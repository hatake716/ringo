//! Host launcher helpers: workspace validation, atomic `agent.json`, and inherited host env.

use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Look up current process user's passwd home directory and username safely via libc.
pub fn passwd_user() -> (String, PathBuf) {
    unsafe {
        let uid = libc::geteuid();
        let pw = libc::getpwuid(uid);
        if !pw.is_null() {
            let name = std::ffi::CStr::from_ptr((*pw).pw_name)
                .to_string_lossy()
                .into_owned();
            let dir = std::ffi::CStr::from_ptr((*pw).pw_dir)
                .to_string_lossy()
                .into_owned();
            return (name, fs::canonicalize(&dir).unwrap_or_else(|_| PathBuf::from(dir)));
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/".to_string());
    let user = env::var("USER").unwrap_or_else(|_| "user".to_string());
    (user, PathBuf::from(home))
}

pub fn config_path() -> Result<PathBuf, String> {
    let (_, user_home) = passwd_user();
    let base = match env::var("XDG_CONFIG_HOME") {
        Ok(val) if !val.is_empty() => PathBuf::from(val),
        _ => user_home.join(".config"),
    };
    if !base.is_absolute() {
        return Err("XDG_CONFIG_HOME must be an absolute directory".to_string());
    }
    Ok(base.join("strata/agent.json"))
}

pub fn read_config() -> Result<Map<String, Value>, String> {
    let path = config_path()?;
    if !path.exists() {
        return Ok(Map::new());
    }
    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let val: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid JSON in {}: {e}", path.display()))?;
    val.as_object()
        .cloned()
        .ok_or_else(|| format!("Configuration must be a JSON object: {}", path.display()))
}

pub fn validate_workspace(value: &str) -> Result<PathBuf, String> {
    if value.is_empty() || value.contains('\0') {
        return Err("workspace must be a nonempty absolute directory path".to_string());
    }
    let requested = Path::new(value);
    if !requested.is_absolute() {
        return Err("workspace must be absolute (expand ~ in your shell)".to_string());
    }
    let root = fs::canonicalize(requested)
        .map_err(|e| format!("workspace does not exist ({value}): {e}"))?;
    if !root.is_dir() {
        return Err(format!("workspace is not a directory: {}", root.display()));
    }
    let cpath = CString::new(root.as_os_str().as_bytes())
        .map_err(|_| "workspace path contains NUL".to_string())?;
    let accessible = unsafe { libc::access(cpath.as_ptr(), libc::R_OK | libc::X_OK) == 0 };
    if !accessible {
        return Err(format!(
            "working directory must be readable and searchable: {}",
            root.display()
        ));
    }
    Ok(root)
}

pub fn selected_workspace(
    config: &Map<String, Value>,
    override_val: Option<&str>,
) -> Result<PathBuf, String> {
    let (_, user_home) = passwd_user();
    let default_ws = user_home.join("StrataWorkspace");
    let raw = match override_val {
        Some(v) => v.to_string(),
        None => config
            .get("workspace")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| default_ws.to_string_lossy().into_owned()),
    };
    validate_workspace(&raw)
}

pub fn write_workspace(config: &mut Map<String, Value>, root: &Path) -> Result<(), String> {
    let path = config_path()?;
    let parent = path
        .parent()
        .ok_or_else(|| "invalid config parent".to_string())?;
    if !parent.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    config.insert(
        "workspace".to_string(),
        Value::String(root.to_string_lossy().into_owned()),
    );
    let mut payload = serde_json::to_string_pretty(&Value::Object(config.clone()))
        .map_err(|e| format!("JSON serialize error: {e}"))?;
    payload.push('\n');

    let pid = std::process::id();
    let mut attempt = 0u32;
    let (tmp_path, mut tmp_file) = loop {
        let candidate = parent.join(format!(".agent-{pid}-{attempt}.json"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 128 => {
                attempt += 1;
            }
            Err(e) => return Err(format!("failed to create temp config: {e}")),
        }
    };

    let write_res = (|| -> std::io::Result<()> {
        tmp_file.write_all(payload.as_bytes())?;
        tmp_file.flush()?;
        tmp_file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed writing config temp file: {e}"));
    }
    drop(tmp_file);

    if let Err(e) = fs::rename(&tmp_path, &path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed replacing {}: {e}", path.display()));
    }
    Ok(())
}

/// Build the inherited host environment map matching `agent-launch.py`.
pub fn host_environment(
    root: &Path,
    tool_path_override: Option<&str>,
    bash_override: Option<&str>,
    askpass_override: Option<&str>,
) -> HashMap<String, String> {
    let mut env_map: HashMap<String, String> = env::vars().collect();
    let (pw_name, user_home) = passwd_user();

    env_map
        .entry("HOME".to_string())
        .or_insert_with(|| user_home.to_string_lossy().into_owned());

    let tool_path = tool_path_override
        .map(str::to_string)
        .or_else(|| env::var("STRATA_TOOL_PATH").ok())
        .unwrap_or_default();
    let bash_bin = bash_override
        .map(str::to_string)
        .or_else(|| env::var("STRATA_AGENT_BASH").ok())
        .unwrap_or_else(|| "bash".to_string());
    let askpass_bin = askpass_override
        .map(str::to_string)
        .or_else(|| env::var("STRATA_ASKPASS_BIN").ok())
        .unwrap_or_else(|| "strata-agent-askpass".to_string());

    let existing_path = env_map.get("PATH").cloned().unwrap_or_default();
    let home_str = user_home.to_string_lossy();
    let per_user = format!("/etc/profiles/per-user/{pw_name}/bin");
    let local_bin = format!("{home_str}/.local/bin");
    let nix_profile_bin = format!("{home_str}/.nix-profile/bin");

    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    for seg in tool_path
        .split(':')
        .chain(existing_path.split(':'))
        .chain([
            local_bin.as_str(),
            nix_profile_bin.as_str(),
            per_user.as_str(),
            "/run/wrappers/bin",
            "/run/current-system/sw/bin",
            "/nix/var/nix/profiles/default/bin",
        ])
    {
        if !seg.is_empty() && seen.insert(seg.to_string()) {
            merged.push(seg.to_string());
        }
    }
    env_map.insert("PATH".to_string(), merged.join(":"));

    let uid = unsafe { libc::getuid() };
    let runtime_dir = format!("/run/user/{uid}");
    if Path::new(&runtime_dir).is_dir() {
        env_map
            .entry("XDG_RUNTIME_DIR".to_string())
            .or_insert_with(|| runtime_dir.clone());
        let bus = Path::new(&env_map["XDG_RUNTIME_DIR"]).join("bus");
        if bus.exists() {
            env_map
                .entry("DBUS_SESSION_BUS_ADDRESS".to_string())
                .or_insert_with(|| format!("unix:path={}", bus.display()));
        }
    }

    env_map.insert(
        "STRATA_AGENT_WORKSPACE".to_string(),
        root.to_string_lossy().into_owned(),
    );
    env_map.insert("STRATA_AGENT_BASH".to_string(), bash_bin);
    env_map.insert("SUDO_ASKPASS".to_string(), askpass_bin);
    env_map
}
