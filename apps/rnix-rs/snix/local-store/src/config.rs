//! Full `nix.conf` configuration parser with multi-file loading, `include` / `!include`,
//! `extra-*` append semantics, `NIX_CONFIG`, and `--option` overrides.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use nix_compat::narinfo::VerifyingKey;
use nix_compat::nixcpp::conf::SandboxSetting;

/// Complete Nix runtime configuration merged from `/etc/nix/nix.conf`,
/// `~/.config/nix/nix.conf`, `NIX_CONFIG`, and `--option` flags.
#[derive(Clone, Debug)]
pub struct FullNixConfig {
    pub store_uri: String,
    pub logical_store_dir: String,
    pub store_dir: PathBuf,
    pub state_dir: PathBuf,
    pub log_dir: PathBuf,
    pub system: String,
    pub extra_platforms: Vec<String>,
    pub system_features: Vec<String>,
    pub substituters: Vec<String>,
    pub trusted_substituters: Vec<String>,
    pub trusted_public_keys: Vec<VerifyingKey>,
    pub trusted_users: Vec<String>,
    pub allowed_users: Vec<String>,
    pub require_sigs: bool,
    pub sandbox: SandboxSetting,
    pub sandbox_fallback: bool,
    pub sandbox_paths: Vec<String>,
    pub max_jobs: usize,
    pub cores: usize,
    pub auto_optimise_store: bool,
    pub keep_outputs: bool,
    pub keep_derivations: bool,
    pub keep_failed: bool,
    pub fallback: bool,
    pub builders: Vec<String>,
    pub builders_use_substitutes: bool,
    pub experimental_features: Vec<String>,
    pub secret_key_files: Vec<PathBuf>,
    pub post_build_hook: Option<PathBuf>,
    pub connect_timeout: u64,
    pub http_connections: usize,
    pub max_silent_time: u64,
    pub timeout: u64,
    pub narinfo_cache_negative_ttl: u64,
    pub impure_env: BTreeMap<String, String>,
    pub extra_raw: BTreeMap<String, String>,
}

impl Default for FullNixConfig {
    fn default() -> Self {
        let default_key = VerifyingKey::parse(
            "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=",
        )
        .expect("default cache.nixos.org key is valid");

        let num_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);

        let arch = std::env::consts::ARCH;
        let os = std::env::consts::OS;
        let default_system = match (arch, os) {
            ("x86_64", "linux") => "x86_64-linux",
            ("aarch64", "linux") => "aarch64-linux",
            ("x86_64", "macos") => "x86_64-darwin",
            ("aarch64", "macos") => "aarch64-darwin",
            ("riscv64", "linux") => "riscv64-linux",
            _ => "x86_64-linux",
        };

        Self {
            store_uri: "auto".to_string(),
            logical_store_dir: "/nix/store".to_string(),
            store_dir: PathBuf::from("/nix/store"),
            state_dir: PathBuf::from("/nix/var/nix"),
            log_dir: PathBuf::from("/nix/var/log/nix"),
            system: default_system.to_string(),
            extra_platforms: vec![],
            system_features: vec![
                "nixos-test".into(),
                "benchmark".into(),
                "big-parallel".into(),
                "kvm".into(),
            ],
            substituters: vec!["https://cache.nixos.org".into()],
            trusted_substituters: vec![],
            trusted_public_keys: vec![default_key],
            trusted_users: vec!["root".into()],
            allowed_users: vec!["*".into()],
            require_sigs: true,
            sandbox: SandboxSetting::True,
            sandbox_fallback: true,
            sandbox_paths: vec![],
            max_jobs: num_cpus,
            cores: 0,
            auto_optimise_store: false,
            keep_outputs: false,
            keep_derivations: true,
            keep_failed: false,
            fallback: false,
            builders: vec![],
            builders_use_substitutes: false,
            experimental_features: vec!["nix-command".into(), "flakes".into()],
            secret_key_files: vec![],
            post_build_hook: None,
            connect_timeout: 0,
            http_connections: 25,
            max_silent_time: 0,
            timeout: 0,
            narinfo_cache_negative_ttl: 3600,
            impure_env: BTreeMap::new(),
            extra_raw: BTreeMap::new(),
        }
    }
}

impl FullNixConfig {
    /// Load configuration from standard locations (`/etc/nix/nix.conf`, `~/.config/nix/nix.conf`,
    /// `NIX_CONF_DIR/nix.conf`, `NIX_USER_CONF_FILES`, `NIX_CONFIG`).
    pub fn load_default() -> Self {
        let mut cfg = Self::default();

        // System config
        let conf_dir = std::env::var("NIX_CONF_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/etc/nix"));
        let _ = cfg.load_file(&conf_dir.join("nix.conf"));

        // User config
        if let Ok(files) = std::env::var("NIX_USER_CONF_FILES") {
            for f in files.split(':').filter(|s| !s.is_empty()) {
                let _ = cfg.load_file(Path::new(f));
            }
        } else if let Ok(home) = std::env::var("HOME") {
            let user_conf = PathBuf::from(home).join(".config/nix/nix.conf");
            let _ = cfg.load_file(&user_conf);
        }

        // NIX_CONFIG environment variable
        if let Ok(env_cfg) = std::env::var("NIX_CONFIG") {
            let _ = cfg.apply_str(&env_cfg, None);
        }

        // Environment variable overrides
        if let Ok(sd) = std::env::var("NIX_STORE_DIR")
            && !sd.is_empty()
        {
            cfg.logical_store_dir = nix_compat::store_path::normalize_store_dir(&sd);
            cfg.store_dir = PathBuf::from(&cfg.logical_store_dir);
        }
        if let Ok(st) = std::env::var("NIX_STATE_DIR")
            && !st.is_empty()
        {
            cfg.state_dir = PathBuf::from(st);
        }
        if let Ok(ld) = std::env::var("NIX_LOG_DIR")
            && !ld.is_empty()
        {
            cfg.log_dir = PathBuf::from(ld);
        }

        cfg
    }

    /// Parse and merge a `nix.conf` file, resolving `include` and `!include` directives.
    pub fn load_file(&mut self, path: &Path) -> io::Result<()> {
        let content = std::fs::read_to_string(path)?;
        self.apply_str(&content, path.parent())
    }

    /// Parse and merge `nix.conf` text.
    pub fn apply_str(&mut self, content: &str, base_dir: Option<&Path>) -> io::Result<()> {
        for raw_line in content.lines() {
            let line = match raw_line.split_once('#') {
                Some((before, _)) => before.trim(),
                None => raw_line.trim(),
            };
            if line.is_empty() {
                continue;
            }

            // Handle `include <path>` and `!include <path>`
            if let Some(inc) = line.strip_prefix("include ") {
                let target = resolve_include(inc.trim(), base_dir);
                self.load_file(&target)?;
                continue;
            }
            if let Some(inc) = line.strip_prefix("!include ") {
                let target = resolve_include(inc.trim(), base_dir);
                if target.exists() {
                    self.load_file(&target)?;
                }
                continue;
            }

            if let Some((key, val)) = line.split_once('=') {
                self.set_option(key.trim(), val.trim())?;
            }
        }
        Ok(())
    }

    /// Apply a single key/value option (supporting `extra-*` append semantics and `--option`).
    pub fn set_option(&mut self, key: &str, val: &str) -> io::Result<()> {
        let tokens = || -> Vec<String> {
            val.split_whitespace().map(String::from).collect()
        };

        match key {
            "store" => self.store_uri = val.to_string(),
            "store-dir" => {
                self.logical_store_dir = nix_compat::store_path::normalize_store_dir(val);
                self.store_dir = PathBuf::from(&self.logical_store_dir);
            }
            "system" => self.system = val.to_string(),
            "extra-platforms" => self.extra_platforms = tokens(),
            "system-features" => self.system_features = tokens(),
            "extra-system-features" => self.system_features.extend(tokens()),
            "substituters" | "binary-caches" => self.substituters = tokens(),
            "extra-substituters" | "extra-binary-caches" => self.substituters.extend(tokens()),
            "trusted-substituters" | "trusted-binary-caches" => {
                self.trusted_substituters = tokens()
            }
            "extra-trusted-substituters" => self.trusted_substituters.extend(tokens()),
            "trusted-public-keys" | "binary-cache-public-keys" => {
                self.trusted_public_keys = parse_verifying_keys(val)?;
            }
            "extra-trusted-public-keys" => {
                self.trusted_public_keys.extend(parse_verifying_keys(val)?);
            }
            "trusted-users" => self.trusted_users = tokens(),
            "extra-trusted-users" => self.trusted_users.extend(tokens()),
            "allowed-users" => self.allowed_users = tokens(),
            "require-sigs" => self.require_sigs = parse_bool(key, val)?,
            "sandbox" | "build-use-sandbox" => {
                self.sandbox = val.parse().map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidInput, format!("invalid sandbox '{val}': {e}"))
                })?;
            }
            "sandbox-fallback" => self.sandbox_fallback = parse_bool(key, val)?,
            "sandbox-paths" | "build-sandbox-paths" => self.sandbox_paths = tokens(),
            "extra-sandbox-paths" => self.sandbox_paths.extend(tokens()),
            "max-jobs" | "build-max-jobs" => {
                self.max_jobs = if val == "auto" {
                    std::thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(4)
                } else {
                    val.parse().map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidInput, format!("invalid max-jobs '{val}'"))
                    })?
                };
            }
            "cores" | "build-cores" => {
                self.cores = val.parse().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, format!("invalid cores '{val}'"))
                })?;
            }
            "auto-optimise-store" => self.auto_optimise_store = parse_bool(key, val)?,
            "keep-outputs" | "gc-keep-outputs" => self.keep_outputs = parse_bool(key, val)?,
            "keep-derivations" | "gc-keep-derivations" => {
                self.keep_derivations = parse_bool(key, val)?
            }
            "keep-failed" => self.keep_failed = parse_bool(key, val)?,
            "fallback" => self.fallback = parse_bool(key, val)?,
            "builders" => {
                self.builders = val
                    .split([';', '\n'])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "builders-use-substitutes" => {
                self.builders_use_substitutes = parse_bool(key, val)?
            }
            "experimental-features" => self.experimental_features = tokens(),
            "extra-experimental-features" => self.experimental_features.extend(tokens()),
            "secret-key-files" => {
                self.secret_key_files = tokens().into_iter().map(PathBuf::from).collect();
            }
            "post-build-hook" => {
                self.post_build_hook = if val.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(val))
                };
            }
            "connect-timeout" => {
                self.connect_timeout = val.parse().unwrap_or(0);
            }
            "http-connections" => {
                self.http_connections = val.parse().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid http-connections '{val}'"),
                    )
                })?;
            }
            "max-silent-time" => {
                self.max_silent_time = val.parse().unwrap_or(0);
            }
            "timeout" => {
                self.timeout = val.parse().unwrap_or(0);
            }
            "narinfo-cache-negative-ttl" => {
                self.narinfo_cache_negative_ttl = val.parse().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid narinfo-cache-negative-ttl '{val}'"),
                    )
                })?;
            }
            "impure-env" => {
                for tok in val.split_whitespace() {
                    if let Some((ek, ev)) = tok.split_once('=') {
                        self.impure_env.insert(ek.to_string(), ev.to_string());
                    }
                }
            }
            other => {
                self.extra_raw.insert(other.to_string(), val.to_string());
            }
        }
        Ok(())
    }

    /// Check whether a given experimental feature is enabled.
    pub fn has_experimental_feature(&self, feat: &str) -> bool {
        self.experimental_features.iter().any(|f| f == feat)
    }
}

fn resolve_include(inc: &str, base_dir: Option<&Path>) -> PathBuf {
    let p = PathBuf::from(inc);
    if p.is_absolute() {
        p
    } else if let Some(base) = base_dir {
        base.join(p)
    } else {
        p
    }
}

fn parse_bool(key: &str, val: &str) -> io::Result<bool> {
    match val {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid boolean '{val}' for option '{key}'"),
        )),
    }
}

fn parse_verifying_keys(val: &str) -> io::Result<Vec<VerifyingKey>> {
    val.split_whitespace()
        .map(|s| {
            VerifyingKey::parse(s).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid public key '{s}': {e}"),
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_full_nix_config_parse_and_extra() {
        let mut cfg = FullNixConfig::default();
        cfg.apply_str(
            r#"
            # Comment line
            max-jobs = 12
            cores = 4
            http-connections = 10
            sandbox = relaxed
            extra-substituters = https://my-cache.example.org
            extra-experimental-features = ca-derivations pipe-operators
            auto-optimise-store = true
            narinfo-cache-negative-ttl = 0
            "#,
            None,
        )
        .unwrap();

        assert_eq!(cfg.max_jobs, 12);
        assert_eq!(cfg.cores, 4);
        assert_eq!(cfg.http_connections, 10);
        assert_eq!(cfg.sandbox, SandboxSetting::Relaxed);
        assert!(cfg.auto_optimise_store);
        assert_eq!(cfg.narinfo_cache_negative_ttl, 0);
        assert_eq!(
            cfg.substituters,
            vec!["https://cache.nixos.org", "https://my-cache.example.org"]
        );
        assert!(cfg.has_experimental_feature("ca-derivations"));
        assert!(cfg.has_experimental_feature("pipe-operators"));
    }
}
