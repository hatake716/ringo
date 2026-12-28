//! Read-only process memory accounting for leak detection and soak tests.

use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessMemory {
    pub rss_kib: u64,
    pub hwm_kib: u64,
    pub vsize_kib: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryStats {
    pub rss_kib: u64,
    pub hwm_kib: u64,
    pub live_windows: u64,
    pub live_surfaces: u64,
    pub fbo_pool_entries: u64,
    pub texture_cache_entries: u64,
    pub live_animations: u64,
}

/// Reads current process RSS, high-water mark, and virtual size from `/proc/self/status`.
pub fn read_self_memory() -> ProcessMemory {
    let mut mem = ProcessMemory::default();
    if let Ok(content) = fs::read_to_string("/proc/self/status") {
        for line in content.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                mem.rss_kib = parse_kib(rest);
            } else if let Some(rest) = line.strip_prefix("VmHWM:") {
                mem.hwm_kib = parse_kib(rest);
            } else if let Some(rest) = line.strip_prefix("VmSize:") {
                mem.vsize_kib = parse_kib(rest);
            }
        }
    }
    mem
}

fn parse_kib(s: &str) -> u64 {
    s.split_whitespace()
        .next()
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(0)
}

/// Filters `libmimalloc` entries from an `LD_PRELOAD` string, preserving any unrelated entries.
/// Returns `None` when the resulting value is empty.
fn strip_mimalloc_from_ld_preload(value: &str) -> Option<String> {
    let is_colon = value.contains(':') && !value.contains(' ');
    let kept: Vec<&str> = value
        .split([':', ' ', '\t'])
        .filter(|tok| !tok.is_empty())
        .filter(|tok| {
            let lower = tok.to_ascii_lowercase();
            !lower.contains("libmimalloc")
        })
        .collect();
    if kept.is_empty() {
        None
    } else if is_colon {
        Some(kept.join(":"))
    } else {
        Some(kept.join(" "))
    }
}

/// Removes `libmimalloc` from `LD_PRELOAD` and clears mimalloc tuning vars after process startup
/// so spawned child processes (GUI apps, Xwayland, `dconf`, `curl`, `wpctl`, etc.) do not inherit
/// the shell's allocator preload.
///
/// Must be called at the very start of `main()` while the process is still single-threaded.
pub fn sanitize_mimalloc_preload_env() {
    #[allow(unused_unsafe)]
    unsafe {
        if let Ok(preload) = std::env::var("LD_PRELOAD") {
            match strip_mimalloc_from_ld_preload(&preload) {
                Some(filtered) => std::env::set_var("LD_PRELOAD", filtered),
                None => std::env::remove_var("LD_PRELOAD"),
            }
        }
        std::env::remove_var("MIMALLOC_PURGE_DELAY");
        std::env::remove_var("MIMALLOC_PURGE_DECOMMITS");
        std::env::remove_var("MIMALLOC_SHOW_ERRORS");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nonzero_self_rss() {
        let mem = read_self_memory();
        assert!(mem.rss_kib > 0);
        assert!(mem.hwm_kib >= mem.rss_kib);
    }

    #[test]
    fn strips_only_mimalloc_from_ld_preload() {
        assert_eq!(
            strip_mimalloc_from_ld_preload("/nix/store/abc-mimalloc/lib/libmimalloc.so"),
            None
        );
        assert_eq!(
            strip_mimalloc_from_ld_preload(
                "/nix/store/abc-mimalloc/lib/libmimalloc.so:/nix/store/xyz/libfoo.so"
            ),
            Some("/nix/store/xyz/libfoo.so".to_string())
        );
        assert_eq!(
            strip_mimalloc_from_ld_preload(
                "/nix/store/xyz/libfoo.so /nix/store/abc-mimalloc/lib/libmimalloc.so.3"
            ),
            Some("/nix/store/xyz/libfoo.so".to_string())
        );
        assert_eq!(
            strip_mimalloc_from_ld_preload(
                "/nix/store/a/libfoo.so:/nix/store/b/libmimalloc.so.3.5:/nix/store/c/libbar.so"
            ),
            Some("/nix/store/a/libfoo.so:/nix/store/c/libbar.so".to_string())
        );
        assert_eq!(strip_mimalloc_from_ld_preload("  :  "), None);
    }
}
