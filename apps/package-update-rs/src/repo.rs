use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::Utc;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tempfile::Builder as TempFileBuilder;

use crate::adapters::find_candidates;
use crate::http::UpstreamFetcher;
use crate::model::{
    decode_sri, entry_str, https_url, is_valid_asset_relpath, is_valid_name, is_valid_tag_or_asset,
    version_key, Candidate, PackageEntry, PrimaryRuntimeLock, SourceLock, SourceStatus,
    UpdateConfig, UpdateError, ADAPTERS,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub trait CommandRunner: Send + Sync {
    fn prefetch_file(&self, algorithm: &str, url: &str) -> Result<String, UpdateError>;
    fn nix_build(&self, root: &Path, targets: &[String]) -> Result<(), UpdateError>;
}

pub struct RealCommandRunner;

fn total_memory_kib() -> Option<u64> {
    let meminfo = fs::read_to_string("/proc/meminfo").ok()?;
    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return Some(kib);
        }
    }
    None
}

fn adaptive_nix_build_flags(target_count: usize) -> Vec<String> {
    const MIN_ADAPTIVE_MEM_KIB: u64 = 16 * 1024 * 1024;
    if std::env::var_os("PACKAGE_UPDATE_NO_AUTO_CORES").is_some() {
        return Vec::new();
    }
    let Some(mem_kib) = total_memory_kib() else {
        return Vec::new();
    };
    if mem_kib < MIN_ADAPTIVE_MEM_KIB {
        return Vec::new();
    }
    let avail = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    if target_count == 1 && avail >= 4 {
        vec![
            "--max-jobs".to_string(),
            "1".to_string(),
            "--cores".to_string(),
            avail.to_string(),
        ]
    } else if target_count == 2 && avail >= 8 {
        vec![
            "--max-jobs".to_string(),
            "2".to_string(),
            "--cores".to_string(),
            (avail / 2).to_string(),
        ]
    } else {
        Vec::new()
    }
}

impl CommandRunner for RealCommandRunner {
    fn prefetch_file(&self, algorithm: &str, url: &str) -> Result<String, UpdateError> {
        let output = Command::new("nix")
            .args(["store", "prefetch-file", "--json", "--hash-type", algorithm, url])
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(UpdateError::with_detail(
                format!(
                    "Command 'nix store prefetch-file' returned non-zero exit status {}.",
                    output.status.code().unwrap_or(1)
                ),
                stderr,
            ));
        }
        Ok(String::from_utf8(output.stdout).map_err(|e| UpdateError::new(e.to_string()))?)
    }

    fn nix_build(&self, root: &Path, targets: &[String]) -> Result<(), UpdateError> {
        let mut cmd = Command::new("nix");
        cmd.args(["build", "--no-link", "--no-update-lock-file"]);
        cmd.args(adaptive_nix_build_flags(targets.len()));
        cmd.args(targets);
        cmd.current_dir(root);
        let status = cmd.status()?;
        if !status.success() {
            return Err(UpdateError::new(format!(
                "Command 'nix build' returned non-zero exit status {}.",
                status.code().unwrap_or(1)
            )));
        }
        Ok(())
    }
}

pub fn read_json(path: &Path) -> Result<Value, UpdateError> {
    let bytes = fs::read(path)
        .map_err(|err| UpdateError::new(format!("Cannot read {}: {err}", path.display())))?;
    serde_json::from_slice(&bytes)
        .map_err(|err| UpdateError::new(format!("Cannot read {}: {err}", path.display())))
}

pub fn inventory(root: &Path, config: &UpdateConfig) -> Result<Vec<String>, UpdateError> {
    let mut names: BTreeSet<String> = config.packages.keys().cloned().collect();
    let pkgs_dir = root.join("pkgs");
    for entry in fs::read_dir(&pkgs_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if ext != "nix" {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if config.excluded_recipes.contains_key(file_name) {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            names.insert(stem.to_string());
        }
    }
    Ok(names.into_iter().collect())
}

pub fn package_rows(
    root: &Path,
    config: &UpdateConfig,
    sources: &BTreeMap<String, SourceLock>,
) -> Result<Vec<Map<String, Value>>, UpdateError> {
    let mut rows = Vec::new();
    for name in inventory(root, config)? {
        let mut row = Map::new();
        row.insert("name".to_string(), Value::String(name.clone()));
        if let Some(entry) = config.packages.get(&name) {
            for (k, v) in entry {
                row.insert(k.clone(), v.clone());
            }
        } else {
            row.insert("kind".to_string(), Value::String("manual".to_string()));
            row.insert(
                "note".to_string(),
                Value::String(
                    "未登録の更新方針。外部ソース・互換性をレビューして登録してください。"
                        .to_string(),
                ),
            );
        }
        if let Some(source) = sources.get(&name) {
            row.insert("version".to_string(), Value::String(source.version.clone()));
        }
        rows.push(row);
    }
    Ok(rows)
}

pub fn load_metadata(
    root: &Path,
) -> Result<(UpdateConfig, BTreeMap<String, SourceLock>), UpdateError> {
    let config_val = read_json(&root.join("pkgs/update-config.json"))?;
    let sources_val = read_json(&root.join("pkgs/sources.json"))?;

    let Some(config_obj) = config_val.as_object() else {
        return Err(UpdateError::new("Unsupported update metadata schema"));
    };
    if config_obj.get("schemaVersion").and_then(Value::as_i64) != Some(1) {
        return Err(UpdateError::new("Unsupported update metadata schema"));
    }
    let Some(pkgs_obj) = config_obj.get("packages").and_then(Value::as_object) else {
        return Err(UpdateError::new("Unsupported update metadata schema"));
    };
    let Some(excluded_obj) = config_obj.get("excludedRecipes").and_then(Value::as_object) else {
        return Err(UpdateError::new("Unsupported update metadata schema"));
    };
    let Some(sources_obj) = sources_val.as_object() else {
        return Err(UpdateError::new("Unsupported update metadata schema"));
    };

    let mut packages = BTreeMap::new();
    for (name, val) in pkgs_obj {
        let Some(entry) = val.as_object() else {
            return Err(UpdateError::new(format!("Invalid package entry: {name:?}")));
        };
        if !is_valid_name(name) {
            return Err(UpdateError::new(format!("Invalid package entry: {name:?}")));
        }
        let kind = entry.get("kind").and_then(Value::as_str);
        if !matches!(
            kind,
            Some("release" | "manual" | "flake-input" | "local")
        ) {
            return Err(UpdateError::new(format!(
                "Unknown update kind for {name}: {:?}",
                entry.get("kind")
            )));
        }
        let kind = kind.expect("checked above");
        if kind == "release" {
            let adapter = entry.get("adapter").and_then(Value::as_str).unwrap_or("");
            if !ADAPTERS.contains(&adapter) {
                return Err(UpdateError::new(format!(
                    "Unknown release adapter for {name}"
                )));
            }
            let required_fields: &[&str] = match adapter {
                "github-release" => &["api"],
                "claude-code" | "android-cli" | "antigravity-cli" => &["latest", "baseUrl"],
                "antigravity" => &["manifest"],
                "antigravity-hub" => &["manifest", "baseUrl"],
                "apt" => &["index", "baseUrl"],
                "chatgpt-apt" => &["index", "baseUrl", "primaryRuntimeManifest"],
                _ => unreachable!(),
            };
            for field in required_fields {
                let s = entry.get(*field).and_then(Value::as_str).ok_or_else(|| {
                    UpdateError::new("URL must be a string")
                })?;
                https_url(s)?;
            }
            if adapter == "github-release" {
                let api = entry_str(entry, "api").unwrap_or("");
                let tag_prefix = entry_str(entry, "tagPrefix").unwrap_or("");
                let asset = entry_str(entry, "asset").unwrap_or("");
                if !api.ends_with("/releases/latest")
                    || !is_valid_tag_or_asset(tag_prefix)
                    || !is_valid_tag_or_asset(asset)
                {
                    return Err(UpdateError::new(format!(
                        "Invalid GitHub release configuration for {name}"
                    )));
                }
            }
            if adapter == "apt" || adapter == "chatgpt-apt" {
                let pkg = entry_str(entry, "package").unwrap_or("");
                let arch = entry_str(entry, "architecture").unwrap_or("");
                if !is_valid_name(pkg) || !is_valid_name(arch) {
                    return Err(UpdateError::new(format!(
                        "Invalid APT package configuration for {name}"
                    )));
                }
            }
            if adapter == "antigravity-hub" {
                let asset = entry_str(entry, "asset").unwrap_or("");
                if !is_valid_asset_relpath(asset) {
                    return Err(UpdateError::new(format!(
                        "Invalid Antigravity Hub asset path for {name}"
                    )));
                }
            }
            if adapter == "antigravity-cli" {
                let platform = entry_str(entry, "platform").unwrap_or("");
                if platform.is_empty() || !is_valid_tag_or_asset(platform) {
                    return Err(UpdateError::new(format!(
                        "Invalid Antigravity CLI platform for {name}"
                    )));
                }
            }
            if adapter == "claude-code" && entry.contains_key("manifestFile") {
                let mf = entry_str(entry, "manifestFile").unwrap_or("");
                if mf.is_empty() || !is_valid_tag_or_asset(mf) {
                    return Err(UpdateError::new(format!(
                        "Invalid Claude Code manifestFile for {name}"
                    )));
                }
            }
        }
        if kind == "flake-input" {
            let input = entry_str(entry, "input").unwrap_or("");
            if !is_valid_name(input) {
                return Err(UpdateError::new(format!(
                    "Invalid flake input for {name}"
                )));
            }
        }
        if !root.join("pkgs").join(format!("{name}.nix")).is_file() {
            return Err(UpdateError::new(format!(
                "Registered package has no recipe: {name}"
            )));
        }
        if kind == "release" && !sources_obj.contains_key(name) {
            return Err(UpdateError::new(format!(
                "Missing source lock for {name}"
            )));
        }
        packages.insert(name.clone(), entry.clone());
    }

    let mut sources = BTreeMap::new();
    for (name, val) in sources_obj {
        let Some(source_obj) = val.as_object() else {
            return Err(UpdateError::new(format!("Unexpected source lock: {name}")));
        };
        let entry = packages.get(name);
        if entry.and_then(|e| entry_str(e, "kind")) != Some("release") {
            return Err(UpdateError::new(format!("Unexpected source lock: {name}")));
        }
        let entry = entry.expect("checked above");
        let version = source_obj
            .get("version")
            .and_then(Value::as_str)
            .ok_or_else(|| UpdateError::new("Unsupported stable version: None"))?;
        version_key(version)?;
        let url_str = source_obj
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| UpdateError::new("URL must be a string"))?;
        https_url(url_str)?;
        let hash_str = source_obj
            .get("hash")
            .and_then(Value::as_str)
            .ok_or_else(|| UpdateError::new("Invalid SRI hash: None"))?;
        let (algorithm, digest) = decode_sri(hash_str)?;
        let adapter = entry_str(entry, "adapter").unwrap_or("");
        let expected_algorithm = if matches!(adapter, "antigravity" | "antigravity-cli") {
            "sha512"
        } else {
            "sha256"
        };
        if algorithm != expected_algorithm {
            return Err(UpdateError::new(format!(
                "{name}: expected a {expected_algorithm} source hash"
            )));
        }
        let build_id = match source_obj.get("buildId") {
            None => {
                if adapter == "antigravity-hub" {
                    return Err(UpdateError::new(format!(
                        "{name}: missing Antigravity Hub buildId"
                    )));
                }
                None
            }
            Some(Value::String(id)) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => {
                Some(id.clone())
            }
            Some(_) => {
                return Err(UpdateError::new(format!(
                    "{name}: invalid Antigravity Hub buildId"
                )));
            }
        };
        let primary_runtime = match source_obj.get("primaryRuntime") {
            None => {
                if adapter == "chatgpt-apt" {
                    return Err(UpdateError::new(format!(
                        "{name}: missing ChatGPT primaryRuntime lock"
                    )));
                }
                None
            }
            Some(Value::Object(pr_obj)) => {
                let pr_ver = pr_obj
                    .get("version")
                    .and_then(Value::as_str)
                    .ok_or_else(|| UpdateError::new(format!("{name}: invalid primaryRuntime version")))?;
                version_key(pr_ver)?;
                let pr_url = pr_obj
                    .get("url")
                    .and_then(Value::as_str)
                    .ok_or_else(|| UpdateError::new(format!("{name}: invalid primaryRuntime url")))?;
                https_url(pr_url)?;
                let pr_hash = pr_obj
                    .get("hash")
                    .and_then(Value::as_str)
                    .ok_or_else(|| UpdateError::new(format!("{name}: invalid primaryRuntime hash")))?;
                let (pr_algo, _) = decode_sri(pr_hash)?;
                if pr_algo != "sha256" {
                    return Err(UpdateError::new(format!(
                        "{name}: primaryRuntime expected a sha256 source hash"
                    )));
                }
                Some(PrimaryRuntimeLock {
                    hash: pr_hash.to_string(),
                    url: pr_url.to_string(),
                    version: pr_ver.to_string(),
                })
            }
            Some(_) => {
                return Err(UpdateError::new(format!(
                    "{name}: invalid primaryRuntime lock"
                )));
            }
        };
        let checksum = if adapter == "claude-code" {
            let expected_hex = hex::encode(&digest);
            let actual = source_obj.get("checksum").and_then(Value::as_str);
            if algorithm != "sha256" || actual != Some(expected_hex.as_str()) {
                return Err(UpdateError::new(
                    "Claude checksum must match the compressed asset SHA256",
                ));
            }
            if !url_str.ends_with("/linux-x64/claude.zst") {
                return Err(UpdateError::new(
                    "Claude Code must use the compressed claude.zst asset",
                ));
            }
            Some(expected_hex)
        } else {
            source_obj
                .get("checksum")
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        sources.insert(
            name.clone(),
            SourceLock {
                build_id,
                checksum,
                hash: hash_str.to_string(),
                primary_runtime,
                url: url_str.to_string(),
                version: version.to_string(),
            },
        );
    }

    Ok((
        UpdateConfig {
            excluded_recipes: excluded_obj.clone(),
            packages,
        },
        sources,
    ))
}

pub fn selected_packages(
    names: &[String],
    config: &UpdateConfig,
    sources: &BTreeMap<String, SourceLock>,
    require_explicit: bool,
) -> Result<Vec<String>, UpdateError> {
    if require_explicit && names.is_empty() {
        return Err(UpdateError::new("Specify at least one package name"));
    }
    let mut selected = Vec::new();
    let mut seen = BTreeSet::new();
    if names.is_empty() {
        for name in sources.keys() {
            if seen.insert(name.clone()) {
                selected.push(name.clone());
            }
        }
    } else {
        for name in names {
            if seen.insert(name.clone()) {
                selected.push(name.clone());
            }
        }
    }

    for name in &selected {
        if !sources.contains_key(name) {
            let hint = match config.packages.get(name) {
                Some(entry) if entry_str(entry, "kind") == Some("flake-input") => {
                    format!("nix flake update {}", entry_str(entry, "input").unwrap_or(""))
                }
                Some(entry) => entry_str(entry, "note")
                    .unwrap_or("Local source; build the package after editing it")
                    .to_string(),
                None => "Local source; build the package after editing it".to_string(),
            };
            return Err(UpdateError::new(format!(
                "{name}: no automatic release updater. {hint}"
            )));
        }
    }
    Ok(selected)
}

pub fn source_status(current: &SourceLock, candidate: &Candidate) -> Result<SourceStatus, UpdateError> {
    let main_same = current.version == candidate.version
        && current.url == candidate.url
        && current.build_id == candidate.build_id;
    if main_same {
        if let Some(cand_hash) = &candidate.hash {
            if cand_hash != &current.hash {
                return Err(UpdateError::new(
                    "Upstream changed the digest of the currently locked asset",
                ));
            }
        }
        if let Some(cand_pr) = &candidate.primary_runtime {
            match &current.primary_runtime {
                None => return Ok(SourceStatus::Update),
                Some(cur_pr) => {
                    if cur_pr.version == cand_pr.version && cur_pr.url == cand_pr.url {
                        if let Some(cand_pr_hash) = &cand_pr.hash {
                            if cand_pr_hash != &cur_pr.hash {
                                return Err(UpdateError::new(
                                    "Upstream changed the digest of the currently locked primary runtime",
                                ));
                            }
                        }
                        return Ok(SourceStatus::Current);
                    }
                    if version_key(&cand_pr.version)? < version_key(&cur_pr.version)? {
                        return Ok(SourceStatus::Older);
                    }
                    return Ok(SourceStatus::Update);
                }
            }
        }
        return Ok(SourceStatus::Current);
    }
    if version_key(&candidate.version)? < version_key(&current.version)? {
        return Ok(SourceStatus::Older);
    }
    Ok(SourceStatus::Update)
}

fn prefetch_url_with_expected(
    expected_hash: Option<&str>,
    url: &str,
    runner: &dyn CommandRunner,
) -> Result<(String, Vec<u8>), UpdateError> {
    let algorithm = match expected_hash {
        Some(h) => decode_sri(h)?.0,
        None => "sha256",
    };
    let stdout = runner.prefetch_file(algorithm, url)?;
    let data: Value = serde_json::from_str(&stdout)?;
    let digest = data
        .get("hash")
        .and_then(Value::as_str)
        .ok_or_else(|| UpdateError::new("Invalid SRI hash: None"))?;
    let (actual_algorithm, raw) = decode_sri(digest)?;
    if actual_algorithm != algorithm
        || expected_hash.is_some_and(|expected| digest != expected)
    {
        return Err(UpdateError::new(
            "Downloaded asset checksum differs from upstream metadata",
        ));
    }
    Ok((digest.to_string(), raw))
}

pub fn prefetch(
    candidate: &Candidate,
    entry: &PackageEntry,
    runner: &dyn CommandRunner,
) -> Result<SourceLock, UpdateError> {
    let (digest, raw) = prefetch_url_with_expected(candidate.hash.as_deref(), &candidate.url, runner)?;
    let primary_runtime = match &candidate.primary_runtime {
        Some(pr) => {
            let (pr_digest, _) = prefetch_url_with_expected(pr.hash.as_deref(), &pr.url, runner)?;
            Some(PrimaryRuntimeLock {
                hash: pr_digest,
                url: pr.url.clone(),
                version: pr.version.clone(),
            })
        }
        None => None,
    };
    let checksum = if entry_str(entry, "adapter") == Some("claude-code") {
        Some(hex::encode(&raw))
    } else {
        None
    };
    Ok(SourceLock {
        build_id: candidate.build_id.clone(),
        checksum,
        hash: digest,
        primary_runtime,
        url: candidate.url.clone(),
        version: candidate.version.clone(),
    })
}

pub fn state_directory(root: &Path) -> Result<PathBuf, UpdateError> {
    let base = match std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or_else(|| UpdateError::new("HOME environment variable is not set"))?;
            home.join(".local/state")
        }
    };
    let resolved = fs::canonicalize(root)?;
    let digest = Sha256::digest(resolved.to_string_lossy().as_bytes());
    let short_hex = &hex::encode(digest)[..16];
    let path = base.join("nixos-package-update").join(short_hex);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)?;
    Ok(path)
}

pub struct UpdateLockGuard {
    _file: File,
}

pub fn update_lock(root: &Path) -> Result<UpdateLockGuard, UpdateError> {
    let path = state_directory(root)?.join("update.lock");
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
            return Err(UpdateError::new(
                "Another package update is running for this repository",
            ));
        }
        return Err(UpdateError::from(err));
    }
    Ok(UpdateLockGuard { _file: file })
}

fn write_sources(
    root: &Path,
    original: &[u8],
    changes: &[(String, SourceLock)],
) -> Result<Option<PathBuf>, UpdateError> {
    let path = root.join("pkgs/sources.json");
    // Recipes may use metadata beyond the fields the updater understands.
    // Replace only the selected locks, preserving the other entries verbatim as JSON values.
    let mut sources: Map<String, Value> = serde_json::from_slice(original)?;
    for (name, lock) in changes {
        sources.insert(name.clone(), serde_json::to_value(lock)?);
    }
    let mut output = serde_json::to_string_pretty(&sources)?;
    output.push('\n');
    let output_bytes = output.into_bytes();
    if output_bytes == original {
        return Ok(None);
    }
    if fs::read(&path)? != original {
        return Err(UpdateError::new(
            "sources.json changed during update; no changes were written",
        ));
    }
    let stamp = Utc::now().format("%Y%m%dT%H%M%S.%6fZ");
    let backup = state_directory(root)?.join(format!("sources-{stamp}.json"));
    {
        let mut handle = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&backup)?;
        handle.write_all(original)?;
    }

    let parent = path.parent().expect("sources.json has parent");
    let mode = fs::metadata(&path)?.permissions().mode() & 0o777;
    let mut temp = TempFileBuilder::new().prefix(".sources-").tempfile_in(parent)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    temp.as_file_mut().write_all(&output_bytes)?;
    temp.as_file().sync_all()?;

    if fs::read(&path)? != original {
        return Err(UpdateError::new(
            "sources.json changed during update; no changes were written",
        ));
    }
    temp.persist(&path).map_err(|err| UpdateError::from(err.error))?;
    Ok(Some(backup))
}

fn prefetch_many(
    items: &[(String, Candidate, PackageEntry)],
    jobs: usize,
    runner: &dyn CommandRunner,
) -> Result<Vec<(String, SourceLock)>, UpdateError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let workers = jobs.clamp(1, 16).min(items.len());
    if workers <= 1 {
        let mut out = Vec::with_capacity(items.len());
        for (name, candidate, entry) in items {
            out.push((name.clone(), prefetch(candidate, entry, runner)?));
        }
        return Ok(out);
    }

    let next_idx = AtomicUsize::new(0);
    let slots: Mutex<Vec<Option<Result<(String, SourceLock), UpdateError>>>> =
        Mutex::new(vec![None; items.len()]);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                if idx >= items.len() {
                    break;
                }
                let (name, candidate, entry) = &items[idx];
                let res = prefetch(candidate, entry, runner).map(|lock| (name.clone(), lock));
                if let Ok(mut guard) = slots.lock() {
                    guard[idx] = Some(res);
                }
            });
        }
    });

    let results = slots
        .into_inner()
        .unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::with_capacity(items.len());
    for slot in results {
        let res = slot.ok_or_else(|| UpdateError::new("Prefetch worker did not complete"))?;
        out.push(res?);
    }
    Ok(out)
}

pub async fn update_sources(
    root: &Path,
    names: &[String],
    jobs: usize,
    wanted: Option<&str>,
    fetcher: Arc<dyn UpstreamFetcher>,
    runner: &dyn CommandRunner,
) -> Result<(Vec<String>, Option<PathBuf>), UpdateError> {
    let _guard = update_lock(root)?;
    let original = fs::read(root.join("pkgs/sources.json"))?;
    let original_config = fs::read(root.join("pkgs/update-config.json"))?;
    let (config, sources) = load_metadata(root)?;
    let selected = selected_packages(names, &config, &sources, true)?;
    if wanted.is_some() && selected.len() != 1 {
        return Err(UpdateError::new(
            "--version requires exactly one package",
        ));
    }
    let candidates = find_candidates(&selected, &config, jobs, wanted, fetcher).await?;
    let mut to_prefetch = Vec::new();
    for (name, candidate) in &candidates {
        let current = sources
            .get(name)
            .ok_or_else(|| UpdateError::new(format!("Missing source lock for {name}")))?;
        let status = source_status(current, candidate)?;
        if status == SourceStatus::Older && wanted.is_none() {
            return Err(UpdateError::new(format!(
                "{name}: upstream candidate is older than the lock; use --version explicitly"
            )));
        }
        if status != SourceStatus::Current {
            let entry = config.packages[name].clone();
            to_prefetch.push((name.clone(), candidate.clone(), entry));
        }
    }
    let changes = prefetch_many(&to_prefetch, jobs, runner)?;
    if fs::read(root.join("pkgs/update-config.json"))? != original_config {
        return Err(UpdateError::new(
            "update-config.json changed during update; no changes were written",
        ));
    }
    let backup = if changes.is_empty() {
        None
    } else {
        write_sources(root, &original, &changes)?
    };
    Ok((changes.into_iter().map(|(name, _)| name).collect(), backup))
}

#[allow(clippy::type_complexity)]
pub async fn update_all_sources(
    root: &Path,
    jobs: usize,
    fetcher: Arc<dyn UpstreamFetcher>,
    runner: &dyn CommandRunner,
) -> Result<(usize, Vec<(String, String, String, SourceStatus)>, Vec<String>, Option<PathBuf>), UpdateError> {
    let _guard = update_lock(root)?;
    let original = fs::read(root.join("pkgs/sources.json"))?;
    let original_config = fs::read(root.join("pkgs/update-config.json"))?;
    let (config, sources) = load_metadata(root)?;
    let pkg_count = inventory(root, &config)?.len();
    let selected = selected_packages(&[], &config, &sources, false)?;
    let candidates = find_candidates(&selected, &config, jobs, None, fetcher).await?;

    let mut rows = Vec::with_capacity(candidates.len());
    let mut to_prefetch = Vec::new();
    for (name, candidate) in &candidates {
        let current = sources
            .get(name)
            .ok_or_else(|| UpdateError::new(format!("Missing source lock for {name}")))?;
        let status = source_status(current, candidate)?;
        rows.push((
            name.clone(),
            current.version.clone(),
            candidate.version.clone(),
            status,
        ));
        if status == SourceStatus::Update {
            let entry = config.packages[name].clone();
            to_prefetch.push((name.clone(), candidate.clone(), entry));
        }
    }

    let changes = prefetch_many(&to_prefetch, jobs, runner)?;
    if fs::read(root.join("pkgs/update-config.json"))? != original_config {
        return Err(UpdateError::new(
            "update-config.json changed during update; no changes were written",
        ));
    }
    let backup = if changes.is_empty() {
        None
    } else {
        write_sources(root, &original, &changes)?
    };
    Ok((
        pkg_count,
        rows,
        changes.into_iter().map(|(name, _)| name).collect(),
        backup,
    ))
}

pub fn build_packages(
    root: &Path,
    names: &[String],
    config: &UpdateConfig,
    runner: &dyn CommandRunner,
) -> Result<(), UpdateError> {
    let known: BTreeSet<String> = inventory(root, config)?.into_iter().collect();
    let mut deduped = Vec::new();
    let mut seen = BTreeSet::new();
    for name in names {
        if !is_valid_name(name) || !known.contains(name) {
            return Err(UpdateError::new(format!("Unknown package: {name:?}")));
        }
        if seen.insert(name.clone()) {
            deduped.push(format!(".#packages.x86_64-linux.{name}"));
        }
    }
    runner.nix_build(root, &deduped)
}

pub fn flake_diff(old_lock: &Path, new_lock: &Path) -> Result<String, UpdateError> {
    let old_val = read_json(old_lock)?;
    let new_val = read_json(new_lock)?;
    let mut lines = Vec::new();
    for name in ["nixpkgs", "home-manager"] {
        let old_rev = old_val
            .pointer(&format!("/nodes/{name}/locked/rev"))
            .and_then(Value::as_str)
            .ok_or_else(|| UpdateError::new(format!("Missing locked rev for {name} in {}", old_lock.display())))?;
        let new_rev = new_val
            .pointer(&format!("/nodes/{name}/locked/rev"))
            .and_then(Value::as_str)
            .ok_or_else(|| UpdateError::new(format!("Missing locked rev for {name} in {}", new_lock.display())))?;
        let old_short: String = old_rev.chars().take(12).collect();
        let new_short: String = new_rev.chars().take(12).collect();
        lines.push(format!("  {name}: {old_short} → {new_short}"));
    }
    for name in ["nixpkgs-kernel", "crane"] {
        let old_rev = old_val
            .pointer(&format!("/nodes/{name}/locked/rev"))
            .and_then(Value::as_str);
        let new_rev = new_val
            .pointer(&format!("/nodes/{name}/locked/rev"))
            .and_then(Value::as_str);
        if old_rev != new_rev {
            let old_short: String = old_rev.map(|s| s.chars().take(12).collect()).unwrap_or_else(|| "none".to_string());
            let new_short: String = new_rev.map(|s| s.chars().take(12).collect()).unwrap_or_else(|| "none".to_string());
            lines.push(format!("  {name}: {old_short} → {new_short}"));
        }
    }
    Ok(lines.join("\n"))
}
