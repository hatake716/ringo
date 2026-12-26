use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use nix_compat::derivation::OutputName;
use serde::Deserialize;

use crate::builder::attrs::DerivationAttrs;

/// Reference, requisite, and size constraints applied to a derivation output after build.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OutputCheck {
    /// If `Some`, only references matching these store paths or output names are allowed.
    pub allowed_references: Option<BTreeSet<String>>,
    /// References matching these store paths or output names are forbidden.
    pub disallowed_references: BTreeSet<String>,
    /// If `Some`, the entire transitive closure (requisites) must be a subset of these.
    pub allowed_requisites: Option<BTreeSet<String>>,
    /// Store paths or output names forbidden anywhere in the transitive closure.
    pub disallowed_requisites: BTreeSet<String>,
    /// Maximum allowed NAR size of the output in bytes.
    pub max_size: Option<u64>,
    /// Maximum allowed total closure NAR size of the output in bytes.
    pub max_closure_size: Option<u64>,
}

impl OutputCheck {
    pub fn is_empty(&self) -> bool {
        self.allowed_references.is_none()
            && self.disallowed_references.is_empty()
            && self.allowed_requisites.is_none()
            && self.disallowed_requisites.is_empty()
            && self.max_size.is_none()
            && self.max_closure_size.is_none()
    }
}

/// Derivation options derived from the contents of a drv (both traditional env vars and `__structuredAttrs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivationOptions {
    /// Specifies for which outputs to skip reference scanning.
    pub unsafe_discard_references: BTreeSet<OutputName>,
    /// Global output checks applied to all outputs (traditional env vars).
    pub global_check: OutputCheck,
    /// Per-output checks from `__structuredAttrs.outputChecks.<out>`.
    pub per_output_checks: BTreeMap<OutputName, OutputCheck>,
    /// Host environment variables to propagate into Fixed-Output Derivations (`impureEnvVars`).
    pub impure_env_vars: Vec<String>,
    /// Whether binary cache substitution is permitted for this derivation (default `true`).
    pub allow_substitutes: bool,
    /// Whether this derivation prefers running locally rather than on remote builders.
    pub prefer_local_build: bool,
    /// Required system features (e.g. `kvm`, `big-parallel`, `nixos-test`, `ca-derivations`).
    pub required_system_features: BTreeSet<String>,
}

impl Default for DerivationOptions {
    fn default() -> Self {
        Self {
            unsafe_discard_references: BTreeSet::new(),
            global_check: OutputCheck::default(),
            per_output_checks: BTreeMap::new(),
            impure_env_vars: Vec::new(),
            allow_substitutes: true,
            prefer_local_build: false,
            required_system_features: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOutputCheck {
    allowed_references: Option<Vec<String>>,
    #[serde(default)]
    disallowed_references: Vec<String>,
    allowed_requisites: Option<Vec<String>>,
    #[serde(default)]
    disallowed_requisites: Vec<String>,
    max_size: Option<u64>,
    max_closure_size: Option<u64>,
}

impl From<RawOutputCheck> for OutputCheck {
    fn from(raw: RawOutputCheck) -> Self {
        Self {
            allowed_references: raw.allowed_references.map(|v| v.into_iter().collect()),
            disallowed_references: raw.disallowed_references.into_iter().collect(),
            allowed_requisites: raw.allowed_requisites.map(|v| v.into_iter().collect()),
            disallowed_requisites: raw.disallowed_requisites.into_iter().collect(),
            max_size: raw.max_size,
            max_closure_size: raw.max_closure_size,
        }
    }
}

fn parse_env_words(env: &BTreeMap<String, Vec<u8>>, key: &str) -> io::Result<Option<Vec<String>>> {
    let Some(bytes) = env.get(key) else {
        return Ok(None);
    };
    let s = std::str::from_utf8(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("derivation attribute '{key}' is not valid UTF-8"),
        )
    })?;
    Ok(Some(
        s.split_ascii_whitespace().map(ToOwned::to_owned).collect(),
    ))
}

fn parse_env_u64(env: &BTreeMap<String, Vec<u8>>, key: &str) -> io::Result<Option<u64>> {
    let Some(bytes) = env.get(key) else {
        return Ok(None);
    };
    let s = std::str::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("'{key}' is not UTF-8")))?
        .trim();
    if s.is_empty() {
        return Ok(None);
    }
    s.parse::<u64>()
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("invalid '{key}': {e}")))
}

fn parse_env_bool(env: &BTreeMap<String, Vec<u8>>, key: &str, default: bool) -> bool {
    match env.get(key) {
        None => default,
        Some(v) => v.as_slice() == b"1" || v.as_slice() == b"true",
    }
}

impl DerivationOptions {
    pub(super) fn from_attrs(attrs: &DerivationAttrs) -> io::Result<Self> {
        match attrs {
            DerivationAttrs::Structured(map) => {
                let unsafe_discard_references = map
                    .get("unsafeDiscardReferences")
                    .map(HashMap::<OutputName, bool>::deserialize)
                    .transpose()?
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|(key, value)| if value { Some(key) } else { None })
                    .collect();

                let mut per_output_checks = BTreeMap::new();
                if let Some(checks_val) = map.get("outputChecks") {
                    let raw_map = HashMap::<OutputName, RawOutputCheck>::deserialize(checks_val)?;
                    for (out_name, raw) in raw_map {
                        per_output_checks.insert(out_name, OutputCheck::from(raw));
                    }
                }

                let impure_env_vars = map
                    .get("impureEnvVars")
                    .and_then(|v| Vec::<String>::deserialize(v).ok())
                    .unwrap_or_default();

                let allow_substitutes = map
                    .get("allowSubstitutes")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);

                let prefer_local_build = map
                    .get("preferLocalBuild")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                let required_system_features = map
                    .get("requiredSystemFeatures")
                    .and_then(|v| Vec::<String>::deserialize(v).ok())
                    .unwrap_or_default()
                    .into_iter()
                    .collect();

                Ok(Self {
                    unsafe_discard_references,
                    global_check: OutputCheck::default(),
                    per_output_checks,
                    impure_env_vars,
                    allow_substitutes,
                    prefer_local_build,
                    required_system_features,
                })
            }
            DerivationAttrs::Env(env) => {
                let global_check = OutputCheck {
                    allowed_references: parse_env_words(env, "allowedReferences")?
                        .map(|v| v.into_iter().collect()),
                    disallowed_references: parse_env_words(env, "disallowedReferences")?
                        .unwrap_or_default()
                        .into_iter()
                        .collect(),
                    allowed_requisites: parse_env_words(env, "allowedRequisites")?
                        .map(|v| v.into_iter().collect()),
                    disallowed_requisites: parse_env_words(env, "disallowedRequisites")?
                        .unwrap_or_default()
                        .into_iter()
                        .collect(),
                    max_size: parse_env_u64(env, "maxSize")?,
                    max_closure_size: parse_env_u64(env, "maxClosureSize")?,
                };

                let impure_env_vars =
                    parse_env_words(env, "impureEnvVars")?.unwrap_or_default();
                let allow_substitutes = parse_env_bool(env, "allowSubstitutes", true);
                let prefer_local_build = parse_env_bool(env, "preferLocalBuild", false);
                let required_system_features = parse_env_words(env, "requiredSystemFeatures")?
                    .unwrap_or_default()
                    .into_iter()
                    .collect();

                Ok(Self {
                    unsafe_discard_references: BTreeSet::new(),
                    global_check,
                    per_output_checks: BTreeMap::new(),
                    impure_env_vars,
                    allow_substitutes,
                    prefer_local_build,
                    required_system_features,
                })
            }
        }
    }

    /// Determines whether to skip reference scanning for a given output.
    pub fn should_discard_output(&self, output: &OutputName) -> bool {
        self.unsafe_discard_references.contains(output)
    }

    /// Returns the effective [`OutputCheck`] for `output_name`.
    pub fn check_for_output(&self, output_name: &OutputName) -> Option<&OutputCheck> {
        if let Some(c) = self.per_output_checks.get(output_name) {
            if !c.is_empty() {
                return Some(c);
            }
        }
        if !self.global_check.is_empty() {
            Some(&self.global_check)
        } else {
            None
        }
    }
}
