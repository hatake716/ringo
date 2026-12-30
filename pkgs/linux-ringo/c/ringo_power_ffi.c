// SPDX-License-Identifier: GPL-2.0
/*
 * Ringo POWER-RS governor bridge (`ringo_teo`, rating=25 > vanilla `teo`=19),
 * cross-subsystem notification entry points, sysctls, and `/proc/ringo_power`.
 */
#include <linux/cpuidle.h>
#include <linux/export.h>
#include <linux/init.h>
#include <linux/ktime.h>
#include <linux/proc_fs.h>
#include <linux/ringo_power.h>
#include <linux/sched/clock.h>
#include <linux/seq_file.h>
#include <linux/smp.h>
#include <linux/sysctl.h>
#include <linux/tick.h>

#include "gov.h"

#ifdef CONFIG_RINGO_POWER_RS

void ringo_power_notify_cpu_interactive_now(void)
{
	ringo_power_rs_notify_cpu_interactive(raw_smp_processor_id(),
					      ktime_get_mono_fast_ns());
}
EXPORT_SYMBOL_GPL(ringo_power_notify_cpu_interactive_now);

void ringo_power_notify_gpu_interactive_now(void)
{
	ringo_power_rs_notify_gpu_interactive(ktime_get_mono_fast_ns());
}
EXPORT_SYMBOL_GPL(ringo_power_notify_gpu_interactive_now);

void ringo_power_adjust_perf(u32 cpu, u8 *min_perf, u8 *des_perf,
			     u8 max_perf, u8 min_limit, u8 cap_perf)
{
	ringo_power_rs_adjust_perf(cpu, min_perf, des_perf, max_perf,
				   min_limit, cap_perf,
				   ktime_get_mono_fast_ns());
}
EXPORT_SYMBOL_GPL(ringo_power_adjust_perf);

void ringo_power_adjust_intel_perf(u32 cpu, int *min_pstate, int *target_pstate,
				   int max_pstate, int min_limit,
				   int guaranteed_pstate, int cap_pstate,
				   bool has_intel_igpu)
{
	ringo_power_rs_adjust_intel_perf(cpu, min_pstate, target_pstate,
					 max_pstate, min_limit,
					 guaranteed_pstate, cap_pstate,
					 has_intel_igpu,
					 ktime_get_mono_fast_ns());
}
EXPORT_SYMBOL_GPL(ringo_power_adjust_intel_perf);

bool ringo_power_intel_hwp_should_boost(u32 cpu, bool has_intel_igpu)
{
	return ringo_power_rs_intel_hwp_should_boost(cpu, has_intel_igpu,
						     ktime_get_mono_fast_ns());
}
EXPORT_SYMBOL_GPL(ringo_power_intel_hwp_should_boost);

/*
 * `ringo_teo` cpuidle governor v4: probabilistic break-even C-state selection
 * with per-CPU `.reflect` idle-duration EWMA learning and proper `NO_HZ_IDLE`
 * tick-stopping when idle sleeps exceed one tick period.
 */
static int ringo_teo_select(struct cpuidle_driver *drv,
			    struct cpuidle_device *dev,
			    bool *stop_tick)
{
	struct ringo_cstate_desc descs[RINGO_POWER_MAX_CSTATES] = { 0 };
	s64 latency_req = cpuidle_governor_latency_req(dev->cpu);
	ktime_t delta_tick = TICK_NSEC / 2;
	s64 sleep_len_ns;
	bool should_stop = true;
	u32 count, i, idx;

	count = (u32)drv->state_count;
	if (count > RINGO_POWER_MAX_CSTATES)
		count = RINGO_POWER_MAX_CSTATES;

	for (i = 0; i < count; i++) {
		const struct cpuidle_state *s = &drv->states[i];
		u8 flags = 0;

		if (dev->states_usage[i].disable)
			flags |= RINGO_CSTATE_FLAG_DISABLED;
		if (s->flags & CPUIDLE_FLAG_POLLING)
			flags |= RINGO_CSTATE_FLAG_POLLING;
		descs[i].exit_latency_ns = s->exit_latency_ns;
		descs[i].target_residency_ns = s->target_residency_ns;
		descs[i].flags = flags;
	}

	sleep_len_ns = tick_nohz_get_sleep_length(&delta_tick);
	idx = ringo_power_rs_select_state(dev->cpu, descs, count,
					  latency_req,
					  sleep_len_ns,
					  delta_tick,
					  TICK_NSEC,
					  tick_nohz_tick_stopped(),
					  ktime_get_mono_fast_ns(),
					  &should_stop);
	*stop_tick = should_stop;
	return (int)idx;
}

static void ringo_teo_reflect(struct cpuidle_device *dev, int index)
{
	bool non_timer_wakeup = !tick_nohz_idle_got_tick();

	dev->last_state_idx = index;
	ringo_power_rs_reflect(dev->cpu, dev->last_residency_ns,
			       non_timer_wakeup, TICK_NSEC);
}

static struct cpuidle_governor ringo_teo_governor = {
	.name		= "ringo_teo",
	.rating		= 25,
	.select		= ringo_teo_select,
	.reflect	= ringo_teo_reflect,
};

static int __init ringo_teo_init(void)
{
	return cpuidle_register_governor(&ringo_teo_governor);
}
postcore_initcall(ringo_teo_init);

#ifdef CONFIG_SYSCTL
static int ringo_power_max_hold_us = 100000;
static int ringo_power_max_lat_us = 1000;
static int ringo_power_max_pct = 100;

static struct ctl_table ringo_power_sysctls[] = {
	{
		.procname	= "ringo_power_enable",
		.data		= &ringo_power_enable,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_ONE,
	},
	{
		.procname	= "ringo_power_hold_us",
		.data		= &ringo_power_hold_us,
		.maxlen		= sizeof(u32),
		.mode		= 0644,
		.proc_handler	= proc_douintvec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= &ringo_power_max_hold_us,
	},
	{
		.procname	= "ringo_power_cstate_lat_us",
		.data		= &ringo_power_cstate_lat_us,
		.maxlen		= sizeof(u32),
		.mode		= 0644,
		.proc_handler	= proc_douintvec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= &ringo_power_max_lat_us,
	},
	{
		.procname	= "ringo_power_pstate_boost_pct",
		.data		= &ringo_power_pstate_boost_pct,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= &ringo_power_max_pct,
	},
};

static int __init ringo_power_sysctl_init(void)
{
	register_sysctl_init("kernel", ringo_power_sysctls);
	return 0;
}
late_initcall(ringo_power_sysctl_init);
#endif

#ifdef CONFIG_PROC_FS
static int ringo_power_proc_show(struct seq_file *m, void *v)
{
	struct ringo_power_stats s;

	ringo_power_rs_get_stats(&s);
	seq_printf(m,
		   "# ringo-power-rs %s enable=%u hold_us=%u cstate_lat_us=%u pstate_boost_pct=%u\n"
		   "cstate_clamps=%llu pstate_boosts=%llu intel_pstate_boosts=%llu intel_igpu_tdp_balances=%llu interactive_events=%llu gpu_interactive_events=%llu ticks_stopped=%llu ticks_kept=%llu deep_idle_entries=%llu\n",
		   RINGO_POWER_VERSION,
		   READ_ONCE(ringo_power_enable),
		   READ_ONCE(ringo_power_hold_us),
		   READ_ONCE(ringo_power_cstate_lat_us),
		   READ_ONCE(ringo_power_pstate_boost_pct),
		   s.cstate_clamps, s.pstate_boosts,
		   s.intel_pstate_boosts, s.intel_igpu_tdp_balances,
		   s.interactive_events, s.gpu_interactive_events,
		   s.ticks_stopped, s.ticks_kept, s.deep_idle_entries);
	return 0;
}

static int __init ringo_power_proc_init(void)
{
	return proc_create_single("ringo_power", 0444, NULL, ringo_power_proc_show) ? 0 : -ENOMEM;
}
fs_initcall(ringo_power_proc_init);
#endif

#endif /* CONFIG_RINGO_POWER_RS */
