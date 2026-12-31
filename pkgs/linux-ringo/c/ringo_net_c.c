// SPDX-License-Identifier: GPL-2.0
/*
 * Ringo NET-C — pure C in-kernel BORE-FQ packet band classifier and
 * cache-line-aligned per-CPU telemetry.
 */
#include <linux/atomic.h>
#include <linux/cache.h>
#include <linux/kernel.h>
#include <linux/ringo_net.h>
#include <linux/smp.h>
#include <linux/string.h>
#include "ringo_net_core.h"

#ifdef CONFIG_RINGO_NET_RS

u8  ringo_net_bore_fq		   = DEFAULT_NET_BORE_FQ;
u8  ringo_net_interactive_bore_max = DEFAULT_NET_INTERACTIVE_BORE_MAX;
u32 ringo_net_small_pkt_bytes	   = DEFAULT_NET_SMALL_PKT_BYTES;

#define PERCPU_NET_SLOTS 256U
#define FLOW_AVG_SLOTS	 16U

struct percpu_net_stats {
	atomic64_t band_counts[3];
	atomic64_t interactive_promotions;
	atomic64_t bulk_demotions;
	atomic_t   flow_avg[FLOW_AVG_SLOTS];
} ____cacheline_aligned_in_smp;

static struct percpu_net_stats percpu_net_stats[PERCPU_NET_SLOTS];

static inline struct percpu_net_stats *net_cpu_slot(void)
{
	return &percpu_net_stats[raw_smp_processor_id() & (PERCPU_NET_SLOTS - 1U)];
}

u8 ringo_net_rs_classify_band(u8 base_band, u32 skb_len, u32 flow_hash,
			      bool is_udp, bool is_tcp, u8 dscp,
			      u8 bore_score, bool in_task)
{
	struct net_classifier_config cfg = {
		.enabled = READ_ONCE(ringo_net_bore_fq) != 0,
		.interactive_bore_max = READ_ONCE(ringo_net_interactive_bore_max),
		.heavy_bore_min = DEFAULT_NET_HEAVY_BORE_MIN,
		.small_pkt_bytes = READ_ONCE(ringo_net_small_pkt_bytes),
	};
	struct percpu_net_stats *slot = net_cpu_slot();
	u32 fidx = flow_hash & (FLOW_AVG_SLOTS - 1U);
	u32 prev_avg = (u32)atomic_read(&slot->flow_avg[fidx]);
	u32 next_avg;
	u8 band, idx;

	if (flow_hash == 0U) {
		next_avg = 0U;
	} else if (prev_avg == 0U) {
		next_avg = skb_len;
	} else {
		next_avg = (u32)(((u64)prev_avg * 3ULL + (u64)skb_len + 2ULL) >> 2);
	}
	if (flow_hash != 0U)
		atomic_set(&slot->flow_avg[fidx], (int)next_avg);

	band = net_classify_fq_band_flow(base_band, skb_len, prev_avg,
					 is_udp, is_tcp, dscp, bore_score,
					 in_task, &cfg);
	idx = band > 2U ? 2U : band;
	atomic64_set(&slot->band_counts[idx],
		     atomic64_read(&slot->band_counts[idx]) + 1);
	if (band == 0U && base_band != 0U)
		atomic64_set(&slot->interactive_promotions,
			     atomic64_read(&slot->interactive_promotions) + 1);
	else if (band == 2U && base_band != 2U)
		atomic64_set(&slot->bulk_demotions,
			     atomic64_read(&slot->bulk_demotions) + 1);
	return band;
}

void ringo_net_rs_get_stats(struct ringo_net_stats *out)
{
	u32 i, b;

	if (!out)
		return;
	memset(out, 0, sizeof(*out));
	for (i = 0; i < PERCPU_NET_SLOTS; i++) {
		for (b = 0; b < 3U; b++)
			out->band_counts[b] += (u64)atomic64_read(&percpu_net_stats[i].band_counts[b]);
		out->interactive_promotions += (u64)atomic64_read(&percpu_net_stats[i].interactive_promotions);
		out->bulk_demotions += (u64)atomic64_read(&percpu_net_stats[i].bulk_demotions);
	}
}

#endif /* CONFIG_RINGO_NET_RS */
