use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use regex::bytes::Regex as BytesRegex;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use url::Url;

use crate::http::{UpstreamFetcher, DEFAULT_BINARY_LIMIT};
use crate::model::{
    entry_str, https_url, https_url_from_value, is_valid_version_str, sri_from_hex, version_key,
    Candidate, PackageEntry, PrimaryRuntimeCandidate, UpdateConfig, UpdateError,
};

fn stanza_split_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\n\s*\n").expect("valid stanza split regex"))
}

fn uri_scheme_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[A-Za-z][A-Za-z0-9+.-]*:").expect("valid scheme regex"))
}

fn android_version_regex() -> &'static BytesRegex {
    static RE: OnceLock<BytesRegex> = OnceLock::new();
    RE.get_or_init(|| BytesRegex::new(r"version=(\d+\.\d+\.\d+)").expect("valid android version regex"))
}

fn is_truthy_json(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

pub fn github_candidate(
    data: &Value,
    entry: &PackageEntry,
    wanted: Option<&str>,
) -> Result<Candidate, UpdateError> {
    let releases: Vec<&Value> = match data {
        Value::Object(_) => vec![data],
        Value::Array(items) => items.iter().collect(),
        _ => return Err(UpdateError::new("Expected GitHub release metadata")),
    };

    let prefix = entry_str(entry, "tagPrefix").unwrap_or("");
    let expected_asset = entry_str(entry, "asset").unwrap_or("");

    let mut best: Option<(Vec<u64>, Candidate)> = None;
    for release in releases {
        let Some(obj) = release.as_object() else {
            continue;
        };
        if is_truthy_json(obj.get("draft")) || is_truthy_json(obj.get("prerelease")) {
            continue;
        }
        let Some(tag) = obj.get("tag_name").and_then(Value::as_str) else {
            continue;
        };
        let Some(version) = tag.strip_prefix(prefix) else {
            continue;
        };
        if !is_valid_version_str(version) || wanted.is_some_and(|w| w != version) {
            continue;
        }
        let Some(assets) = obj.get("assets").and_then(Value::as_array) else {
            return Err(UpdateError::new("GitHub release assets are missing"));
        };
        let matches: Vec<&serde_json::Map<String, Value>> = assets
            .iter()
            .filter_map(Value::as_object)
            .filter(|asset| asset.get("name").and_then(Value::as_str) == Some(expected_asset))
            .collect();
        if matches.len() != 1 {
            return Err(UpdateError::new(format!(
                "Expected one release asset {expected_asset:?}"
            )
            .replace('"', "'")));
        }
        let matched = matches[0];
        let url = https_url_from_value(matched.get("browser_download_url"))?;
        let hash = match matched.get("digest") {
            None | Some(Value::Null) => None,
            Some(Value::String(digest)) => {
                let Some(hex_part) = digest.strip_prefix("sha256:") else {
                    return Err(UpdateError::new("Unsupported GitHub asset digest"));
                };
                Some(sri_from_hex(hex_part, "sha256")?)
            }
            Some(_) => return Err(UpdateError::new("Unsupported GitHub asset digest")),
        };
        let key = version_key(version)?;
        let candidate = Candidate {
            version: version.to_string(),
            url,
            hash,
            build_id: None,
            primary_runtime: None,
        };
        match &best {
            Some((best_key, _)) if &key <= best_key => {}
            _ => best = Some((key, candidate)),
        }
    }

    best.map(|(_, cand)| cand)
        .ok_or_else(|| UpdateError::new("No matching stable GitHub release found"))
}

pub fn apt_candidate(
    text: &str,
    entry: &PackageEntry,
    wanted: Option<&str>,
) -> Result<Candidate, UpdateError> {
    let expected_pkg = entry_str(entry, "package").unwrap_or("");
    let expected_arch = entry_str(entry, "architecture").unwrap_or("");
    let base_raw = https_url_from_value(entry.get("baseUrl"))?;
    let base = format!("{}/", base_raw.trim_end_matches('/'));
    let base_url = Url::parse(&base).map_err(|_| UpdateError::new("Invalid APT baseUrl"))?;

    let mut best: Option<(Vec<u64>, Candidate)> = None;
    for paragraph in stanza_split_regex().split(text.trim()) {
        if paragraph.trim().is_empty() {
            continue;
        }
        let mut fields: BTreeMap<&str, &str> = BTreeMap::new();
        for line in paragraph.lines() {
            if line.is_empty() || line.chars().next().is_some_and(char::is_whitespace) {
                continue;
            }
            let Some((key, value)) = line.split_once(':') else {
                return Err(UpdateError::new("Malformed APT package stanza"));
            };
            if fields.contains_key(key) {
                return Err(UpdateError::new("Malformed APT package stanza"));
            }
            fields.insert(key, value.trim());
        }

        if fields.get("Package").copied() != Some(expected_pkg)
            || fields.get("Architecture").copied() != Some(expected_arch)
        {
            continue;
        }
        let version = fields.get("Version").copied().unwrap_or("");
        let key = version_key(version)?;
        if wanted.is_some_and(|w| w != version) {
            continue;
        }
        let filename = fields.get("Filename").copied().unwrap_or("");
        if filename.is_empty()
            || filename.starts_with('/')
            || filename.split('/').any(|seg| seg == "..")
            || uri_scheme_regex().is_match(filename)
            || filename.contains('\\')
        {
            return Err(UpdateError::new("Invalid APT Filename"));
        }
        let joined = base_url
            .join(filename)
            .map_err(|_| UpdateError::new("Invalid APT Filename"))?;
        let url = https_url(joined.as_str())?.to_string();
        if !url.starts_with(&base) {
            return Err(UpdateError::new("APT Filename escaped the repository"));
        }
        let sha256_hex = fields.get("SHA256").copied().unwrap_or("");
        let hash = sri_from_hex(sha256_hex, "sha256")?;
        let candidate = Candidate {
            version: version.to_string(),
            url,
            hash: Some(hash),
            build_id: None,
            primary_runtime: None,
        };
        match &best {
            Some((best_key, _)) if &key <= best_key => {}
            _ => best = Some((key, candidate)),
        }
    }

    best.map(|(_, cand)| cand)
        .ok_or_else(|| UpdateError::new("No matching APT package found"))
}

pub async fn android_cli_candidate(
    entry: &PackageEntry,
    wanted: Option<&str>,
    fetcher: &dyn UpstreamFetcher,
) -> Result<Candidate, UpdateError> {
    let latest_url = entry_str(entry, "latest").unwrap_or("");
    let base_url = entry_str(entry, "baseUrl").unwrap_or("");
    let binary = fetcher
        .fetch_binary(latest_url, DEFAULT_BINARY_LIMIT)
        .await?;
    let captures = android_version_regex()
        .captures(&binary)
        .ok_or_else(|| UpdateError::new("Android CLI launcher has no embedded version string"))?;
    let embedded = std::str::from_utf8(captures.get(1).expect("capture group 1").as_bytes())
        .map_err(|_| UpdateError::new("Android CLI launcher has invalid version string"))?;
    let version = wanted.unwrap_or(embedded).to_string();
    version_key(&version)?;
    let url = https_url(&format!(
        "{}/{version}/linux_x86_64/android",
        base_url.trim_end_matches('/')
    ))?
    .to_string();
    if url != latest_url {
        let pinned = fetcher.fetch_binary(&url, DEFAULT_BINARY_LIMIT).await?;
        if pinned != binary {
            return Err(UpdateError::new(
                "Android CLI latest and versioned assets differ",
            ));
        }
    }
    let digest = Sha256::digest(&binary);
    let hash = sri_from_hex(&hex::encode(digest), "sha256")?;
    Ok(Candidate {
        version,
        url,
        hash: Some(hash),
        build_id: None,
        primary_runtime: None,
    })
}

fn unquote_yaml_scalar(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

pub fn parse_antigravity_hub_manifest(text: &str) -> Result<(String, String), UpdateError> {
    let mut version: Option<String> = None;
    let mut first_file_url: Option<String> = None;
    let mut in_files = false;

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let is_indented = line.starts_with(' ') || line.starts_with('\t');
        if !is_indented {
            in_files = false;
            if let Some(rest) = trimmed.strip_prefix("version:") {
                let v = unquote_yaml_scalar(rest);
                version_key(v)?;
                version = Some(v.to_string());
            } else if trimmed == "files:" {
                in_files = true;
            }
            continue;
        }
        if in_files && first_file_url.is_none() {
            let item = trimmed.strip_prefix('-').map(str::trim).unwrap_or(trimmed);
            if let Some(rest) = item.strip_prefix("url:") {
                let u = unquote_yaml_scalar(rest);
                https_url(u)?;
                first_file_url = Some(u.to_string());
            }
        }
    }

    let version = version.ok_or_else(|| {
        UpdateError::new("Antigravity Hub YAML manifest missing valid version")
    })?;
    let file_url = first_file_url.ok_or_else(|| {
        UpdateError::new("Antigravity Hub YAML manifest missing files[].url")
    })?;
    let parsed = Url::parse(&file_url)
        .map_err(|_| UpdateError::new("Invalid Antigravity Hub YAML file URL"))?;
    let ver_prefix = format!("{version}-");
    let build_id = parsed
        .path_segments()
        .into_iter()
        .flatten()
        .find_map(|seg| seg.strip_prefix(&ver_prefix))
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| {
            UpdateError::new("Antigravity Hub YAML manifest URL missing numeric buildId")
        })?
        .to_string();
    Ok((version, build_id))
}

async fn resolve_chatgpt_primary_runtime(
    manifest_url: &str,
    fetcher: &dyn UpstreamFetcher,
) -> Result<PrimaryRuntimeCandidate, UpdateError> {
    let body = fetcher.fetch_text(manifest_url).await?;
    let data: Value = serde_json::from_str(&body)?;
    let Some(obj) = data.as_object() else {
        return Err(UpdateError::new(
            "Expected ChatGPT primary runtime manifest object",
        ));
    };
    let version = obj
        .get("bundleVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    version_key(version)?;
    let url = https_url_from_value(obj.get("archiveUrl"))?;
    let format_ok = match obj.get("format").and_then(Value::as_str) {
        Some(fmt) => matches!(fmt.to_ascii_lowercase().as_str(), "tar.xz" | "tar.gz"),
        None => url.ends_with(".tar.xz") || url.ends_with(".tar.gz"),
    };
    if !format_ok {
        return Err(UpdateError::new(
            "Unsupported ChatGPT primary runtime archive format",
        ));
    }
    let sha256_hex = obj
        .get("archiveSha256")
        .and_then(Value::as_str)
        .unwrap_or("");
    let hash = sri_from_hex(sha256_hex, "sha256")?;
    Ok(PrimaryRuntimeCandidate {
        version: version.to_string(),
        url,
        hash: Some(hash),
    })
}

pub async fn resolve_candidate(
    entry: &PackageEntry,
    wanted: Option<&str>,
    fetcher: &dyn UpstreamFetcher,
) -> Result<Candidate, UpdateError> {
    if let Some(w) = wanted {
        version_key(w)?;
    }
    let adapter = entry_str(entry, "adapter").unwrap_or("");
    match adapter {
        "github-release" => {
            let api = entry_str(entry, "api").unwrap_or("");
            let url = if let Some(w) = wanted {
                let prefix = api.rsplit_once("/releases").map(|(p, _)| p).unwrap_or(api);
                let tag_prefix = entry_str(entry, "tagPrefix").unwrap_or("");
                format!("{prefix}/releases/tags/{tag_prefix}{w}")
            } else {
                api.to_string()
            };
            let body = fetcher.fetch_text(&url).await?;
            let data: Value = serde_json::from_str(&body)?;
            github_candidate(&data, entry, wanted)
        }
        "apt" => {
            let index = entry_str(entry, "index").unwrap_or("");
            let body = fetcher.fetch_text(index).await?;
            apt_candidate(&body, entry, wanted)
        }
        "chatgpt-apt" => {
            let index = entry_str(entry, "index").unwrap_or("");
            let pr_manifest = entry_str(entry, "primaryRuntimeManifest").unwrap_or("");
            let (body, pr) = tokio::try_join!(
                fetcher.fetch_text(index),
                resolve_chatgpt_primary_runtime(pr_manifest, fetcher),
            )?;
            let mut candidate = apt_candidate(&body, entry, wanted)?;
            candidate.primary_runtime = Some(pr);
            Ok(candidate)
        }
        "claude-code" => {
            let version = match wanted {
                Some(w) => w.to_string(),
                None => {
                    let latest = entry_str(entry, "latest").unwrap_or("");
                    fetcher.fetch_text(latest).await?.trim().to_string()
                }
            };
            version_key(&version)?;
            let base = entry_str(entry, "baseUrl").unwrap_or("").trim_end_matches('/');
            let url = https_url(&format!("{base}/{version}/linux-x64/claude.zst"))?.to_string();
            let hash = if let Some(manifest_file) = entry_str(entry, "manifestFile") {
                let manifest_url_raw = format!(
                    "{base}/{version}/{}",
                    manifest_file.trim_start_matches('/')
                );
                let manifest_url = https_url(&manifest_url_raw)?;
                let body = fetcher.fetch_text(manifest_url).await?;
                let data: Value = serde_json::from_str(&body)?;
                let plat = data
                    .pointer("/platforms/linux-x64")
                    .and_then(Value::as_object)
                    .ok_or_else(|| UpdateError::new("Claude manifest missing platforms.linux-x64"))?;
                if plat.get("binary").and_then(Value::as_str) != Some("claude.zst") {
                    return Err(UpdateError::new("Claude manifest binary mismatch"));
                }
                let checksum = plat
                    .get("checksum")
                    .and_then(Value::as_str)
                    .ok_or_else(|| UpdateError::new("Claude manifest missing checksum"))?;
                Some(sri_from_hex(checksum, "sha256")?)
            } else {
                None
            };
            Ok(Candidate {
                version,
                url,
                hash,
                build_id: None,
                primary_runtime: None,
            })
        }
        "antigravity" => {
            let manifest_url = entry_str(entry, "manifest").unwrap_or("");
            let body = fetcher.fetch_text(manifest_url).await?;
            let manifest: Value = serde_json::from_str(&body)?;
            let Some(obj) = manifest.as_object() else {
                return Err(UpdateError::new("Expected Antigravity manifest object"));
            };
            let version = obj.get("version").and_then(Value::as_str).unwrap_or("");
            version_key(version)?;
            if wanted.is_some_and(|w| w != version) {
                return Err(UpdateError::new(
                    "Antigravity manifest only supplies its current version",
                ));
            }
            let url = https_url_from_value(obj.get("url"))?;
            let sha512 = obj.get("sha512").and_then(Value::as_str).unwrap_or("");
            let hash = sri_from_hex(sha512, "sha512")?;
            Ok(Candidate {
                version: version.to_string(),
                url,
                hash: Some(hash),
                build_id: None,
                primary_runtime: None,
            })
        }
        "antigravity-hub" => {
            let manifest_url = entry_str(entry, "manifest").unwrap_or("");
            let body = fetcher.fetch_text(manifest_url).await?;
            let (version, build_id) = parse_antigravity_hub_manifest(&body)?;
            if wanted.is_some_and(|w| w != version) {
                return Err(UpdateError::new(
                    "Antigravity Hub manifest only supplies its current version",
                ));
            }
            let base = entry_str(entry, "baseUrl").unwrap_or("").trim_end_matches('/');
            let asset = entry_str(entry, "asset").unwrap_or("").trim_start_matches('/');
            let url = https_url(&format!("{base}/{version}-{build_id}/{asset}"))?.to_string();
            Ok(Candidate {
                version,
                url,
                hash: None,
                build_id: Some(build_id),
                primary_runtime: None,
            })
        }
        "antigravity-cli" => {
            let version = match wanted {
                Some(w) => w.to_string(),
                None => {
                    let latest = entry_str(entry, "latest").unwrap_or("");
                    fetcher.fetch_text(latest).await?.trim().to_string()
                }
            };
            version_key(&version)?;
            let base = entry_str(entry, "baseUrl").unwrap_or("").trim_end_matches('/');
            let platform = entry_str(entry, "platform").unwrap_or("");
            let manifest_url_raw = format!("{base}/{version}/manifest.json");
            let manifest_url = https_url(&manifest_url_raw)?;
            let body = fetcher.fetch_text(manifest_url).await?;
            let manifest: Value = serde_json::from_str(&body)?;
            let plat = manifest
                .get("platforms")
                .and_then(Value::as_object)
                .and_then(|m| m.get(platform))
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    UpdateError::new(format!("Antigravity CLI manifest missing platform {platform}"))
                })?;
            let url = https_url_from_value(plat.get("url"))?;
            let sha512 = plat.get("sha512").and_then(Value::as_str).unwrap_or("");
            let hash = sri_from_hex(sha512, "sha512")?;
            Ok(Candidate {
                version,
                url,
                hash: Some(hash),
                build_id: None,
                primary_runtime: None,
            })
        }
        "android-cli" => android_cli_candidate(entry, wanted, fetcher).await,
        other => Err(UpdateError::new(format!(
            "Unsupported release adapter: {other}"
        ))),
    }
}

pub async fn find_candidates(
    names: &[String],
    config: &UpdateConfig,
    jobs: usize,
    wanted: Option<&str>,
    fetcher: Arc<dyn UpstreamFetcher>,
) -> Result<Vec<(String, Candidate)>, UpdateError> {
    let semaphore = Arc::new(Semaphore::new(jobs.clamp(1, 16)));
    let handles: Vec<_> = names
        .iter()
        .map(|name| {
            let name = name.clone();
            let entry = config
                .packages
                .get(&name)
                .cloned()
                .ok_or_else(|| UpdateError::new(format!("Missing package entry: {name}")));
            let wanted = wanted.map(str::to_string);
            let fetcher = Arc::clone(&fetcher);
            let sem = Arc::clone(&semaphore);
            tokio::spawn(async move {
                let entry = entry?;
                let _permit = sem
                    .acquire_owned()
                    .await
                    .map_err(|_| UpdateError::new("Semaphore closed"))?;
                let res = resolve_candidate(&entry, wanted.as_deref(), fetcher.as_ref()).await;
                Ok::<(String, Result<Candidate, UpdateError>), UpdateError>((name, res))
            })
        })
        .collect();

    let mut ordered = Vec::with_capacity(names.len());
    let mut errors = Vec::new();
    for handle in handles {
        let (name, res) = handle
            .await
            .map_err(|err| UpdateError::new(format!("Candidate worker panicked: {err}")))??;
        match res {
            Ok(candidate) => ordered.push((name, candidate)),
            Err(err) => errors.push(format!("{name}: {err}")),
        }
    }
    if !errors.is_empty() {
        errors.sort();
        return Err(UpdateError::new(errors.join("\n")));
    }
    Ok(ordered)
}
