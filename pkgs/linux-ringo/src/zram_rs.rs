// SPDX-License-Identifier: GPL-2.0
//! Ringo ZRAM-RS — in-kernel Rust tiered compression policy, fast same-element
//! page detector, and entropy bypass for Linux 7.4 zram.

use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use kernel::bindings;
use kernel::prelude::*;

include!("zram_core.rs");

const __LOG_PREFIX: &[u8] = b"ringo_zram_rs\0";

#[no_mangle]
pub static ringo_zram_enable: AtomicU8 = AtomicU8::new(DEFAULT_ZRAM_ENABLE);

#[no_mangle]
pub static ringo_zram_interactive_bore_max: AtomicU8 =
    AtomicU8::new(DEFAULT_ZRAM_INTERACTIVE_BORE_MAX);

#[no_mangle]
pub static ringo_zram_entropy_bypass: AtomicU8 = AtomicU8::new(DEFAULT_ZRAM_ENTROPY_BYPASS);

const PERCPU_SLOTS: usize = 256;

#[repr(align(64))]
struct PerCpuZramStats {
    same_filled_hits: AtomicU64,
    fast_tier_writes: AtomicU64,
    dense_tier_writes: AtomicU64,
    entropy_bypasses: AtomicU64,
    fallback_primary: AtomicU64,
}

impl PerCpuZramStats {
    const fn new() -> Self {
        Self {
            same_filled_hits: AtomicU64::new(0),
            fast_tier_writes: AtomicU64::new(0),
            dense_tier_writes: AtomicU64::new(0),
            entropy_bypasses: AtomicU64::new(0),
            fallback_primary: AtomicU64::new(0),
        }
    }
}

static PERCPU_STATS: [PerCpuZramStats; PERCPU_SLOTS] =
    [const { PerCpuZramStats::new() }; PERCPU_SLOTS];

#[inline]
fn cpu_slot() -> &'static PerCpuZramStats {
    let idx = (kernel::cpu::CpuId::current().as_u32() as usize) & (PERCPU_SLOTS - 1);
    &PERCPU_STATS[idx]
}

/// Detects whether a 4 KiB page consists of a single repeated 64-bit value.
///
/// # Safety
///
/// `words` must point to an aligned 4 KiB readable page (`512` `u64` words),
/// and `element_out` must be a valid writable `u64` pointer.
#[export]
pub unsafe extern "C" fn ringo_zram_rs_page_same_filled(
    words: *const u64,
    element_out: *mut u64,
) -> bool {
    if words.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees `words` points to a readable 4 KiB page.
    let page = unsafe { &*words.cast::<[u64; PAGE_U64_WORDS]>() };
    if let Some(elem) = page_same_filled_u64(page) {
        if !element_out.is_null() {
            // SAFETY: `element_out` is non-null and writable per caller contract.
            unsafe { *element_out = elem };
        }
        cpu_slot().same_filled_hits.fetch_add(1, Ordering::Relaxed);
        true
    } else {
        false
    }
}

/// Selects the compression stream slot (`>= 0`) or incompressible bypass (`-1`).
///
/// # Safety
///
/// `page_bytes` must point to a readable 4 KiB page (or null to skip entropy probe).
#[export]
pub unsafe extern "C" fn ringo_zram_rs_choose_comp_prio(
    page_bytes: *const u8,
    primary_is_fast: bool,
    fast_prio: u32,
    dense_prio: u32,
    bore_score: u8,
    is_kthread: bool,
) -> i32 {
    let enabled = ringo_zram_enable.load(Ordering::Relaxed) != 0;
    if !enabled {
        cpu_slot().fallback_primary.fetch_add(1, Ordering::Relaxed);
        return 0;
    }

    let entropy_on = ringo_zram_entropy_bypass.load(Ordering::Relaxed) != 0;
    let high_entropy = if entropy_on && !page_bytes.is_null() {
        // SAFETY: Caller guarantees `page_bytes` points to a readable 4 KiB page.
        let bytes = unsafe { &*page_bytes.cast::<[u8; PAGE_BYTES]>() };
        probe_incompressible(bytes)
    } else {
        false
    };

    let eff_fast = if primary_is_fast { 0 } else { fast_prio };
    let eff_dense = if !primary_is_fast { 0 } else { dense_prio };
    let decision = select_zram_tier(
        enabled,
        entropy_on,
        ringo_zram_interactive_bore_max.load(Ordering::Relaxed),
        high_entropy,
        eff_fast,
        eff_dense,
        bore_score,
        is_kthread,
    );

    let slot = cpu_slot();
    match decision {
        ZramTierDecision::Fast(_) => {
            slot.fast_tier_writes.fetch_add(1, Ordering::Relaxed);
        }
        ZramTierDecision::Dense(_) => {
            slot.dense_tier_writes.fetch_add(1, Ordering::Relaxed);
        }
        ZramTierDecision::BypassIncompressible => {
            slot.entropy_bypasses.fetch_add(1, Ordering::Relaxed);
        }
    }
    decision.as_c_prio()
}

/// Copies summed per-CPU telemetry into `out` for `/proc/ringo_zram`.
///
/// # Safety
///
/// `out` must be a valid writable pointer to `struct ringo_zram_stats`.
#[export]
pub unsafe extern "C" fn ringo_zram_rs_get_stats(out: *mut bindings::ringo_zram_stats) {
    if out.is_null() {
        return;
    }
    let mut s = bindings::ringo_zram_stats {
        same_filled_hits: 0,
        fast_tier_writes: 0,
        dense_tier_writes: 0,
        entropy_bypasses: 0,
        fallback_primary: 0,
    };
    for slot in &PERCPU_STATS {
        s.same_filled_hits = s
            .same_filled_hits
            .wrapping_add(slot.same_filled_hits.load(Ordering::Relaxed));
        s.fast_tier_writes = s
            .fast_tier_writes
            .wrapping_add(slot.fast_tier_writes.load(Ordering::Relaxed));
        s.dense_tier_writes = s
            .dense_tier_writes
            .wrapping_add(slot.dense_tier_writes.load(Ordering::Relaxed));
        s.entropy_bypasses = s
            .entropy_bypasses
            .wrapping_add(slot.entropy_bypasses.load(Ordering::Relaxed));
        s.fallback_primary = s
            .fallback_primary
            .wrapping_add(slot.fallback_primary.load(Ordering::Relaxed));
    }
    // SAFETY: `out` is non-null and writable per caller contract.
    unsafe { *out = s };
}
