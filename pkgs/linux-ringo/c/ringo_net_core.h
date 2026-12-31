/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Pure, allocation-free C core for Ringo NET BORE-FQ packet band classifier
 * (3 priority bands: 0 = interactive/low-latency, 1 = normal, 2 = bulk/bg).
 */
#ifndef _LINUX_RINGO_NET_CORE_H
#define _LINUX_RINGO_NET_CORE_H

#ifdef __KERNEL__
#include <linux/ringo_core_types.h>
#else
#include "ringo_core_types.h"
#endif

#define DEFAULT_NET_BORE_FQ		1U
#define DEFAULT_NET_INTERACTIVE_BORE_MAX 12U
#define DEFAULT_NET_HEAVY_BORE_MIN	22U
#define DEFAULT_NET_SMALL_PKT_BYTES	512U
#define NET_UDP_INTERACTIVE_MAX_BYTES	1280U
#define NET_TCP_ACK_MAX_BYTES		96U
#define NET_BULK_MIN_BYTES		1200U

struct net_classifier_config {
	bool enabled;
	u8 interactive_bore_max;
	u8 heavy_bore_min;
	u32 small_pkt_bytes;
};

static inline struct net_classifier_config net_classifier_default_config(void)
{
	struct net_classifier_config cfg = {
		.enabled = DEFAULT_NET_BORE_FQ != 0U,
		.interactive_bore_max = DEFAULT_NET_INTERACTIVE_BORE_MAX,
		.heavy_bore_min = DEFAULT_NET_HEAVY_BORE_MIN,
		.small_pkt_bytes = DEFAULT_NET_SMALL_PKT_BYTES,
	};
	return cfg;
}

static inline u8 net_classify_fq_band(u8 base_band, u32 skb_len,
				      bool is_udp, bool is_tcp,
				      u8 dscp, u8 score, bool in_task,
				      const struct net_classifier_config *cfg)
{
	u8 clamped = base_band > 2U ? 2U : base_band;

	if (!cfg->enabled)
		return clamped;
	if (dscp >= 46U)
		return 0U;
	if (dscp == 8U || dscp == 1U)
		return 2U;
	if (clamped != 1U)
		return clamped;
	if (is_tcp && skb_len <= NET_TCP_ACK_MAX_BYTES)
		return 0U;
	if (in_task) {
		if (score <= cfg->interactive_bore_max &&
		    (skb_len <= cfg->small_pkt_bytes ||
		     (is_udp && skb_len <= NET_UDP_INTERACTIVE_MAX_BYTES)))
			return 0U;
		if (score >= cfg->heavy_bore_min && skb_len >= NET_BULK_MIN_BYTES)
			return 2U;
	}
	return clamped;
}

static inline u8 net_classify_fq_band_flow(u8 base_band, u32 skb_len,
					   u32 flow_avg_len,
					   bool is_udp, bool is_tcp,
					   u8 dscp, u8 score, bool in_task,
					   const struct net_classifier_config *cfg)
{
	u8 clamped = base_band > 2U ? 2U : base_band;

	if (!cfg->enabled)
		return clamped;
	if (dscp >= 46U)
		return 0U;
	if (dscp == 8U || dscp == 1U)
		return 2U;
	if (clamped != 1U)
		return clamped;
	if (is_tcp && skb_len <= NET_TCP_ACK_MAX_BYTES)
		return 0U;
	if (flow_avg_len >= NET_BULK_MIN_BYTES) {
		if (in_task && score >= cfg->heavy_bore_min && skb_len >= NET_BULK_MIN_BYTES)
			return 2U;
		return clamped;
	}
	return net_classify_fq_band(base_band, skb_len, is_udp, is_tcp,
				    dscp, score, in_task, cfg);
}

#endif /* _LINUX_RINGO_NET_CORE_H */
