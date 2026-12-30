use std::collections::BTreeMap;
use std::fmt;
use std::sync::OnceLock;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

pub const ADAPTERS: &[&str] = &[
    "github-release",
    "claude-code",
    "antigravity",
    "antigravity-hub",
    "antigravity-cli",
    "apt",
    "chatgpt-apt",
    "android-cli",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateError {
    pub message: String,
    pub detail: Option<String>,
}

impl UpdateError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(message: impl Into<String>, detail: impl Into<String>) -> Self {
        let d = detail.into();
        let trimmed = d.trim();
        Self {
            message: message.into(),
            detail: if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            },
        }
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UpdateError {}

impl From<std::io::Error> for UpdateError {
    fn from(err: std::io::Error) -> Self {
        Self::new(err.to_string())
    }
}

impl From<serde_json::Error> for UpdateError {
    fn from(err: serde_json::Error) -> Self {
        Self::new(err.to_string())
    }
}

fn name_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[a-z0-9][a-z0-9-]*\z").expect("valid name regex"))
}

fn version_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[0-9]+(?:\.[0-9]+)*\z").expect("valid version regex"))
}

fn tag_asset_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[A-Za-z0-9_.-]+\z").expect("valid tag/asset regex"))
}

pub fn is_valid_name(value: &str) -> bool {
    name_regex().is_match(value)
}

pub fn is_valid_version_str(value: &str) -> bool {
    version_regex().is_match(value)
}

pub fn is_valid_tag_or_asset(value: &str) -> bool {
    tag_asset_regex().is_match(value)
}

pub fn is_valid_asset_relpath(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('/')
        && !value.contains('\\')
        && !value.contains(':')
        && !value.chars().any(char::is_whitespace)
        && value.split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

pub fn https_url(value: &str) -> Result<&str, UpdateError> {
    if value.chars().any(char::is_whitespace) {
        return Err(UpdateError::new(format!(
            "Expected an HTTPS URL without credentials: {value:?}"
        )));
    }
    let parsed = Url::parse(value).map_err(|_| {
        UpdateError::new(format!(
            "Expected an HTTPS URL without credentials: {value:?}"
        ))
    })?;
    // Url::parse also accepts browser shortcuts such as "https:example.com".
    // Store a complete HTTPS URL so Nix and the HTTP client interpret it alike.
    let authority = value
        .split_once("://")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
        .unwrap_or_default();
    if parsed.scheme() != "https"
        || authority.is_empty()
        || authority.contains(['@', '\\'])
        || parsed.host_str().is_none_or(str::is_empty)
        || parsed.fragment().is_some()
    {
        return Err(UpdateError::new(format!(
            "Expected an HTTPS URL without credentials: {value:?}"
        )));
    }
    Ok(value)
}

pub fn https_url_from_value(value: Option<&Value>) -> Result<String, UpdateError> {
    let Some(s) = value.and_then(Value::as_str) else {
        return Err(UpdateError::new("URL must be a string"));
    };
    https_url(s).map(str::to_string)
}

pub fn version_key(value: &str) -> Result<Vec<u64>, UpdateError> {
    if !is_valid_version_str(value) {
        return Err(UpdateError::new(format!(
            "Unsupported stable version: {value:?}"
        )));
    }
    let mut parts = Vec::new();
    for part in value.split('.') {
        let num = part.parse::<u64>().map_err(|_| {
            UpdateError::new(format!("Unsupported stable version: {value:?}"))
        })?;
        parts.push(num);
    }
    while parts.len() > 1 && parts.last() == Some(&0) {
        parts.pop();
    }
    Ok(parts)
}

pub fn sri_from_hex(value: &str, algorithm: &str) -> Result<String, UpdateError> {
    let size = match algorithm {
        "sha256" => 64,
        "sha512" => 128,
        _ => return Err(UpdateError::new(format!("Unsupported digest algorithm: {algorithm}"))),
    };
    if value.len() != size || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UpdateError::new(format!("Invalid {algorithm} checksum")));
    }
    let bytes = hex::decode(value)
        .map_err(|_| UpdateError::new(format!("Invalid {algorithm} checksum")))?;
    Ok(format!("{algorithm}-{}", STANDARD.encode(bytes)))
}

pub fn decode_sri(value: &str) -> Result<(&str, Vec<u8>), UpdateError> {
    let Some((algorithm, encoded)) = value.split_once('-') else {
        return Err(UpdateError::new(format!("Invalid SRI hash: {value:?}")));
    };
    let expected_len = match algorithm {
        "sha256" => 32,
        "sha512" => 64,
        _ => return Err(UpdateError::new(format!("Invalid SRI hash: {value:?}"))),
    };
    let raw = STANDARD
        .decode(encoded.as_bytes())
        .map_err(|_| UpdateError::new(format!("Invalid SRI hash: {value:?}")))?;
    if raw.len() != expected_len {
        return Err(UpdateError::new(format!("Invalid SRI hash: {value:?}")));
    }
    Ok((algorithm, raw))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrimaryRuntimeCandidate {
    pub version: String,
    pub url: String,
    pub hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub version: String,
    pub url: String,
    pub hash: Option<String>,
    pub build_id: Option<String>,
    pub primary_runtime: Option<PrimaryRuntimeCandidate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceStatus {
    Current,
    Older,
    Update,
}

impl SourceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceStatus::Current => "current",
            SourceStatus::Older => "older",
            SourceStatus::Update => "update",
        }
    }
}

/// Canonical alphabetical field order matches Python `json.dumps(..., sort_keys=True)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrimaryRuntimeLock {
    pub hash: String,
    pub url: String,
    pub version: String,
}

/// Canonical alphabetical field order matches Python `json.dumps(..., sort_keys=True)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLock {
    #[serde(rename = "buildId", skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
    pub hash: String,
    #[serde(rename = "primaryRuntime", skip_serializing_if = "Option::is_none")]
    pub primary_runtime: Option<PrimaryRuntimeLock>,
    pub url: String,
    pub version: String,
}

pub type PackageEntry = serde_json::Map<String, Value>;

#[derive(Debug, Clone)]
pub struct UpdateConfig {
    pub excluded_recipes: serde_json::Map<String, Value>,
    pub packages: BTreeMap<String, PackageEntry>,
}

pub fn entry_str<'a>(entry: &'a PackageEntry, key: &str) -> Option<&'a str> {
    entry.get(key).and_then(Value::as_str)
}
