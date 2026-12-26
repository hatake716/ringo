//! Nix `flake.lock` (version 7) schema, parser, writer, and `follows` resolver.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

/// Current Nix flake lockfile format version.
pub const FLAKE_LOCK_VERSION: u32 = 7;

/// Represents a complete `flake.lock` JSON file (format v7).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LockFile {
    pub nodes: BTreeMap<String, LockNode>,
    pub root: String,
    pub version: u32,
}

/// An input edge in a lock node: either a direct node name (`"nixpkgs"`)
/// or a `follows` path (`["nixpkgs", "lib"]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InputSpec {
    Direct(String),
    Follows(Vec<String>),
}

/// A single node in `flake.lock`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LockNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flake: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, InputSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked: Option<BTreeMap<String, JsonValue>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<BTreeMap<String, JsonValue>>,
}

impl LockNode {
    /// Whether this node is a Nix flake (defaults to `true` when omitted).
    pub fn is_flake(&self) -> bool {
        self.flake.unwrap_or(true)
    }
}

impl Default for LockFile {
    fn default() -> Self {
        Self::empty()
    }
}

impl LockFile {
    /// Create a minimal valid empty v7 lockfile with only a `"root"` node.
    pub fn empty() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert("root".to_string(), LockNode::default());
        Self {
            nodes,
            root: "root".to_string(),
            version: FLAKE_LOCK_VERSION,
        }
    }

    /// Parse a `flake.lock` JSON string.
    pub fn from_json_str(s: &str) -> io::Result<Self> {
        let lock: Self = serde_json::from_str(s)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("invalid flake.lock: {e}")))?;
        if lock.version < 5 || lock.version > 7 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported flake.lock version {} (expected 5..=7)", lock.version),
            ));
        }
        if !lock.nodes.contains_key(&lock.root) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("flake.lock root node '{}' not found in nodes", lock.root),
            ));
        }
        Ok(lock)
    }

    /// Read a `flake.lock` file from disk.
    pub fn from_file(path: &Path) -> io::Result<Self> {
        let content = std::fs::read_to_string(path)?;
        Self::from_json_str(&content)
    }

    /// Serialize this lockfile to canonical pretty-printed JSON matching Nix's formatting.
    pub fn to_json_pretty(&self) -> io::Result<String> {
        let mut s = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::other(format!("failed to serialize flake.lock: {e}")))?;
        s.push('\n');
        Ok(s)
    }

    /// Write this lockfile to disk.
    pub fn write_to_file(&self, path: &Path) -> io::Result<()> {
        std::fs::write(path, self.to_json_pretty()?)
    }

    /// Resolve an input name on `node_name` through arbitrary `follows` chains,
    /// returning the target node key in `self.nodes`.
    pub fn resolve_input(&self, node_name: &str, input_name: &str) -> io::Result<String> {
        let node = self.nodes.get(node_name).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("lockfile node '{node_name}' does not exist"),
            )
        })?;
        let spec = node.inputs.get(input_name).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("input '{input_name}' not found in lockfile node '{node_name}'"),
            )
        })?;
        self.resolve_spec(spec, &mut HashSet::new())
    }

    /// Resolve a `follows` path starting from `self.root`.
    pub fn resolve_path(&self, path: &[String]) -> io::Result<String> {
        self.resolve_spec(&InputSpec::Follows(path.to_vec()), &mut HashSet::new())
    }

    fn resolve_spec(&self, spec: &InputSpec, visited: &mut HashSet<String>) -> io::Result<String> {
        match spec {
            InputSpec::Direct(target) => {
                if !self.nodes.contains_key(target) {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("lockfile target node '{target}' missing"),
                    ));
                }
                Ok(target.clone())
            }
            InputSpec::Follows(path) => {
                let mut cur = self.root.clone();
                for segment in path {
                    let visit_key = format!("{cur}/{segment}");
                    if !visited.insert(visit_key) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("cyclic follows detected at '{cur}/{segment}'"),
                        ));
                    }
                    let node = self.nodes.get(&cur).ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("lockfile node '{cur}' does not exist while resolving follows"),
                        )
                    })?;
                    let next_spec = node.inputs.get(segment).ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("follows segment '{segment}' not found in node '{cur}'"),
                        )
                    })?;
                    cur = self.resolve_spec(next_spec, visited)?;
                }
                Ok(cur)
            }
        }
    }

    /// Allocate a unique node name in `self.nodes` (e.g., `"nixpkgs"`, `"nixpkgs_2"`, ...).
    pub fn allocate_node_name(&self, preferred: &str) -> String {
        if !self.nodes.contains_key(preferred) {
            return preferred.to_string();
        }
        let mut idx = 2u32;
        loop {
            let candidate = format!("{preferred}_{idx}");
            if !self.nodes.contains_key(&candidate) {
                return candidate;
            }
            idx += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lockfile_roundtrip_and_follows() {
        let json = r#"{
  "nodes": {
    "flake-utils": {
      "inputs": {
        "systems": "systems"
      },
      "locked": {
        "lastModified": 1700000000,
        "narHash": "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
        "owner": "numtide",
        "repo": "flake-utils",
        "rev": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "type": "github"
      },
      "original": {
        "owner": "numtide",
        "repo": "flake-utils",
        "type": "github"
      }
    },
    "my-lib": {
      "flake": false,
      "inputs": {
        "sys": [
          "flake-utils",
          "systems"
        ]
      },
      "locked": {
        "path": "/tmp/my-lib",
        "type": "path"
      }
    },
    "root": {
      "inputs": {
        "flake-utils": "flake-utils",
        "my-lib": "my-lib"
      }
    },
    "systems": {
      "locked": {
        "owner": "nix-systems",
        "repo": "default",
        "rev": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "type": "github"
      }
    }
  },
  "root": "root",
  "version": 7
}"#;
        let lock = LockFile::from_json_str(json).expect("must parse v7 lockfile");
        assert_eq!(lock.version, 7);
        assert_eq!(lock.resolve_input("root", "flake-utils").unwrap(), "flake-utils");
        assert_eq!(lock.resolve_input("my-lib", "sys").unwrap(), "systems");
        assert!(!lock.nodes["my-lib"].is_flake());
        assert!(lock.nodes["flake-utils"].is_flake());

        let reparsed = LockFile::from_json_str(&lock.to_json_pretty().unwrap()).unwrap();
        assert_eq!(lock, reparsed);
    }
}
