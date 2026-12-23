//! `$XDG_STATE_HOME/ringo-appearance-apply/before-light/` backup storage for
//! cleanly restoring pre-light Qt / KDE configuration on dark mode return.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::ini::{Skip, replace_bytes};

pub const PROG: &str = "ringo-appearance-apply";

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn xdg_path(env_key: &str, suffix: &[&str]) -> PathBuf {
    if let Some(val) = std::env::var_os(env_key) {
        if !val.is_empty() {
            let p = PathBuf::from(&val);
            if p.is_absolute() {
                return p;
            }
        }
    }
    let mut out = home_dir();
    for part in suffix {
        out.push(part);
    }
    out
}

pub fn state_home() -> PathBuf {
    xdg_path("XDG_STATE_HOME", &[".local", "state"])
}

pub fn host_config_home() -> PathBuf {
    xdg_path("XDG_CONFIG_HOME", &[".config"])
}

pub fn host_data_home() -> PathBuf {
    xdg_path("XDG_DATA_HOME", &[".local", "share"])
}

/// Match Python `urllib.parse.quote(bytes, safe="")`: keep `A-Za-z0-9_.-~`, encode rest `%XX`.
pub fn quote_all(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct BeforeLight {
    pub directory: PathBuf,
}

impl BeforeLight {
    pub fn new() -> Self {
        Self {
            directory: state_home().join(PROG).join("before-light"),
        }
    }

    pub fn slot(&self, path: &Path) -> PathBuf {
        let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let real_bytes = real.as_os_str().as_bytes();
        let mut name = quote_all(real_bytes);
        if name.len() > 200 {
            let mut hasher = Sha256::new();
            hasher.update(real_bytes);
            let digest = format!("{:x}", hasher.finalize());
            let base = real
                .file_name()
                .map(|n| quote_all(n.as_bytes()))
                .unwrap_or_default();
            let combined = format!("{digest}-{base}");
            name = combined.chars().take(200).collect();
        }
        self.directory.join(name)
    }

    pub fn load(&self, path: &Path) -> Result<Option<Vec<u8>>, Skip> {
        let slot = self.slot(path);
        match fs::read(&slot) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Skip(format!(
                "ライトにする前の写し {} を読めないので触らない ({e})",
                slot.display()
            ))),
        }
    }

    pub fn save(&self, path: &Path, data: &[u8]) -> Result<(), Skip> {
        let slot = self.slot(path);
        let res = (|| -> Result<(), String> {
            fs::create_dir_all(&self.directory).map_err(|e| e.to_string())?;
            fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
            replace_bytes(&slot, data, 0o600)
        })();
        res.map_err(|e| {
            Skip(format!(
                "ライトにする前の写しを {} に残せないので書き換えない ({e})",
                slot.display()
            ))
        })
    }

    pub fn discard(&self, path: &Path) {
        let _ = fs::remove_file(self.slot(path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_quotes_and_truncates_long_paths() {
        let store = BeforeLight {
            directory: PathBuf::from("/tmp/state/ringo-appearance-apply/before-light"),
        };
        let s1 = store.slot(Path::new("/tmp/a b/kdeglobals"));
        assert_eq!(s1.file_name().unwrap().to_string_lossy(), "%2Ftmp%2Fa%20b%2Fkdeglobals");

        let long_path = format!("/tmp/{}/kdeglobals", "x".repeat(250));
        let s2 = store.slot(Path::new(&long_path));
        assert!(s2.file_name().unwrap().len() <= 200);
        assert_eq!(s2.parent().unwrap(), store.directory);
    }
}
