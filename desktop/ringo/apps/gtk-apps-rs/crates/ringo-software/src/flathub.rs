//! Flathub API v2 curated collections & async disk-cached media fetcher.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use chrono::Utc;
use sha1::{Digest, Sha1};

use crate::model::FlathubCollections;

const COLLECTIONS_TTL_SECS: i64 = 6 * 3600;
const MAX_CONCURRENT_DOWNLOADS: usize = 4;

/// High-quality curated fallback apps (used immediately on first paint & offline).
pub const CURATED_HERO_IDS: &[&str] = &[
    "org.blender.Blender",
    "com.obsproject.Studio",
    "md.obsidian.Obsidian",
    "org.kde.krita",
    "org.gimp.GIMP",
    "org.kde.kdenlive",
];

pub const CURATED_POPULAR_IDS: &[&str] = &[
    "org.blender.Blender",
    "com.obsproject.Studio",
    "org.gimp.GIMP",
    "md.obsidian.Obsidian",
    "org.libreoffice.LibreOffice",
    "org.videolan.VLC",
    "com.discordapp.Discord",
    "com.spotify.Client",
    "org.kde.krita",
    "org.kde.kdenlive",
    "com.vscodium.codium",
    "org.audacityteam.Audacity",
    "org.localsend.localsend_app",
    "org.inkscape.Inkscape",
    "org.mozilla.thunderbird",
    "org.freecad.FreeCAD",
    "com.usebottles.bottles",
    "io.missioncenter.MissionCenter",
];

pub const CURATED_TRENDING_IDS: &[&str] = &[
    "io.missioncenter.MissionCenter",
    "com.github.tchx84.Flatseal",
    "org.localsend.localsend_app",
    "io.gitlab.adhami3310.Impression",
    "net.retrodeck.retrodeck",
    "org.godotengine.Godot",
    "org.darktable.Darktable",
    "fr.handbrake.ghb",
    "org.musescore.MuseScore",
    "com.github.xournalpp.xournalpp",
    "com.github.jeromerobert.pdfarranger",
    "org.remmina.Remmina",
];

pub fn cache_root() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| glib::home_dir().join(".cache"));
    base.join("ringo-software")
}

pub fn media_cache_dir() -> PathBuf {
    cache_root().join("media")
}

pub fn collections_cache_path() -> PathBuf {
    cache_root().join("flathub_collections.json")
}

/// Read cached Flathub collections (or curated fallback if no cache yet).
pub fn load_cached_collections() -> FlathubCollections {
    let path = collections_cache_path();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(parsed) = serde_json::from_str::<FlathubCollections>(&raw) {
            if !parsed.popular.is_empty() || !parsed.trending.is_empty() {
                return parsed;
            }
        }
    }
    fallback_collections()
}

pub fn fallback_collections() -> FlathubCollections {
    FlathubCollections {
        fetched_at: 0,
        app_of_the_day: Some("org.blender.Blender".to_string()),
        trending: CURATED_TRENDING_IDS.iter().map(|s| (*s).to_string()).collect(),
        popular: CURATED_POPULAR_IDS.iter().map(|s| (*s).to_string()).collect(),
        recently_updated: CURATED_HERO_IDS.iter().map(|s| (*s).to_string()).collect(),
        recently_added: CURATED_TRENDING_IDS.iter().map(|s| (*s).to_string()).collect(),
    }
}

pub fn is_collections_fresh(c: &FlathubCollections) -> bool {
    let now = Utc::now().timestamp();
    c.fetched_at > 0 && (now - c.fetched_at) < COLLECTIONS_TTL_SECS
}

/// Fetch live Flathub v2 collections (`trending`, `popular`, `recently-updated`, `recently-added`, `app-of-the-day`).
pub fn fetch_flathub_collections() -> Option<FlathubCollections> {
    let trending = fetch_collection_ids("https://flathub.org/api/v2/collection/trending?page=1&per_page=24");
    let popular = fetch_collection_ids("https://flathub.org/api/v2/collection/popular?page=1&per_page=24");
    let recently_updated = fetch_collection_ids("https://flathub.org/api/v2/collection/recently-updated?page=1&per_page=24");
    let recently_added = fetch_collection_ids("https://flathub.org/api/v2/collection/recently-added?page=1&per_page=18");
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let aotd_url = format!("https://flathub.org/api/v2/app-picks/app-of-the-day/{today}");
    let app_of_the_day = curl_json(&aotd_url)
        .and_then(|v| v.get("app_id").and_then(|s| s.as_str()).map(str::to_string));

    if trending.is_empty() && popular.is_empty() && recently_updated.is_empty() {
        return None;
    }

    let fb = fallback_collections();
    let cols = FlathubCollections {
        fetched_at: Utc::now().timestamp(),
        app_of_the_day: app_of_the_day.or(fb.app_of_the_day),
        trending: if trending.is_empty() { fb.trending } else { trending },
        popular: if popular.is_empty() { fb.popular } else { popular },
        recently_updated: if recently_updated.is_empty() { fb.recently_updated } else { recently_updated },
        recently_added: if recently_added.is_empty() { fb.recently_added } else { recently_added },
    };

    let path = collections_cache_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(&cols) {
        let _ = fs::write(&path, json);
    }
    Some(cols)
}

fn fetch_collection_ids(url: &str) -> Vec<String> {
    let Some(val) = curl_json(url) else {
        return Vec::new();
    };
    let Some(hits) = val.get("hits").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    hits.iter()
        .filter_map(|item| {
            item.get("app_id")
                .or_else(|| item.get("id"))
                .and_then(|s| s.as_str())
                .map(str::to_string)
        })
        .collect()
}

fn curl_json(url: &str) -> Option<serde_json::Value> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "8",
            "--connect-timeout",
            "4",
            "-A",
            "RingoSoftware/1.0",
            url,
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

/// Compute stable cached file path for a remote media URL.
pub fn cached_media_path(url: &str) -> PathBuf {
    let mut hasher = Sha1::new();
    hasher.update(url.as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let ext = url
        .split('?')
        .next()
        .and_then(|p| p.rsplit('.').next())
        .filter(|e| matches!(*e, "png" | "jpg" | "jpeg" | "webp" | "svg"))
        .unwrap_or("img");
    media_cache_dir().join(format!("{hex}.{ext}"))
}

struct DownloadLimiter {
    active: Mutex<(usize, HashSet<String>)>,
    cvar: Condvar,
}

fn limiter() -> &'static Arc<DownloadLimiter> {
    static LIMITER: OnceLock<Arc<DownloadLimiter>> = OnceLock::new();
    LIMITER.get_or_init(|| {
        Arc::new(DownloadLimiter {
            active: Mutex::new((0, HashSet::new())),
            cvar: Condvar::new(),
        })
    })
}

/// Download a remote screenshot/icon URL to the disk cache (returns cached path immediately if present).
pub fn fetch_media_blocking(url: &str) -> Option<PathBuf> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return None;
    }
    let target = cached_media_path(url);
    if target.is_file() && fs::metadata(&target).map(|m| m.len() > 64).unwrap_or(false) {
        return Some(target);
    }

    let lim = limiter();
    {
        let mut guard = lim.active.lock().ok()?;
        while guard.0 >= MAX_CONCURRENT_DOWNLOADS || guard.1.contains(url) {
            // If same URL just finished while waiting, return cached file immediately.
            guard = lim.cvar.wait(guard).ok()?;
            if target.is_file() && fs::metadata(&target).map(|m| m.len() > 64).unwrap_or(false) {
                return Some(target);
            }
        }
        guard.0 += 1;
        guard.1.insert(url.to_string());
    }

    let result = (|| -> Option<PathBuf> {
        let dir = media_cache_dir();
        let _ = fs::create_dir_all(&dir);
        let tmp = dir.join(format!(
            ".tmp-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let status = Command::new("curl")
            .args([
                "-fsSL",
                "--max-time",
                "12",
                "--connect-timeout",
                "5",
                "-A",
                "RingoSoftware/1.0",
                "-o",
            ])
            .arg(&tmp)
            .arg(url)
            .status()
            .ok()?;
        if status.success() && fs::metadata(&tmp).map(|m| m.len() > 64).unwrap_or(false) {
            if fs::rename(&tmp, &target).is_ok() {
                return Some(target);
            }
        }
        let _ = fs::remove_file(&tmp);
        None
    })();

    if let Ok(mut guard) = lim.active.lock() {
        guard.0 = guard.0.saturating_sub(1);
        guard.1.remove(url);
        lim.cvar.notify_all();
    }
    result
}

/// Calculate total disk space used by Ringo Software cache.
pub fn cache_size_bytes() -> u64 {
    fn dir_size(p: &PathBuf) -> u64 {
        let Ok(rd) = fs::read_dir(p) else {
            return 0;
        };
        let mut sum = 0u64;
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                sum += dir_size(&path);
            } else if let Ok(meta) = entry.metadata() {
                sum += meta.len();
            }
        }
        sum
    }
    dir_size(&cache_root())
}

pub fn clear_cache() -> Result<(), String> {
    let dir = cache_root();
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("キャッシュ削除エラー: {e}"))?;
    }
    Ok(())
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
