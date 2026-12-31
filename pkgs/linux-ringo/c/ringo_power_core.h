/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Pure, allocation-free C core for Ringo POWER interactive C-state latency
 * clamping, tickless NO_HZ_IDLE EDP selection, and P-state/EPP boost policy.
 */
#ifndef _LINUX_RINGO_POWER_CORE_H
#define _LINUX_RINGO_POWER_CORE_H

#ifdef __KERNEL__
#include <linux/ringo_core_types.h>
#include <linux/ringo_power.h>
#else
#include "ringo_core_types.h"
#endif

#define DEFAULT_POWER_ENABLE		1U
#define DEFAULT_POWER_HOLD_US		4000U
#define DEFAULT_POWER_GPU_HOLD_US	8000U
#define DEFAULT_POWER_CSTATE_LAT_US	20U
#define DEFAULT_POWER_PSTATE_BOOST_PCT	25U

#define NSEC_PER_USEC_PWR		1000ULL
#define MAX_CPUIDLE_STATES		10U

#ifndef RINGO_CSTATE_FLAG_DISABLED
#define RINGO_CSTATE_FLAG_DISABLED	(1U << 0)
#endif
#ifndef RINGO_CSTATE_FLAG_POLLING
#define RINGO_CSTATE_FLAG_POLLING	(1U << 1)
#endif

#define IDLE_EWMA_CLAMP_NS		100000000ULL

#ifndef _LINUX_RINGO_POWER_H
struct ringo_cstate_desc {
	s64 exit_latency_ns;
	s64 target_residency_ns;
	u8  flags;
	u8  _pad[7];
};
#endif

static inline bool cstate_is_disabled(const struct ringo_cstate_desc *s)
{
	return (s->flags & RINGO_CSTATE_FLAG_DISABLED) != 0U;
}

static inline bool cstate_is_polling(const struct ringo_cstate_desc *s)
{
	return (s->flags & RINGO_CSTATE_FLAG_POLLING) != 0U;
}

static inline void power_update_idle_ewma(u64 prev_idle_ns,
					  u64 measured_ns,
					  u16 prev_short_q8,
					  bool was_short_intercept,
					  u64 *next_idle_out,
					  u16 *next_short_out)
{
	u64 sample_ns = measured_ns > IDLE_EWMA_CLAMP_NS ? IDLE_EWMA_CLAMP_NS : measured_ns;
	u32 short_sample = was_short_intercept ? 255U : 0U;
	u32 next_short = ((u32)prev_short_q8 * 3U + short_sample + 2U) >> 2;

	*next_idle_out = ringo_ewma_u64_alpha4(prev_idle_ns, sample_ns);
	*next_short_out = (u16)(next_short > 255U ? 255U : next_short);
}

static inline u8 power_single_decay_tier(u64 now_ns, u64 last_ns, u32 hold_us)
{
	u64 elapsed, h;

	if (last_ns == 0ULL || hold_us == 0U)
		return 0U;
	elapsed = now_ns - last_ns;
	h = ringo_sat_mul_u64((u64)hold_us, NSEC_PER_USEC_PWR);
	if (elapsed <= h)
		return 3U;
	if (elapsed <= ringo_sat_mul_u64(h, 2ULL))
		return 2U;
	if (elapsed <= ringo_sat_mul_u64(h, 4ULL))
		return 1U;
	return 0U;
}

static inline u8 power_calc_interactive_decay_tier(u64 now_ns, u64 last_cpu_ns,
						   u64 last_gpu_ns, u32 cpu_hold_us,
						   u32 gpu_hold_us)
{
	u8 ct = power_single_decay_tier(now_ns, last_cpu_ns, cpu_hold_us);
	u8 gt = power_single_decay_tier(now_ns, last_gpu_ns, gpu_hold_us);

	return ct >= gt ? ct : gt;
}

static inline bool power_is_interactive_window_active(u64 now_ns,
						      u64 last_cpu_ns,
						      u64 last_gpu_ns,
						      u32 cpu_hold_us,
						      u32 gpu_hold_us)
{
	bool cpu_hot = last_cpu_ns != 0ULL &&
		(now_ns - last_cpu_ns) <= ((u64)cpu_hold_us * NSEC_PER_USEC_PWR);
	bool gpu_hot = last_gpu_ns != 0ULL &&
		(now_ns - last_gpu_ns) <= ((u64)gpu_hold_us * NSEC_PER_USEC_PWR);

	return cpu_hot || gpu_hot;
}

static inline s64 power_calc_effective_cstate_latency_ns(s64 orig_lat_ns,
							 bool enabled,
							 bool interactive_active,
							 u32 cstate_lat_us,
							 bool *clamped_out)
{
	s64 clamp_ns;

	if (!enabled || !interactive_active || cstate_lat_us == 0U) {
		if (clamped_out)
			*clamped_out = false;
		return orig_lat_ns;
	}
	clamp_ns = (s64)cstate_lat_us * (s64)NSEC_PER_USEC_PWR;
	if (orig_lat_ns > clamp_ns) {
		if (clamped_out)
			*clamped_out = true;
		return clamp_ns;
	}
	if (clamped_out)
		*clamped_out = false;
	return orig_lat_ns;
}

static inline s64 power_calc_effective_cstate_latency_tiered_ns(s64 orig_lat_ns,
								bool enabled,
								u8 tier,
								u32 cstate_lat_us,
								bool *clamped_out)
{
	s64 mult, clamp_ns;

	if (!enabled || tier == 0U || cstate_lat_us == 0U) {
		if (clamped_out)
			*clamped_out = false;
		return orig_lat_ns;
	}
	mult = tier == 3U ? 1 : (tier == 2U ? 2 : 4);
	clamp_ns = (s64)cstate_lat_us * (s64)NSEC_PER_USEC_PWR * mult;
	if (orig_lat_ns > clamp_ns) {
		if (clamped_out)
			*clamped_out = true;
		return clamp_ns;
	}
	if (clamped_out)
		*clamped_out = false;
	return orig_lat_ns;
}

static inline u32 power_select_cstate_edp(const struct ringo_cstate_desc *states,
					  u32 state_count,
					  s64 orig_lat_ns,
					  bool enabled,
					  u8 tier,
					  u32 cstate_lat_us,
					  s64 sleep_len_ns,
					  s64 delta_tick_ns,
					  s64 tick_nsec,
					  bool tick_stopped,
					  u64 idle_ewma_ns,
					  u16 short_idle_q8,
					  bool *stop_tick_out,
					  bool *clamped_out)
{
	u32 count = state_count > MAX_CPUIDLE_STATES ? MAX_CPUIDLE_STATES : state_count;
	bool clamped = false;
	s64 eff_lat_ns, safe_sleep_ns, ewma_i64, expected_sleep_ns;
	s32 first_enabled = -1, idx = -1;
	u32 chosen, i;
	bool stop_tick;

	if (count == 0U || !states) {
		if (stop_tick_out)
			*stop_tick_out = false;
		if (clamped_out)
			*clamped_out = false;
		return 0U;
	}

	eff_lat_ns = power_calc_effective_cstate_latency_tiered_ns(
		orig_lat_ns, enabled, tier, cstate_lat_us, &clamped);

	safe_sleep_ns = sleep_len_ns < 0 ? 0 : sleep_len_ns;
	ewma_i64 = idle_ewma_ns > (u64)RINGO_S64_MAX ? RINGO_S64_MAX : (s64)idle_ewma_ns;
	if (short_idle_q8 >= 160U && ewma_i64 > 0) {
		expected_sleep_ns = safe_sleep_ns < ewma_i64 ? safe_sleep_ns : ewma_i64;
	} else if (tier == 3U && ewma_i64 > 0) {
		s64 two_ewma = ewma_i64 > (RINGO_S64_MAX / 2) ? RINGO_S64_MAX : (ewma_i64 * 2);

		expected_sleep_ns = safe_sleep_ns < two_ewma ? safe_sleep_ns : two_ewma;
	} else {
		expected_sleep_ns = safe_sleep_ns;
	}

	for (i = 0U; i < count; i++) {
		if (!cstate_is_disabled(&states[i])) {
			if (first_enabled < 0)
				first_enabled = (s32)i;
			if (states[i].exit_latency_ns <= eff_lat_ns &&
			    states[i].target_residency_ns <= expected_sleep_ns)
				idx = (s32)i;
		}
	}

	chosen = (idx >= 0) ? (u32)idx : (first_enabled >= 0 ? (u32)first_enabled : 0U);

	if (cstate_is_polling(&states[chosen]))
		stop_tick = false;
	else if (tick_stopped)
		stop_tick = true;
	else
		stop_tick = (safe_sleep_ns >= tick_nsec) && (tier < 3U) && (short_idle_q8 < 170U);

	if (!stop_tick && delta_tick_ns > 0 &&
	    states[chosen].target_residency_ns > delta_tick_ns) {
		u32 fallback = first_enabled >= 0 ? (u32)first_enabled : 0U;
		u32 j;

		for (j = 0U; j < chosen; j++) {
			if (!cstate_is_disabled(&states[j]) &&
			    states[j].exit_latency_ns <= eff_lat_ns &&
			    states[j].target_residency_ns <= delta_tick_ns)
				fallback = j;
		}
		chosen = fallback;
		if (cstate_is_polling(&states[chosen]))
			stop_tick = false;
	}

	if (stop_tick_out)
		*stop_tick_out = stop_tick;
	if (clamped_out)
		*clamped_out = clamped;
	return chosen;
}

static inline bool power_calc_pstate_interactive_perf(u8 min_perf, u8 des_perf,
						    u8 max_perf, u8 min_limit,
						    u8 cap_perf, bool enabled,
						    bool interactive_active,
						    u8 boost_pct,
						    u8 *new_min_out,
						    u8 *new_des_out)
{
	u32 clamped_pct, floor_val;
	u8 new_min, new_des;

	if (!enabled || !interactive_active || boost_pct == 0U || cap_perf == 0U) {
		*new_min_out = min_perf;
		*new_des_out = des_perf;
		return false;
	}
	clamped_pct = boost_pct > 100U ? 100U : (u32)boost_pct;
	floor_val = (((u32)cap_perf) * clamped_pct) / 100U;
	if (floor_val < (u32)min_limit)
		floor_val = (u32)min_limit;
	if (floor_val > (u32)max_perf)
		floor_val = (u32)max_perf;
	new_min = min_perf < (u8)floor_val ? (u8)floor_val : min_perf;
	new_des = des_perf < (u8)floor_val ? (u8)floor_val : des_perf;
	*new_min_out = new_min;
	*new_des_out = new_des;
	return new_min != min_perf || new_des != des_perf;
}

static inline bool power_calc_pstate_interactive_perf_tiered(u8 min_perf, u8 des_perf,
							   u8 max_perf, u8 min_limit,
							   u8 cap_perf, bool enabled,
							   u8 tier, u8 boost_pct,
							   u8 *new_min_out,
							   u8 *new_des_out)
{
	u8 eff_pct;

	if (!enabled || tier < 2U || boost_pct == 0U || cap_perf == 0U) {
		*new_min_out = min_perf;
		*new_des_out = des_perf;
		return false;
	}
	eff_pct = tier >= 3U ? boost_pct : (u8)((((u32)boost_pct) * 3U) / 5U);
	return power_calc_pstate_interactive_perf(min_perf, des_perf, max_perf,
						  min_limit, cap_perf, enabled,
						  true, eff_pct,
						  new_min_out, new_des_out);
}

static inline bool power_calc_intel_pstate_perf(s32 min_pstate, s32 target_pstate,
						s32 max_pstate, s32 min_limit,
						s32 guaranteed_pstate, s32 cap_pstate,
						bool enabled, u8 cpu_tier, u8 gpu_tier,
						bool has_intel_igpu, u8 boost_pct,
						s32 *new_min_out, s32 *new_target_out,
						bool *tdp_balanced_out)
{
	u8 tier = cpu_tier >= gpu_tier ? cpu_tier : gpu_tier;
	s32 clamped_pct, eff_pct, floor_val, new_min, new_target;
	bool igpu_active, changed;

	if (!enabled || tier < 2U || boost_pct == 0U || cap_pstate <= 0) {
		*new_min_out = min_pstate;
		*new_target_out = target_pstate;
		if (tdp_balanced_out)
			*tdp_balanced_out = false;
		return false;
	}
	clamped_pct = boost_pct > 100U ? 100 : (s32)boost_pct;
	igpu_active = has_intel_igpu && gpu_tier >= 2U;
	if (igpu_active)
		eff_pct = clamped_pct >> 1;
	else if (tier == 2U)
		eff_pct = (clamped_pct * 3) >> 2;
	else
		eff_pct = clamped_pct;

	if (eff_pct <= 0) {
		*new_min_out = min_pstate;
		*new_target_out = target_pstate;
		if (tdp_balanced_out)
			*tdp_balanced_out = false;
		return false;
	}
	floor_val = (cap_pstate * eff_pct) / 100;
	if (igpu_active && guaranteed_pstate > 0 && floor_val > guaranteed_pstate)
		floor_val = guaranteed_pstate;
	if (floor_val < min_limit)
		floor_val = min_limit;
	if (floor_val > max_pstate)
		floor_val = max_pstate;
	new_min = min_pstate < floor_val ? floor_val : min_pstate;
	new_target = target_pstate < floor_val ? floor_val : target_pstate;
	changed = new_min != min_pstate || new_target != target_pstate;
	*new_min_out = new_min;
	*new_target_out = new_target;
	if (tdp_balanced_out)
		*tdp_balanced_out = changed && igpu_active;
	return changed;
}

static inline bool power_should_intel_hwp_dynamic_boost(bool enabled,
							u8 cpu_tier,
							u8 gpu_tier,
							bool has_intel_igpu)
{
	return enabled && cpu_tier == 3U && !(has_intel_igpu && gpu_tier >= 2U);
}

#endif /* _LINUX_RINGO_POWER_CORE_H */
