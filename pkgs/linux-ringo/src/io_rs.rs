// SPDX-License-Identifier: GPL-2.0
//! Ringo BORE-IO — in-kernel Rust NVMe `blk-mq` scheduler policy, `lzcnt`
//! latency histogram bucketing, and per-CPU cache-line-aligned telemetry.

use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use kernel::bindings;
use kernel::prelude::*;

include!("io_core.rs");

const __LOG_PREFIX: &[u8] = b"bore_io_rs\0";

#[no_mangle]
pub static ringo_io_interactive_bore_max: AtomicU8 =
    AtomicU8::new(DEFAULT_IO_INTERACTIVE_BORE_MAX);

#[no_mangle]
pub static ringo_io_iread_target_us: AtomicU32 = AtomicU32::new(DEFAULT_IO_IREAD_TARGET_US);

const PERCPU_SLOTS: usize = 256;

#[repr(align(64))]
struct PerCpuIoStats {
    dispatched: [AtomicU64; BORE_IO_NUM_DOMAINS],
    iread_priority_picks: AtomicU64,
    throttle_adjusts: AtomicU64,
}

impl PerCpuIoStats {
    const fn new() -> Self {
        Self {
            dispatched: [const { AtomicU64::new(0) }; BORE_IO_NUM_DOMAINS],
            iread_priority_picks: AtomicU64::new(0),
            throttle_adjusts: AtomicU64::new(0),
        }
    }
}

static PERCPU_IO_STATS: [PerCpuIoStats; PERCPU_SLOTS] =
    [const { PerCpuIoStats::new() }; PERCPU_SLOTS];

#[inline]
fn cpu_slot() -> &'static PerCpuIoStats {
    let idx = (kernel::cpu::CpuId::current().as_u32() as usize) & (PERCPU_SLOTS - 1);
    &PERCPU_IO_STATS[idx]
}

/// Classifies an I/O request into one of the 5 BORE-IO domains.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_io_rs_classify_domain(
    op_kind: u32,
    is_sync: bool,
    bore_score: u8,
) -> u32 {
    classify_io_domain(
        op_kind,
        is_sync,
        bore_score,
        ringo_io_interactive_bore_max.load(Ordering::Relaxed),
    )
}

/// Maps request latency to histogram bucket `0..=7` via hardware `lzcnt`.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_io_rs_latency_bucket(lat_ns: u64, target_ns: u64) -> u32 {
    latency_bucket_lzcnt(lat_ns, target_ns)
}

/// Computes the new queue token depth for `domain` using Little's Law PD control.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_io_rs_adjust_depth(
    domain: u32,
    cur_depth: u32,
    p99_bucket: u32,
    prev_p99_bucket: u32,
    iread_bad: bool,
) -> u32 {
    calc_adjusted_depth_pd(domain, cur_depth, p99_bucket, prev_p99_bucket, iread_bad)
}

/// Picks the next dispatch domain from `non_empty_mask`.
///
/// # Safety
///
/// `started_new_batch` must be null or a valid writable `bool` pointer.
#[export]
pub unsafe extern "C" fn ringo_io_rs_pick_domain(
    cur_domain: u32,
    batching: u32,
    non_empty_mask: u32,
    started_new_batch: *mut bool,
) -> u32 {
    match pick_dispatch_domain(cur_domain, batching, non_empty_mask) {
        Some((dom, new_batch)) => {
            if !started_new_batch.is_null() {
                // SAFETY: Caller guarantees non-null writable pointer.
                unsafe { *started_new_batch = new_batch };
            }
            dom
        }
        None => BORE_IO_NUM_DOMAINS as u32,
    }
}

/// Returns default max token depth for `domain`.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_io_rs_default_depth(domain: u32) -> u32 {
    if (domain as usize) < BORE_IO_NUM_DOMAINS {
        BORE_IO_MAX_DEPTH[domain as usize]
    } else {
        BORE_IO_MAX_DEPTH[BORE_IO_NUM_DOMAINS - 1]
    }
}

/// Returns dispatch batch size for `domain`.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_io_rs_batch_size(domain: u32) -> u32 {
    if (domain as usize) < BORE_IO_NUM_DOMAINS {
        BORE_IO_BATCH_SIZE[domain as usize]
    } else {
        1
    }
}

/// Returns target latency in nanoseconds for `domain`.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_io_rs_target_ns(domain: u32) -> u64 {
    if domain == DOMAIN_INTERACTIVE_READ {
        u64::from(ringo_io_iread_target_us.load(Ordering::Relaxed)).saturating_mul(1_000)
    } else if (domain as usize) < BORE_IO_NUM_DOMAINS {
        BORE_IO_DEFAULT_TARGET_NS[domain as usize]
    } else {
        0
    }
}

/// Records a dispatch event on the current CPU's cache-line-private slot.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_io_rs_record_dispatch(domain: u32, iread_preempt: bool) {
    let slot = cpu_slot();
    if (domain as usize) < BORE_IO_NUM_DOMAINS {
        slot.dispatched[domain as usize].fetch_add(1, Ordering::Relaxed);
    }
    if iread_preempt {
        slot.iread_priority_picks.fetch_add(1, Ordering::Relaxed);
    }
}

/// Records a token-depth throttle adjustment event.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_io_rs_record_throttle() {
    cpu_slot().throttle_adjusts.fetch_add(1, Ordering::Relaxed);
}

/// Snapshots summed per-CPU telemetry into `out` for `/proc/ringo_io`.
///
/// # Safety
///
/// `out` must be a valid writable pointer to `struct ringo_io_stats`.
#[export]
pub unsafe extern "C" fn ringo_io_rs_get_stats(out: *mut bindings::ringo_io_stats) {
    if out.is_null() {
        return;
    }
    let mut s = bindings::ringo_io_stats {
        dispatched: [0; BORE_IO_NUM_DOMAINS],
        iread_priority_picks: 0,
        throttle_adjusts: 0,
    };
    for slot in &PERCPU_IO_STATS {
        let mut d = 0;
        while d < BORE_IO_NUM_DOMAINS {
            s.dispatched[d] =
                s.dispatched[d].wrapping_add(slot.dispatched[d].load(Ordering::Relaxed));
            d += 1;
        }
        s.iread_priority_picks = s
            .iread_priority_picks
            .wrapping_add(slot.iread_priority_picks.load(Ordering::Relaxed));
        s.throttle_adjusts = s
            .throttle_adjusts
            .wrapping_add(slot.throttle_adjusts.load(Ordering::Relaxed));
    }
    // SAFETY: `out` is non-null and writable per caller contract.
    unsafe { *out = s };
}
