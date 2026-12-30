// SPDX-License-Identifier: GPL-2.0
/*
 * Zero-allocation, lock-free packet header extractor and sysctl/proc bridge
 * for Ringo NET-RS (`sch_fq` BORE-aware packet classifier).
 */
#include <linux/export.h>
#include <linux/if_ether.h>
#include <linux/in.h>
#include <linux/init.h>
#include <linux/ip.h>
#include <linux/ipv6.h>
#include <linux/proc_fs.h>
#include <linux/ringo_net.h>
#ifdef CONFIG_SCHED_BORE
#include <linux/sched/bore.h>
#endif
#include <linux/seq_file.h>
#include <linux/skbuff.h>
#include <linux/sysctl.h>

#ifdef CONFIG_RINGO_NET_RS

u8 ringo_net_fq_classify_band(const struct sk_buff *skb, u8 base_band)
{
	bool is_udp = false, is_tcp = false;
	bool task_ctx = in_task();
	u8 dscp = 0, score = 0;
	u8 proto = 0;

	int nh_off = skb_network_offset(skb);

	if (likely(nh_off >= 0)) {
		unsigned int off = (unsigned int)nh_off;

		if (skb->protocol == htons(ETH_P_IP) &&
		    off + sizeof(struct iphdr) <= skb_headlen(skb)) {
			const struct iphdr *iph = (const struct iphdr *)(skb->data + off);

			dscp = iph->tos >> 2;
			proto = iph->protocol;
		} else if (skb->protocol == htons(ETH_P_IPV6) &&
			   off + sizeof(struct ipv6hdr) <= skb_headlen(skb)) {
			const struct ipv6hdr *ip6h = (const struct ipv6hdr *)(skb->data + off);

			dscp = ((ip6h->priority << 4) | (ip6h->flow_lbl[0] >> 4)) >> 2;
			proto = ip6h->nexthdr;
		}
	}

	if (proto == IPPROTO_UDP)
		is_udp = true;
	else if (proto == IPPROTO_TCP)
		is_tcp = true;

#ifdef CONFIG_SCHED_BORE
	if (task_ctx)
		score = bore_score(current);
#endif

	return ringo_net_rs_classify_band(base_band, skb->len,
					  skb_get_hash_raw(skb),
					  is_udp, is_tcp, dscp, score, task_ctx);
}
EXPORT_SYMBOL_GPL(ringo_net_fq_classify_band);

#ifdef CONFIG_SYSCTL
static int ringo_net_max_bore = 39;
static int ringo_net_max_pkt = 65535;

static struct ctl_table ringo_net_sysctls[] = {
	{
		.procname	= "ringo_net_bore_fq",
		.data		= &ringo_net_bore_fq,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_ONE,
	},
	{
		.procname	= "ringo_net_interactive_bore_max",
		.data		= &ringo_net_interactive_bore_max,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= &ringo_net_max_bore,
	},
	{
		.procname	= "ringo_net_small_pkt_bytes",
		.data		= &ringo_net_small_pkt_bytes,
		.maxlen		= sizeof(u32),
		.mode		= 0644,
		.proc_handler	= proc_douintvec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= &ringo_net_max_pkt,
	},
};

static int __init ringo_net_sysctl_init(void)
{
	register_sysctl_init("kernel", ringo_net_sysctls);
	return 0;
}
late_initcall(ringo_net_sysctl_init);
#endif

#ifdef CONFIG_PROC_FS
static int ringo_net_proc_show(struct seq_file *m, void *v)
{
	struct ringo_net_stats s;

	ringo_net_rs_get_stats(&s);
	seq_printf(m,
		   "# ringo-net-rs %s bore_fq=%u interactive_bore_max=%u small_pkt_bytes=%u\n"
		   "band0=%llu band1=%llu band2=%llu interactive_promotions=%llu bulk_demotions=%llu\n",
		   RINGO_NET_VERSION,
		   READ_ONCE(ringo_net_bore_fq),
		   READ_ONCE(ringo_net_interactive_bore_max),
		   READ_ONCE(ringo_net_small_pkt_bytes),
		   s.band_counts[0], s.band_counts[1], s.band_counts[2],
		   s.interactive_promotions, s.bulk_demotions);
	return 0;
}

static int __init ringo_net_proc_init(void)
{
	return proc_create_single("ringo_net", 0444, NULL, ringo_net_proc_show) ? 0 : -ENOMEM;
}
fs_initcall(ringo_net_proc_init);
#endif

#endif /* CONFIG_RINGO_NET_RS */
