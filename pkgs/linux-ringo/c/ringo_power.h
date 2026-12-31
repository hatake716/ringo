/* SPDX-License-Identifier: GPL-2.0 */
#ifndef _LINUX_RINGO_POWER_H
#define _LINUX_RINGO_POWER_H

#include <linux/types.h>

#define RINGO_POWER_VERSION		"3.0.0-ringo4-gpucc"
#define RINGO_POWER_MAX_CSTATES		10
#define RINGO_CSTATE_FLAG_DISABLED	(1U << 0)
#define RINGO_CSTATE_FLAG_POLLING	(1U << 1)

struct ringo_cstate_desc {
	s64 exit_latency_ns;
	s64 target_residency_ns;
	u8  flags;
	u8  _pad[7];
};

struct ringo_power_stats {
	u64 cstate_clamps;
	u64 pstate_boosts;
	u64 intel_pstate_boosts;
	u64 intel_igpu_tdp_balances;
	u64 interactive_events;
	u64 gpu_interactive_events;
	u64 ticks_stopped;
	u64 ticks_kept;
	u64 deep_idle_entries;
};

#ifdef CONFIG_RINGO_POWER_RS

extern u8  ringo_power_enable;
extern u32 ringo_power_hold_us;
extern u32 ringo_power_cstate_lat_us;
extern u8  ringo_power_pstate_boost_pct;

/* Built-in Rust entry points (drivers/cpuidle/governors/ringo_power_rs.rs). */
extern void ringo_power_rs_notify_cpu_interactive(u32 cpu, u64 now_ns);
extern void ringo_power_rs_notify_gpu_interactive(u64 now_ns);
extern s64  ringo_power_rs_clamp_latency(u32 cpu, s64 orig_lat_ns, u64 now_ns);
extern u32  ringo_power_rs_select_state(u32 cpu,
					const struct ringo_cstate_desc *states,
					u32 state_count,
					s64 orig_lat_ns,
					s64 sleep_len_ns,
					s64 delta_tick_ns,
					s64 tick_nsec,
					bool tick_stopped,
					u64 now_ns,
					bool *stop_tick_out);
extern void ringo_power_rs_reflect(u32 cpu, u64 measured_ns,
				   bool non_timer_wakeup, u64 tick_nsec);
extern void ringo_power_rs_adjust_perf(u32 cpu, u8 *min_perf, u8 *des_perf,
				       u8 max_perf, u8 min_limit, u8 cap_perf,
				       u64 now_ns);
extern void ringo_power_rs_adjust_intel_perf(u32 cpu, int *min_pstate,
					     int *target_pstate, int max_pstate,
					     int min_limit, int guaranteed_pstate,
					     int cap_pstate, bool has_intel_igpu,
					     u64 now_ns);
extern bool ringo_power_rs_intel_hwp_should_boost(u32 cpu, bool has_intel_igpu,
						  u64 now_ns);
extern void ringo_power_rs_get_stats(struct ringo_power_stats *out);

/* Lightweight cross-subsystem helpers (ringo_power_ffi.c). */
extern void ringo_power_notify_cpu_interactive_now(void);
extern void ringo_power_notify_gpu_interactive_now(void);
extern void ringo_power_adjust_perf(u32 cpu, u8 *min_perf, u8 *des_perf,
				    u8 max_perf, u8 min_limit, u8 cap_perf);
extern void ringo_power_adjust_intel_perf(u32 cpu, int *min_pstate,
					  int *target_pstate, int max_pstate,
					  int min_limit, int guaranteed_pstate,
					  int cap_pstate, bool has_intel_igpu);
extern bool ringo_power_intel_hwp_should_boost(u32 cpu, bool has_intel_igpu);

#else /* !CONFIG_RINGO_POWER_RS */

static inline void ringo_power_notify_cpu_interactive_now(void) { }
static inline void ringo_power_notify_gpu_interactive_now(void) { }
static inline void ringo_power_adjust_perf(u32 cpu, u8 *min_perf, u8 *des_perf,
					   u8 max_perf, u8 min_limit, u8 cap_perf) { }
static inline void ringo_power_adjust_intel_perf(u32 cpu, int *min_pstate,
						 int *target_pstate, int max_pstate,
						 int min_limit, int guaranteed_pstate,
						 int cap_pstate, bool has_intel_igpu) { }
static inline bool ringo_power_intel_hwp_should_boost(u32 cpu, bool has_intel_igpu)
{
	return false;
}

#endif /* CONFIG_RINGO_POWER_RS */

#endif /* _LINUX_RINGO_POWER_H */
