//! Implements `builtins.derivation`, the core of what makes Nix build packages.
use crate::builtins::DerivationError;
use crate::snix_store_io::SnixStoreIO;
use bstr::BString;
use nix_compat::derivation::{DerivationBuilder, OutputHash, OutputName};
use nix_compat::store_path::{StorePath, StorePathRef};
use snix_build_glue::known_paths::KnownPaths;
use snix_eval::builtin_macros::builtins;
use snix_eval::generators::{self, GenCo, emit_warning_kind};
use snix_eval::{
    AddContext, ErrorKind, NixAttrs, NixContext, NixContextElement, Value, WarningKind,
};
use std::collections::{BTreeSet, VecDeque, btree_map};
use std::rc::Rc;

// Constants used for strangely named fields in derivation inputs.
const IGNORE_NULLS: &str = "__ignoreNulls";
pub const STRUCTURED_ATTRS_ENABLE_KEY: &str = "__structuredAttrs";

/// Ensure a derivation (and its transitive `input_derivations`) is registered in `known_paths`,
/// loading any previously-built `.drv` files from the store if necessary.
fn ensure_drv_loaded(
    drv_path: &StorePath,
    known_paths: &mut KnownPaths,
    state: &SnixStoreIO,
) -> std::io::Result<()> {
    if known_paths.get_drv_by_drvpath(&drv_path.as_ref()).is_some() {
        return Ok(());
    }
    let unverified = state
        .tokio_handle
        .block_on(state.scheduler.load_derivation(drv_path))?;
    let deps: Vec<StorePath> = unverified.input_derivations().keys().cloned().collect();
    for dep in deps {
        ensure_drv_loaded(&dep, known_paths, state)?;
    }
    known_paths
        .insert_loaded_derivation(unverified, drv_path.name().strip_drv_ext().unwrap_or(drv_path.name()))
        .map_err(std::io::Error::other)?;
    Ok(())
}

/// Populate the inputs of a derivation from the build references
/// found when scanning the derivation's parameters and extracting their contexts.
fn populate_inputs(
    drv: &mut DerivationBuilder,
    full_context: NixContext,
    known_paths: &mut KnownPaths,
    state: &SnixStoreIO,
) -> std::io::Result<()> {
    for element in full_context.iter() {
        match element {
            NixContextElement::Plain(source) => {
                let sp = StorePathRef::from_absolute_path(source.as_bytes())
                    .expect("invalid store path")
                    .to_owned();
                drv.input_sources.insert(sp);
            }

            NixContextElement::Single {
                name,
                derivation: derivation_str,
            } => {
                let (derivation, _rest) =
                    StorePath::from_absolute_path_full(derivation_str).expect("valid store path");

                #[cfg(debug_assertions)]
                assert!(
                    _rest.iter().next().is_none(),
                    "Extra path not empty for {derivation_str}"
                );

                let _ = ensure_drv_loaded(&derivation, known_paths, state);

                let name: OutputName = name
                    .parse()
                    .expect("Snix bug: output name in context invalid");

                match drv.input_derivations.entry(derivation.clone()) {
                    btree_map::Entry::Vacant(entry) => {
                        entry.insert(BTreeSet::from([name]));
                    }

                    btree_map::Entry::Occupied(mut entry) => {
                        entry.get_mut().insert(name);
                    }
                }
            }

            NixContextElement::Derivation(drv_path) => {
                let (root_drv, _rest) =
                    StorePath::from_absolute_path_full(drv_path).expect("valid store path");

                #[cfg(debug_assertions)]
                assert!(
                    _rest.iter().next().is_none(),
                    "Extra path not empty for {drv_path}"
                );

                // Match C++ Nix DrvDeep (`computeFSClosure(d.drvPath, refs)`):
                // expand the full transitive closure of the derivation path across both
                // `.drv` files (input_derivations + input_sources) and store path references.
                let mut visited = BTreeSet::new();
                let mut queue = VecDeque::new();
                if visited.insert(root_drv.clone()) {
                    queue.push_back(root_drv);
                }

                while let Some(sp) = queue.pop_front() {
                    drv.input_sources.insert(sp.clone());

                    if sp.name().is_drv() {
                        ensure_drv_loaded(&sp, known_paths, state)?;
                        let dep_drv = known_paths
                            .get_drv_by_drvpath(&sp.as_ref())
                            .expect("derivation loaded into KnownPaths");
                        let output_names: Vec<OutputName> =
                            dep_drv.outputs().names().cloned().collect();
                        let next_drvs: Vec<StorePath> =
                            dep_drv.input_derivations().keys().cloned().collect();
                        let next_srcs: Vec<StorePath> =
                            dep_drv.input_sources().iter().cloned().collect();

                        match drv.input_derivations.entry(sp.clone()) {
                            btree_map::Entry::Vacant(entry) => {
                                entry.insert(output_names.into_iter().collect());
                            }
                            btree_map::Entry::Occupied(mut entry) => {
                                entry.get_mut().extend(output_names);
                            }
                        }

                        for child_drv in next_drvs {
                            if visited.insert(child_drv.clone()) {
                                queue.push_back(child_drv);
                            }
                        }
                        for child_src in next_srcs {
                            if visited.insert(child_src.clone()) {
                                queue.push_back(child_src);
                            }
                        }
                    } else if let Ok(Some(meta)) = state
                        .tokio_handle
                        .block_on(state.scheduler.path_info_service.get_metadata(*sp.digest()))
                    {
                        for reference in meta.references {
                            if visited.insert(reference.clone()) {
                                queue.push_back(reference);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[builtins(state = "Rc<SnixStoreIO>")]
pub(crate) mod derivation_builtins {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use bstr::ByteSlice;

    use nix_compat::derivation::{OutputHashMode, OutputsBuilder};
    use nix_compat::nixhash::{HashAlgo, NixHash};
    use nix_compat::store_path::{StorePathName, downstream_placeholder, hash_placeholder};
    use snix_build_glue::builder;
    use snix_eval::generators::Gen;
    use snix_eval::{NixContext, NixContextElement, NixString, try_cek_to_value};

    use crate::builtins::utils::strong_importing_coerce_to_string;

    use super::*;

    #[builtin("placeholder")]
    async fn builtin_placeholder(co: GenCo, input: Value) -> Result<Value, ErrorKind> {
        if input.is_catchable() {
            return Ok(input);
        }

        let nix_string = input
            .to_str()
            .context("looking at output name in builtins.placeholder")?;
        let output_name = nix_string.to_str()?;

        let placeholder = hash_placeholder(output_name);

        Ok(placeholder.into())
    }

    /// Strictly construct a Nix derivation from the supplied arguments.
    ///
    /// This is considered an internal function, users usually want to
    /// use the higher-level `builtins.derivation` instead.
    #[builtin("derivationStrict")]
    async fn builtin_derivation_strict(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        input: Value,
    ) -> Result<Value, ErrorKind> {
        if input.is_catchable() {
            return Ok(input);
        }

        let input = input.to_attrs()?;
        let name = generators::request_force(&co, input.select_required("name")?.clone()).await;

        if name.is_catchable() {
            return Ok(name);
        }

        let name = name.to_str().context("determining derivation name")?;
        let drv_name = StorePathName::from_slice(&name).map_err(|err| {
            DerivationError::InvalidDerivation(
                nix_compat::derivation::DerivationError::InvalidDerivationName(
                    name.to_vec(),
                    err.into(),
                ),
            )
        })?;

        let mut drv = DerivationBuilder::default();

        let mut input_context = NixContext::new();

        /// Inserts a key and value into the drv.environment BTreeMap, and fails if the
        /// key did already exist before.
        fn insert_env(
            drv: &mut DerivationBuilder,
            k: &str, /* TODO: non-utf8 env keys */
            v: BString,
        ) -> Result<(), DerivationError> {
            if drv.environment.insert(k.into(), v).is_some() {
                return Err(DerivationError::DuplicateEnvVar(k.into()));
            }
            Ok(())
        }

        // Check whether null attributes should be ignored or passed through.
        let ignore_nulls = match input.select(IGNORE_NULLS) {
            Some(b) => generators::request_force(&co, b.clone()).await.as_bool()?,
            None => false,
        };

        // Peek at the STRUCTURED_ATTRS argument.
        // If it's set and true, provide a BTreeMap that gets populated while looking at the arguments.
        // We need it to be a BTreeMap, so iteration order of keys is reproducible.
        let mut structured_attrs: Option<BTreeMap<&str, serde_json::Value>> =
            match input.select(STRUCTURED_ATTRS_ENABLE_KEY) {
                Some(b) => generators::request_force(&co, b.clone())
                    .await
                    .as_bool()?
                    .then_some(Default::default()),
                None => None,
            };

        let mut output_hash: Option<String> = None;
        let mut output_hash_algo: Option<String> = None;
        let mut output_hash_mode: Option<String> = None;
        let mut content_addressed = false;
        let mut impure = false;

        // Look at the arguments passed to builtins.derivationStrict.
        // Some set special fields in the Derivation struct, some change
        // behaviour of other functionality.
        for (arg_name, arg_value) in input.iter_sorted() {
            let arg_name = arg_name.to_str()?;
            // force the current value.
            let value = generators::request_force(&co, arg_value.clone()).await;

            // filter out nulls if ignore_nulls is set.
            if ignore_nulls && matches!(value, Value::Null) {
                continue;
            }

            match arg_name {
                // Command line arguments to the builder.
                // These are only set in drv.arguments.
                "args" => {
                    for arg in value.to_list()? {
                        let s =
                            try_cek_to_value!(strong_importing_coerce_to_string(&co, arg).await);
                        input_context.mimic(&s);
                        drv.arguments.push(s.to_str()?.to_owned())
                    }
                }

                // If outputs is set, populate drv.outputs with them.
                "outputs" => {
                    if let Some(structured_attrs) = structured_attrs.as_mut() {
                        let outputs = value
                            .to_list()
                            .context("looking at the `outputs` parameter of the derivation")?;
                        let mut output_names = Vec::with_capacity(outputs.len());
                        for output in outputs {
                            let output_name = generators::request_force(&co, output)
                                .await
                                .to_str()
                                .context("determining output name")?;
                            input_context.mimic(&output_name);
                            let output_name: OutputName = output_name
                                .to_str()?
                                .parse()
                                .map_err(|err| ErrorKind::SnixError(Arc::new(err)))?;
                            output_names.push(output_name);
                        }
                        let mut outputs_set: BTreeSet<_> = output_names.iter().cloned().collect();
                        if outputs_set.len() != output_names.len() {
                            for output_name in output_names {
                                if !outputs_set.remove(&output_name) {
                                    return Err(DerivationError::DuplicateOutput(output_name).into());
                                }
                            }
                            unreachable!("should have found the duplicate output name");
                        }
                        drv.outputs = OutputsBuilder::InputAddressed(outputs_set);
                        let names = output_names.iter().map(ToString::to_string).collect();
                        structured_attrs.insert(arg_name, names);
                    } else if matches!(value, Value::String(_)) {
                        let val_str = try_cek_to_value!(
                            strong_importing_coerce_to_string(&co, value).await
                        );
                        input_context.mimic(&val_str);
                        let raw_str = val_str.to_str()?;
                        let mut output_names = Vec::new();
                        for tok in raw_str.split_whitespace() {
                            let output_name: OutputName = tok
                                .parse()
                                .map_err(|err| ErrorKind::SnixError(Arc::new(err)))?;
                            output_names.push(output_name);
                        }
                        let mut outputs_set: BTreeSet<_> = output_names.iter().cloned().collect();
                        if outputs_set.len() != output_names.len() {
                            for output_name in output_names {
                                if !outputs_set.remove(&output_name) {
                                    return Err(DerivationError::DuplicateOutput(output_name).into());
                                }
                            }
                            unreachable!("should have found the duplicate output name");
                        }
                        drv.outputs = OutputsBuilder::InputAddressed(outputs_set);
                        insert_env(&mut drv, arg_name, val_str.as_bytes().into())?;
                    } else {
                        let outputs = value
                            .to_list()
                            .context("looking at the `outputs` parameter of the derivation")?;

                        let mut output_names = Vec::with_capacity(outputs.len());

                        for output in outputs {
                            let output_name = generators::request_force(&co, output)
                                .await
                                .to_str()
                                .context("determining output name")?;

                            input_context.mimic(&output_name);

                            let output_name: OutputName = output_name
                                .to_str()?
                                .parse()
                                .map_err(|err| ErrorKind::SnixError(Arc::new(err)))?;

                            output_names.push(output_name);
                        }
                        let mut outputs_set: BTreeSet<_> = output_names.iter().cloned().collect();
                        if outputs_set.len() != output_names.len() {
                            for output_name in output_names {
                                if !outputs_set.remove(&output_name) {
                                    return Err(DerivationError::DuplicateOutput(output_name).into());
                                }
                            }
                            unreachable!("should have found the duplicate output name");
                        }
                        drv.outputs = OutputsBuilder::InputAddressed(outputs_set);
                        insert_env(&mut drv, arg_name, output_names.join(" ").into())?;
                    }
                    // drv.environment[$output_name] is added after the loop,
                    // with whatever is in drv.outputs[$output_name].
                }

                // handle builder and system.
                "builder" | "system" => {
                    let val_str =
                        try_cek_to_value!(strong_importing_coerce_to_string(&co, value).await);
                    input_context.mimic(&val_str);

                    if arg_name == "builder" {
                        val_str.to_str()?.clone_into(&mut drv.command);
                    } else {
                        val_str.to_str()?.clone_into(&mut drv.system);
                    }

                    // Either populate drv.environment or structured_attrs.
                    if let Some(ref mut structured_attrs) = structured_attrs {
                        // No need to check for dups, we only iterate over every attribute name once
                        structured_attrs.insert(arg_name, val_str.to_str()?.to_owned().into());
                    } else {
                        insert_env(&mut drv, arg_name, val_str.as_bytes().into())?;
                    }
                }

                // Don't add `STRUCTURED_ATTRS_ENABLE_KEY`.
                STRUCTURED_ATTRS_ENABLE_KEY if structured_attrs.is_some() => continue,

                // IGNORE_NULLS is always skipped, even if it's not set to true.
                IGNORE_NULLS => continue,

                "__contentAddressed" => {
                    if value.as_bool()? {
                        content_addressed = true;
                        continue;
                    }
                    if let Some(ref mut structured_attrs) = structured_attrs {
                        let (val_json, context) = value.into_contextful_json(&co).await?;
                        input_context.extend(context);
                        structured_attrs.insert(arg_name, val_json);
                    } else {
                        let val_str = try_cek_to_value!(
                            strong_importing_coerce_to_string(&co, value).await
                        );
                        input_context.mimic(&val_str);
                        insert_env(&mut drv, arg_name, val_str.as_bytes().into())?;
                    }
                }

                "__impure" => {
                    if value.as_bool()? {
                        impure = true;
                        continue;
                    }
                    if let Some(ref mut structured_attrs) = structured_attrs {
                        let (val_json, context) = value.into_contextful_json(&co).await?;
                        input_context.extend(context);
                        structured_attrs.insert(arg_name, val_json);
                    } else {
                        let val_str = try_cek_to_value!(
                            strong_importing_coerce_to_string(&co, value).await
                        );
                        input_context.mimic(&val_str);
                        insert_env(&mut drv, arg_name, val_str.as_bytes().into())?;
                    }
                }

                // all other args.
                _ => {
                    if arg_name == builder::attrs::STRUCTURED_ATTRS_JSON_KEY {
                        return Err(DerivationError::StructuredAttrsJsonKeyPresent.into());
                    }

                    match structured_attrs {
                        // In SA case, force and add to structured attrs.
                        Some(ref mut structured_attrs) => {
                            let val = generators::request_force(&co, value).await;
                            if val.is_catchable() {
                                return Ok(val);
                            }
                            if matches!(
                                arg_name,
                                "outputHash" | "outputHashAlgo" | "outputHashMode"
                            ) {
                                let s = try_cek_to_value!(
                                    strong_importing_coerce_to_string(&co, val.clone()).await
                                );
                                let s_str = s.to_str()?.to_owned();
                                match arg_name {
                                    "outputHash" => output_hash = Some(s_str),
                                    "outputHashAlgo" => output_hash_algo = Some(s_str),
                                    "outputHashMode" => output_hash_mode = Some(s_str),
                                    _ => {}
                                }
                            }

                            let (val_json, context) = val.into_contextful_json(&co).await?;
                            input_context.extend(context);

                            // No need to check for dups, we only iterate over every attribute name once
                            structured_attrs.insert(arg_name, val_json);
                        }
                        // In non-SA case, coerce to string and add to env.
                        None => {
                            let val_str = try_cek_to_value!(
                                strong_importing_coerce_to_string(&co, value).await
                            );
                            input_context.mimic(&val_str);

                            if matches!(
                                arg_name,
                                "outputHash" | "outputHashAlgo" | "outputHashMode"
                            ) {
                                let s_str = val_str.to_str()?.to_owned();
                                match arg_name {
                                    "outputHash" => output_hash = Some(s_str),
                                    "outputHashAlgo" => output_hash_algo = Some(s_str),
                                    "outputHashMode" => output_hash_mode = Some(s_str),
                                    _ => {}
                                }
                            }

                            insert_env(&mut drv, arg_name, val_str.as_bytes().into())?;
                        }
                    }
                }
            }
        }
        // end of per-argument loop

        // Set the outputs, dealing with FOD / floating CA / impure fields if required.
        {
            if let Some(hash_str) = output_hash {
                if content_addressed || impure {
                    return Err(ErrorKind::SnixError(Arc::new(
                        DerivationError::ConflictingOutputTypes,
                    )));
                }
                if !drv.outputs.is_single() || !drv.outputs.contains(&OutputName::out()) {
                    return Err(ErrorKind::SnixError(Arc::new(
                        DerivationError::ConflictingOutputTypes,
                    )));
                }

                // parse outputHashMode.
                let mode = output_hash_mode
                    .filter(|s| !s.is_empty())
                    .map(|s| s.parse().map_err(|err| ErrorKind::SnixError(Arc::new(err))))
                    .transpose()?
                    .unwrap_or(OutputHashMode::Flat);

                // parse outputHashAlgo
                let want_algo: Option<HashAlgo> = output_hash_algo
                    .filter(|s| !s.is_empty())
                    .map(|s| s.parse())
                    .transpose()
                    .map_err(|err| ErrorKind::SnixError(Arc::new(err)))?;

                // construct a NixHash (empty string means dummy all-zero digest when algo is set)
                let hash = if hash_str.is_empty() {
                    let algo = want_algo.ok_or_else(|| {
                        ErrorKind::InvalidHash(
                            "empty outputHash requires outputHashAlgo".to_string(),
                        )
                    })?;
                    NixHash::zero(algo)
                } else {
                    NixHash::from_str(&hash_str, want_algo)
                        .map_err(|err| ErrorKind::SnixError(Arc::new(err)))?
                };

                if mode == OutputHashMode::Text && hash.algo() != HashAlgo::Sha256 {
                    return Err(ErrorKind::InvalidHash(
                        "text outputHashMode only supports sha256".to_string(),
                    ));
                }

                // Emit a warning if the hash was SRI, but with wrong padding.
                if let Some(rest) = hash_str.strip_prefix(hash.algo().sri_prefix())
                    && data_encoding::BASE64.encode_len(hash.algo().digest_length()) != rest.len()
                {
                    emit_warning_kind(&co, WarningKind::SRIHashWrongPadding).await;
                }
                drv.outputs = OutputsBuilder::Fixed(OutputHash { mode, hash });
            } else if impure || content_addressed {
                let mode = output_hash_mode
                    .filter(|s| !s.is_empty())
                    .map(|s| s.parse().map_err(|err| ErrorKind::SnixError(Arc::new(err))))
                    .transpose()?
                    .unwrap_or(OutputHashMode::Recursive);
                let algo = output_hash_algo
                    .filter(|s| !s.is_empty())
                    .map(|s| s.parse())
                    .transpose()
                    .map_err(|err| ErrorKind::SnixError(Arc::new(err)))?
                    .unwrap_or(HashAlgo::Sha256);
                if mode == OutputHashMode::Text && algo != HashAlgo::Sha256 {
                    return Err(ErrorKind::InvalidHash(
                        "text outputHashMode only supports sha256".to_string(),
                    ));
                }
                let names: BTreeSet<OutputName> = drv.outputs.names().cloned().collect();
                drv.outputs = if impure {
                    OutputsBuilder::Impure { mode, algo, names }
                } else {
                    OutputsBuilder::FloatingCa { mode, algo, names }
                };
            }
        }

        // Each output name needs to exist in the environment and will be populated
        // by the DerivationBuilder. DerivationBuilder will emit a tracing warning
        // if any environment variables shadow the output name. We though want to emit
        // our own warning and so we remove the offending variables while emit warnings.
        for output_name in drv.outputs.names() {
            if drv.environment.remove(output_name.as_str()).is_some() {
                emit_warning_kind(&co, WarningKind::ShadowedOutput(output_name.to_string())).await;
            }
        }

        if let Some(structured_attrs) = structured_attrs {
            // configure __json using nlohmann/C++ Nix compatible float formatting
            drv.environment.insert(
                builder::attrs::STRUCTURED_ATTRS_JSON_KEY.to_string(),
                BString::from(snix_eval::to_nix_json_string(&structured_attrs)?),
            );
        }

        let mut known_paths = state.as_ref().scheduler.known_paths.write();
        populate_inputs(&mut drv, input_context, &mut known_paths, state.as_ref()).map_err(
            |e| ErrorKind::IO {
                path: None,
                error: Rc::new(e),
            },
        )?;

        // Register the Derivation in known_paths, getting back a verified variant.
        let drv = known_paths
            .add_derivation(drv_name, drv)
            .map_err(|e| ErrorKind::SnixError(Arc::from(e)))?;

        // Assemble the attrset to return from this builtin.
        Ok(Value::Attrs(NixAttrs::from_iter(
            drv.outputs()
                .names()
                .map(|output_name| {
                    let out_str = drv
                        .outputs()
                        .get(output_name)
                        .map(|path| path.to_absolute_path())
                        .unwrap_or_else(|| downstream_placeholder(drv.drv_path(), output_name));
                    (
                        output_name.into(),
                        NixString::new_context_from(
                            NixContextElement::Single {
                                name: output_name.into(),
                                derivation: drv.drv_path().to_absolute_path(),
                            }
                            .into(),
                            out_str,
                        ),
                    )
                })
                .chain(std::iter::once((
                    "drvPath".to_owned(),
                    NixString::new_context_from(
                        NixContextElement::Derivation(drv.drv_path().to_absolute_path()).into(),
                        drv.drv_path().to_absolute_path(),
                    ),
                ))),
        )))
    }
}
