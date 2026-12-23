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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nonzero_self_rss() {
        let mem = read_self_memory();
        assert!(mem.rss_kib > 0);
        assert!(mem.hwm_kib >= mem.rss_kib);
    }
}
