// SPDX-License-Identifier: GPL-2.0
//! Ringo POWER-RS — unified in-kernel Rust CPU/GPU interactive power coordinator
//! coupling BORE-RS, NTSYNC-RS, and GPU-RS signals directly into `ringo_teo`
//! cpuidle latency clamping and `amd-pstate` performance floors.

use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use kernel::bindings;
use kernel::prelude::*;

include!("power_core.rs");

const __LOG_PREFIX: &[u8] = b"ringo_power_rs\0";

#[no_mangle]
pub static ringo_power_enable: AtomicU8 = AtomicU8::new(DEFAULT_POWER_ENABLE);

#[no_mangle]
pub static ringo_power_hold_us: AtomicU32 = AtomicU32::new(DEFAULT_POWER_HOLD_US);

#[no_mangle]
pub static ringo_power_cstate_lat_us: AtomicU32 = AtomicU32::new(DEFAULT_POWER_CSTATE_LAT_US);

#[no_mangle]
pub static ringo_power_pstate_boost_pct: AtomicU8 = AtomicU8::new(DEFAULT_POWER_PSTATE_BOOST_PCT);

const PERCPU_SLOTS: usize = 256;

#[repr(align(64))]
struct PerCpuPowerState {
    last_interactive_ns: AtomicU64,
    cstate_clamps: AtomicU64,
    pstate_boosts: AtomicU64,
    interactive_events: AtomicU64,
}

impl PerCpuPowerState {
    const fn new() -> Self {
        Self {
            last_interactive_ns: AtomicU64::new(0),
            cstate_clamps: AtomicU64::new(0),
            pstate_boosts: AtomicU64::new(0),
            interactive_events: AtomicU64::new(0),
        }
    }
}

static PERCPU_POWER: [PerCpuPowerState; PERCPU_SLOTS] =
    [const { PerCpuPowerState::new() }; PERCPU_SLOTS];

static LAST_GPU_INTERACTIVE_NS: AtomicU64 = AtomicU64::new(0);
static GPU_INTERACTIVE_EVENTS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn cpu_slot(cpu: u32) -> &'static PerCpuPowerState {
    &PERCPU_POWER[(cpu as usize) & (PERCPU_SLOTS - 1)]
}

/// Records an interactive CPU event (BORE-RS sleep/wake or `/dev/ntsync`).
///
/// # Safety
///
/// Always safe to call (lock-free relaxed store on CPU-private cache line).
#[export]
pub unsafe extern "C" fn ringo_power_rs_notify_cpu_interactive(cpu: u32, now_ns: u64) {
    let slot = cpu_slot(cpu);
    slot.last_interactive_ns.store(now_ns, Ordering::Relaxed);
    let ev = slot.interactive_events.load(Ordering::Relaxed);
    slot.interactive_events
        .store(ev.wrapping_add(1), Ordering::Relaxed);
}

/// Records an interactive GPU frame event from `ringo_gpu_rs`.
///
/// # Safety
///
/// Always safe to call (lock-free relaxed store).
#[export]
pub unsafe extern "C" fn ringo_power_rs_notify_gpu_interactive(now_ns: u64) {
    LAST_GPU_INTERACTIVE_NS.store(now_ns, Ordering::Relaxed);
    GPU_INTERACTIVE_EVENTS.fetch_add(1, Ordering::Relaxed);
}

/// Clamps cpuidle exit-latency constraint when interactive window is active.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_power_rs_clamp_latency(
    cpu: u32,
    orig_lat_ns: i64,
    now_ns: u64,
) -> i64 {
    let enabled = ringo_power_enable.load(Ordering::Relaxed) != 0;
    if !enabled {
        return orig_lat_ns;
    }
    let slot = cpu_slot(cpu);
    let last_cpu = slot.last_interactive_ns.load(Ordering::Relaxed);
    let last_gpu = LAST_GPU_INTERACTIVE_NS.load(Ordering::Relaxed);
    let hold_us = ringo_power_hold_us.load(Ordering::Relaxed);
    let active = is_interactive_window_active(
        now_ns,
        last_cpu,
        last_gpu,
        hold_us,
        hold_us.saturating_mul(2).max(DEFAULT_POWER_GPU_HOLD_US),
    );
    let (eff, clamped) = calc_effective_cstate_latency_ns(
        orig_lat_ns,
        enabled,
        active,
        ringo_power_cstate_lat_us.load(Ordering::Relaxed),
    );
    if clamped {
        let c = slot.cstate_clamps.load(Ordering::Relaxed);
        slot.cstate_clamps.store(c.wrapping_add(1), Ordering::Relaxed);
    }
    eff
}

/// Applies interactive performance floor boost inside `amd_pstate_adjust_perf()`.
///
/// # Safety
///
/// `min_perf` and `des_perf` must be valid writable `u8` pointers.
#[export]
pub unsafe extern "C" fn ringo_power_rs_adjust_perf(
    cpu: u32,
    min_perf: *mut u8,
    des_perf: *mut u8,
    max_perf: u8,
    min_limit: u8,
    cap_perf: u8,
    now_ns: u64,
) {
    if min_perf.is_null() || des_perf.is_null() {
        return;
    }
    let enabled = ringo_power_enable.load(Ordering::Relaxed) != 0;
    if !enabled {
        return;
    }
    let slot = cpu_slot(cpu);
    let last_cpu = slot.last_interactive_ns.load(Ordering::Relaxed);
    let last_gpu = LAST_GPU_INTERACTIVE_NS.load(Ordering::Relaxed);
    let hold_us = ringo_power_hold_us.load(Ordering::Relaxed);
    let active = is_interactive_window_active(
        now_ns,
        last_cpu,
        last_gpu,
        hold_us,
        hold_us.saturating_mul(2).max(DEFAULT_POWER_GPU_HOLD_US),
    );
    // SAFETY: Caller guarantees non-null writable pointers.
    let (cur_min, cur_des) = unsafe { (*min_perf, *des_perf) };
    let (new_min, new_des, boosted) = calc_pstate_interactive_perf(
        cur_min,
        cur_des,
        max_perf,
        min_limit,
        cap_perf,
        enabled,
        active,
        ringo_power_pstate_boost_pct.load(Ordering::Relaxed),
    );
    if boosted {
        // SAFETY: Caller guarantees non-null writable pointers.
        unsafe {
            *min_perf = new_min;
            *des_perf = new_des;
        }
        slot.pstate_boosts.fetch_add(1, Ordering::Relaxed);
    }
}

/// Snapshots summed per-CPU power telemetry into `out` for `/proc/ringo_power`.
///
/// # Safety
///
/// `out` must be a valid writable pointer to `struct ringo_power_stats`.
#[export]
pub unsafe extern "C" fn ringo_power_rs_get_stats(out: *mut bindings::ringo_power_stats) {
    if out.is_null() {
        return;
    }
    let mut s = bindings::ringo_power_stats {
        cstate_clamps: 0,
        pstate_boosts: 0,
        interactive_events: 0,
        gpu_interactive_events: GPU_INTERACTIVE_EVENTS.load(Ordering::Relaxed),
    };
    for slot in &PERCPU_POWER {
        s.cstate_clamps = s
            .cstate_clamps
            .wrapping_add(slot.cstate_clamps.load(Ordering::Relaxed));
        s.pstate_boosts = s
            .pstate_boosts
            .wrapping_add(slot.pstate_boosts.load(Ordering::Relaxed));
        s.interactive_events = s
            .interactive_events
            .wrapping_add(slot.interactive_events.load(Ordering::Relaxed));
    }
    // SAFETY: `out` is non-null and writable per caller contract.
    unsafe { *out = s };
}
