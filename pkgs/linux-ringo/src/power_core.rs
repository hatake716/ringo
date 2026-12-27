// SPDX-License-Identifier: GPL-2.0
// Pure `no_std`, allocation-free, panic-free Rust core for Ringo POWER-RS:
// unified BORE-RS + GPU-RS interactive C-state latency clamp and P-state/EPP
// performance floor boost.

pub const DEFAULT_POWER_ENABLE: u8 = 1;
pub const DEFAULT_POWER_HOLD_US: u32 = 4_000;
pub const DEFAULT_POWER_GPU_HOLD_US: u32 = 8_000;
pub const DEFAULT_POWER_CSTATE_LAT_US: u32 = 20;
pub const DEFAULT_POWER_PSTATE_BOOST_PCT: u8 = 25;

pub const NSEC_PER_USEC_PWR: u64 = 1_000;

/// Returns `true` if either per-CPU interactive activity or global GPU
/// interactive frame activity occurred within their hold windows.
#[inline]
pub const fn is_interactive_window_active(
    now_ns: u64,
    last_cpu_ns: u64,
    last_gpu_ns: u64,
    cpu_hold_us: u32,
    gpu_hold_us: u32,
) -> bool {
    let cpu_hot = last_cpu_ns != 0
        && now_ns.wrapping_sub(last_cpu_ns) <= (cpu_hold_us as u64) * NSEC_PER_USEC_PWR;
    let gpu_hot = last_gpu_ns != 0
        && now_ns.wrapping_sub(last_gpu_ns) <= (gpu_hold_us as u64) * NSEC_PER_USEC_PWR;
    cpu_hot || gpu_hot
}

/// Computes the effective cpuidle exit-latency constraint in nanoseconds.
///
/// When interactive activity is hot, clamps the budget to `cstate_lat_us`
/// (default 20 us, preventing deep C2/C3 100-400 us wakeup stalls while still
/// allowing shallow C1/C1E power gating).
#[inline]
pub const fn calc_effective_cstate_latency_ns(
    orig_lat_ns: i64,
    enabled: bool,
    interactive_active: bool,
    cstate_lat_us: u32,
) -> (i64, bool) {
    if !enabled || !interactive_active || cstate_lat_us == 0 {
        return (orig_lat_ns, false);
    }
    let clamp_ns = (cstate_lat_us as i64).saturating_mul(NSEC_PER_USEC_PWR as i64);
    if orig_lat_ns > clamp_ns {
        (clamp_ns, true)
    } else {
        (orig_lat_ns, false)
    }
}

/// Computes boosted `(min_perf, des_perf)` floors for `amd-pstate` when a CPU
/// or GPU interactive window is active.
#[inline]
pub const fn calc_pstate_interactive_perf(
    min_perf: u8,
    des_perf: u8,
    max_perf: u8,
    min_limit: u8,
    cap_perf: u8,
    enabled: bool,
    interactive_active: bool,
    boost_pct: u8,
) -> (u8, u8, bool) {
    if !enabled || !interactive_active || boost_pct == 0 || cap_perf == 0 {
        return (min_perf, des_perf, false);
    }
    let clamped_pct = if boost_pct > 100 { 100 } else { boost_pct };
    let mut floor = (((cap_perf as u32) * (clamped_pct as u32)) / 100) as u8;
    if floor < min_limit {
        floor = min_limit;
    }
    if floor > max_perf {
        floor = max_perf;
    }
    let new_min = if min_perf < floor { floor } else { min_perf };
    let new_des = if des_perf < floor { floor } else { des_perf };
    let boosted = new_min != min_perf || new_des != des_perf;
    (new_min, new_des, boosted)
}
