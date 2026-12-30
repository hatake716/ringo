// SPDX-License-Identifier: GPL-2.0
//! Ringo NET-RS — in-kernel pure Rust BORE-FQ packet band classifier and
//! cache-line-aligned per-CPU telemetry.

use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use kernel::bindings;
use kernel::prelude::*;

include!("net_core.rs");

const __LOG_PREFIX: &[u8] = b"ringo_net_rs\0";

#[no_mangle]
pub static ringo_net_bore_fq: AtomicU8 = AtomicU8::new(DEFAULT_NET_BORE_FQ);

#[no_mangle]
pub static ringo_net_interactive_bore_max: AtomicU8 =
    AtomicU8::new(DEFAULT_NET_INTERACTIVE_BORE_MAX);

#[no_mangle]
pub static ringo_net_small_pkt_bytes: AtomicU32 = AtomicU32::new(DEFAULT_NET_SMALL_PKT_BYTES);

const PERCPU_SLOTS: usize = 256;
const FLOW_AVG_SLOTS: usize = 16;

#[repr(align(64))]
struct PerCpuNetStats {
    band_counts: [AtomicU64; 3],
    interactive_promotions: AtomicU64,
    bulk_demotions: AtomicU64,
    flow_avg: [AtomicU32; FLOW_AVG_SLOTS],
}

impl PerCpuNetStats {
    const fn new() -> Self {
        Self {
            band_counts: [const { AtomicU64::new(0) }; 3],
            interactive_promotions: AtomicU64::new(0),
            bulk_demotions: AtomicU64::new(0),
            flow_avg: [const { AtomicU32::new(0) }; FLOW_AVG_SLOTS],
        }
    }
}

static PERCPU_NET_STATS: [PerCpuNetStats; PERCPU_SLOTS] =
    [const { PerCpuNetStats::new() }; PERCPU_SLOTS];

#[inline]
fn cpu_slot() -> &'static PerCpuNetStats {
    let idx = (kernel::cpu::CpuId::current().as_u32() as usize) & (PERCPU_SLOTS - 1);
    &PERCPU_NET_STATS[idx]
}

/// Classifies an outgoing packet into `sch_fq` band `0..=2`.
///
/// # Safety
///
/// Always safe to call (pure arithmetic + CPU-private relaxed counters).
#[export]
pub unsafe extern "C" fn ringo_net_rs_classify_band(
    base_band: u8,
    skb_len: u32,
    flow_hash: u32,
    is_udp: bool,
    is_tcp: bool,
    dscp: u8,
    bore_score: u8,
    in_task: bool,
) -> u8 {
    let cfg = NetClassifierConfig {
        enabled: ringo_net_bore_fq.load(Ordering::Relaxed) != 0,
        interactive_bore_max: ringo_net_interactive_bore_max.load(Ordering::Relaxed),
        heavy_bore_min: DEFAULT_NET_HEAVY_BORE_MIN,
        small_pkt_bytes: ringo_net_small_pkt_bytes.load(Ordering::Relaxed),
    };
    let slot = cpu_slot();
    let fidx = (flow_hash as usize) & (FLOW_AVG_SLOTS - 1);
    let prev_avg = slot.flow_avg[fidx].load(Ordering::Relaxed);
    let next_avg = if flow_hash == 0 {
        0
    } else if prev_avg == 0 {
        skb_len
    } else {
        ((prev_avg as u64 * 3 + skb_len as u64 + 2) >> 2) as u32
    };
    if flow_hash != 0 {
        slot.flow_avg[fidx].store(next_avg, Ordering::Relaxed);
    }

    let band = classify_fq_band_flow(
        base_band, skb_len, prev_avg, is_udp, is_tcp, dscp, bore_score, in_task, &cfg,
    );
    let idx = usize::from(band.min(2));
    let cur = slot.band_counts[idx].load(Ordering::Relaxed);
    slot.band_counts[idx].store(cur.wrapping_add(1), Ordering::Relaxed);
    if band == 0 && base_band != 0 {
        let p = slot.interactive_promotions.load(Ordering::Relaxed);
        slot.interactive_promotions
            .store(p.wrapping_add(1), Ordering::Relaxed);
    } else if band == 2 && base_band != 2 {
        let d = slot.bulk_demotions.load(Ordering::Relaxed);
        slot.bulk_demotions
            .store(d.wrapping_add(1), Ordering::Relaxed);
    }
    band
}

/// Snapshots summed per-CPU telemetry into `out` for `/proc/ringo_net`.
///
/// # Safety
///
/// `out` must be a valid writable pointer to `struct ringo_net_stats`.
#[export]
pub unsafe extern "C" fn ringo_net_rs_get_stats(out: *mut bindings::ringo_net_stats) {
    if out.is_null() {
        return;
    }
    let mut s = bindings::ringo_net_stats {
        band_counts: [0; 3],
        interactive_promotions: 0,
        bulk_demotions: 0,
    };
    for slot in &PERCPU_NET_STATS {
        let mut b = 0;
        while b < 3 {
            s.band_counts[b] =
                s.band_counts[b].wrapping_add(slot.band_counts[b].load(Ordering::Relaxed));
            b += 1;
        }
        s.interactive_promotions = s
            .interactive_promotions
            .wrapping_add(slot.interactive_promotions.load(Ordering::Relaxed));
        s.bulk_demotions = s
            .bulk_demotions
            .wrapping_add(slot.bulk_demotions.load(Ordering::Relaxed));
    }
    // SAFETY: `out` is non-null and writable per caller contract.
    unsafe { *out = s };
}
