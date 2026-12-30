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
pub const MAX_CPUIDLE_STATES: usize = 10;
pub const CSTATE_FLAG_DISABLED: u8 = 1 << 0;
pub const CSTATE_FLAG_POLLING: u8 = 1 << 1;
pub const IDLE_EWMA_CLAMP_NS: u64 = 100_000_000; // 100 ms

/// Compact descriptor of a hardware C-state for pure Rust selection.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CStateDesc {
    pub exit_latency_ns: i64,
    pub target_residency_ns: i64,
    pub flags: u8,
}

impl CStateDesc {
    pub const fn empty() -> Self {
        Self {
            exit_latency_ns: 0,
            target_residency_ns: 0,
            flags: CSTATE_FLAG_DISABLED,
        }
    }

    #[inline]
    pub const fn is_disabled(self) -> bool {
        (self.flags & CSTATE_FLAG_DISABLED) != 0
    }

    #[inline]
    pub const fn is_polling(self) -> bool {
        (self.flags & CSTATE_FLAG_POLLING) != 0
    }
}

/// Updates per-CPU idle-duration EWMA and short non-timer intercept ratio (Q8, `alpha = 1/4`).
#[inline]
pub const fn update_idle_ewma(
    prev_idle_ns: u64,
    measured_ns: u64,
    prev_short_q8: u16,
    was_short_intercept: bool,
) -> (u64, u16) {
    let sample_ns = if measured_ns > IDLE_EWMA_CLAMP_NS {
        IDLE_EWMA_CLAMP_NS
    } else {
        measured_ns
    };
    let next_idle = if prev_idle_ns == 0 {
        sample_ns
    } else {
        ((prev_idle_ns as u128 * 3 + sample_ns as u128 + 2) >> 2) as u64
    };
    let short_sample: u32 = if was_short_intercept { 255 } else { 0 };
    let next_short = ((prev_short_q8 as u32 * 3 + short_sample + 2) >> 2) as u16;
    let clamped_short = if next_short > 255 { 255 } else { next_short };
    (next_idle, clamped_short)
}

/// v4 probabilistic break-even C-state selector with proper `NO_HZ_IDLE` tick stopping.
///
/// Fixes the v3 bug where `target_residency_ns < TICK_NSEC` unconditionally disabled
/// tickless idle on modern Ryzen/Intel shallow C-states (e.g. C2 `36 us`).
/// Returns `(selected_state_idx, stop_tick, latency_was_clamped)`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn select_cstate_edp(
    states: &[CStateDesc],
    orig_lat_ns: i64,
    enabled: bool,
    tier: u8,
    cstate_lat_us: u32,
    sleep_len_ns: i64,
    delta_tick_ns: i64,
    tick_nsec: i64,
    tick_stopped: bool,
    idle_ewma_ns: u64,
    short_idle_q8: u16,
) -> (usize, bool, bool) {
    let count = states.len().min(MAX_CPUIDLE_STATES);
    if count == 0 {
        return (0, false, false);
    }

    let (eff_lat_ns, clamped) =
        calc_effective_cstate_latency_tiered_ns(orig_lat_ns, enabled, tier, cstate_lat_us);

    let safe_sleep_ns = if sleep_len_ns < 0 { 0i64 } else { sleep_len_ns };
    let ewma_i64 = idle_ewma_ns.min(i64::MAX as u64) as i64;
    let expected_sleep_ns = if short_idle_q8 >= 160 && ewma_i64 > 0 {
        safe_sleep_ns.min(ewma_i64)
    } else if tier == 3 && ewma_i64 > 0 {
        safe_sleep_ns.min(ewma_i64.saturating_mul(2))
    } else {
        safe_sleep_ns
    };

    // Find first enabled fallback state, then deepest enabled state meeting
    // both the EDP exit-latency ceiling and the energy break-even residency floor.
    let mut first_enabled: Option<usize> = None;
    let mut idx: Option<usize> = None;
    let mut i = 0usize;
    while i < count {
        let s = states[i];
        if !s.is_disabled() {
            if first_enabled.is_none() {
                first_enabled = Some(i);
            }
            if s.exit_latency_ns <= eff_lat_ns && s.target_residency_ns <= expected_sleep_ns {
                idx = Some(i);
            }
        }
        i += 1;
    }

    let mut chosen = idx.or(first_enabled).unwrap_or(0);

    // Tickless (`NO_HZ_IDLE`) decision: stop the periodic scheduler tick whenever
    // the next scheduled timer is at least one tick away and the CPU is neither
    // in its hottest interactive window (`tier == 3`) nor dominated by frequent
    // sub-tick non-timer interrupts.
    let mut stop_tick = if states[chosen].is_polling() {
        false
    } else if tick_stopped {
        true
    } else {
        safe_sleep_ns >= tick_nsec && tier < 3 && short_idle_q8 < 170
    };

    // If keeping the tick active, avoid entering a state whose break-even
    // residency exceeds `delta_tick_ns` (prevents net energy loss).
    if !stop_tick && delta_tick_ns > 0 && states[chosen].target_residency_ns > delta_tick_ns {
        let mut fallback = first_enabled.unwrap_or(0);
        let mut j = 0usize;
        while j < chosen {
            let s = states[j];
            if !s.is_disabled()
                && s.exit_latency_ns <= eff_lat_ns
                && s.target_residency_ns <= delta_tick_ns
            {
                fallback = j;
            }
            j += 1;
        }
        chosen = fallback;
        if states[chosen].is_polling() {
            stop_tick = false;
        }
    }

    (chosen, stop_tick, clamped)
}

/// v4 convex-power tiered interactive performance floor for `amd-pstate`.
///
/// Decays boost smoothly across EDP tiers (`3 -> 100%`, `2 -> 60%`, `1/0 -> 0%`)
/// to cut unnecessary high V-F residency during cooling/idle windows.
#[inline]
#[allow(clippy::too_many_arguments)]
pub const fn calc_pstate_interactive_perf_tiered(
    min_perf: u8,
    des_perf: u8,
    max_perf: u8,
    min_limit: u8,
    cap_perf: u8,
    enabled: bool,
    tier: u8,
    boost_pct: u8,
) -> (u8, u8, bool) {
    if !enabled || tier < 2 || boost_pct == 0 || cap_perf == 0 {
        return (min_perf, des_perf, false);
    }
    let eff_pct = if tier >= 3 {
        boost_pct
    } else {
        (((boost_pct as u32) * 3) / 5) as u8
    };
    calc_pstate_interactive_perf(
        min_perf, des_perf, max_perf, min_limit, cap_perf, enabled, true, eff_pct,
    )
}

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
