//! Thread-safe process-local caches for channels, HTML option docs, Nixvim, NVF, nix.dev, and Noogle.

use crate::config::{
    FALLBACK_CHANNELS, darwin_url, home_manager_url, nixdev_search_index, nixos_api,
    nixvim_chunks_base, noogle_api, nvf_options_url,
};
use crate::html::{HtmlOption, NvfOption, parse_html_options_from_str, parse_nvf_options_from_str};
use crate::utils::{
    HttpErr, format_thousands, get_json, get_text, nixos_basic_auth_header, post_json,
};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

const DISCOVERY_RETRY_COOLDOWN: Duration = Duration::from_secs(30);
const ROLLOVER_RECHECK: Duration = Duration::from_secs(300);

#[derive(Default)]
struct ChannelState {
    alias_names: Option<Vec<String>>,
    empty_aliases: HashSet<String>,
    available_channels: Option<BTreeMap<String, String>>,
    resolved_channels: Option<HashMap<String, String>>,
    using_fallback: bool,
    failed_at: Option<Instant>,
    rollover_at: Option<Instant>,
}

pub struct ChannelCache {
    state: Mutex<ChannelState>,
}

impl Default for ChannelCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ChannelCache {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(ChannelState::default()),
        }
    }

    fn alias_re() -> &'static Regex {
        static RE: OnceLock<Regex> = OnceLock::new();
        RE.get_or_init(|| Regex::new(r"^latest-(\d+)-nixos-(unstable|\d+\.\d+)$").unwrap())
    }

    pub fn using_fallback(&self) -> bool {
        self.state.lock().unwrap().using_fallback
    }

    pub fn empty_aliases(&self) -> HashSet<String> {
        self.state.lock().unwrap().empty_aliases.clone()
    }

    pub fn get_available(&self) -> BTreeMap<String, String> {
        let mut guard = self.state.lock().unwrap();
        Self::expire_rollover_locked(&mut guard);
        Self::available_locked(&mut guard)
    }

    pub fn get_resolved(&self) -> HashMap<String, String> {
        let mut guard = self.state.lock().unwrap();
        Self::expire_rollover_locked(&mut guard);
        if let Some(ref resolved) = guard.resolved_channels {
            return resolved.clone();
        }
        let (resolved, used_fallback, cacheable) = Self::resolve_channels_locked(&mut guard);
        guard.using_fallback = used_fallback;
        if !used_fallback && cacheable {
            guard.resolved_channels = Some(resolved.clone());
        }
        resolved
    }

    fn expire_rollover_locked(state: &mut ChannelState) {
        if let Some(t) = state.rollover_at
            && t.elapsed() >= ROLLOVER_RECHECK
        {
            state.rollover_at = None;
            state.alias_names = None;
            state.available_channels = None;
            state.resolved_channels = None;
            state.empty_aliases.clear();
        }
    }

    fn aliases_locked(state: &mut ChannelState) -> Vec<String> {
        if let Some(ref names) = state.alias_names {
            return names.clone();
        }
        if let Some(t) = state.failed_at
            && t.elapsed() < DISCOVERY_RETRY_COOLDOWN
        {
            return Vec::new();
        }
        let aliases = Self::fetch_aliases();
        if !aliases.is_empty() {
            state.alias_names = Some(aliases.clone());
            state.failed_at = None;
        } else {
            state.failed_at = Some(Instant::now());
        }
        aliases
    }

    fn fetch_aliases() -> Vec<String> {
        let auth = nixos_basic_auth_header();
        let url = format!("{}/_cat/aliases?format=json", nixos_api());
        let Ok(Value::Array(entries)) =
            get_json(&url, &[], &[("Authorization", &auth)], Duration::from_secs(10))
        else {
            return Vec::new();
        };
        let re = Self::alias_re();
        entries
            .into_iter()
            .filter_map(|e| e.get("alias").and_then(Value::as_str).map(str::to_string))
            .filter(|alias| re.is_match(alias))
            .collect()
    }

    fn discover_available_locked(
        state: &mut ChannelState,
    ) -> (BTreeMap<String, String>, HashSet<String>, bool) {
        let mut available = BTreeMap::new();
        let mut empty = HashSet::new();
        let aliases = Self::aliases_locked(state);
        let mut complete = !aliases.is_empty();
        let auth = nixos_basic_auth_header();
        let base = nixos_api();
        let payload = json!({ "query": { "match_all": {} } });

        for alias in aliases {
            let url = format!("{base}/{alias}/_count");
            match post_json(&url, &payload, &[("Authorization", &auth)], Duration::from_secs(10)) {
                Ok(val) => {
                    let count = val.get("count").and_then(Value::as_u64).unwrap_or(0);
                    if count > 0 {
                        available.insert(alias, format!("{} documents", format_thousands(count)));
                    } else {
                        empty.insert(alias);
                    }
                }
                Err(_) => {
                    complete = false;
                }
            }
        }
        (available, empty, complete)
    }

    fn available_locked(state: &mut ChannelState) -> BTreeMap<String, String> {
        if let Some(ref avail) = state.available_channels {
            return avail.clone();
        }
        let (counted, empty, complete) = Self::discover_available_locked(state);
        state.empty_aliases = empty.clone();
        state.rollover_at = if empty.is_empty() {
            None
        } else {
            Some(Instant::now())
        };
        if complete {
            state.available_channels = Some(counted.clone());
        }
        counted
    }

    fn resolve_channels_locked(
        state: &mut ChannelState,
    ) -> (HashMap<String, String>, bool, bool) {
        let aliases = Self::aliases_locked(state);
        if aliases.is_empty() {
            let fb: HashMap<String, String> = FALLBACK_CHANNELS
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect();
            return (fb, true, false);
        }

        let _avail = Self::available_locked(state);
        let empty = state.empty_aliases.clone();
        let cacheable = state.available_channels.is_some();

        let re = Self::alias_re();
        let mut by_channel: HashMap<String, Vec<(u64, String)>> = HashMap::new();
        for alias in aliases {
            if empty.contains(&alias) {
                continue;
            }
            if let Some(caps) = re.captures(&alias) {
                let generation: u64 = caps[1].parse().unwrap_or(0);
                let chan = caps[2].to_string();
                by_channel.entry(chan).or_default().push((generation, alias));
            }
        }

        for list in by_channel.values_mut() {
            list.sort_by(|a, b| b.0.cmp(&a.0));
        }

        let mut resolved = HashMap::new();
        if let Some(uns) = by_channel.get("unstable").and_then(|v| v.first()) {
            resolved.insert("unstable".to_string(), uns.1.clone());
        }

        let mut release_versions: Vec<String> = by_channel
            .keys()
            .filter(|k| *k != "unstable")
            .cloned()
            .collect();
        release_versions.sort_by(|a, b| {
            let pa = parse_release_tuple(a);
            let pb = parse_release_tuple(b);
            pb.cmp(&pa)
        });

        for ver in &release_versions {
            if let Some(first) = by_channel.get(ver).and_then(|v| v.first()) {
                resolved.insert(ver.clone(), first.1.clone());
            }
        }
        if let Some(latest_rel) = release_versions.first()
            && let Some(target) = resolved.get(latest_rel).cloned()
        {
            resolved.insert("stable".to_string(), target.clone());
            resolved.insert("beta".to_string(), target);
        }

        if resolved.is_empty() {
            let fb: HashMap<String, String> = FALLBACK_CHANNELS
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect();
            return (fb, true, false);
        }

        (resolved, false, cacheable)
    }
}

fn parse_release_tuple(v: &str) -> (u32, u32) {
    let mut parts = v.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (major, minor)
}

pub struct HtmlOptionsCache {
    url_fn: fn() -> String,
    display_name: &'static str,
    options: Mutex<Option<Vec<HtmlOption>>>,
}

impl HtmlOptionsCache {
    pub const fn new(url_fn: fn() -> String, display_name: &'static str) -> Self {
        Self {
            url_fn,
            display_name,
            options: Mutex::new(None),
        }
    }

    pub fn get_options(&self) -> Result<Vec<HtmlOption>, String> {
        let mut guard = self.options.lock().unwrap();
        if let Some(ref opts) = *guard {
            return Ok(opts.clone());
        }
        let url = (self.url_fn)();
        let html = get_text(&url, &[], &[], Duration::from_secs(30))
            .map_err(|e| format!("Failed to fetch {} options: {e}", self.display_name))?;
        let parsed = parse_html_options_from_str(&html, &url);
        if parsed.is_empty() {
            return Err(format!(
                "Failed to parse {} options: no options found",
                self.display_name
            ));
        }
        *guard = Some(parsed.clone());
        Ok(parsed)
    }
}

pub struct NixvimCache {
    options: Mutex<Option<Vec<Value>>>,
}

impl NixvimCache {
    pub const fn new() -> Self {
        Self {
            options: Mutex::new(None),
        }
    }

    pub fn get_options(&self) -> Result<Vec<Value>, String> {
        let mut guard = self.options.lock().unwrap();
        if let Some(ref opts) = *guard {
            return Ok(opts.clone());
        }
        let base = nixvim_chunks_base();
        let mut all = Vec::new();
        let mut chunk_id = 0usize;
        loop {
            let url = format!("{base}/{chunk_id}.json");
            match get_json(&url, &[], &[], Duration::from_secs(30)) {
                Ok(Value::Array(items)) => all.extend(items),
                Ok(_) => {
                    return Err(format!(
                        "Unexpected Nixvim options payload at {url}: expected JSON list"
                    ));
                }
                Err(HttpErr::Status(404, _)) => {
                    if chunk_id == 0 {
                        return Err(format!(
                            "First Nixvim options chunk returned 404 at {url}; the NuschtOS data layout may have changed."
                        ));
                    }
                    break;
                }
                Err(HttpErr::Timeout) => return Err("Timeout fetching Nixvim options".to_string()),
                Err(e) => return Err(format!("Failed to fetch Nixvim options: {e}")),
            }
            chunk_id += 1;
        }
        *guard = Some(all.clone());
        Ok(all)
    }
}

pub struct NvfCache {
    options: Mutex<Option<Vec<NvfOption>>>,
}

impl NvfCache {
    pub const fn new() -> Self {
        Self {
            options: Mutex::new(None),
        }
    }

    pub fn get_options(&self) -> Result<Vec<NvfOption>, String> {
        let mut guard = self.options.lock().unwrap();
        if let Some(ref opts) = *guard {
            return Ok(opts.clone());
        }
        let url = nvf_options_url();
        let html = get_text(&url, &[], &[], Duration::from_secs(30))
            .map_err(|e| format!("Failed to fetch NVF options: {e}"))?;
        let parsed = parse_nvf_options_from_str(&html, &url);
        if parsed.is_empty() {
            return Err("Failed to parse NVF options: no canonical vim.* options found".to_string());
        }
        *guard = Some(parsed.clone());
        Ok(parsed)
    }
}

pub struct NixDevCache {
    index: Mutex<Option<Value>>,
}

impl NixDevCache {
    pub const fn new() -> Self {
        Self {
            index: Mutex::new(None),
        }
    }

    pub fn get_index(&self) -> Result<Value, String> {
        let mut guard = self.index.lock().unwrap();
        if let Some(ref idx) = *guard {
            return Ok(idx.clone());
        }
        let url = nixdev_search_index();
        let body = get_text(&url, &[], &[], Duration::from_secs(30)).map_err(|e| match e {
            HttpErr::Timeout => "Timeout fetching nix.dev search index".to_string(),
            other => format!("Failed to fetch nix.dev index: {other}"),
        })?;
        let trimmed = body.trim();
        let inner = trimmed
            .strip_prefix("Search.setIndex(")
            .and_then(|s| s.strip_suffix(')'))
            .ok_or_else(|| "Unexpected nix.dev search index format".to_string())?;
        let val: Value = serde_json::from_str(inner)
            .map_err(|e| format!("Failed to parse nix.dev index: {e}"))?;
        *guard = Some(val.clone());
        Ok(val)
    }
}

pub struct NoogleCache {
    data: Mutex<Option<(Vec<Value>, Map<String, Value>)>>,
}

impl NoogleCache {
    pub const fn new() -> Self {
        Self {
            data: Mutex::new(None),
        }
    }

    pub fn get_data(&self) -> Result<(Vec<Value>, Map<String, Value>), String> {
        let mut guard = self.data.lock().unwrap();
        if let Some(ref d) = *guard {
            return Ok(d.clone());
        }
        let url = noogle_api();
        let payload = get_json(&url, &[], &[], Duration::from_secs(60)).map_err(|e| match e {
            HttpErr::Timeout => "Timeout fetching Noogle data".to_string(),
            other => format!("Failed to fetch Noogle data: {other}"),
        })?;
        let data = payload
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let builtins = payload
            .get("builtinTypes")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let result = (data, builtins);
        *guard = Some(result.clone());
        Ok(result)
    }
}

pub static CHANNEL_CACHE: LazyLock<ChannelCache> = LazyLock::new(ChannelCache::new);
pub static HOME_MANAGER_CACHE: HtmlOptionsCache =
    HtmlOptionsCache::new(home_manager_url, "Home Manager");
pub static DARWIN_CACHE: HtmlOptionsCache = HtmlOptionsCache::new(darwin_url, "nix-darwin");
pub static NIXVIM_CACHE: NixvimCache = NixvimCache::new();
pub static NVF_CACHE: NvfCache = NvfCache::new();
pub static NIXDEV_CACHE: NixDevCache = NixDevCache::new();
pub static NOOGLE_CACHE: NoogleCache = NoogleCache::new();
