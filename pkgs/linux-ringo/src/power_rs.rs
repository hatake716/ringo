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
    intel_pstate_boosts: AtomicU64,
    intel_igpu_tdp_balances: AtomicU64,
    interactive_events: AtomicU64,
}

impl PerCpuPowerState {
    const fn new() -> Self {
        Self {
            last_interactive_ns: AtomicU64::new(0),
            cstate_clamps: AtomicU64::new(0),
            pstate_boosts: AtomicU64::new(0),
            intel_pstate_boosts: AtomicU64::new(0),
            intel_igpu_tdp_balances: AtomicU64::new(0),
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

/// Clamps cpuidle exit-latency constraint using multi-stage exponential EDP decay.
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
    let tier = calc_interactive_decay_tier(
        now_ns,
        last_cpu,
        last_gpu,
        hold_us,
        hold_us.saturating_mul(2).max(DEFAULT_POWER_GPU_HOLD_US),
    );
    let (eff, clamped) = calc_effective_cstate_latency_tiered_ns(
        orig_lat_ns,
        enabled,
        tier,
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

/// Applies interactive performance floor boost inside `intel_cpufreq_adjust_perf()`
/// with Pareto TDP balancing when an Intel integrated GPU is actively rendering.
///
/// # Safety
///
/// `min_pstate` and `target_pstate` must be valid writable `i32` pointers.
#[export]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn ringo_power_rs_adjust_intel_perf(
    cpu: u32,
    min_pstate: *mut i32,
    target_pstate: *mut i32,
    max_pstate: i32,
    min_limit: i32,
    guaranteed_pstate: i32,
    cap_pstate: i32,
    has_intel_igpu: bool,
    now_ns: u64,
) {
    if min_pstate.is_null() || target_pstate.is_null() {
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
    let gpu_hold_us = hold_us.saturating_mul(2).max(DEFAULT_POWER_GPU_HOLD_US);
    let cpu_tier = single_decay_tier(now_ns, last_cpu, hold_us);
    let gpu_tier = single_decay_tier(now_ns, last_gpu, gpu_hold_us);
    // SAFETY: Caller guarantees non-null writable pointers.
    let (cur_min, cur_tgt) = unsafe { (*min_pstate, *target_pstate) };
    let (new_min, new_tgt, tdp_balanced) = calc_intel_pstate_perf(
        cur_min,
        cur_tgt,
        max_pstate,
        min_limit,
        guaranteed_pstate,
        cap_pstate,
        enabled,
        cpu_tier,
        gpu_tier,
        has_intel_igpu,
        ringo_power_pstate_boost_pct.load(Ordering::Relaxed),
    );
    if new_min != cur_min || new_tgt != cur_tgt {
        // SAFETY: Caller guarantees non-null writable pointers.
        unsafe {
            *min_pstate = new_min;
            *target_pstate = new_tgt;
        }
        slot.intel_pstate_boosts.fetch_add(1, Ordering::Relaxed);
        if tdp_balanced {
            slot.intel_igpu_tdp_balances.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Decides whether Intel HWP dynamic boost should step up on this CPU.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_power_rs_intel_hwp_should_boost(
    cpu: u32,
    has_intel_igpu: bool,
    now_ns: u64,
) -> bool {
    let enabled = ringo_power_enable.load(Ordering::Relaxed) != 0;
    if !enabled {
        return false;
    }
    let slot = cpu_slot(cpu);
    let last_cpu = slot.last_interactive_ns.load(Ordering::Relaxed);
    let last_gpu = LAST_GPU_INTERACTIVE_NS.load(Ordering::Relaxed);
    let hold_us = ringo_power_hold_us.load(Ordering::Relaxed);
    let gpu_hold_us = hold_us.saturating_mul(2).max(DEFAULT_POWER_GPU_HOLD_US);
    let cpu_tier = single_decay_tier(now_ns, last_cpu, hold_us);
    let gpu_tier = single_decay_tier(now_ns, last_gpu, gpu_hold_us);
    should_intel_hwp_dynamic_boost(enabled, cpu_tier, gpu_tier, has_intel_igpu)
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
        intel_pstate_boosts: 0,
        intel_igpu_tdp_balances: 0,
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
        s.intel_pstate_boosts = s
            .intel_pstate_boosts
            .wrapping_add(slot.intel_pstate_boosts.load(Ordering::Relaxed));
        s.intel_igpu_tdp_balances = s
            .intel_igpu_tdp_balances
            .wrapping_add(slot.intel_igpu_tdp_balances.load(Ordering::Relaxed));
        s.interactive_events = s
            .interactive_events
            .wrapping_add(slot.interactive_events.load(Ordering::Relaxed));
    }
    // SAFETY: `out` is non-null and writable per caller contract.
    unsafe { *out = s };
}
