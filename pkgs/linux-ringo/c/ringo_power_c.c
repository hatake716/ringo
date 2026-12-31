// SPDX-License-Identifier: GPL-2.0
/*
 * Ringo POWER-C — unified pure C in-kernel CPU/GPU interactive power coordinator
 * coupling BORE, NTSYNC, and Ringo GPU signals into `ringo_teo` cpuidle latency
 * clamping and `amd-pstate` / `intel_pstate` performance floors.
 */
#include <linux/atomic.h>
#include <linux/cache.h>
#include <linux/kernel.h>
#include <linux/ringo_power.h>
#include <linux/string.h>
#include "ringo_power_core.h"

#ifdef CONFIG_RINGO_POWER_RS

u8  ringo_power_enable		= DEFAULT_POWER_ENABLE;
u32 ringo_power_hold_us		= DEFAULT_POWER_HOLD_US;
u32 ringo_power_cstate_lat_us	= DEFAULT_POWER_CSTATE_LAT_US;
u8  ringo_power_pstate_boost_pct = DEFAULT_POWER_PSTATE_BOOST_PCT;

#define PERCPU_POWER_SLOTS 256U

struct percpu_power_state {
	atomic64_t last_interactive_ns;
	atomic64_t idle_ewma_ns;
	atomic_t   short_idle_q8;
	atomic64_t cstate_clamps;
	atomic64_t pstate_boosts;
	atomic64_t intel_pstate_boosts;
	atomic64_t intel_igpu_tdp_balances;
	atomic64_t interactive_events;
	atomic64_t ticks_stopped;
	atomic64_t ticks_kept;
	atomic64_t deep_idle_entries;
} ____cacheline_aligned_in_smp;

static struct percpu_power_state percpu_power[PERCPU_POWER_SLOTS];
static atomic64_t last_gpu_interactive_ns = ATOMIC64_INIT(0);
static atomic64_t gpu_interactive_events = ATOMIC64_INIT(0);

static inline struct percpu_power_state *power_cpu_slot(u32 cpu)
{
	return &percpu_power[cpu & (PERCPU_POWER_SLOTS - 1U)];
}

void ringo_power_rs_notify_cpu_interactive(u32 cpu, u64 now_ns)
{
	struct percpu_power_state *slot = power_cpu_slot(cpu);

	atomic64_set(&slot->last_interactive_ns, (s64)now_ns);
	atomic64_set(&slot->interactive_events,
		     atomic64_read(&slot->interactive_events) + 1);
}

void ringo_power_rs_notify_gpu_interactive(u64 now_ns)
{
	atomic64_set(&last_gpu_interactive_ns, (s64)now_ns);
	atomic64_inc(&gpu_interactive_events);
}

s64 ringo_power_rs_clamp_latency(u32 cpu, s64 orig_lat_ns, u64 now_ns)
{
	bool enabled = READ_ONCE(ringo_power_enable) != 0;
	struct percpu_power_state *slot;
	u64 last_cpu, last_gpu;
	u32 hold_us, gpu_hold_us;
	u8 tier;
	s64 eff;
	bool clamped = false;

	if (!enabled)
		return orig_lat_ns;
	slot = power_cpu_slot(cpu);
	last_cpu = (u64)atomic64_read(&slot->last_interactive_ns);
	last_gpu = (u64)atomic64_read(&last_gpu_interactive_ns);
	hold_us = READ_ONCE(ringo_power_hold_us);
	gpu_hold_us = ringo_sat_mul_u32(hold_us, 2U);
	if (gpu_hold_us < DEFAULT_POWER_GPU_HOLD_US)
		gpu_hold_us = DEFAULT_POWER_GPU_HOLD_US;
	tier = power_calc_interactive_decay_tier(now_ns, last_cpu, last_gpu,
						 hold_us, gpu_hold_us);
	eff = power_calc_effective_cstate_latency_tiered_ns(
		orig_lat_ns, enabled, tier,
		READ_ONCE(ringo_power_cstate_lat_us), &clamped);
	if (clamped)
		atomic64_set(&slot->cstate_clamps,
			     atomic64_read(&slot->cstate_clamps) + 1);
	return eff;
}

u32 ringo_power_rs_select_state(u32 cpu,
				const struct ringo_cstate_desc *states,
				u32 state_count,
				s64 orig_lat_ns,
				s64 sleep_len_ns,
				s64 delta_tick_ns,
				s64 tick_nsec,
				bool tick_stopped,
				u64 now_ns,
				bool *stop_tick_out)
{
	struct percpu_power_state *slot;
	bool enabled, clamped = false, should_stop = false;
	u64 last_cpu, last_gpu, idle_ewma;
	u32 hold_us, gpu_hold_us, chosen;
	u16 short_q8;
	u8 tier;

	if (!states || state_count == 0U) {
		if (stop_tick_out)
			*stop_tick_out = false;
		return 0U;
	}

	slot = power_cpu_slot(cpu);
	enabled = READ_ONCE(ringo_power_enable) != 0;
	last_cpu = (u64)atomic64_read(&slot->last_interactive_ns);
	last_gpu = (u64)atomic64_read(&last_gpu_interactive_ns);
	hold_us = READ_ONCE(ringo_power_hold_us);
	gpu_hold_us = ringo_sat_mul_u32(hold_us, 2U);
	if (gpu_hold_us < DEFAULT_POWER_GPU_HOLD_US)
		gpu_hold_us = DEFAULT_POWER_GPU_HOLD_US;
	tier = power_calc_interactive_decay_tier(now_ns, last_cpu, last_gpu,
						 hold_us, gpu_hold_us);
	idle_ewma = (u64)atomic64_read(&slot->idle_ewma_ns);
	short_q8 = (u16)atomic_read(&slot->short_idle_q8);

	chosen = power_select_cstate_edp(states, state_count, orig_lat_ns,
					 enabled, tier,
					 READ_ONCE(ringo_power_cstate_lat_us),
					 sleep_len_ns, delta_tick_ns, tick_nsec,
					 tick_stopped, idle_ewma, short_q8,
					 &should_stop, &clamped);

	if (clamped)
		atomic64_set(&slot->cstate_clamps,
			     atomic64_read(&slot->cstate_clamps) + 1);
	if (should_stop)
		atomic64_set(&slot->ticks_stopped,
			     atomic64_read(&slot->ticks_stopped) + 1);
	else
		atomic64_set(&slot->ticks_kept,
			     atomic64_read(&slot->ticks_kept) + 1);
	if (chosen > 0U && states[chosen].exit_latency_ns >= 10000)
		atomic64_set(&slot->deep_idle_entries,
			     atomic64_read(&slot->deep_idle_entries) + 1);

	if (stop_tick_out)
		*stop_tick_out = should_stop;
	return chosen;
}

void ringo_power_rs_reflect(u32 cpu, u64 measured_ns,
			    bool non_timer_wakeup, u64 tick_nsec)
{
	struct percpu_power_state *slot = power_cpu_slot(cpu);
	u64 prev_idle = (u64)atomic64_read(&slot->idle_ewma_ns);
	u16 prev_short = (u16)atomic_read(&slot->short_idle_q8);
	bool was_short = non_timer_wakeup && measured_ns < tick_nsec;
	u64 next_idle = 0ULL;
	u16 next_short = 0U;

	power_update_idle_ewma(prev_idle, measured_ns, prev_short, was_short,
			       &next_idle, &next_short);
	atomic64_set(&slot->idle_ewma_ns, (s64)next_idle);
	atomic_set(&slot->short_idle_q8, (int)next_short);
}

void ringo_power_rs_adjust_perf(u32 cpu, u8 *min_perf, u8 *des_perf,
				u8 max_perf, u8 min_limit, u8 cap_perf,
				u64 now_ns)
{
	bool enabled = READ_ONCE(ringo_power_enable) != 0;
	struct percpu_power_state *slot;
	u64 last_cpu, last_gpu;
	u32 hold_us, gpu_hold_us;
	u8 tier, new_min = 0, new_des = 0;

	if (!min_perf || !des_perf || !enabled)
		return;

	slot = power_cpu_slot(cpu);
	last_cpu = (u64)atomic64_read(&slot->last_interactive_ns);
	last_gpu = (u64)atomic64_read(&last_gpu_interactive_ns);
	hold_us = READ_ONCE(ringo_power_hold_us);
	gpu_hold_us = ringo_sat_mul_u32(hold_us, 2U);
	if (gpu_hold_us < DEFAULT_POWER_GPU_HOLD_US)
		gpu_hold_us = DEFAULT_POWER_GPU_HOLD_US;
	tier = power_calc_interactive_decay_tier(now_ns, last_cpu, last_gpu,
						 hold_us, gpu_hold_us);

	if (power_calc_pstate_interactive_perf_tiered(*min_perf, *des_perf,
						      max_perf, min_limit,
						      cap_perf, enabled, tier,
						      READ_ONCE(ringo_power_pstate_boost_pct),
						      &new_min, &new_des)) {
		*min_perf = new_min;
		*des_perf = new_des;
		atomic64_inc(&slot->pstate_boosts);
	}
}

void ringo_power_rs_adjust_intel_perf(u32 cpu, int *min_pstate,
				      int *target_pstate, int max_pstate,
				      int min_limit, int guaranteed_pstate,
				      int cap_pstate, bool has_intel_igpu,
				      u64 now_ns)
{
	bool enabled = READ_ONCE(ringo_power_enable) != 0;
	struct percpu_power_state *slot;
	u64 last_cpu, last_gpu;
	u32 hold_us, gpu_hold_us;
	u8 cpu_tier, gpu_tier;
	s32 new_min = 0, new_tgt = 0;
	bool tdp_balanced = false;

	if (!min_pstate || !target_pstate || !enabled)
		return;

	slot = power_cpu_slot(cpu);
	last_cpu = (u64)atomic64_read(&slot->last_interactive_ns);
	last_gpu = (u64)atomic64_read(&last_gpu_interactive_ns);
	hold_us = READ_ONCE(ringo_power_hold_us);
	gpu_hold_us = ringo_sat_mul_u32(hold_us, 2U);
	if (gpu_hold_us < DEFAULT_POWER_GPU_HOLD_US)
		gpu_hold_us = DEFAULT_POWER_GPU_HOLD_US;
	cpu_tier = power_single_decay_tier(now_ns, last_cpu, hold_us);
	gpu_tier = power_single_decay_tier(now_ns, last_gpu, gpu_hold_us);

	if (power_calc_intel_pstate_perf(*min_pstate, *target_pstate,
					 max_pstate, min_limit,
					 guaranteed_pstate, cap_pstate,
					 enabled, cpu_tier, gpu_tier,
					 has_intel_igpu,
					 READ_ONCE(ringo_power_pstate_boost_pct),
					 &new_min, &new_tgt, &tdp_balanced)) {
		*min_pstate = new_min;
		*target_pstate = new_tgt;
		atomic64_inc(&slot->intel_pstate_boosts);
		if (tdp_balanced)
			atomic64_inc(&slot->intel_igpu_tdp_balances);
	}
}

bool ringo_power_rs_intel_hwp_should_boost(u32 cpu, bool has_intel_igpu, u64 now_ns)
{
	bool enabled = READ_ONCE(ringo_power_enable) != 0;
	struct percpu_power_state *slot;
	u64 last_cpu, last_gpu;
	u32 hold_us, gpu_hold_us;
	u8 cpu_tier, gpu_tier;

	if (!enabled)
		return false;
	slot = power_cpu_slot(cpu);
	last_cpu = (u64)atomic64_read(&slot->last_interactive_ns);
	last_gpu = (u64)atomic64_read(&last_gpu_interactive_ns);
	hold_us = READ_ONCE(ringo_power_hold_us);
	gpu_hold_us = ringo_sat_mul_u32(hold_us, 2U);
	if (gpu_hold_us < DEFAULT_POWER_GPU_HOLD_US)
		gpu_hold_us = DEFAULT_POWER_GPU_HOLD_US;
	cpu_tier = power_single_decay_tier(now_ns, last_cpu, hold_us);
	gpu_tier = power_single_decay_tier(now_ns, last_gpu, gpu_hold_us);

	return power_should_intel_hwp_dynamic_boost(enabled, cpu_tier,
						    gpu_tier, has_intel_igpu);
}

void ringo_power_rs_get_stats(struct ringo_power_stats *out)
{
	u32 i;

	if (!out)
		return;
	memset(out, 0, sizeof(*out));
	out->gpu_interactive_events = (u64)atomic64_read(&gpu_interactive_events);
	for (i = 0; i < PERCPU_POWER_SLOTS; i++) {
		out->cstate_clamps += (u64)atomic64_read(&percpu_power[i].cstate_clamps);
		out->pstate_boosts += (u64)atomic64_read(&percpu_power[i].pstate_boosts);
		out->intel_pstate_boosts += (u64)atomic64_read(&percpu_power[i].intel_pstate_boosts);
		out->intel_igpu_tdp_balances += (u64)atomic64_read(&percpu_power[i].intel_igpu_tdp_balances);
		out->interactive_events += (u64)atomic64_read(&percpu_power[i].interactive_events);
		out->ticks_stopped += (u64)atomic64_read(&percpu_power[i].ticks_stopped);
		out->ticks_kept += (u64)atomic64_read(&percpu_power[i].ticks_kept);
		out->deep_idle_entries += (u64)atomic64_read(&percpu_power[i].deep_idle_entries);
	}
}

#endif /* CONFIG_RINGO_POWER_RS */
