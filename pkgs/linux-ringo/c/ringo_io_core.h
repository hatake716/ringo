/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Pure, allocation-free C core for Ringo BORE-IO 5-domain NVMe `blk-mq`
 * scheduler policy, Little's Law PD queue-depth control, and dispatch selection.
 */
#ifndef _LINUX_RINGO_IO_CORE_H
#define _LINUX_RINGO_IO_CORE_H

#ifdef __KERNEL__
#include <linux/ringo_core_types.h>
#include <linux/ringo_io.h>
#else
#include "ringo_core_types.h"
#endif

#ifndef BORE_IO_NUM_DOMAINS
#define BORE_IO_NUM_DOMAINS		5U
#endif
#ifndef BORE_IO_LATENCY_BUCKETS
#define BORE_IO_LATENCY_BUCKETS		8U
#endif

#define IO_DOMAIN_INTERACTIVE_READ	0U
#define IO_DOMAIN_NORMAL_READ		1U
#define IO_DOMAIN_SYNC_WRITE		2U
#define IO_DOMAIN_ASYNC_WRITE		3U
#define IO_DOMAIN_DISCARD_OTHER		4U

#define IO_OP_READ			0U
#define IO_OP_WRITE			1U
#define IO_OP_DISCARD_OR_OTHER		2U

#define DEFAULT_IO_INTERACTIVE_BORE_MAX	12U
#define DEFAULT_IO_IREAD_TARGET_US	1000U

static const u32 BORE_IO_MAX_DEPTH[BORE_IO_NUM_DOMAINS] = { 256U, 128U, 128U, 64U, 32U };
static const u32 BORE_IO_MIN_DEPTH[BORE_IO_NUM_DOMAINS] = { 8U, 2U, 2U, 2U, 1U };
static const u32 BORE_IO_BATCH_SIZE[BORE_IO_NUM_DOMAINS] = { 16U, 8U, 8U, 4U, 1U };
static const u64 BORE_IO_DEFAULT_TARGET_NS[BORE_IO_NUM_DOMAINS] = {
	1000000ULL,
	3000000ULL,
	5000000ULL,
	12000000ULL,
	0ULL,
};

static inline u32 io_classify_domain(u32 op_kind, bool is_sync,
				     u8 score, u8 interactive_max)
{
	if (op_kind == IO_OP_READ)
		return (is_sync && score <= interactive_max)
			? IO_DOMAIN_INTERACTIVE_READ : IO_DOMAIN_NORMAL_READ;
	if (op_kind == IO_OP_WRITE)
		return is_sync ? IO_DOMAIN_SYNC_WRITE : IO_DOMAIN_ASYNC_WRITE;
	return IO_DOMAIN_DISCARD_OTHER;
}

static inline u32 io_latency_bucket_lzcnt(u64 lat_ns, u64 target_ns)
{
	if (lat_ns == 0ULL || target_ns == 0ULL)
		return 0U;
	if (lat_ns <= (target_ns >> 2))
		return 0U;
	if (lat_ns <= (target_ns >> 1))
		return 1U;
	if (lat_ns <= ringo_sat_sub_u64(target_ns, target_ns >> 2))
		return 2U;
	if (lat_ns <= target_ns)
		return 3U;
	if (lat_ns <= ringo_sat_mul_u64(target_ns, 2ULL))
		return 4U;
	if (lat_ns <= ringo_sat_mul_u64(target_ns, 4ULL))
		return 5U;
	if (lat_ns <= ringo_sat_mul_u64(target_ns, 8ULL))
		return 6U;
	return 7U;
}

static inline s32 io_calc_p99_bucket(const u32 *buckets)
{
	u64 total = 0ULL, threshold, running = 0ULL;
	u32 i, b;

	for (i = 0U; i < BORE_IO_LATENCY_BUCKETS; i++)
		total += (u64)buckets[i];
	if (total == 0ULL)
		return -1;
	threshold = (total * 99ULL + 99ULL) / 100ULL;
	for (b = 0U; b < BORE_IO_LATENCY_BUCKETS; b++) {
		running += (u64)buckets[b];
		if (running >= threshold)
			return (s32)b;
	}
	return (s32)(BORE_IO_LATENCY_BUCKETS - 1U);
}

static inline u32 io_calc_adjusted_depth_pd(u32 domain,
					    u32 cur_depth,
					    u32 p99_bucket,
					    u32 prev_p99_bucket,
					    bool iread_bad)
{
	u32 idx = domain < BORE_IO_NUM_DOMAINS ? domain : (BORE_IO_NUM_DOMAINS - 1U);
	u32 min_d = BORE_IO_MIN_DEPTH[idx];
	u32 max_d = BORE_IO_MAX_DEPTH[idx];
	bool trending_worse = p99_bucket > prev_p99_bucket;
	u32 next = cur_depth;

	if (domain == IO_DOMAIN_INTERACTIVE_READ) {
		if (p99_bucket >= 4U)
			next = max_d;
		else
			next = ringo_sat_add_u32(cur_depth, max_d >> 3);
	} else if (iread_bad) {
		if (domain == IO_DOMAIN_ASYNC_WRITE || domain == IO_DOMAIN_DISCARD_OTHER)
			next = cur_depth >> 1;
		else
			next = ringo_sat_sub_u32(cur_depth, cur_depth >> 2);
	} else if (p99_bucket >= 4U) {
		u32 shift = p99_bucket >= 6U ? 1U : (p99_bucket == 5U ? 2U : 3U);
		u32 cut = cur_depth >> shift;

		next = ringo_sat_sub_u32(cur_depth, cut == 0U ? 1U : cut);
	} else if (p99_bucket == 3U && trending_worse) {
		next = cur_depth;
	} else if (p99_bucket <= 2U) {
		u32 raw_step = max_d >> 4;
		u32 step;

		if (trending_worse) {
			u32 half = raw_step >> 1;

			step = half == 0U ? 1U : half;
		} else {
			step = raw_step;
		}
		next = ringo_sat_add_u32(cur_depth, step == 0U ? 1U : step);
	}

	if (next < min_d)
		return min_d;
	if (next > max_d)
		return max_d;
	return next;
}

static inline u32 io_calc_adjusted_depth(u32 domain, u32 cur_depth,
					 u32 p99_bucket, bool iread_bad)
{
	return io_calc_adjusted_depth_pd(domain, cur_depth, p99_bucket, p99_bucket, iread_bad);
}

static inline bool io_pick_dispatch_domain(u32 cur_domain,
					   u32 batching,
					   u32 non_empty_mask,
					   u32 *domain_out,
					   bool *new_batch_out)
{
	u32 cur, step;

	if (non_empty_mask == 0U)
		return false;

	cur = cur_domain < BORE_IO_NUM_DOMAINS ? cur_domain : 0U;
	if ((non_empty_mask & (1U << cur)) != 0U && batching < BORE_IO_BATCH_SIZE[cur]) {
		*domain_out = cur;
		*new_batch_out = false;
		return true;
	}
	if ((non_empty_mask & (1U << IO_DOMAIN_INTERACTIVE_READ)) != 0U &&
	    (cur != IO_DOMAIN_INTERACTIVE_READ ||
	     non_empty_mask == (1U << IO_DOMAIN_INTERACTIVE_READ))) {
		*domain_out = IO_DOMAIN_INTERACTIVE_READ;
		*new_batch_out = true;
		return true;
	}
	for (step = 1U; step <= BORE_IO_NUM_DOMAINS; step++) {
		u32 cand = (cur + step) % BORE_IO_NUM_DOMAINS;

		if ((non_empty_mask & (1U << cand)) != 0U) {
			*domain_out = cand;
			*new_batch_out = true;
			return true;
		}
	}
	return false;
}

#endif /* _LINUX_RINGO_IO_CORE_H */
