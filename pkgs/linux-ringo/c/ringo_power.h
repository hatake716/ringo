/* SPDX-License-Identifier: GPL-2.0 */
#ifndef _LINUX_RINGO_POWER_H
#define _LINUX_RINGO_POWER_H

#include <linux/types.h>

#define RINGO_POWER_VERSION	"1.0.0-ringo2"

struct ringo_power_stats {
	u64 cstate_clamps;
	u64 pstate_boosts;
	u64 interactive_events;
	u64 gpu_interactive_events;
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
extern void ringo_power_rs_adjust_perf(u32 cpu, u8 *min_perf, u8 *des_perf,
				       u8 max_perf, u8 min_limit, u8 cap_perf,
				       u64 now_ns);
extern void ringo_power_rs_get_stats(struct ringo_power_stats *out);

/* Lightweight cross-subsystem helpers (ringo_power_ffi.c). */
extern void ringo_power_notify_cpu_interactive_now(void);
extern void ringo_power_notify_gpu_interactive_now(void);
extern void ringo_power_adjust_perf(u32 cpu, u8 *min_perf, u8 *des_perf,
				    u8 max_perf, u8 min_limit, u8 cap_perf);

#else /* !CONFIG_RINGO_POWER_RS */

static inline void ringo_power_notify_cpu_interactive_now(void) { }
static inline void ringo_power_notify_gpu_interactive_now(void) { }
static inline void ringo_power_adjust_perf(u32 cpu, u8 *min_perf, u8 *des_perf,
					   u8 max_perf, u8 min_limit, u8 cap_perf) { }

#endif /* CONFIG_RINGO_POWER_RS */

#endif /* _LINUX_RINGO_POWER_H */
