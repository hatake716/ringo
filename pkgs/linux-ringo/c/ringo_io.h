/* SPDX-License-Identifier: GPL-2.0 */
#ifndef _LINUX_RINGO_IO_H
#define _LINUX_RINGO_IO_H

#include <linux/types.h>

#define RINGO_IO_VERSION		"3.0.0-ringo4-gpucc"
#define BORE_IO_NUM_DOMAINS		5
#define BORE_IO_LATENCY_BUCKETS		8

enum bore_io_domain {
	BORE_IO_INTERACTIVE_READ	= 0,
	BORE_IO_NORMAL_READ		= 1,
	BORE_IO_SYNC_WRITE		= 2,
	BORE_IO_ASYNC_WRITE		= 3,
	BORE_IO_DISCARD_OTHER		= 4,
};

struct ringo_io_stats {
	u64 dispatched[BORE_IO_NUM_DOMAINS];
	u64 iread_priority_picks;
	u64 throttle_adjusts;
};

#ifdef CONFIG_IOSCHED_BORE_RS

extern u8  ringo_io_interactive_bore_max;
extern u32 ringo_io_iread_target_us;

extern u32  ringo_io_rs_classify_domain(u32 op_kind, bool is_sync, u8 bore_score);
extern u32  ringo_io_rs_latency_bucket(u64 lat_ns, u64 target_ns);
extern u32  ringo_io_rs_adjust_depth(u32 domain, u32 cur_depth,
				     u32 p99_bucket, u32 prev_p99_bucket,
				     bool iread_bad);
extern u32  ringo_io_rs_pick_domain(u32 cur_domain, u32 batching,
				    u32 non_empty_mask, bool *started_new_batch);
extern u32  ringo_io_rs_default_depth(u32 domain);
extern u32  ringo_io_rs_batch_size(u32 domain);
extern u64  ringo_io_rs_target_ns(u32 domain);
extern void ringo_io_rs_record_dispatch(u32 domain, bool iread_preempt);
extern void ringo_io_rs_record_throttle(void);
extern void ringo_io_rs_get_stats(struct ringo_io_stats *out);

#endif /* CONFIG_IOSCHED_BORE_RS */

#endif /* _LINUX_RINGO_IO_H */
