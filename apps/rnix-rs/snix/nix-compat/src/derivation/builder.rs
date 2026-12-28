use std::collections::{BTreeMap, BTreeSet};

use bstr::BString;
use tracing::warn;

use crate::derivation::outputs::OutputsBuilder;
use crate::derivation::write::{AtermWriteable, shadow};
use crate::derivation::{Derivation, UnverifiedDerivation};
use crate::derivation::{
    DerivationError, HashDerivationModuloLookup, HdmLookup, OutputHashMode, OutputName, Outputs,
    outputs::OutputsError,
};
use crate::nixhash::{NixHash, Sha256, Sha256Digester};
use crate::store_path::{self, StorePath, StorePathName, current_store_dir, hash_placeholder};

/// Builder for [`Derivation`] and [`UnverifiedDerivation`].
///
/// This helps to build either a `Derivation` or a `UnverifiedDerivation` from
/// its component fields.
///
/// Since both `Derivation` and `UnverifiedDerivation` are immutable
/// this builder is needed to construct them from scratch.
///
/// The fields are public so that they can be mutated without any getters and setters.
/// The fields don't know about output paths for a derivation, only output names
/// and whether it's a FOD.
///
/// Once the fields are populated:
///  - [`build`] returns a fully validated [`Derivation`].
///    It takes the derivation name and the HDM lookup function, calculating output paths on its own.
///  - [`build_unverified`] returns a [`UnverifiedDerivation`]
///    It takes [Outputs], which can be constructed using the constructors there.
///
/// ## Validation
///
/// When building a [`Derivation`] or an [`UnverifiedDerivation`] the following things are checked:
/// - [`StorePath`] of input derivations end in `.drv`.
/// - `system` is not empty.
/// - `builder` is not empty.
/// - no environment variable name is empty.
///
/// In addition, if producing a [Derivation], all of its invariants are checked as well.
///
/// [`StorePath`]: nix_compat::store_path::StorePath
/// [`build`]: Self::build
/// [`build_unverified`]: Self::build_unverified
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
pub struct DerivationBuilder {
    /// Command line arguments to builder
    #[cfg_attr(feature = "serde", serde(rename = "args"))]
    pub arguments: Vec<String>,

    /// Command to execute. This is usually a path to `bash`.
    ///
    /// **NOTE:** This is called `builder` in cppnix and in Nix code.
    pub command: String,

    /// Environment variables to include in build environmennt.
    #[cfg_attr(feature = "serde", serde(rename = "env"))]
    pub environment: BTreeMap<String, BString>,

    /// Map from drv path to output names used from this derivation.
    #[cfg_attr(feature = "serde", serde(rename = "inputDrvs"))]
    pub input_derivations: BTreeMap<StorePath, BTreeSet<OutputName>>,

    /// Plain store paths of additional inputs.
    #[cfg_attr(feature = "serde", serde(rename = "inputSrcs"))]
    pub input_sources: BTreeSet<StorePath>,

    /// Builder for the outputs of this derivation.
    pub outputs: OutputsBuilder,

    /// System used to build this derivation.
    pub system: String,
}

impl DerivationBuilder {
    /// Calculate HDM with provided environment variable and output replacements.
    pub(super) fn hash_derivation_modulo_with_outputs<O, L, E, EK, EV>(
        &self,
        environment: E,
        outputs: &O,
        lookup: L,
    ) -> Result<Sha256, DerivationError>
    where
        E: IntoIterator<Item = (EK, EV)>,
        EK: AsRef<[u8]>,
        EV: AsRef<[u8]>,
        O: AtermWriteable,
        L: HashDerivationModuloLookup,
    {
        // For each input_derivation, look up the hash derivation modulo,
        // and replace the derivation path with the hash_derivation_modulo.
        let mut replacements = BTreeMap::<Sha256, BTreeSet<OutputName>>::new();
        for (drv_path, output_names) in &self.input_derivations {
            let hdm = lookup
                .lookup_hdm(&drv_path.as_ref())
                .ok_or_else(|| DerivationError::MissingInputDerivation(drv_path.clone()))?;

            replacements
                .entry(hdm)
                .or_default()
                .extend(output_names.iter().cloned());
        }

        let mut hasher = Sha256Digester::new();
        let _ = self.serialize_with_replacements(
            &mut hasher,
            environment,
            outputs,
            replacements.iter(),
        );

        Ok(hasher.finalize())
    }

    fn hash_derivation_modulo<L>(&self, lookup: L) -> Result<Sha256, DerivationError>
    where
        L: HashDerivationModuloLookup,
    {
        // In order to generate the correct ATerm, the environment variables that
        // correspond to each output need to be blank, but since `environment` is
        // a public field we can't gurantee this. So instead make a special
        // iterator where the blank entries hide the actual contents in
        // `environment`.
        let environment = shadow(
            self.environment
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_slice())),
            self.outputs.names().map(|name| (name.as_str(), &b""[..])),
        );
        self.hash_derivation_modulo_with_outputs(environment, &self.outputs, lookup)
    }

    /// Calculate and return [`Outputs`] for this `DerivationBuilder`.
    ///
    /// This will also ensure that the [`OutputsBuilder`] is valid, and that
    /// the provided `name` can be combined with the name of the output to
    /// produce a valid [`StorePath`].
    ///
    /// To calculate the outputs paths for input addressed outputs we
    /// need to lookup the [hash derivation modulo] of all input
    /// derivations, which is done using the provided
    /// [`HashDerivationModuloLookup`].
    ///
    /// Internally this calls [`store_path::build_ca_path`] or
    /// [`store_path::build_output_path`], depending on output type, to actually
    /// make the [`StorePath`].
    ///
    /// [hash derivation modulo]: nix_compat::derivation#hash-derivation-modulo
    pub fn calculate_outputs<L>(
        &self,
        name: &StorePathName,
        lookup: L,
    ) -> Result<Outputs, DerivationError>
    where
        L: HashDerivationModuloLookup,
    {
        match &self.outputs {
            OutputsBuilder::Fixed(output_hash) => {
                let store_dir = current_store_dir();
                let store_path = match output_hash.mode {
                    OutputHashMode::Text => {
                        let NixHash::Sha256(digest) = output_hash.hash else {
                            return Err(OutputsError::InvalidOutputNameForFixed(
                                "text mode only supports sha256".to_string(),
                            )
                            .into());
                        };
                        store_path::build_text_path_from_content_digest_in(
                            &store_dir,
                            name,
                            digest,
                            [],
                        )
                    }
                    OutputHashMode::Git => {
                        store_path::build_git_ca_path_in(&store_dir, name, &output_hash.hash)
                    }
                    OutputHashMode::Flat | OutputHashMode::Recursive => {
                        store_path::build_ca_path_in(
                            &store_dir,
                            name,
                            output_hash.mode == OutputHashMode::Recursive,
                            &output_hash.hash,
                            [],
                            false,
                        )
                    }
                };
                Ok(Outputs::fixed_output(
                    output_hash.clone(),
                    store_path.to_owned(),
                ))
            }
            OutputsBuilder::FloatingCa { mode, algo, names } => {
                if names.is_empty() {
                    return Err(OutputsError::NoOutputs().into());
                }
                Ok(Outputs::floating_ca(*mode, *algo, names.clone()))
            }
            OutputsBuilder::Impure { mode, algo, names } => {
                if names.is_empty() {
                    return Err(OutputsError::NoOutputs().into());
                }
                Ok(Outputs::impure(*mode, *algo, names.clone()))
            }
            OutputsBuilder::Deferred(names) => {
                if names.is_empty() {
                    return Err(OutputsError::NoOutputs().into());
                }
                Ok(Outputs::deferred(names.clone()))
            }
            OutputsBuilder::InputAddressed(output_names) if output_names.is_empty() => {
                Err(OutputsError::NoOutputs().into())
            }
            OutputsBuilder::InputAddressed(output_names) => {
                let mut has_deferred = false;
                for drv_path in self.input_derivations.keys() {
                    match lookup.lookup_hdm_state(&drv_path.as_ref()) {
                        HdmLookup::Found(_) => {}
                        HdmLookup::Deferred => {
                            has_deferred = true;
                            break;
                        }
                        HdmLookup::Missing => {
                            return Err(DerivationError::MissingInputDerivation(drv_path.clone()));
                        }
                    }
                }
                if has_deferred {
                    return Ok(Outputs::deferred(output_names.clone()));
                }

                let hash_derivation_modulo = self.hash_derivation_modulo(lookup)?;
                let store_dir = current_store_dir();
                let mut outputs = BTreeMap::new();
                for output_name in output_names.iter() {
                    // Assemble the name, which is either the drv-name suffixed `-{output_name}`,
                    // except in the `out` case, where it's omitted.
                    let name = output_name.build_store_path_name(name).map_err(|e| {
                        OutputsError::InvalidOutputDerivationPath(name.to_string(), e.into())
                    })?;

                    // use [build_output_path_in] with [hash_derivation_modulo].
                    let store_path = store_path::build_output_path_in(
                        &store_dir,
                        &name,
                        &hash_derivation_modulo,
                        output_name,
                    );
                    if outputs
                        .insert(output_name.clone(), store_path.to_owned())
                        .is_some()
                    {
                        return Err(OutputsError::DuplicateOutputName(output_name.clone()).into());
                    }
                }
                Outputs::input_addressed_from_iter(outputs).map_err(From::from)
            }
        }
    }

    /// Consume this builder and return the built [`Derivation`] if possible.
    ///
    /// This will build the [validated] and full [`Derivation`] using the data from
    /// this `DerivationBuilder`, the provided `name` and provided
    /// [`HashDerivationModuloLookup`].
    ///
    /// [validated]: #validation
    pub fn build<L>(self, name: &StorePathName, lookup: L) -> Result<Derivation, DerivationError>
    where
        L: HashDerivationModuloLookup,
    {
        Ok(self.build_with_hdm(name, lookup)?.0)
    }

    /// Consume this builder and return both the validated [`Derivation`] and its precomputed
    /// hash derivation modulo (`None` for floating CA / impure / deferred derivations).
    ///
    /// For non-deferred input-addressed derivations, this fuses the Output-HDM, Input-HDM, and
    /// `drvPath` SHA-256 calculations so `replacements`, invariant ATerm fields, and non-output
    /// environment variable escaping are performed only once.
    pub fn build_with_hdm<L>(
        self,
        name: &StorePathName,
        lookup: L,
    ) -> Result<(Derivation, Option<Sha256>), DerivationError>
    where
        L: HashDerivationModuloLookup,
    {
        if let OutputsBuilder::InputAddressed(ref output_names) = self.outputs {
            if output_names.is_empty() {
                return Err(OutputsError::NoOutputs().into());
            }

            let mut replacements = BTreeMap::<Sha256, BTreeSet<OutputName>>::new();
            let mut has_deferred = false;
            for (drv_path, dep_outs) in &self.input_derivations {
                match lookup.lookup_hdm_state(&drv_path.as_ref()) {
                    HdmLookup::Found(hdm) => {
                        replacements
                            .entry(hdm)
                            .or_default()
                            .extend(dep_outs.iter().cloned());
                    }
                    HdmLookup::Deferred => {
                        has_deferred = true;
                        break;
                    }
                    HdmLookup::Missing => {
                        return Err(DerivationError::MissingInputDerivation(drv_path.clone()));
                    }
                }
            }

            if has_deferred {
                let outputs = Outputs::deferred(output_names.clone());
                let inner = self.build_unverified(outputs)?;
                let drv_path = inner.calculate_derivation_path(name)?;
                return Ok((Derivation { drv_path, inner }, None));
            }

            use crate::derivation::write::{
                AtermWriteable, DERIVATION_PREFIX, write_arguments, write_builder, write_char,
                write_field, write_input_derivations, write_input_sources, write_system,
            };
            use std::io::Write;

            // Pre-serialize invariant ATerm middle section once.
            let mut middle_buf = Vec::with_capacity(256);
            let _ = write_char(&mut middle_buf, ',');
            let _ = write_input_sources(&mut middle_buf, &self.input_sources);
            let _ = write_char(&mut middle_buf, ',');
            let _ = write_system(&mut middle_buf, &self.system);
            let _ = write_char(&mut middle_buf, ',');
            let _ = write_builder(&mut middle_buf, &self.command);
            let _ = write_char(&mut middle_buf, ',');
            let _ = write_arguments(&mut middle_buf, &self.arguments);
            let _ = write_char(&mut middle_buf, ',');

            // Pre-serialize HDM-replaced input derivations once.
            let mut hdm_input_drvs_buf = Vec::with_capacity(self.input_derivations.len() * 80 + 2);
            let _ = write_input_derivations(&mut hdm_input_drvs_buf, replacements.iter());

            // Pre-serialize env map once, leaving placeholders where output values are spliced.
            let mut env_buf = Vec::with_capacity(self.environment.len() * 48 + 4);
            let mut env_slots: Vec<(usize, OutputName)> = Vec::with_capacity(output_names.len());
            let _ = write_char(&mut env_buf, '[');
            let merged = shadow(
                self.environment
                    .iter()
                    .map(|(k, v)| (k.as_str(), Some(v.as_slice()))),
                output_names.iter().map(|n| (n.as_str(), None)),
            );
            for (i, (k, v_opt)) in merged.enumerate() {
                if i > 0 {
                    let _ = write_char(&mut env_buf, ',');
                }
                let _ = write_char(&mut env_buf, '(');
                let _ = write_field(&mut env_buf, k, true);
                let _ = write_char(&mut env_buf, ',');
                if let Some(v) = v_opt {
                    let _ = write_field(&mut env_buf, v, true);
                } else {
                    let out_name = output_names
                        .get(k)
                        .expect("placeholder key must be in output_names");
                    env_slots.push((env_buf.len(), out_name.clone()));
                }
                let _ = write_char(&mut env_buf, ')');
            }
            let _ = write_char(&mut env_buf, ']');
            let _ = write_char(&mut env_buf, ')');

            let write_env_with = |hasher: &mut Sha256Digester, outputs: Option<&Outputs>| {
                let mut cursor = 0usize;
                for (slot_off, out_name) in &env_slots {
                    let _ = hasher.write_all(&env_buf[cursor..*slot_off]);
                    match outputs.and_then(|o| o.get(out_name)) {
                        Some(sp) => {
                            let _ = write_field(hasher, sp.to_absolute_path().as_bytes(), true);
                        }
                        None => {
                            let _ = hasher.write_all(b"\"\"");
                        }
                    }
                    cursor = *slot_off;
                }
                let _ = hasher.write_all(&env_buf[cursor..]);
            };

            // 1. Output-HDM (empty output paths in both outputs list and env).
            let mut out_hdm_hasher = Sha256Digester::new();
            let _ = out_hdm_hasher.write_all(DERIVATION_PREFIX.as_bytes());
            let _ = write_char(&mut out_hdm_hasher, '(');
            let _ = self.outputs.aterm_write(&mut out_hdm_hasher);
            let _ = write_char(&mut out_hdm_hasher, ',');
            let _ = out_hdm_hasher.write_all(&hdm_input_drvs_buf);
            let _ = out_hdm_hasher.write_all(&middle_buf);
            write_env_with(&mut out_hdm_hasher, None);
            let out_hdm = out_hdm_hasher.finalize();

            let store_dir = current_store_dir();
            let mut outputs_map = BTreeMap::new();
            for output_name in output_names.iter() {
                let sp_name = output_name.build_store_path_name(name).map_err(|e| {
                    OutputsError::InvalidOutputDerivationPath(name.to_string(), e.into())
                })?;
                let store_path =
                    store_path::build_output_path_in(&store_dir, &sp_name, &out_hdm, output_name);
                if outputs_map
                    .insert(output_name.clone(), store_path.to_owned())
                    .is_some()
                {
                    return Err(OutputsError::DuplicateOutputName(output_name.clone()).into());
                }
            }
            let outputs = Outputs::input_addressed_from_iter(outputs_map)?;

            // Build & validate UnverifiedDerivation (preserving shadow warnings & validation).
            let inner = self.build_unverified(outputs)?;

            // 2. Input-HDM (real output paths in both outputs list and env, HDM-replaced inputDrvs).
            let mut outputs_aterm = Vec::with_capacity(inner.outputs().len() * 80 + 2);
            let _ = inner.outputs().aterm_write(&mut outputs_aterm);

            let mut in_hdm_hasher = Sha256Digester::new();
            let _ = in_hdm_hasher.write_all(DERIVATION_PREFIX.as_bytes());
            let _ = write_char(&mut in_hdm_hasher, '(');
            let _ = in_hdm_hasher.write_all(&outputs_aterm);
            let _ = write_char(&mut in_hdm_hasher, ',');
            let _ = in_hdm_hasher.write_all(&hdm_input_drvs_buf);
            let _ = in_hdm_hasher.write_all(&middle_buf);
            write_env_with(&mut in_hdm_hasher, Some(inner.outputs()));
            let in_hdm = in_hdm_hasher.finalize();

            // 3. drvPath (real output paths, raw inputDrvs, reused middle & env buffers).
            let mut drv_hasher = Sha256Digester::new();
            let _ = drv_hasher.write_all(DERIVATION_PREFIX.as_bytes());
            let _ = write_char(&mut drv_hasher, '(');
            let _ = drv_hasher.write_all(&outputs_aterm);
            let _ = write_char(&mut drv_hasher, ',');
            let _ = write_input_derivations(&mut drv_hasher, inner.input_derivations().iter());
            let _ = drv_hasher.write_all(&middle_buf);
            write_env_with(&mut drv_hasher, Some(inner.outputs()));

            let mut references: BTreeSet<crate::store_path::StorePathRef> = inner
                .input_derivations()
                .keys()
                .map(StorePath::as_ref)
                .collect();
            references.extend(inner.input_sources().iter().map(StorePath::as_ref));
            let drv_name = name.build_drv_name().map_err(|err| {
                DerivationError::InvalidDerivationName(
                    format!("{name}.drv").into_bytes(),
                    err.into(),
                )
            })?;
            let drv_path = store_path::build_text_path_from_content_digest_in(
                &store_dir,
                &drv_name,
                drv_hasher.finalize(),
                references,
            )
            .to_owned();

            return Ok((Derivation { drv_path, inner }, Some(in_hdm)));
        }

        let outputs = self.calculate_outputs(name, lookup)?;
        let inner = self.build_unverified(outputs)?;
        let drv_path = inner.calculate_derivation_path(name)?;
        let hdm = if inner.is_deferred_hdm() {
            None
        } else {
            inner.fod_digest()
        };
        Ok((Derivation { drv_path, inner }, hdm))
    }

    /// Consume this builder and return a [`UnverifiedDerivation`] with the provided `outputs`.
    ///
    /// This will [validate] and update environment variables for outputs to their store paths.
    ///
    /// [validate]: #validation
    pub fn build_unverified(
        mut self,
        outputs: Outputs,
    ) -> Result<UnverifiedDerivation, DerivationError> {
        // Set environment variables corresponding to outputs to the store path of the outputs,
        // placeholders for floating CA / impure outputs, or empty string for deferred outputs.
        if outputs.is_floating_ca() || outputs.is_impure() {
            for output_name in outputs.names() {
                self.environment.insert(
                    output_name.to_string(),
                    hash_placeholder(output_name.as_str()).into(),
                );
            }
        } else if outputs.is_deferred() {
            for output_name in outputs.names() {
                self.environment
                    .insert(output_name.to_string(), BString::default());
            }
        } else {
            for (output_name, store_path) in outputs.iter() {
                if self
                    .environment
                    .insert(
                        output_name.to_string(),
                        store_path.to_absolute_path().into(),
                    )
                    .is_some()
                {
                    warn!(output.name = %output_name, "this derivation's environment shadows the output name {output_name}");
                }
            }
        }
        self.validate()?;

        // Replace outputs builder if it doesn't match the provided outputs
        if self.outputs != outputs {
            self.outputs = outputs.clone().into_builder();
        }
        Ok(UnverifiedDerivation {
            builder: self,
            outputs,
        })
    }

    /// [Validate] the fields of this builder.
    ///
    /// [Validate]: #validation
    fn validate(&self) -> Result<(), DerivationError> {
        // Validate all input_derivation paths to end with .drv.
        // The output names are already validated as we're using the OutputName type.
        for input_derivation_path in self.input_derivations.keys() {
            if !input_derivation_path.name().is_drv() {
                return Err(DerivationError::InvalidInputDerivationPrefix(
                    input_derivation_path.to_string(),
                ));
            }
        }

        // validate platform
        if self.system.is_empty() {
            return Err(DerivationError::InvalidPlatform(self.system.to_string()));
        }

        // validate command
        if self.command.is_empty() {
            return Err(DerivationError::InvalidCommand(self.command.to_string()));
        }

        // validate env, none of the keys may be empty.
        for k in self.environment.keys() {
            if k.is_empty() {
                return Err(DerivationError::InvalidEnvironmentKey(k.to_string()));
            }
        }

        Ok(())
    }
}
