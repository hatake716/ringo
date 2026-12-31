// SPDX-License-Identifier: GPL-2.0
/*
 * Ringo BORE-IO — pure C in-kernel NVMe `blk-mq` scheduler policy,
 * latency histogram bucketing, and per-CPU cache-line-aligned telemetry.
 */
#include <linux/atomic.h>
#include <linux/cache.h>
#include <linux/kernel.h>
#include <linux/ringo_io.h>
#include <linux/smp.h>
#include <linux/string.h>
#include "ringo_io_core.h"

#ifdef CONFIG_IOSCHED_BORE_RS

u8  ringo_io_interactive_bore_max = DEFAULT_IO_INTERACTIVE_BORE_MAX;
u32 ringo_io_iread_target_us	  = DEFAULT_IO_IREAD_TARGET_US;

#define PERCPU_IO_SLOTS 256U

struct percpu_io_stats {
	atomic64_t dispatched[BORE_IO_NUM_DOMAINS];
	atomic64_t iread_priority_picks;
	atomic64_t throttle_adjusts;
} ____cacheline_aligned_in_smp;

static struct percpu_io_stats percpu_io_stats[PERCPU_IO_SLOTS];

static inline struct percpu_io_stats *io_cpu_slot(void)
{
	return &percpu_io_stats[raw_smp_processor_id() & (PERCPU_IO_SLOTS - 1U)];
}

u32 ringo_io_rs_classify_domain(u32 op_kind, bool is_sync, u8 bore_score)
{
	return io_classify_domain(op_kind, is_sync, bore_score,
				  READ_ONCE(ringo_io_interactive_bore_max));
}

u32 ringo_io_rs_latency_bucket(u64 lat_ns, u64 target_ns)
{
	return io_latency_bucket_lzcnt(lat_ns, target_ns);
}

u32 ringo_io_rs_adjust_depth(u32 domain, u32 cur_depth,
			     u32 p99_bucket, u32 prev_p99_bucket,
			     bool iread_bad)
{
	return io_calc_adjusted_depth_pd(domain, cur_depth, p99_bucket,
					 prev_p99_bucket, iread_bad);
}

u32 ringo_io_rs_pick_domain(u32 cur_domain, u32 batching,
			    u32 non_empty_mask, bool *started_new_batch)
{
	u32 dom = BORE_IO_NUM_DOMAINS;
	bool new_batch = false;

	if (io_pick_dispatch_domain(cur_domain, batching, non_empty_mask,
				    &dom, &new_batch)) {
		if (started_new_batch)
			*started_new_batch = new_batch;
		return dom;
	}
	return BORE_IO_NUM_DOMAINS;
}

u32 ringo_io_rs_default_depth(u32 domain)
{
	if (domain < BORE_IO_NUM_DOMAINS)
		return BORE_IO_MAX_DEPTH[domain];
	return BORE_IO_MAX_DEPTH[BORE_IO_NUM_DOMAINS - 1U];
}

u32 ringo_io_rs_batch_size(u32 domain)
{
	if (domain < BORE_IO_NUM_DOMAINS)
		return BORE_IO_BATCH_SIZE[domain];
	return 1U;
}

u64 ringo_io_rs_target_ns(u32 domain)
{
	if (domain == IO_DOMAIN_INTERACTIVE_READ)
		return (u64)READ_ONCE(ringo_io_iread_target_us) * 1000ULL;
	if (domain < BORE_IO_NUM_DOMAINS)
		return BORE_IO_DEFAULT_TARGET_NS[domain];
	return 0ULL;
}

void ringo_io_rs_record_dispatch(u32 domain, bool iread_preempt)
{
	struct percpu_io_stats *slot = io_cpu_slot();

	if (domain < BORE_IO_NUM_DOMAINS)
		atomic64_inc(&slot->dispatched[domain]);
	if (iread_preempt)
		atomic64_inc(&slot->iread_priority_picks);
}

void ringo_io_rs_record_throttle(void)
{
	atomic64_inc(&io_cpu_slot()->throttle_adjusts);
}

void ringo_io_rs_get_stats(struct ringo_io_stats *out)
{
	u32 i, d;

	if (!out)
		return;
	memset(out, 0, sizeof(*out));
	for (i = 0; i < PERCPU_IO_SLOTS; i++) {
		for (d = 0; d < BORE_IO_NUM_DOMAINS; d++)
			out->dispatched[d] += (u64)atomic64_read(&percpu_io_stats[i].dispatched[d]);
		out->iread_priority_picks += (u64)atomic64_read(&percpu_io_stats[i].iread_priority_picks);
		out->throttle_adjusts += (u64)atomic64_read(&percpu_io_stats[i].throttle_adjusts);
	}
}

#endif /* CONFIG_IOSCHED_BORE_RS */
