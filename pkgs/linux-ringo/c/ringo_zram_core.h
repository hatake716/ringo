/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Pure, allocation-free C core for Ringo ZRAM tiered compression, fast
 * same-element page detector, and 128-sample 3-feature popcnt entropy probe.
 */
#ifndef _LINUX_RINGO_ZRAM_CORE_H
#define _LINUX_RINGO_ZRAM_CORE_H

#ifdef __KERNEL__
#include <linux/ringo_core_types.h>
#else
#include "ringo_core_types.h"
#endif

#define DEFAULT_ZRAM_ENABLE			1U
#define DEFAULT_ZRAM_INTERACTIVE_BORE_MAX	12U
#define DEFAULT_ZRAM_ENTROPY_BYPASS		1U

#define ZRAM_ENTROPY_SAMPLES			128U
#define ZRAM_ENTROPY_UNIQUE_THRESHOLD		90U
#define ZRAM_ENTROPY_DELTA_UNIQUE_THRESHOLD	90U
#define ZRAM_ENTROPY_PAIR_THRESHOLD		88U
#define ZRAM_ENTROPY_MAX_RUNS			4U

#define ZRAM_PAGE_U64_WORDS			512U
#define ZRAM_PAGE_BYTES				4096U

enum zram_tier_kind {
	ZRAM_TIER_FAST = 0,
	ZRAM_TIER_DENSE = 1,
	ZRAM_TIER_BYPASS = 2,
};

struct zram_tier_decision {
	u8 kind;
	u32 prio;
};

static inline s32 zram_decision_as_c_prio(struct zram_tier_decision d)
{
	if (d.kind == ZRAM_TIER_BYPASS)
		return -1;
	return (s32)d.prio;
}

static inline bool zram_page_same_filled_u64(const u64 *words, u64 *element_out)
{
	u64 val = words[0];
	u64 head;
	u32 i;

	head = (words[1] ^ val) | (words[2] ^ val) | (words[3] ^ val) |
	       (words[4] ^ val) | (words[5] ^ val) | (words[6] ^ val) |
	       (words[7] ^ val);
	if (head != 0ULL)
		return false;

	for (i = 8U; i < ZRAM_PAGE_U64_WORDS; i += 8U) {
		u64 d0 = (words[i] ^ val) | (words[i + 1U] ^ val) |
			 (words[i + 2U] ^ val) | (words[i + 3U] ^ val);
		u64 d1 = (words[i + 4U] ^ val) | (words[i + 5U] ^ val) |
			 (words[i + 6U] ^ val) | (words[i + 7U] ^ val);

		if ((d0 | d1) != 0ULL)
			return false;
	}
	if (element_out)
		*element_out = val;
	return true;
}

static inline bool zram_probe_incompressible(const u8 *bytes)
{
	u64 seen[4] = { 0ULL, 0ULL, 0ULL, 0ULL };
	u64 seen_delta[4] = { 0ULL, 0ULL, 0ULL, 0ULL };
	u64 seen_pair[4] = { 0ULL, 0ULL, 0ULL, 0ULL };
	u32 runs = 0U;
	u32 unique, delta_unique, pair_unique;
	u32 i;

	for (i = 0U; i < ZRAM_ENTROPY_SAMPLES; i++) {
		u32 pos = (i * 31U + (i >> 2)) & (ZRAM_PAGE_BYTES - 2U);
		u8 b0 = bytes[pos];
		u8 b1 = bytes[pos + 1U];
		u8 d = (u8)(b1 - b0);
		u32 pair = ((u32)b0) | (((u32)b1) << 8);
		u32 h = (pair * 0x9e3779b1U) >> 24;

		seen[b0 >> 6] |= 1ULL << (b0 & 63U);
		seen_delta[d >> 6] |= 1ULL << (d & 63U);
		seen_pair[h >> 6] |= 1ULL << (h & 63U);
		if (b0 == b1)
			runs++;
	}

	unique = ringo_popcnt64(seen[0]) + ringo_popcnt64(seen[1]) +
		 ringo_popcnt64(seen[2]) + ringo_popcnt64(seen[3]);
	delta_unique = ringo_popcnt64(seen_delta[0]) + ringo_popcnt64(seen_delta[1]) +
		       ringo_popcnt64(seen_delta[2]) + ringo_popcnt64(seen_delta[3]);
	pair_unique = ringo_popcnt64(seen_pair[0]) + ringo_popcnt64(seen_pair[1]) +
		      ringo_popcnt64(seen_pair[2]) + ringo_popcnt64(seen_pair[3]);

	return unique >= ZRAM_ENTROPY_UNIQUE_THRESHOLD &&
	       delta_unique >= ZRAM_ENTROPY_DELTA_UNIQUE_THRESHOLD &&
	       pair_unique >= ZRAM_ENTROPY_PAIR_THRESHOLD &&
	       runs <= ZRAM_ENTROPY_MAX_RUNS;
}

static inline struct zram_tier_decision zram_select_tier(bool enabled,
							 bool entropy_bypass,
							 u8 interactive_bore_max,
							 bool high_entropy,
							 u32 fast_prio,
							 u32 dense_prio,
							 u8 bore_score,
							 bool is_kthread)
{
	struct zram_tier_decision dec;

	if (!enabled) {
		dec.kind = ZRAM_TIER_DENSE;
		dec.prio = 0U;
		return dec;
	}
	if (entropy_bypass && high_entropy) {
		dec.kind = ZRAM_TIER_BYPASS;
		dec.prio = 0U;
		return dec;
	}
	if (!is_kthread && bore_score <= interactive_bore_max) {
		dec.kind = ZRAM_TIER_FAST;
		dec.prio = fast_prio;
		return dec;
	}
	dec.kind = ZRAM_TIER_DENSE;
	dec.prio = dense_prio;
	return dec;
}

#endif /* _LINUX_RINGO_ZRAM_CORE_H */
