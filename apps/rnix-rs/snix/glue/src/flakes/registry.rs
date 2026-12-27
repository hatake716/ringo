//! Nix flake registry resolution (`~/.config/nix/registry.json`, `/etc/nix/registry.json`, and built-in defaults).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegistryFile {
    pub flops: Option<Vec<RegistryEntry>>,
    #[serde(default)]
    pub flakes: Vec<RegistryEntry>,
    #[serde(default = "default_version")]
    pub version: u32,
}

fn default_version() -> u32 {
    2
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub from: BTreeMap<String, JsonValue>,
    pub to: BTreeMap<String, JsonValue>,
    #[serde(default)]
    pub exact: bool,
}

/// Resolves indirect flake references (e.g., `nixpkgs`, `nixos`, `flake-utils`)
/// using user, system, and built-in global registries.
#[derive(Clone, Debug, Default)]
pub struct FlakeRegistry {
    entries: Vec<RegistryEntry>,
}

impl FlakeRegistry {
    /// Load user (`~/.config/nix/registry.json`), system (`/etc/nix/registry.json`),
    /// and built-in NixOS default registry entries.
    pub fn load_default() -> Self {
        let mut entries = Vec::new();

        // 1. User registry (~/.config/nix/registry.json)
        if let Ok(home) = std::env::var("HOME") {
            let user_reg = PathBuf::from(home).join(".config/nix/registry.json");
            Self::load_file_into(&user_reg, &mut entries);
        }

        // 2. System registry (/etc/nix/registry.json)
        Self::load_file_into(&PathBuf::from("/etc/nix/registry.json"), &mut entries);

        // 3. Built-in default global registry (matches NixOS/flake-registry)
        entries.extend(Self::builtin_defaults());

        Self { entries }
    }

    fn load_file_into(path: &PathBuf, entries: &mut Vec<RegistryEntry>) {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(reg) = serde_json::from_str::<RegistryFile>(&text)
        {
            entries.extend(reg.flakes);
        }
    }

    fn builtin_defaults() -> Vec<RegistryEntry> {
        let mk = |id: &str, owner: &str, repo: &str, r#ref: Option<&str>| {
            let mut from = BTreeMap::new();
            from.insert("type".into(), JsonValue::String("indirect".into()));
            from.insert("id".into(), JsonValue::String(id.into()));

            let mut to = BTreeMap::new();
            to.insert("type".into(), JsonValue::String("github".into()));
            to.insert("owner".into(), JsonValue::String(owner.into()));
            to.insert("repo".into(), JsonValue::String(repo.into()));
            if let Some(r) = r#ref {
                to.insert("ref".into(), JsonValue::String(r.into()));
            }

            RegistryEntry {
                from,
                to,
                exact: false,
            }
        };

        vec![
            mk("nixpkgs", "NixOS", "nixpkgs", Some("nixpkgs-unstable")),
            mk("nixos", "NixOS", "nixpkgs", Some("nixos-unstable")),
            mk("flake-utils", "numtide", "flake-utils", None),
            mk("home-manager", "nix-community", "home-manager", None),
            mk("systems", "nix-systems", "default", None),
            mk("nix", "NixOS", "nix", None),
        ]
    }

    /// Add an explicit mapping (highest priority, e.g. from `--override-flake` or tests).
    pub fn prepend_entry(&mut self, from_id: &str, to: BTreeMap<String, JsonValue>) {
        let mut from = BTreeMap::new();
        from.insert("type".into(), JsonValue::String("indirect".into()));
        from.insert("id".into(), JsonValue::String(from_id.into()));
        self.entries.insert(
            0,
            RegistryEntry {
                from,
                to,
                exact: false,
            },
        );
    }

    /// Resolve an indirect flake ID (`id`, optional `ref`, optional `rev`) into a concrete attrset map.
    pub fn resolve_indirect(
        &self,
        id: &str,
        r#ref: Option<&str>,
        rev: Option<&str>,
    ) -> Option<BTreeMap<String, JsonValue>> {
        for entry in &self.entries {
            let entry_type = entry.from.get("type").and_then(|v| v.as_str());
            let entry_id = entry.from.get("id").and_then(|v| v.as_str());
            if entry_type == Some("indirect") && entry_id == Some(id) {
                let mut resolved = entry.to.clone();
                if let Some(r) = r#ref {
                    resolved.insert("ref".into(), JsonValue::String(r.to_string()));
                }
                if let Some(rv) = rev {
                    resolved.insert("rev".into(), JsonValue::String(rv.to_string()));
                }
                return Some(resolved);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_builtin_registry_resolution() {
        let reg = FlakeRegistry {
            entries: FlakeRegistry::builtin_defaults(),
        };
        let resolved = reg
            .resolve_indirect("nixpkgs", Some("nixos-26.05"), None)
            .expect("nixpkgs must resolve");
        assert_eq!(resolved["type"], "github");
        assert_eq!(resolved["owner"], "NixOS");
        assert_eq!(resolved["repo"], "nixpkgs");
        assert_eq!(resolved["ref"], "nixos-26.05");
    }
}
