/* SPDX-License-Identifier: GPL-2.0 */
#ifndef _LINUX_RINGO_ZRAM_H
#define _LINUX_RINGO_ZRAM_H

#include <linux/types.h>

#define RINGO_ZRAM_VERSION	"3.0.0-ringo4-gpucc"

struct ringo_zram_stats {
	u64 same_filled_hits;
	u64 fast_tier_writes;
	u64 dense_tier_writes;
	u64 entropy_bypasses;
	u64 fallback_primary;
};

#ifdef CONFIG_RINGO_ZRAM_RS

extern u8 ringo_zram_enable;
extern u8 ringo_zram_interactive_bore_max;
extern u8 ringo_zram_entropy_bypass;

/* Built-in Rust entry points (drivers/block/ringo_zram_rs.rs). */
extern bool ringo_zram_rs_page_same_filled(const u64 *words, u64 *element_out);
extern s32  ringo_zram_rs_choose_comp_prio(const u8 *page_bytes,
					   bool primary_is_fast,
					   u32 fast_prio,
					   u32 dense_prio,
					   u8 bore_score,
					   bool is_kthread);
extern void ringo_zram_rs_get_stats(struct ringo_zram_stats *out);

/* EXPORT_SYMBOL_GPL API for zram.ko (drivers/block/ringo_zram_ffi.c). */
extern bool ringo_zram_page_same_filled(const void *mem, unsigned long *element);
extern int  ringo_zram_choose_comp_prio(const void *mem,
					bool primary_is_fast,
					u32 fast_prio,
					u32 dense_prio,
					u8 bore_score,
					bool is_kthread);

#else /* !CONFIG_RINGO_ZRAM_RS */

static inline int ringo_zram_choose_comp_prio(const void *mem,
					      bool primary_is_fast,
					      u32 fast_prio,
					      u32 dense_prio,
					      u8 bore_score,
					      bool is_kthread)
{
	return 0;
}

#endif /* CONFIG_RINGO_ZRAM_RS */

#endif /* _LINUX_RINGO_ZRAM_H */
