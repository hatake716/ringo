/* SPDX-License-Identifier: GPL-2.0 */
#ifndef _LINUX_RINGO_NET_H
#define _LINUX_RINGO_NET_H

#include <linux/types.h>

#define RINGO_NET_VERSION	"3.0.0-ringo4-gpucc"

struct sk_buff;

struct ringo_net_stats {
	u64 band_counts[3];
	u64 interactive_promotions;
	u64 bulk_demotions;
};

#ifdef CONFIG_RINGO_NET_RS

extern u8  ringo_net_bore_fq;
extern u8  ringo_net_interactive_bore_max;
extern u32 ringo_net_small_pkt_bytes;

extern u8   ringo_net_rs_classify_band(u8 base_band, u32 skb_len,
				       u32 flow_hash,
				       bool is_udp, bool is_tcp,
				       u8 dscp, u8 bore_score, bool in_task);
extern void ringo_net_rs_get_stats(struct ringo_net_stats *out);

extern u8 ringo_net_fq_classify_band(const struct sk_buff *skb, u8 base_band);

#else /* !CONFIG_RINGO_NET_RS */

static inline u8 ringo_net_fq_classify_band(const struct sk_buff *skb, u8 base_band)
{
	return base_band;
}

#endif /* CONFIG_RINGO_NET_RS */

#endif /* _LINUX_RINGO_NET_H */
