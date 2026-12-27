//! Provides [`build_env_and_options`] which parses derivation attributes into the
//! sandbox's `environment_vars`, `additional_files`, and [`DerivationOptions`].

// NOTE: structuredAttrs can be tricky to debug, due to some of the following reasons:
//  - structured attrs only works with a real bash,
//    as `NIX_ATTRS_SH_FILE` uses `declare`, which is not present in the busybox sandbox shell.
//  - We must source the bash script, as neither `$PATH` nor `$out` will be present in the env.
// If you want to inspect file contents and/or env vars set, the following
// nix repl prompt might be a good starting point (invoked with `-f path/to/nixpkgs`):
// ```
// :b builtins.derivation { name = "script.sh"; system = builtins.currentSystem; PATH = lib.makeBinPath [pkgs.coreutils]; FOO = "bar"; builder="${bash}/bin/bash";
//    args = ["-xc" "source \${NIX_ATTRS_SH_FILE:-/dev/null}; cat \${NIX_ATTRS_JSON_FILE:-/dev/null}; out=\${out:-\${outputs[out]}}; cat \${NIX_ATTRS_SH_FILE:-/dev/null} >\$out; exit 0"];
//    __structuredAttrs = true;}
// ```
// NOTE: when inspecting the created env, the _ one comes from bash itself!
// > When  bash invokes an external command, the variable _ is set to the full
// > pathname of the command and passed to that command in its environment.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::PathBuf;

use bstr::BString;
use bytes::Bytes;
use nix_compat::derivation::{OutputName, UnverifiedDerivation};
use nix_compat::nixbase32;
use nix_compat::nixhash::Sha256;
use nix_compat::path_info::ExportedPathInfo;
use nix_compat::path_info::export_reference_graph::make_validity_registration;
use nix_compat::store_path::{StorePath, hash_placeholder};
use nix_compat::structured_attrs::write_attrs_sh_file;
use serde::Deserialize;
use snix_build::buildservice::{AdditionalFile, EnvVar};
use snix_store::path_info::PathMetadata;

use crate::builder::opts::DerivationOptions;

/// These are the environment variables that Nix sets in its sandbox for every
/// build.
pub(crate) const NIX_ENVIRONMENT_VARS: [(&str, &str); 12] = [
    ("HOME", "/homeless-shelter"),
    ("NIX_BUILD_CORES", "0"), // TODO: make this configurable?
    ("NIX_BUILD_TOP", "/build"),
    ("NIX_LOG_FD", "2"),
    ("NIX_STORE", "/nix/store"),
    ("PATH", "/path-not-set"),
    ("PWD", "/build"),
    ("TEMP", "/build"),
    ("TEMPDIR", "/build"),
    ("TERM", "xterm-256color"),
    ("TMP", "/build"),
    ("TMPDIR", "/build"),
];

pub const STRUCTURED_ATTRS_JSON_KEY: &str = "__json";

const SH_FILE_ENV_NAME: &str = "NIX_ATTRS_SH_FILE";
const SH_FILE_PATH: &str = "/build/.attrs.sh";
const JSON_FILE_ENV_NAME: &str = "NIX_ATTRS_JSON_FILE";
const JSON_FILE_PATH: &str = "/build/.attrs.json";

// FUTUREWORK: on other architectures (MacOS) these paths might not be const…

/// Optional build-time configuration knobs passed from `nix.conf` / CLI flags.
#[derive(Debug, Default, Clone)]
pub struct BuilderConfig {
    /// Override for `NIX_BUILD_CORES` (when `None`, defaults to `"0"`).
    pub build_cores: Option<usize>,
}

/// Parses derivation attributes (including structuredAttrs, if present)
/// and produces the build's sorted `environment_vars`, `additional_files`, and
/// [`DerivationOptions`].
pub(super) fn build_env_and_options(
    derivation: &UnverifiedDerivation,
    inputs: &BTreeMap<StorePath, PathMetadata>,
    config: &BuilderConfig,
) -> io::Result<(Vec<EnvVar>, Vec<AdditionalFile>, DerivationOptions)> {
    let attrs = DerivationAttrs::from_derivation(derivation)?;
    let drv_opts = DerivationOptions::from_attrs(&attrs)?;
    let is_fixed = derivation.outputs().is_fixed();
    let (environment_vars, additional_files) =
        attrs.into_build_env(inputs, &drv_opts, is_fixed, config)?;
    Ok((environment_vars, additional_files, drv_opts))
}

/// Abstracts over traditional environment variables vs structured attrs.
#[derive(Debug)]
pub(super) enum DerivationAttrs {
    Env(BTreeMap<String, Vec<u8>>),
    Structured(serde_json::Map<String, serde_json::Value>),
}

impl DerivationAttrs {
    /// Extracts derivation attributes from an [`UnverifiedDerivation`],
    /// replacing output placeholders in either structuredAttrs
    /// or each environment variable.
    fn from_derivation(derivation: &UnverifiedDerivation) -> io::Result<Self> {
        if let Some(json_str) = derivation.environment().get(STRUCTURED_ATTRS_JSON_KEY) {
            let json_str = replace_placeholders_b(json_str, derivation.outputs());
            let mut map = match serde_json::from_slice::<serde_json::Value>(&json_str) {
                Ok(serde_json::Value::Object(map)) => map,
                Ok(_) => {
                    return Err(io::Error::other(
                        "expected a JSON object at __json key in Derivation",
                    ));
                }
                Err(e) => return Err(e.into()),
            };

            // Nix adds outputs[output_name] = output_path to the JSON and shell script inside the build (but not in the ATerm)
            map.insert(
                "outputs".to_string(),
                serde_json::Value::Object(serde_json::Map::from_iter(
                    derivation
                        .outputs()
                        .iter()
                        .map(|(output_name, output_path)| {
                            (
                                output_name.as_str().to_string(),
                                serde_json::Value::String(output_path.to_absolute_path()),
                            )
                        }),
                )),
            );

            Ok(Self::Structured(map))
        } else {
            let env = derivation
                .environment()
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        replace_placeholders_b(v, derivation.outputs()).into(),
                    )
                })
                .collect();

            Ok(Self::Env(env))
        }
    }

    /// Consumes the attributes and produces the build's `environment_vars`
    /// and `additional_files`(sorted) including default Nix sandbox environment vars.
    fn into_build_env(
        self,
        inputs: &BTreeMap<StorePath, PathMetadata>,
        drv_opts: &DerivationOptions,
        is_fixed: bool,
        config: &BuilderConfig,
    ) -> io::Result<(Vec<EnvVar>, Vec<AdditionalFile>)> {
        let mut environment_vars: BTreeMap<String, Vec<u8>> = NIX_ENVIRONMENT_VARS
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_owned().into()))
            .collect();
        environment_vars.insert(
            "NIX_STORE".to_string(),
            nix_compat::store_path::current_store_dir()
                .into_owned()
                .into_bytes(),
        );
        if let Some(cores) = config.build_cores {
            environment_vars.insert("NIX_BUILD_CORES".to_string(), cores.to_string().into_bytes());
        }
        let mut additional_files: BTreeMap<String, Bytes> = BTreeMap::new();

        let exported_graphs = self.resolve_export_references_graphs(inputs)?;

        match self {
            Self::Structured(mut map) => {
                for (key, graph) in exported_graphs {
                    map.insert(
                        key,
                        serde_json::to_value(&graph)
                            .expect("Snix bug: unable to serialize ExportedPathInfo"),
                    );
                }

                environment_vars.insert(JSON_FILE_ENV_NAME.to_owned(), JSON_FILE_PATH.into());
                additional_files.insert(
                    JSON_FILE_PATH[1..].to_string(),
                    serde_json::to_string(&map)
                        .expect("Snix bug: unable to serialize json")
                        .into(),
                );

                environment_vars.insert(SH_FILE_ENV_NAME.to_owned(), SH_FILE_PATH.into());
                additional_files.insert(SH_FILE_PATH[1..].to_string(), {
                    let mut out = String::new();
                    write_attrs_sh_file(&mut out, map).unwrap();
                    Bytes::from(out)
                });
            }
            Self::Env(env) => {
                for (key, graph) in exported_graphs {
                    let mut out = String::new();
                    make_validity_registration(
                        &mut out,
                        graph
                            .iter()
                            .map(|info| (&info.path, info.references.iter())),
                    )
                    .expect("writing to String cannot fail");
                    additional_files.insert(format!("build/{key}"), Bytes::from(out));
                }

                environment_vars.extend(env);

                // passAsFile is only treated specially in the non-SA case.
                handle_pass_as_file(&mut environment_vars, &mut additional_files)?;
            }
        }

        // Fixed-Output Derivations may read selected impure environment variables from the host
        // (e.g. `http_proxy`, `https_proxy`, `NIX_SSL_CERT_FILE`, `NIX_HASHED_MIRRORS`).
        if is_fixed {
            for var_name in &drv_opts.impure_env_vars {
                if let Some(val) = std::env::var_os(var_name) {
                    use std::os::unix::ffi::OsStrExt;
                    environment_vars.insert(var_name.clone(), val.as_bytes().to_vec());
                }
            }
        }

        Ok((
            environment_vars
                .into_iter()
                .map(|(key, value)| EnvVar {
                    key,
                    value: Bytes::from(value),
                })
                .collect(),
            additional_files
                .into_iter()
                .map(|(path, contents)| AdditionalFile {
                    path: PathBuf::from(path),
                    contents,
                })
                .collect(),
        ))
    }

    /// Parses `exportReferencesGraph` from env var or structured attrs and resolves
    /// each entry into its sorted [`ExportedPathInfo`] closure.
    fn resolve_export_references_graphs<'a>(
        &self,
        inputs: &'a BTreeMap<StorePath, PathMetadata>,
    ) -> io::Result<Vec<(String, BTreeSet<ExportedPathInfo<'a>>)>> {
        let graphs: BTreeMap<String, Vec<StorePath>> = match self {
            Self::Structured(map) => match map.get("exportReferencesGraph") {
                None => return Ok(vec![]),
                Some(raw) => BTreeMap::<String, Vec<String>>::deserialize(raw)?
                    .into_iter()
                    .map(|(key, paths)| {
                        let roots = paths
                            .iter()
                            .map(|p| parse_export_store_path(&key, p))
                            .collect::<io::Result<Vec<_>>>()?;
                        Ok((key, roots))
                    })
                    .collect::<io::Result<_>>()?,
            },
            Self::Env(env) => {
                let Some(raw) = env.get("exportReferencesGraph") else {
                    return Ok(vec![]);
                };
                let s = std::str::from_utf8(raw).map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "exportReferencesGraph is not a valid utf8 string",
                    )
                })?;

                let mut iter = s.split_ascii_whitespace();
                let mut graphs = BTreeMap::new();
                while let Some(key) = iter.next() {
                    let Some(path_str) = iter.next() else {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("odd number of tokens in 'exportReferencesGraph': '{s}'"),
                        ));
                    };
                    // Ensure key is a single valid filename inside /build.
                    let _ = snix_castore::PathComponent::try_from(key).map_err(|e| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("invalid file name '{key}' in 'exportReferencesGraph': {e}"),
                        )
                    })?;
                    graphs.insert(
                        key.to_owned(),
                        vec![parse_export_store_path(key, path_str)?],
                    );
                }
                graphs
            }
        };

        graphs
            .into_iter()
            .map(|(key, roots)| {
                let closure = compute_closure(&roots, inputs)?;
                let exported = closure
                    .into_iter()
                    .map(|(sp, info)| {
                        let closure_size: u64 = compute_closure(std::iter::once(sp), inputs)?
                            .values()
                            .map(|i| i.nar_size)
                            .sum();
                        Ok(ExportedPathInfo {
                            closure_size,
                            nar_sha256: info.nar_sha256,
                            nar_size: info.nar_size,
                            path: sp.as_ref(),
                            deriver: None,
                            references: info.references.iter().map(StorePath::as_ref).collect(),
                            signatures: vec![],
                        })
                    })
                    .collect::<io::Result<BTreeSet<_>>>()?;
                Ok((key, exported))
            })
            .collect()
    }
}

fn parse_export_store_path(key: &str, path_str: &str) -> io::Result<StorePath> {
    let (store_path, _sub_path) = StorePath::from_absolute_path_full(path_str).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid store path '{path_str}' in 'exportReferencesGraph.{key}': {e}"),
        )
    })?;
    Ok(store_path)
}

/// Given a set of root store paths and the resolved input [`PathInfo`]s,
/// returns the transitive closure of [`PathInfo`]s reachable from `roots`,
/// ordered by [`StorePath`].
fn compute_closure<'a, 'b>(
    roots: impl IntoIterator<Item = &'b StorePath>,
    inputs: &'a BTreeMap<StorePath, PathMetadata>,
) -> io::Result<BTreeMap<&'a StorePath, &'a PathMetadata>> {
    let mut closure: BTreeMap<&'a StorePath, &'a PathMetadata> = BTreeMap::new();
    let mut queue: VecDeque<&'a StorePath> = VecDeque::new();

    for root in roots {
        let (sp, info) = inputs.get_key_value(root).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("exportReferencesGraph refers to unknown input store path: {root}"),
            )
        })?;
        if closure.insert(sp, info).is_none() {
            queue.push_back(sp);
        }
    }

    while let Some(sp) = queue.pop_front() {
        let info = closure[sp];
        for reference in &info.references {
            let (ref_sp, ref_info) = inputs.get_key_value(reference).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("store path {sp} references unknown input store path: {reference}"),
                )
            })?;
            if closure.insert(ref_sp, ref_info).is_none() {
                queue.push_back(ref_sp);
            }
        }
    }

    Ok(closure)
}

/// handle passAsFile, if set.
/// For each env $x in that list, the original env is removed, and a $xPath
/// environment var added instead, referring to a path inside the build with
/// the contents from the original env var.
fn handle_pass_as_file(
    environment_vars: &mut BTreeMap<String, Vec<u8>>,
    additional_files: &mut BTreeMap<String, Bytes>,
) -> io::Result<()> {
    let pass_as_file = environment_vars.get("passAsFile").map(|v| {
        // Convert pass_as_file to string.
        // When it gets here, it contains a space-separated list of env var
        // keys, which must be strings.
        String::from_utf8(v.to_vec())
    });

    if let Some(pass_as_file) = pass_as_file {
        let pass_as_file = pass_as_file.map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "passAsFile elements are no valid utf8 strings",
            )
        })?;

        for x in pass_as_file.split_ascii_whitespace() {
            match environment_vars.remove_entry(x) {
                Some((k, contents)) => {
                    let (new_k, path) = calculate_pass_as_file_env(&k);

                    additional_files.insert(path[1..].to_string(), Bytes::from(contents));
                    environment_vars.insert(new_k, path.into());
                }
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("passAsFile refers to non-existent env key '{x}'"),
                    ));
                }
            }
        }
    }

    Ok(())
}

/// For a given key k in a derivation environment that's supposed to be passed as file,
/// calculate the ${k}Path key and filepath value that it's being replaced with
/// while preparing the build.
/// The filepath is `/build/.attr-${nixbase32(sha256(key))}`.
fn calculate_pass_as_file_env(k: &str) -> (String, String) {
    (
        format!("{k}Path"),
        format!(
            "/build/.attr-{}",
            nixbase32::encode(&Sha256::digest_bytes(k))
        ),
    )
}

/// Replace all references to `placeholder outputName` inside the derivation
fn replace_placeholders_b<'i, I>(s: &BString, outputs: I) -> BString
where
    I: IntoIterator<Item = (&'i OutputName, &'i StorePath)>,
{
    use bstr::ByteSlice;
    let mut s = s.clone();
    for (out_name, path) in outputs {
        let placeholder = hash_placeholder(out_name.as_str());
        s = s
            .replace(placeholder.as_bytes(), path.to_absolute_path().as_bytes())
            .into();
    }
    s
}
