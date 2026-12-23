mod vdf;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::vdf::{binary_dumps, binary_loads, text_dumps, text_loads, VdfMap, VdfValue};

const DEFAULT_OPT: &str = "steam-dual-gpu %command%";

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/root"))
}

fn default_disabled_marker() -> PathBuf {
    let config_home = env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    config_home.join("steam-dual-gpu").join("defaults-disabled")
}

struct Args {
    steam_root: PathBuf,
    state_dir: PathBuf,
    dry_run: bool,
    wait_lock: bool,
}

fn parse_args() -> Result<Args, String> {
    let home = home_dir();
    let mut steam_root = home.join(".local/share/Steam");
    let mut state_dir = home.join(".local/state/steam-dual-gpu");
    let mut dry_run = false;
    let mut wait_lock = false;

    let mut it = env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--steam-root" => {
                let v = it.next().ok_or("--steam-root requires a value")?;
                steam_root = PathBuf::from(v);
            }
            "--state-dir" => {
                let v = it.next().ok_or("--state-dir requires a value")?;
                state_dir = PathBuf::from(v);
            }
            "--dry-run" => dry_run = true,
            "--wait-lock" => wait_lock = true,
            "--help" | "-h" => {
                println!(
                    "Usage: steam-dual-gpu-defaults [--steam-root PATH] [--state-dir PATH] [--dry-run] [--wait-lock]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unrecognized argument: {other}")),
        }
    }

    Ok(Args {
        steam_root,
        state_dir,
        dry_run,
        wait_lock,
    })
}

fn steam_running() -> bool {
    let my_uid = unsafe { libc::getuid() };
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let proc_dir = entry.path();
        let Ok(status_bytes) = fs::read(proc_dir.join("status")) else {
            continue;
        };
        let mut uid_ok = false;
        for line in status_bytes.split(|&b| b == b'\n') {
            if let Some(rest) = line.strip_prefix(b"Uid:") {
                if let Some(first) = std::str::from_utf8(rest)
                    .ok()
                    .and_then(|s| s.split_whitespace().next())
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    if first == my_uid {
                        uid_ok = true;
                    }
                }
                break;
            }
        }
        if !uid_ok {
            continue;
        }
        let Ok(exe) = fs::read_link(proc_dir.join("exe")) else {
            continue;
        };
        let Some(basename) = exe.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if matches!(basename, "steam" | "steam.sh" | "steamrt" | "steamwebhelper") {
            if basename == "steamwebhelper" {
                if let Ok(cmd_bytes) = fs::read(proc_dir.join("cmdline")) {
                    let cmd = String::from_utf8_lossy(&cmd_bytes);
                    if !cmd.contains("-cef-source-dir") {
                        return true;
                    }
                }
            } else {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone)]
struct AppInfo {
    app_type: String,
    #[allow(dead_code)]
    name: String,
}

fn fail_appinfo(msg: &str) -> ! {
    eprintln!("{}", json!({ "error": msg }));
    std::process::exit(1);
}

fn read_appinfo(steam_root: &Path) -> Option<HashMap<u32, AppInfo>> {
    let path = steam_root.join("appcache").join("appinfo.vdf");
    if !path.is_file() {
        return None;
    }
    let meta = match fs::metadata(&path) {
        Ok(m) => m,
        Err(e) => fail_appinfo(&format!("appinfo.vdf read fail: {e}")),
    };
    if meta.len() > 200 * 1024 * 1024 {
        fail_appinfo("appinfo.vdf too large");
    }
    let data = match fs::read(&path) {
        Ok(d) => d,
        Err(e) => fail_appinfo(&format!("appinfo.vdf read fail: {e}")),
    };
    if data.len() < 16 {
        fail_appinfo("appinfo.vdf too small");
    }
    let magic = u32::from_le_bytes(data[0..4].try_into().unwrap());
    let _universe = u32::from_le_bytes(data[4..8].try_into().unwrap());
    let string_table_offset = u64::from_le_bytes(data[8..16].try_into().unwrap()) as usize;
    if magic != 0x07564429 {
        fail_appinfo("appinfo.vdf bad magic");
    }
    if string_table_offset < 16 || string_table_offset > data.len() {
        fail_appinfo("appinfo.vdf bad string_table_offset");
    }

    // Parse string table
    let mut pos = string_table_offset;
    if pos + 4 > data.len() {
        fail_appinfo("appinfo.vdf truncated string table");
    }
    let count = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
    pos += 4;
    let mut keys = Vec::with_capacity(count.min(1_000_000));
    for _ in 0..count {
        let Some(rel_end) = data[pos..].iter().position(|&b| b == 0) else {
            fail_appinfo("appinfo.vdf string table truncated");
        };
        keys.push(String::from_utf8_lossy(&data[pos..pos + rel_end]).into_owned());
        pos += rel_end + 1;
    }

    // Parse entries
    let mut result = HashMap::new();
    let mut pos = 16usize;
    let table_offset = string_table_offset;
    let mut terminated = false;
    while pos + 4 <= table_offset {
        let appid = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
        if appid == 0 {
            if pos + 4 == table_offset {
                terminated = true;
                break;
            }
            fail_appinfo("appinfo.vdf zero appid before table end");
        }
        if pos + 8 > table_offset {
            fail_appinfo(&format!(
                "appinfo.vdf truncated entry header at appid {appid}"
            ));
        }
        let entry_size = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if entry_size < 60 {
            fail_appinfo(&format!("appinfo.vdf entry {appid} too small"));
        }
        let payload_end = pos
            .checked_add(8)
            .and_then(|v| v.checked_add(entry_size))
            .unwrap_or(usize::MAX);
        if payload_end > table_offset {
            fail_appinfo(&format!("appinfo.vdf entry {appid} overflows table"));
        }
        let payload_start = pos + 68;
        if payload_start > payload_end {
            fail_appinfo(&format!("appinfo.vdf entry {appid} bad header"));
        }
        let payload = &data[payload_start..payload_end];
        let parsed = match binary_loads(payload, Some(&keys)) {
            Ok(m) => m,
            Err(e) => fail_appinfo(&format!("appinfo.vdf entry {appid} parse fail: {e}")),
        };

        let mut app_type = String::new();
        let mut name = String::new();
        if let Some((_, VdfValue::Map(ai))) = parsed
            .entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("appinfo"))
        {
            if let Some((_, VdfValue::Map(common))) = ai
                .entries
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("common"))
            {
                for (k, v) in &common.entries {
                    if k.eq_ignore_ascii_case("type") {
                        app_type = value_to_string(v).to_ascii_lowercase();
                    } else if k.eq_ignore_ascii_case("name") {
                        name = value_to_string(v);
                    }
                }
            }
        }
        result.insert(appid, AppInfo { app_type, name });
        pos = payload_end;
    }

    if !terminated {
        fail_appinfo("appinfo.vdf missing zero-appid terminator");
    }
    Some(result)
}

fn value_to_string(v: &VdfValue) -> String {
    match v {
        VdfValue::Str(s) => s.clone(),
        VdfValue::Int32(n) => n.to_string(),
        VdfValue::UInt64(n) => n.to_string(),
        VdfValue::Int64(n) => n.to_string(),
        VdfValue::Float32(f) => f.to_string(),
        VdfValue::Pointer(p) => p.to_string(),
        VdfValue::Color(c) => c.to_string(),
        VdfValue::WideStr(u) => String::from_utf16_lossy(u),
        VdfValue::Map(_) => String::new(),
    }
}

fn is_target_type(app_type: &str) -> bool {
    matches!(app_type, "game" | "demo" | "mod")
}

/// Minimal POSIX shlex.split compatible tokenizer.
fn shlex_split(input: &str) -> Result<Vec<String>, ()> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if c.is_ascii_whitespace() {
            if in_token {
                tokens.push(std::mem::take(&mut current));
                in_token = false;
            }
            continue;
        }
        in_token = true;
        match c {
            '\'' => loop {
                match chars.next() {
                    Some('\'') => break,
                    Some(ch) => current.push(ch),
                    None => return Err(()),
                }
            },
            '"' => loop {
                match chars.next() {
                    Some('"') => break,
                    Some('\\') => match chars.next() {
                        Some(esc @ ('"' | '\\' | '$' | '`' | '\n')) => {
                            if esc != '\n' {
                                current.push(esc);
                            }
                        }
                        Some(other) => {
                            current.push('\\');
                            current.push(other);
                        }
                        None => return Err(()),
                    },
                    Some(ch) => current.push(ch),
                    None => return Err(()),
                }
            },
            '\\' => match chars.next() {
                Some(ch) => current.push(ch),
                None => return Err(()),
            },
            other => current.push(other),
        }
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

fn transform_launch_options(existing: &str) -> (String, bool) {
    let stripped = existing.trim();
    if stripped.is_empty() {
        return (DEFAULT_OPT.to_string(), true);
    }
    let tokens: Vec<String> = shlex_split(stripped)
        .unwrap_or_else(|_| stripped.split_whitespace().map(String::from).collect());
    for tok in &tokens {
        let base = Path::new(tok)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(tok.as_str());
        if base == "steam-dual-gpu" {
            return (existing.to_string(), false);
        }
    }
    if stripped == "gamemoderun %command%" {
        return (DEFAULT_OPT.to_string(), true);
    }
    if stripped.contains("%command%") {
        let new_val = stripped.replacen("%command%", "steam-dual-gpu %command%", 1);
        return (new_val, true);
    }
    (format!("steam-dual-gpu %command% {stripped}"), true)
}

fn is_valid_state_entry(item: &str) -> bool {
    if let Some(rest) = item.strip_prefix("shortcut:") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    let bytes = item.as_bytes();
    !bytes.is_empty()
        && (b'1'..=b'9').contains(&bytes[0])
        && bytes[1..].iter().all(|b| b.is_ascii_digit())
}

fn load_state(state_dir: &Path, account: &str) -> Result<HashSet<String>, String> {
    let state_file = state_dir.join(format!("defaults-{account}.json"));
    if !state_file.is_file() {
        return Ok(HashSet::new());
    }
    let text = fs::read_to_string(&state_file)
        .map_err(|e| format!("state file {}: {e}", state_file.display()))?;
    let data: Value = serde_json::from_str(&text)
        .map_err(|e| format!("state file {}: {e}", state_file.display()))?;
    let obj = data
        .as_object()
        .ok_or_else(|| format!("state file {}: root is not a dict", state_file.display()))?;
    let processed = obj
        .get("processed")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            format!(
                "state file {}: 'processed' is not a list",
                state_file.display()
            )
        })?;
    let mut result = HashSet::with_capacity(processed.len());
    for item in processed {
        let s = item.as_str().ok_or_else(|| {
            format!(
                "state file {}: processed item {item} is not str",
                state_file.display()
            )
        })?;
        if !is_valid_state_entry(s) {
            return Err(format!(
                "state file {}: invalid processed entry {s:?}",
                state_file.display()
            ));
        }
        result.insert(s.to_string());
    }
    Ok(result)
}

fn save_state(state_dir: &Path, account: &str, processed: &HashSet<String>) -> Result<(), String> {
    let state_file = state_dir.join(format!("defaults-{account}.json"));
    let mut sorted: Vec<&String> = processed.iter().collect();
    sorted.sort();
    let data = json!({ "processed": sorted });
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = state_dir.join(format!(".state-{pid}-{nanos}.tmp"));

    let res = (|| -> Result<(), std::io::Error> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let rendered = serde_json::to_string(&data)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        f.write_all(rendered.as_bytes())?;
        f.flush()?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    if let Err(e) = fs::rename(&tmp, &state_file) {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

fn timestamp_slug() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs() as i64;
    let nanos = dur.as_nanos();
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400) as u32;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let h = sod / 3600;
    let mi = (sod % 3600) / 60;
    let s = sod % 60;
    format!("{y:04}{m:02}{d:02}-{h:02}{mi:02}{s:02}-{nanos}")
}

fn backup_file(
    filepath: &Path,
    state_dir: &Path,
    account: &str,
    original_bytes: &[u8],
) -> Result<(), String> {
    let ts = timestamp_slug();
    let backup_dir = state_dir.join("defaults-backups").join(ts).join(account);
    fs::create_dir_all(&backup_dir).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&backup_dir, fs::Permissions::from_mode(0o700));
    let dest = backup_dir.join(
        filepath
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("backup.vdf")),
    );
    let pid = std::process::id();
    let tmp = backup_dir.join(format!(".bak-{pid}.tmp"));
    let res = (|| -> Result<(), std::io::Error> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(original_bytes)?;
        f.flush()?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    if let Err(e) = fs::rename(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

fn atomic_write_if_unchanged(
    filepath: &Path,
    prefix: &str,
    output_bytes: &[u8],
    original_bytes: &[u8],
) -> Result<bool, String> {
    let dir = filepath
        .parent()
        .ok_or_else(|| "file has no parent dir".to_string())?;
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!("{prefix}{pid}-{nanos}.tmp"));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(output_bytes)?;
        f.flush()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }

    if steam_running() {
        let _ = fs::remove_file(&tmp);
        return Ok(false);
    }
    let current_bytes = match fs::read(filepath) {
        Ok(b) => b,
        Err(_) => {
            let _ = fs::remove_file(&tmp);
            return Ok(false);
        }
    };
    if current_bytes != original_bytes {
        let _ = fs::remove_file(&tmp);
        return Ok(false);
    }
    if let Err(e) = fs::rename(&tmp, filepath) {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(true)
}

fn process_localconfig(
    filepath: &Path,
    account: &str,
    appinfo_map: &HashMap<u32, AppInfo>,
    state_dir: &Path,
    dry_run: bool,
    original_bytes: &[u8],
) -> Result<(usize, HashSet<String>), String> {
    let Ok(original_text) = std::str::from_utf8(original_bytes) else {
        return Ok((0, HashSet::new()));
    };
    let Ok(mut data) = text_loads(original_text) else {
        return Ok((0, HashSet::new()));
    };

    let processed = load_state(state_dir, account)?;

    let Some(ucl) = data.ci_get_map_mut("UserLocalConfigStore")? else {
        return Ok((0, HashSet::new()));
    };
    let Some(software) = ucl.ci_get_map_mut("Software")? else {
        return Ok((0, HashSet::new()));
    };
    let Some(valve) = software.ci_get_map_mut("Valve")? else {
        return Ok((0, HashSet::new()));
    };
    let Some(steam) = valve.ci_get_map_mut("Steam")? else {
        return Ok((0, HashSet::new()));
    };
    let Some(apps) = steam.ci_get_map_mut("apps")? else {
        return Ok((0, HashSet::new()));
    };

    let mut target_ids: BTreeSet<u32> = BTreeSet::new();
    for (&aid, info) in appinfo_map {
        if is_target_type(&info.app_type) {
            target_ids.insert(aid);
        }
    }
    for (k, _) in &apps.entries {
        if let Ok(aid) = k.parse::<u32>() {
            if aid > 0 && aid < 2_147_483_648 && !appinfo_map.contains_key(&aid) {
                target_ids.insert(aid);
            }
        }
    }

    let mut changed = 0usize;
    let mut new_processed = HashSet::new();
    let mut existing_keys: HashSet<String> = HashSet::new();

    for (k, v) in &mut apps.entries {
        existing_keys.insert(k.clone());
        let Ok(appid) = k.parse::<u32>() else {
            continue;
        };
        if appid == 0 || appid >= 2_147_483_648 {
            continue;
        }
        let key_str = appid.to_string();
        if processed.contains(&key_str) || !target_ids.contains(&appid) {
            continue;
        }
        let VdfValue::Map(ref mut app_data) = v else {
            continue;
        };
        let existing_lo = app_data.as_str_ci("LaunchOptions")?.unwrap_or_default();
        let (new_lo, did_change) = transform_launch_options(&existing_lo);
        if did_change {
            app_data.ci_set("LaunchOptions", VdfValue::Str(new_lo));
            changed += 1;
        }
        new_processed.insert(key_str);
    }

    for &aid in &target_ids {
        let key_str = aid.to_string();
        if processed.contains(&key_str) || existing_keys.contains(&key_str) {
            continue;
        }
        let mut new_node = VdfMap::new();
        let (new_lo, _) = transform_launch_options("");
        new_node
            .entries
            .push(("LaunchOptions".to_string(), VdfValue::Str(new_lo)));
        apps.entries.push((key_str.clone(), VdfValue::Map(new_node)));
        changed += 1;
        new_processed.insert(key_str);
    }

    if changed == 0 || dry_run {
        return Ok((changed, new_processed));
    }

    backup_file(filepath, state_dir, account, original_bytes)?;
    let output = text_dumps(&data);
    let written = atomic_write_if_unchanged(filepath, ".lc-", output.as_bytes(), original_bytes)?;
    if !written {
        return Ok((0, HashSet::new()));
    }
    Ok((changed, new_processed))
}

fn process_shortcuts(
    filepath: &Path,
    account: &str,
    state_dir: &Path,
    dry_run: bool,
    original_bytes: &[u8],
) -> Result<(usize, HashSet<String>), String> {
    let Ok(mut data) = binary_loads(original_bytes, None) else {
        return Ok((0, HashSet::new()));
    };
    let processed = load_state(state_dir, account)?;

    let mut changed = 0usize;
    let mut new_processed = HashSet::new();

    {
        let shortcuts_root = if data.ci_get_map("shortcuts")?.is_some() {
            data.ci_get_map_mut("shortcuts")?.unwrap()
        } else {
            &mut data
        };

        for (_, v) in &mut shortcuts_root.entries {
            let VdfValue::Map(ref mut sc) = v else {
                continue;
            };
            let raw_appid = match sc.ci_get("appid")? {
                Some(VdfValue::Int32(n)) => Some((*n as i64 & 0xFFFF_FFFF) as u32),
                Some(VdfValue::UInt64(n)) => Some((*n & 0xFFFF_FFFF) as u32),
                Some(VdfValue::Int64(n)) => Some((*n & 0xFFFF_FFFF) as u32),
                Some(VdfValue::Str(s)) => s.parse::<i64>().ok().map(|n| (n & 0xFFFF_FFFF) as u32),
                _ => None,
            };
            let Some(appid_int) = raw_appid else {
                continue;
            };
            let state_key = format!("shortcut:{appid_int}");
            if processed.contains(&state_key) {
                continue;
            }
            let existing_lo = sc.as_str_ci("LaunchOptions")?.unwrap_or_default();
            let (new_lo, did_change) = transform_launch_options(&existing_lo);
            if did_change {
                sc.ci_set("LaunchOptions", VdfValue::Str(new_lo));
                changed += 1;
            }
            new_processed.insert(state_key);
        }
    }

    if changed == 0 || dry_run {
        return Ok((changed, new_processed));
    }

    backup_file(filepath, state_dir, account, original_bytes)?;
    let output = binary_dumps(&data);
    let written = atomic_write_if_unchanged(filepath, ".sc-", &output, original_bytes)?;
    if !written {
        return Ok((0, HashSet::new()));
    }
    Ok((changed, new_processed))
}

struct LockGuard {
    file: File,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn list_accounts(userdata_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(userdata_dir) else {
        return Vec::new();
    };
    let mut accounts = Vec::new();
    for entry in entries.flatten() {
        if entry.path().is_dir() {
            if let Some(name) = entry.file_name().to_str() {
                accounts.push(name.to_string());
            }
        }
    }
    accounts
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("steam-dual-gpu-defaults: {e}");
            std::process::exit(2);
        }
    };

    if default_disabled_marker().is_file() {
        println!("{}", json!({ "reason": "disabled", "status": "skipped" }));
        return;
    }

    if steam_running() {
        println!(
            "{}",
            json!({ "reason": "steam-running", "status": "skipped" })
        );
        return;
    }

    let Some(appinfo_map) = read_appinfo(&args.steam_root) else {
        println!(
            "{}",
            json!({ "reason": "steam-not-found", "status": "skipped" })
        );
        return;
    };

    let userdata_dir = args.steam_root.join("userdata");
    if !userdata_dir.is_dir() {
        println!(
            "{}",
            json!({ "reason": "no-userdata", "status": "skipped" })
        );
        return;
    }

    let accounts = list_accounts(&userdata_dir);

    if args.dry_run {
        let mut lc_changed_total = 0usize;
        let mut sc_changed_total = 0usize;
        let mut acct_count = 0usize;
        for account in &accounts {
            let account_path = userdata_dir.join(account);
            let lc_path = account_path.join("config").join("localconfig.vdf");
            if lc_path.is_file() {
                if let Ok(orig) = fs::read(&lc_path) {
                    match process_localconfig(
                        &lc_path,
                        account,
                        &appinfo_map,
                        &args.state_dir,
                        true,
                        &orig,
                    ) {
                        Ok((c, _)) => lc_changed_total += c,
                        Err(e) => {
                            eprintln!("steam-dual-gpu-defaults: {e}");
                            std::process::exit(1);
                        }
                    }
                }
            }
            let sc_path = account_path.join("config").join("shortcuts.vdf");
            if sc_path.is_file() {
                if let Ok(orig) = fs::read(&sc_path) {
                    match process_shortcuts(&sc_path, account, &args.state_dir, true, &orig) {
                        Ok((c, _)) => sc_changed_total += c,
                        Err(e) => {
                            eprintln!("steam-dual-gpu-defaults: {e}");
                            std::process::exit(1);
                        }
                    }
                }
            }
            acct_count += 1;
        }
        println!(
            "{}",
            json!({
                "accounts": acct_count,
                "lc_changed": lc_changed_total,
                "sc_changed": sc_changed_total,
                "status": "dry-run",
            })
        );
        return;
    }

    // Validate all account states BEFORE any writes
    for account in &accounts {
        if let Err(e) = load_state(&args.state_dir, account) {
            eprintln!("steam-dual-gpu-defaults: {e}");
            std::process::exit(1);
        }
    }

    if let Err(e) = fs::create_dir_all(&args.state_dir) {
        eprintln!("steam-dual-gpu-defaults: {e}");
        std::process::exit(1);
    }
    let _ = fs::set_permissions(&args.state_dir, fs::Permissions::from_mode(0o700));

    let lock_path = args.state_dir.join(".lock");
    let lock_file = match OpenOptions::new().create(true).append(true).open(&lock_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("steam-dual-gpu-defaults: {e}");
            std::process::exit(1);
        }
    };
    let flags = if args.wait_lock {
        libc::LOCK_EX
    } else {
        libc::LOCK_EX | libc::LOCK_NB
    };
    let rc = unsafe { libc::flock(lock_file.as_raw_fd(), flags) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if !args.wait_lock
            && (err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN))
        {
            println!("{}", json!({ "reason": "lock-held", "status": "skipped" }));
            return;
        }
        eprintln!("steam-dual-gpu-defaults: lock failed: {err}");
        std::process::exit(1);
    }
    let _lock_guard = LockGuard { file: lock_file };

    if steam_running() {
        println!(
            "{}",
            json!({ "reason": "steam-running", "status": "skipped" })
        );
        return;
    }

    let mut lc_changed_total = 0usize;
    let mut sc_changed_total = 0usize;
    let mut acct_count = 0usize;

    for account in &accounts {
        let account_path = userdata_dir.join(account);

        let lc_path = account_path.join("config").join("localconfig.vdf");
        if lc_path.is_file() {
            if let Ok(orig_lc) = fs::read(&lc_path) {
                match process_localconfig(
                    &lc_path,
                    account,
                    &appinfo_map,
                    &args.state_dir,
                    false,
                    &orig_lc,
                ) {
                    Ok((c, lc_processed)) => {
                        if !lc_processed.is_empty() {
                            let mut existing = match load_state(&args.state_dir, account) {
                                Ok(s) => s,
                                Err(e) => {
                                    eprintln!("steam-dual-gpu-defaults: {e}");
                                    std::process::exit(1);
                                }
                            };
                            existing.extend(lc_processed);
                            if let Err(e) = save_state(&args.state_dir, account, &existing) {
                                eprintln!("steam-dual-gpu-defaults: {e}");
                                std::process::exit(1);
                            }
                        }
                        lc_changed_total += c;
                    }
                    Err(e) => {
                        eprintln!("steam-dual-gpu-defaults: {e}");
                        std::process::exit(1);
                    }
                }
            }
        }

        let sc_path = account_path.join("config").join("shortcuts.vdf");
        if sc_path.is_file() {
            if let Ok(orig_sc) = fs::read(&sc_path) {
                match process_shortcuts(&sc_path, account, &args.state_dir, false, &orig_sc) {
                    Ok((c, sc_processed)) => {
                        if !sc_processed.is_empty() {
                            let mut existing = match load_state(&args.state_dir, account) {
                                Ok(s) => s,
                                Err(e) => {
                                    eprintln!("steam-dual-gpu-defaults: {e}");
                                    std::process::exit(1);
                                }
                            };
                            existing.extend(sc_processed);
                            if let Err(e) = save_state(&args.state_dir, account, &existing) {
                                eprintln!("steam-dual-gpu-defaults: {e}");
                                std::process::exit(1);
                            }
                        }
                        sc_changed_total += c;
                    }
                    Err(e) => {
                        eprintln!("steam-dual-gpu-defaults: {e}");
                        std::process::exit(1);
                    }
                }
            }
        }

        acct_count += 1;
    }

    println!(
        "{}",
        json!({
            "accounts": acct_count,
            "lc_changed": lc_changed_total,
            "sc_changed": sc_changed_total,
            "status": "ok",
        })
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_transform_launch_options() {
        assert_eq!(
            transform_launch_options(""),
            ("steam-dual-gpu %command%".to_string(), true)
        );
        assert_eq!(
            transform_launch_options("gamemoderun %command%"),
            ("steam-dual-gpu %command%".to_string(), true)
        );
        assert_eq!(
            transform_launch_options("MANGOHUD=1 %command% --skip-intro"),
            ("MANGOHUD=1 steam-dual-gpu %command% --skip-intro".to_string(), true)
        );
        assert_eq!(
            transform_launch_options("-fullscreen"),
            ("steam-dual-gpu %command% -fullscreen".to_string(), true)
        );
        assert_eq!(
            transform_launch_options("steam-dual-gpu --no-fg %command%"),
            ("steam-dual-gpu --no-fg %command%".to_string(), false)
        );
        assert_eq!(
            transform_launch_options("/run/current-system/sw/bin/steam-dual-gpu %command%"),
            ("/run/current-system/sw/bin/steam-dual-gpu %command%".to_string(), false)
        );
    }

    #[test]
    fn test_state_entry_validation() {
        assert!(is_valid_state_entry("730"));
        assert!(is_valid_state_entry("shortcut:123456"));
        assert!(!is_valid_state_entry("0"));
        assert!(!is_valid_state_entry("shortcut:"));
        assert!(!is_valid_state_entry("abc"));
    }
}
