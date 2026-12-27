// SPDX-License-Identifier: GPL-2.0
// Pure `no_std`, allocation-free, panic-free Rust core for Ringo ZRAM-RS:
// - Branchless 8-way unrolled same-element 4 KiB page detector with fast
//   first-cache-line early reject.
// - Fast 64-sample `popcnt` byte-diversity probe to bypass compression on
//   high-entropy encrypted/random/media pages.
// - BORE-aware tiered stream selector (low-latency LZ4 for interactive direct
//   reclaim vs dense ZSTD for background kswapd / heavy tasks).

pub const DEFAULT_ZRAM_ENABLE: u8 = 1;
pub const DEFAULT_ZRAM_INTERACTIVE_BORE_MAX: u8 = 12;
pub const DEFAULT_ZRAM_ENTROPY_BYPASS: u8 = 1;

/// Threshold of unique byte values (out of 64 strided samples) above which
/// a page is classified as high-entropy/incompressible.
pub const ZRAM_ENTROPY_UNIQUE_THRESHOLD: u32 = 58;

/// Maximum adjacent equal-byte pairs permitted in high-entropy bypass.
pub const ZRAM_ENTROPY_MAX_RUNS: u32 = 1;

/// Number of 64-bit words in a 4 KiB page.
pub const PAGE_U64_WORDS: usize = 512;

/// Number of bytes in a 4 KiB page.
pub const PAGE_BYTES: usize = 4096;

/// Tiered compression decision returned by [`select_zram_tier`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ZramTierDecision {
    /// Use the fast low-latency stream (slot index).
    Fast(u32),
    /// Use the dense high-ratio stream (slot index).
    Dense(u32),
    /// Store raw uncompressed (high-entropy bypass).
    BypassIncompressible,
}

impl ZramTierDecision {
    /// Converts decision to C return value (`-1` = incompressible bypass, else slot index).
    #[inline]
    pub const fn as_c_prio(self) -> i32 {
        match self {
            Self::Fast(idx) | Self::Dense(idx) => idx as i32,
            Self::BypassIncompressible => -1,
        }
    }
}

/// Branchless 8-way unrolled same-element detector for a 4 KiB page.
///
/// Rejects mixed pages on the very first 64-byte cache line (8 words), then
/// checks the remaining 504 words using XOR reduction with zero FPU overhead.
#[inline]
pub fn page_same_filled_u64(words: &[u64; PAGE_U64_WORDS]) -> Option<u64> {
    let val = words[0];

    // Fast reject on first 64-byte cache line.
    let head = (words[1] ^ val)
        | (words[2] ^ val)
        | (words[3] ^ val)
        | (words[4] ^ val)
        | (words[5] ^ val)
        | (words[6] ^ val)
        | (words[7] ^ val);
    if head != 0 {
        return None;
    }

    let mut acc0 = 0u64;
    let mut acc1 = 0u64;
    let mut i = 8usize;
    while i < PAGE_U64_WORDS {
        let d0 = (words[i] ^ val)
            | (words[i + 1] ^ val)
            | (words[i + 2] ^ val)
            | (words[i + 3] ^ val);
        let d1 = (words[i + 4] ^ val)
            | (words[i + 5] ^ val)
            | (words[i + 6] ^ val)
            | (words[i + 7] ^ val);
        acc0 |= d0;
        acc1 |= d1;
        if (acc0 | acc1) != 0 {
            return None;
        }
        i += 8;
    }
    Some(val)
}

/// Fast 64-sample byte-diversity + transition probe using a 256-bit bitmap
/// and hardware `popcnt` (`count_ones()` on x86-64-v3).
#[inline]
pub fn probe_incompressible(bytes: &[u8; PAGE_BYTES]) -> bool {
    let mut seen = [0u64; 4];
    let mut runs = 0u32;
    let mut prev = bytes[0];
    seen[(prev >> 6) as usize] |= 1u64 << (prev & 63);

    // 64 evenly strided samples across 4096 bytes (prime-ish odd step within 64-byte blocks).
    let mut idx = 1usize;
    while idx < 64 {
        let pos = (idx * 63 + (idx >> 2)) & (PAGE_BYTES - 1);
        let b = bytes[pos];
        seen[(b >> 6) as usize] |= 1u64 << (b & 63);
        if b == prev {
            runs += 1;
        }
        prev = b;
        idx += 1;
    }

    let unique =
        seen[0].count_ones() + seen[1].count_ones() + seen[2].count_ones() + seen[3].count_ones();
    unique >= ZRAM_ENTROPY_UNIQUE_THRESHOLD && runs <= ZRAM_ENTROPY_MAX_RUNS
}

/// Selects the optimal zram compression stream (or incompressible bypass) based
/// on task BORE interactivity score, reclaim context (`kswapd` vs direct), and
/// optional fast entropy probe.
#[inline]
pub fn select_zram_tier(
    enabled: bool,
    entropy_bypass: bool,
    interactive_bore_max: u8,
    high_entropy: bool,
    fast_prio: u32,
    dense_prio: u32,
    bore_score: u8,
    is_kthread: bool,
) -> ZramTierDecision {
    if !enabled {
        return ZramTierDecision::Dense(0);
    }
    if entropy_bypass && high_entropy {
        return ZramTierDecision::BypassIncompressible;
    }
    if !is_kthread && bore_score <= interactive_bore_max {
        ZramTierDecision::Fast(fast_prio)
    } else {
        ZramTierDecision::Dense(dense_prio)
    }
}
