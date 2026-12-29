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

/// Computes a 4-level exponential EDP decay tier (`0..=3`) for a timestamp delta.
///
/// - `3`: within `1 * hold_us` (hot — full responsiveness)
/// - `2`: within `2 * hold_us` (warm — 2x relaxed C-state budget)
/// - `1`: within `4 * hold_us` (cooling — 4x relaxed C-state budget)
/// - `0`: beyond `4 * hold_us` (idle — unconstrained deep sleep)
#[inline]
pub const fn single_decay_tier(now_ns: u64, last_ns: u64, hold_us: u32) -> u8 {
    if last_ns == 0 || hold_us == 0 {
        return 0;
    }
    let elapsed = now_ns.wrapping_sub(last_ns);
    let h = (hold_us as u64).saturating_mul(NSEC_PER_USEC_PWR);
    if elapsed <= h {
        3
    } else if elapsed <= h.saturating_mul(2) {
        2
    } else if elapsed <= h.saturating_mul(4) {
        1
    } else {
        0
    }
}

/// Returns the combined interactive EDP decay tier (`max(cpu_tier, gpu_tier)`).
#[inline]
pub const fn calc_interactive_decay_tier(
    now_ns: u64,
    last_cpu_ns: u64,
    last_gpu_ns: u64,
    cpu_hold_us: u32,
    gpu_hold_us: u32,
) -> u8 {
    let ct = single_decay_tier(now_ns, last_cpu_ns, cpu_hold_us);
    let gt = single_decay_tier(now_ns, last_gpu_ns, gpu_hold_us);
    if ct >= gt { ct } else { gt }
}

/// Computes the effective cpuidle exit-latency constraint using exponential EDP decay.
///
/// Tier 3 clamps to `1x cstate_lat_us`, Tier 2 to `2x`, Tier 1 to `4x`, Tier 0 leaves
/// `orig_lat_ns` unconstrained for maximum package C-state residency when truly idle.
#[inline]
pub const fn calc_effective_cstate_latency_tiered_ns(
    orig_lat_ns: i64,
    enabled: bool,
    tier: u8,
    cstate_lat_us: u32,
) -> (i64, bool) {
    if !enabled || tier == 0 || cstate_lat_us == 0 {
        return (orig_lat_ns, false);
    }
    let mult: i64 = match tier {
        3 => 1,
        2 => 2,
        _ => 4,
    };
    let clamp_ns = (cstate_lat_us as i64)
        .saturating_mul(NSEC_PER_USEC_PWR as i64)
        .saturating_mul(mult);
    if orig_lat_ns > clamp_ns {
        (clamp_ns, true)
    } else {
        (orig_lat_ns, false)
    }
}

/// Computes Intel HWP `intel_cpufreq_adjust_perf()` floors with Pareto TDP balancing.
///
/// When an Intel integrated GPU is present and actively rendering (`has_intel_igpu
/// && gpu_tier >= 2`), caps the CPU boost floor at `boost_pct / 2` and no higher
/// than `guaranteed_pstate` so shared package TDP headroom stays available for
/// the iGPU GT clock. Returns `(new_min, new_target, tdp_balanced)`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub const fn calc_intel_pstate_perf(
    min_pstate: i32,
    target_pstate: i32,
    max_pstate: i32,
    min_limit: i32,
    guaranteed_pstate: i32,
    cap_pstate: i32,
    enabled: bool,
    cpu_tier: u8,
    gpu_tier: u8,
    has_intel_igpu: bool,
    boost_pct: u8,
) -> (i32, i32, bool) {
    let tier = if cpu_tier >= gpu_tier { cpu_tier } else { gpu_tier };
    if !enabled || tier < 2 || boost_pct == 0 || cap_pstate <= 0 {
        return (min_pstate, target_pstate, false);
    }
    let clamped_pct = if boost_pct > 100 { 100 } else { boost_pct } as i32;
    let igpu_active = has_intel_igpu && gpu_tier >= 2;
    let eff_pct = if igpu_active {
        clamped_pct >> 1
    } else if tier == 2 {
        (clamped_pct * 3) >> 2
    } else {
        clamped_pct
    };
    if eff_pct <= 0 {
        return (min_pstate, target_pstate, false);
    }
    let mut floor = (cap_pstate * eff_pct) / 100;
    if igpu_active && guaranteed_pstate > 0 && floor > guaranteed_pstate {
        floor = guaranteed_pstate;
    }
    if floor < min_limit {
        floor = min_limit;
    }
    if floor > max_pstate {
        floor = max_pstate;
    }
    let new_min = if min_pstate < floor { floor } else { min_pstate };
    let new_target = if target_pstate < floor { floor } else { target_pstate };
    let changed = new_min != min_pstate || new_target != target_pstate;
    (new_min, new_target, changed && igpu_active)
}

/// Decides whether `intel_pstate_update_util_hwp_local()` should trigger an
/// immediate HWP dynamic boost step for an interactive CPU burst.
///
/// Defers to shared-TDP headroom when an Intel iGPU is actively running frames.
#[inline]
pub const fn should_intel_hwp_dynamic_boost(
    enabled: bool,
    cpu_tier: u8,
    gpu_tier: u8,
    has_intel_igpu: bool,
) -> bool {
    enabled && cpu_tier == 3 && !(has_intel_igpu && gpu_tier >= 2)
}
