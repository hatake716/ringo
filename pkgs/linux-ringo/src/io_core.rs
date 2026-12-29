// SPDX-License-Identifier: GPL-2.0
// Pure `no_std`, allocation-free, panic-free Rust core for Ringo BORE-IO:
// BORE-aware 5-domain NVMe blk-mq I/O scheduler with `lzcnt` latency
// histogram bucketing and adaptive p99 queue-depth throttling.

pub const BORE_IO_NUM_DOMAINS: usize = 5;
pub const BORE_IO_LATENCY_BUCKETS: usize = 8;

/// Domain IDs matching `enum bore_io_domain` in `ringo_io.h`.
pub const DOMAIN_INTERACTIVE_READ: u32 = 0;
pub const DOMAIN_NORMAL_READ: u32 = 1;
pub const DOMAIN_SYNC_WRITE: u32 = 2;
pub const DOMAIN_ASYNC_WRITE: u32 = 3;
pub const DOMAIN_DISCARD_OTHER: u32 = 4;

/// Operation kind passed from C (`rq_op` normalized).
pub const IO_OP_READ: u32 = 0;
pub const IO_OP_WRITE: u32 = 1;
pub const IO_OP_DISCARD_OR_OTHER: u32 = 2;

pub const DEFAULT_IO_INTERACTIVE_BORE_MAX: u8 = 12;
pub const DEFAULT_IO_IREAD_TARGET_US: u32 = 1_000;

/// Max device-wide token depth per scheduling domain.
pub const BORE_IO_MAX_DEPTH: [u32; BORE_IO_NUM_DOMAINS] = [256, 128, 128, 64, 32];

/// Minimum safe floor per domain (prevents starvation under severe congestion).
pub const BORE_IO_MIN_DEPTH: [u32; BORE_IO_NUM_DOMAINS] = [8, 2, 2, 2, 1];

/// Dispatch batch size per domain.
pub const BORE_IO_BATCH_SIZE: [u32; BORE_IO_NUM_DOMAINS] = [16, 8, 8, 4, 1];

/// Default target latency in nanoseconds per domain.
pub const BORE_IO_DEFAULT_TARGET_NS: [u64; BORE_IO_NUM_DOMAINS] = [
    1_000_000,  // InteractiveRead: 1 ms
    3_000_000,  // NormalRead: 3 ms
    5_000_000,  // SyncWrite: 5 ms
    12_000_000, // AsyncWrite: 12 ms
    0,          // DiscardOther: unmeasured
];

/// Classifies an I/O request into one of the 5 BORE-IO domains.
#[inline]
pub const fn classify_io_domain(
    op_kind: u32,
    is_sync: bool,
    bore_score: u8,
    interactive_max: u8,
) -> u32 {
    match op_kind {
        IO_OP_READ => {
            if is_sync && bore_score <= interactive_max {
                DOMAIN_INTERACTIVE_READ
            } else {
                DOMAIN_NORMAL_READ
            }
        }
        IO_OP_WRITE => {
            if is_sync {
                DOMAIN_SYNC_WRITE
            } else {
                DOMAIN_ASYNC_WRITE
            }
        }
        _ => DOMAIN_DISCARD_OTHER,
    }
}

/// Computes an O(1), division-free latency histogram bucket (`0..=7`) using
/// exact power-of-two target multiples (eliminating MSB aliasing on arbitrary `target_ns`).
///
/// Buckets `0..=3` are `<= target_ns` ("good"); buckets `4..=7` represent
/// `<= 2x`, `<= 4x`, `<= 8x`, and `> 8x` target latency.
#[inline]
pub const fn latency_bucket_lzcnt(lat_ns: u64, target_ns: u64) -> u32 {
    if lat_ns == 0 || target_ns == 0 {
        return 0;
    }
    if lat_ns <= (target_ns >> 2) {
        0
    } else if lat_ns <= (target_ns >> 1) {
        1
    } else if lat_ns <= target_ns.saturating_sub(target_ns >> 2) {
        2
    } else if lat_ns <= target_ns {
        3
    } else if lat_ns <= target_ns.saturating_mul(2) {
        4
    } else if lat_ns <= target_ns.saturating_mul(4) {
        5
    } else if lat_ns <= target_ns.saturating_mul(8) {
        6
    } else {
        7
    }
}

/// Computes the p99 bucket from an 8-bucket histogram (or `None` if empty).
#[inline]
pub fn calc_p99_bucket(buckets: &[u32; BORE_IO_LATENCY_BUCKETS]) -> Option<u32> {
    let mut total = 0u64;
    let mut i = 0;
    while i < BORE_IO_LATENCY_BUCKETS {
        total += u64::from(buckets[i]);
        i += 1;
    }
    if total == 0 {
        return None;
    }
    let threshold = (total * 99).div_ceil(100);
    let mut running = 0u64;
    let mut b = 0;
    while b < BORE_IO_LATENCY_BUCKETS {
        running += u64::from(buckets[b]);
        if running >= threshold {
            return Some(b as u32);
        }
        b += 1;
    }
    Some((BORE_IO_LATENCY_BUCKETS - 1) as u32)
}

/// Adjusts a domain's queue token depth based on its own p99 bucket and
/// whether `InteractiveRead` is currently missing its latency target.
#[inline]
pub const fn calc_adjusted_depth(
    domain: u32,
    cur_depth: u32,
    p99_bucket: u32,
    iread_bad: bool,
) -> u32 {
    calc_adjusted_depth_pd(domain, cur_depth, p99_bucket, p99_bucket, iread_bad)
}

/// v3 Little's Law proportional-derivative (PD) queue-depth controller.
///
/// Uses `prev_p99_bucket` as the derivative term to eliminate limit-cycle
/// oscillation: holds depth steady when latency is trending worse (`p99 == 3 &&
/// p99 > prev_p99`), and scales backoff proportionally to overshoot severity.
#[inline]
pub const fn calc_adjusted_depth_pd(
    domain: u32,
    cur_depth: u32,
    p99_bucket: u32,
    prev_p99_bucket: u32,
    iread_bad: bool,
) -> u32 {
    let idx = if (domain as usize) < BORE_IO_NUM_DOMAINS {
        domain as usize
    } else {
        BORE_IO_NUM_DOMAINS - 1
    };
    let min_d = BORE_IO_MIN_DEPTH[idx];
    let max_d = BORE_IO_MAX_DEPTH[idx];
    let trending_worse = p99_bucket > prev_p99_bucket;

    let mut next = cur_depth;
    if domain == DOMAIN_INTERACTIVE_READ {
        // Keep InteractiveRead wide open so foreground reads never self-throttle.
        next = if p99_bucket >= 4 {
            max_d
        } else {
            cur_depth.saturating_add(max_d >> 3)
        };
    } else if iread_bad {
        // Aggressively shed background/normal depth to protect interactive p99.
        next = match domain {
            DOMAIN_ASYNC_WRITE | DOMAIN_DISCARD_OTHER => cur_depth >> 1,
            _ => cur_depth.saturating_sub(cur_depth >> 2),
        };
    } else if p99_bucket >= 4 {
        // Proportional backoff scaled by overshoot severity (4 -> 1/8, 5 -> 1/4, 6+ -> 1/2).
        let shift = if p99_bucket >= 6 {
            1
        } else if p99_bucket == 5 {
            2
        } else {
            3
        };
        let cut = cur_depth >> shift;
        next = cur_depth.saturating_sub(if cut == 0 { 1 } else { cut });
    } else if p99_bucket == 3 && trending_worse {
        // Derivative damping: hold depth flat instead of growing into congestion.
        next = cur_depth;
    } else if p99_bucket <= 2 {
        // Healthy latency: recover depth gradually (slower if rising toward target).
        let raw_step = max_d >> 4;
        let step = if trending_worse {
            let half = raw_step >> 1;
            if half == 0 { 1 } else { half }
        } else {
            raw_step
        };
        next = cur_depth.saturating_add(if step == 0 { 1 } else { step });
    }

    if next < min_d {
        min_d
    } else if next > max_d {
        max_d
    } else {
        next
    }
}

/// Selects the next domain to dispatch from `non_empty_mask` (bit `d` set if
/// domain `d` has pending requests).
///
/// Prioritizes `InteractiveRead` immediately whenever pending, while honoring
/// batch limits to guarantee bounded starvation-free progress for other domains.
#[inline]
pub const fn pick_dispatch_domain(
    cur_domain: u32,
    batching: u32,
    non_empty_mask: u32,
) -> Option<(u32, bool)> {
    if non_empty_mask == 0 {
        return None;
    }

    let cur = if (cur_domain as usize) < BORE_IO_NUM_DOMAINS {
        cur_domain
    } else {
        0
    };

    // Keep draining current batch if still entitled and non-empty.
    if (non_empty_mask & (1u32 << cur)) != 0 && batching < BORE_IO_BATCH_SIZE[cur as usize] {
        return Some((cur, false));
    }

    // Immediate priority for InteractiveRead unless we just finished an InteractiveRead batch
    // and another domain is waiting (prevents total starvation).
    if (non_empty_mask & (1u32 << DOMAIN_INTERACTIVE_READ)) != 0
        && (cur != DOMAIN_INTERACTIVE_READ || non_empty_mask == (1u32 << DOMAIN_INTERACTIVE_READ))
    {
        return Some((DOMAIN_INTERACTIVE_READ, true));
    }

    // Round-robin scan starting after `cur`.
    let mut step = 1u32;
    while step <= BORE_IO_NUM_DOMAINS as u32 {
        let cand = (cur + step) % (BORE_IO_NUM_DOMAINS as u32);
        if (non_empty_mask & (1u32 << cand)) != 0 {
            return Some((cand, true));
        }
        step += 1;
    }

    None
}
