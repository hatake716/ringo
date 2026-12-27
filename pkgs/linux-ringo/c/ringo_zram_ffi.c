// SPDX-License-Identifier: GPL-2.0
/*
 * Minimal C FFI export bridge, sysctls, and /proc/ringo_zram for Ringo ZRAM-RS.
 */
#include <linux/export.h>
#include <linux/init.h>
#include <linux/proc_fs.h>
#include <linux/ringo_zram.h>
#include <linux/seq_file.h>
#include <linux/sysctl.h>

#ifdef CONFIG_RINGO_ZRAM_RS

bool ringo_zram_page_same_filled(const void *mem, unsigned long *element)
{
	u64 val = 0;

	if (ringo_zram_rs_page_same_filled((const u64 *)mem, &val)) {
		*element = (unsigned long)val;
		return true;
	}
	return false;
}
EXPORT_SYMBOL_GPL(ringo_zram_page_same_filled);

int ringo_zram_choose_comp_prio(const void *mem, bool primary_is_fast,
				u32 fast_prio, u32 dense_prio,
				u8 bore_score, bool is_kthread)
{
	return (int)ringo_zram_rs_choose_comp_prio((const u8 *)mem,
						   primary_is_fast,
						   fast_prio, dense_prio,
						   bore_score, is_kthread);
}
EXPORT_SYMBOL_GPL(ringo_zram_choose_comp_prio);

#ifdef CONFIG_SYSCTL
static int ringo_zram_max_bore = 39;

static struct ctl_table ringo_zram_sysctls[] = {
	{
		.procname	= "ringo_zram_enable",
		.data		= &ringo_zram_enable,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_ONE,
	},
	{
		.procname	= "ringo_zram_interactive_bore_max",
		.data		= &ringo_zram_interactive_bore_max,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= &ringo_zram_max_bore,
	},
	{
		.procname	= "ringo_zram_entropy_bypass",
		.data		= &ringo_zram_entropy_bypass,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_ONE,
	},
};

static int __init ringo_zram_sysctl_init(void)
{
	register_sysctl_init("kernel", ringo_zram_sysctls);
	return 0;
}
late_initcall(ringo_zram_sysctl_init);
#endif

#ifdef CONFIG_PROC_FS
static int ringo_zram_proc_show(struct seq_file *m, void *v)
{
	struct ringo_zram_stats s;

	ringo_zram_rs_get_stats(&s);
	seq_printf(m,
		   "# ringo-zram-rs %s enable=%u interactive_bore_max=%u entropy_bypass=%u\n"
		   "same_filled_hits=%llu fast_tier_writes=%llu dense_tier_writes=%llu entropy_bypasses=%llu fallback_primary=%llu\n",
		   RINGO_ZRAM_VERSION,
		   READ_ONCE(ringo_zram_enable),
		   READ_ONCE(ringo_zram_interactive_bore_max),
		   READ_ONCE(ringo_zram_entropy_bypass),
		   s.same_filled_hits, s.fast_tier_writes,
		   s.dense_tier_writes, s.entropy_bypasses,
		   s.fallback_primary);
	return 0;
}

static int __init ringo_zram_proc_init(void)
{
	return proc_create_single("ringo_zram", 0444, NULL, ringo_zram_proc_show) ? 0 : -ENOMEM;
}
fs_initcall(ringo_zram_proc_init);
#endif

#endif /* CONFIG_RINGO_ZRAM_RS */
