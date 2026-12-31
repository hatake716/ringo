// SPDX-License-Identifier: GPL-2.0
/*
 * Ringo ZRAM-C — pure C in-kernel tiered compression policy, fast
 * same-element page detector, and entropy bypass for Linux 7.4 zram.
 */
#include <linux/atomic.h>
#include <linux/cache.h>
#include <linux/kernel.h>
#include <linux/ringo_zram.h>
#include <linux/smp.h>
#include <linux/string.h>
#include "ringo_zram_core.h"

#ifdef CONFIG_RINGO_ZRAM_RS

u8 ringo_zram_enable		   = DEFAULT_ZRAM_ENABLE;
u8 ringo_zram_interactive_bore_max = DEFAULT_ZRAM_INTERACTIVE_BORE_MAX;
u8 ringo_zram_entropy_bypass	   = DEFAULT_ZRAM_ENTROPY_BYPASS;

#define PERCPU_ZRAM_SLOTS 256U

struct percpu_zram_stats {
	atomic64_t same_filled_hits;
	atomic64_t fast_tier_writes;
	atomic64_t dense_tier_writes;
	atomic64_t entropy_bypasses;
	atomic64_t fallback_primary;
} ____cacheline_aligned_in_smp;

static struct percpu_zram_stats percpu_zram_stats[PERCPU_ZRAM_SLOTS];

static inline struct percpu_zram_stats *zram_cpu_slot(void)
{
	return &percpu_zram_stats[raw_smp_processor_id() & (PERCPU_ZRAM_SLOTS - 1U)];
}

bool ringo_zram_rs_page_same_filled(const u64 *words, u64 *element_out)
{
	u64 elem = 0ULL;

	if (!words)
		return false;
	if (zram_page_same_filled_u64(words, &elem)) {
		if (element_out)
			*element_out = elem;
		atomic64_inc(&zram_cpu_slot()->same_filled_hits);
		return true;
	}
	return false;
}

s32 ringo_zram_rs_choose_comp_prio(const u8 *page_bytes,
				   bool primary_is_fast,
				   u32 fast_prio,
				   u32 dense_prio,
				   u8 bore_score,
				   bool is_kthread)
{
	bool enabled = READ_ONCE(ringo_zram_enable) != 0;
	bool entropy_on;
	bool high_entropy = false;
	u32 eff_fast, eff_dense;
	struct zram_tier_decision decision;
	struct percpu_zram_stats *slot = zram_cpu_slot();

	if (!enabled) {
		atomic64_inc(&slot->fallback_primary);
		return 0;
	}

	entropy_on = READ_ONCE(ringo_zram_entropy_bypass) != 0;
	if (entropy_on && page_bytes)
		high_entropy = zram_probe_incompressible(page_bytes);

	eff_fast = primary_is_fast ? 0U : fast_prio;
	eff_dense = !primary_is_fast ? 0U : dense_prio;
	decision = zram_select_tier(enabled, entropy_on,
				    READ_ONCE(ringo_zram_interactive_bore_max),
				    high_entropy, eff_fast, eff_dense,
				    bore_score, is_kthread);

	if (decision.kind == ZRAM_TIER_FAST)
		atomic64_inc(&slot->fast_tier_writes);
	else if (decision.kind == ZRAM_TIER_DENSE)
		atomic64_inc(&slot->dense_tier_writes);
	else
		atomic64_inc(&slot->entropy_bypasses);

	return zram_decision_as_c_prio(decision);
}

void ringo_zram_rs_get_stats(struct ringo_zram_stats *out)
{
	u32 i;

	if (!out)
		return;
	memset(out, 0, sizeof(*out));
	for (i = 0; i < PERCPU_ZRAM_SLOTS; i++) {
		out->same_filled_hits += (u64)atomic64_read(&percpu_zram_stats[i].same_filled_hits);
		out->fast_tier_writes += (u64)atomic64_read(&percpu_zram_stats[i].fast_tier_writes);
		out->dense_tier_writes += (u64)atomic64_read(&percpu_zram_stats[i].dense_tier_writes);
		out->entropy_bypasses += (u64)atomic64_read(&percpu_zram_stats[i].entropy_bypasses);
		out->fallback_primary += (u64)atomic64_read(&percpu_zram_stats[i].fallback_primary);
	}
}

#endif /* CONFIG_RINGO_ZRAM_RS */
