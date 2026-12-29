// SPDX-License-Identifier: GPL-2.0
/*
 * Ringo BORE-IO blk-mq elevator bridge (`bore-io`): 5-domain BORE-aware
 * NVMe I/O scheduler delegating classification, `lzcnt` latency bucketing,
 * p99 queue-depth adjustment, and starvation-free dispatch domain selection
 * to `block/bore_io_rs.rs`.
 */
#include <linux/blkdev.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/module.h>
#include <linux/proc_fs.h>
#include <linux/ringo_io.h>
#include <linux/sbitmap.h>
#ifdef CONFIG_SCHED_BORE
#include <linux/sched/bore.h>
#endif
#include <linux/seq_file.h>
#include <linux/sysctl.h>

#include "blk.h"
#include "blk-mq.h"
#include "blk-mq-sched.h"
#include "elevator.h"

#ifdef CONFIG_IOSCHED_BORE_RS

enum {
	BORE_IO_DEFAULT_ASYNC_PERCENT = 75,
};

struct bore_io_cpu_latency {
	atomic_t buckets[BORE_IO_DISCARD_OTHER][BORE_IO_LATENCY_BUCKETS];
};

struct bore_io_ctx_queue {
	spinlock_t lock;
	struct list_head rq_list[BORE_IO_NUM_DOMAINS];
} ____cacheline_aligned_in_smp;

struct bore_io_queue_data {
	struct request_queue *q;
	struct sbitmap_queue domain_tokens[BORE_IO_NUM_DOMAINS];
	struct bore_io_cpu_latency __percpu *cpu_latency;
	struct timer_list timer;
	unsigned int latency_buckets[BORE_IO_DISCARD_OTHER][BORE_IO_LATENCY_BUCKETS];
	unsigned long latency_timeout[BORE_IO_DISCARD_OTHER];
	int domain_p99[BORE_IO_DISCARD_OTHER];
	int prev_domain_p99[BORE_IO_DISCARD_OTHER];
};

struct bore_io_hctx_data {
	spinlock_t lock;
	struct list_head rqs[BORE_IO_NUM_DOMAINS];
	unsigned int cur_domain;
	unsigned int batching;
	struct bore_io_ctx_queue *kcqs;
	struct sbitmap kcq_map[BORE_IO_NUM_DOMAINS];
	struct sbq_wait domain_wait[BORE_IO_NUM_DOMAINS];
	struct sbq_wait_state *domain_ws[BORE_IO_NUM_DOMAINS];
	atomic_t wait_index[BORE_IO_NUM_DOMAINS];
};

static inline u32 bore_io_op_kind(blk_opf_t opf)
{
	switch (opf & REQ_OP_MASK) {
	case REQ_OP_READ:
		return 0;
	case REQ_OP_WRITE:
		return 1;
	default:
		return 2;
	}
}

static inline u32 bore_io_classify_opf(blk_opf_t opf)
{
	u8 score = 0;

#ifdef CONFIG_SCHED_BORE
	score = bore_score(current);
#endif
	return ringo_io_rs_classify_domain(bore_io_op_kind(opf),
					   op_is_sync(opf), score);
}

static inline int rq_get_token(struct request *rq)
{
	return (int)((long)rq->elv.priv[0] & 0xffff) - 1;
}

static inline u32 rq_get_domain(struct request *rq)
{
	return ((unsigned long)rq->elv.priv[0] >> 16) & 0xff;
}

static inline void rq_set_token_domain(struct request *rq, int token, u32 domain)
{
	unsigned long packed = ((unsigned long)(domain & 0xff) << 16) |
			       ((unsigned long)(token + 1) & 0xffff);
	rq->elv.priv[0] = (void *)packed;
}

static void bore_io_resize_domain(struct bore_io_queue_data *bqd,
				  u32 domain, u32 depth)
{
	u32 max_d = ringo_io_rs_default_depth(domain);

	depth = clamp(depth, 1U, max_d);
	if (depth != bqd->domain_tokens[domain].sb.depth) {
		sbitmap_queue_resize(&bqd->domain_tokens[domain], depth);
		ringo_io_rs_record_throttle();
	}
}

static int bore_io_calc_p99(struct bore_io_queue_data *bqd, u32 domain)
{
	unsigned int *buckets = bqd->latency_buckets[domain];
	unsigned int b, samples = 0, target;

	for (b = 0; b < BORE_IO_LATENCY_BUCKETS; b++)
		samples += buckets[b];
	if (!samples)
		return -1;
	if (!bqd->latency_timeout[domain])
		bqd->latency_timeout[domain] = max(jiffies + HZ, 1UL);
	if (samples < 256 && time_is_after_jiffies(bqd->latency_timeout[domain]))
		return -1;
	bqd->latency_timeout[domain] = 0;

	target = DIV_ROUND_UP(samples * 99, 100);
	for (b = 0; b < BORE_IO_LATENCY_BUCKETS - 1; b++) {
		if (buckets[b] >= target)
			break;
		target -= buckets[b];
	}
	memset(buckets, 0, sizeof(bqd->latency_buckets[domain]));
	return (int)b;
}

static void bore_io_timer_fn(struct timer_list *t)
{
	struct bore_io_queue_data *bqd = timer_container_of(bqd, t, timer);
	bool iread_bad = false;
	u32 d, b;
	int cpu;

	for_each_possible_cpu(cpu) {
		struct bore_io_cpu_latency *lat = per_cpu_ptr(bqd->cpu_latency, cpu);

		for (d = 0; d < BORE_IO_DISCARD_OTHER; d++) {
			for (b = 0; b < BORE_IO_LATENCY_BUCKETS; b++)
				bqd->latency_buckets[d][b] +=
					atomic_xchg(&lat->buckets[d][b], 0);
		}
	}

	for (d = 0; d < BORE_IO_DISCARD_OTHER; d++) {
		int p99 = bore_io_calc_p99(bqd, d);

		if (p99 >= 0) {
			bqd->prev_domain_p99[d] = bqd->domain_p99[d];
			bqd->domain_p99[d] = p99;
		}
		if (d == BORE_IO_INTERACTIVE_READ && bqd->domain_p99[d] >= 4)
			iread_bad = true;
	}

	for (d = 0; d < BORE_IO_DISCARD_OTHER; d++) {
		int p99 = bqd->domain_p99[d];
		int prev_p99 = bqd->prev_domain_p99[d];
		u32 cur_d, next_d;

		if (p99 < 0 && !iread_bad)
			continue;
		cur_d = bqd->domain_tokens[d].sb.depth;
		next_d = ringo_io_rs_adjust_depth(d, cur_d,
						  p99 >= 0 ? (u32)p99 : 0,
						  prev_p99 >= 0 ? (u32)prev_p99 : (p99 >= 0 ? (u32)p99 : 0),
						  iread_bad);
		bore_io_resize_domain(bqd, d, next_d);
	}
}

static int bore_io_domain_wake(wait_queue_entry_t *wqe, unsigned mode,
			       int flags, void *key)
{
	struct blk_mq_hw_ctx *hctx = READ_ONCE(wqe->private);
	struct sbq_wait *wait = container_of(wqe, struct sbq_wait, wait);

	sbitmap_del_wait_queue(wait);
	blk_mq_run_hw_queue(hctx, true);
	return 1;
}

static void bore_io_depth_updated(struct request_queue *q)
{
	blk_mq_set_min_shallow_depth(q, q->async_depth);
}

static int bore_io_init_sched(struct request_queue *q, struct elevator_queue *eq)
{
	blk_stat_enable_accounting(q);
	blk_queue_flag_clear(QUEUE_FLAG_SQ_SCHED, q);
	q->elevator = eq;
	q->async_depth = q->nr_requests * BORE_IO_DEFAULT_ASYNC_PERCENT / 100;
	bore_io_depth_updated(q);
	return 0;
}

static void *bore_io_alloc_sched_data(struct request_queue *q)
{
	struct bore_io_queue_data *bqd;
	int i;

	bqd = kzalloc_node(sizeof(*bqd), GFP_KERNEL, q->node);
	if (!bqd)
		return NULL;
	bqd->q = q;
	bqd->cpu_latency = alloc_percpu_gfp(struct bore_io_cpu_latency,
					    GFP_KERNEL | __GFP_ZERO);
	if (!bqd->cpu_latency)
		goto err_bqd;
	timer_setup(&bqd->timer, bore_io_timer_fn, 0);

	for (i = 0; i < BORE_IO_NUM_DOMAINS; i++) {
		if (sbitmap_queue_init_node(&bqd->domain_tokens[i],
					    ringo_io_rs_default_depth(i), -1,
					    false, GFP_KERNEL, q->node)) {
			while (--i >= 0)
				sbitmap_queue_free(&bqd->domain_tokens[i]);
			goto err_lat;
		}
	}
	for (i = 0; i < BORE_IO_DISCARD_OTHER; i++) {
		bqd->domain_p99[i] = -1;
		bqd->prev_domain_p99[i] = -1;
	}
	return bqd;

err_lat:
	free_percpu(bqd->cpu_latency);
err_bqd:
	kfree(bqd);
	return NULL;
}

static void bore_io_exit_sched(struct elevator_queue *e)
{
	struct bore_io_queue_data *bqd = e->elevator_data;

	timer_shutdown_sync(&bqd->timer);
	blk_stat_disable_accounting(bqd->q);
}

static void bore_io_free_sched_data(void *elv_data)
{
	struct bore_io_queue_data *bqd = elv_data;
	int i;

	if (!bqd)
		return;
	for (i = 0; i < BORE_IO_NUM_DOMAINS; i++)
		sbitmap_queue_free(&bqd->domain_tokens[i]);
	free_percpu(bqd->cpu_latency);
	kfree(bqd);
}

static int bore_io_init_hctx(struct blk_mq_hw_ctx *hctx, unsigned int hctx_idx)
{
	struct bore_io_hctx_data *bhd;
	int i, j;

	bhd = kmalloc_node(sizeof(*bhd), GFP_KERNEL, hctx->numa_node);
	if (!bhd)
		return -ENOMEM;
	bhd->kcqs = kmalloc_array_node(hctx->nr_ctx, sizeof(*bhd->kcqs),
				       GFP_KERNEL, hctx->numa_node);
	if (!bhd->kcqs)
		goto err_bhd;
	for (i = 0; i < hctx->nr_ctx; i++) {
		spin_lock_init(&bhd->kcqs[i].lock);
		for (j = 0; j < BORE_IO_NUM_DOMAINS; j++)
			INIT_LIST_HEAD(&bhd->kcqs[i].rq_list[j]);
	}
	for (i = 0; i < BORE_IO_NUM_DOMAINS; i++) {
		if (sbitmap_init_node(&bhd->kcq_map[i], hctx->nr_ctx,
				      ilog2(8), GFP_KERNEL, hctx->numa_node,
				      false, false)) {
			while (--i >= 0)
				sbitmap_free(&bhd->kcq_map[i]);
			goto err_kcqs;
		}
	}
	spin_lock_init(&bhd->lock);
	for (i = 0; i < BORE_IO_NUM_DOMAINS; i++) {
		INIT_LIST_HEAD(&bhd->rqs[i]);
		bhd->domain_wait[i].sbq = NULL;
		init_waitqueue_func_entry(&bhd->domain_wait[i].wait,
					  bore_io_domain_wake);
		bhd->domain_wait[i].wait.private = hctx;
		INIT_LIST_HEAD(&bhd->domain_wait[i].wait.entry);
		atomic_set(&bhd->wait_index[i], 0);
	}
	bhd->cur_domain = 0;
	bhd->batching = 0;
	hctx->sched_data = bhd;
	return 0;

err_kcqs:
	kfree(bhd->kcqs);
err_bhd:
	kfree(bhd);
	return -ENOMEM;
}

static void bore_io_exit_hctx(struct blk_mq_hw_ctx *hctx, unsigned int hctx_idx)
{
	struct bore_io_hctx_data *bhd = hctx->sched_data;
	int i;

	for (i = 0; i < BORE_IO_NUM_DOMAINS; i++)
		sbitmap_free(&bhd->kcq_map[i]);
	kfree(bhd->kcqs);
	kfree(bhd);
}

static void bore_io_limit_depth(blk_opf_t opf, struct blk_mq_alloc_data *data)
{
	if (!blk_mq_is_sync_read(opf))
		data->shallow_depth = data->q->async_depth;
}

static bool bore_io_bio_merge(struct request_queue *q, struct bio *bio,
			      unsigned int nr_segs)
{
	struct blk_mq_ctx *ctx = blk_mq_get_ctx(q);
	struct blk_mq_hw_ctx *hctx = blk_mq_map_queue(bio->bi_opf, ctx);
	struct bore_io_hctx_data *bhd = hctx->sched_data;
	struct bore_io_ctx_queue *kcq = &bhd->kcqs[ctx->index_hw[hctx->type]];
	u32 domain = bore_io_classify_opf(bio->bi_opf);
	bool merged;

	spin_lock(&kcq->lock);
	merged = blk_bio_list_merge(hctx->queue, &kcq->rq_list[domain], bio, nr_segs);
	spin_unlock(&kcq->lock);
	return merged;
}

static void bore_io_prepare_request(struct request *rq)
{
	u32 domain = bore_io_classify_opf(rq->cmd_flags);

	rq_set_token_domain(rq, -1, domain);
}

static void bore_io_insert_requests(struct blk_mq_hw_ctx *hctx,
				    struct list_head *rq_list,
				    blk_insert_t flags)
{
	struct bore_io_hctx_data *bhd = hctx->sched_data;
	struct request *rq, *next;

	list_for_each_entry_safe(rq, next, rq_list, queuelist) {
		u32 domain = rq_get_domain(rq);
		struct bore_io_ctx_queue *kcq =
			&bhd->kcqs[rq->mq_ctx->index_hw[hctx->type]];

		if (domain >= BORE_IO_NUM_DOMAINS)
			domain = BORE_IO_NORMAL_READ;
		spin_lock(&kcq->lock);
		if (flags & BLK_MQ_INSERT_AT_HEAD)
			list_move(&rq->queuelist, &kcq->rq_list[domain]);
		else
			list_move_tail(&rq->queuelist, &kcq->rq_list[domain]);
		sbitmap_set_bit(&bhd->kcq_map[domain],
				rq->mq_ctx->index_hw[hctx->type]);
		spin_unlock(&kcq->lock);
	}
}

static void bore_io_finish_request(struct request *rq)
{
	struct bore_io_queue_data *bqd = rq->q->elevator->elevator_data;
	int token = rq_get_token(rq);
	u32 domain = rq_get_domain(rq);

	if (token >= 0 && domain < BORE_IO_NUM_DOMAINS)
		sbitmap_queue_clear(&bqd->domain_tokens[domain], token,
				    rq->mq_ctx->cpu);
}

static void bore_io_completed_request(struct request *rq, u64 now)
{
	struct bore_io_queue_data *bqd = rq->q->elevator->elevator_data;
	struct bore_io_cpu_latency *lat;
	u32 domain = rq_get_domain(rq);
	u64 target, delta;
	u32 bucket;

	if (domain >= BORE_IO_DISCARD_OTHER)
		return;
	target = ringo_io_rs_target_ns(domain);
	delta = now > rq->start_time_ns ? now - rq->start_time_ns : 0;
	bucket = ringo_io_rs_latency_bucket(delta, target);

	lat = get_cpu_ptr(bqd->cpu_latency);
	atomic_inc(&lat->buckets[domain][bucket]);
	put_cpu_ptr(bqd->cpu_latency);

	timer_reduce(&bqd->timer, jiffies + HZ / 10);
}

struct bore_io_flush_data {
	struct bore_io_hctx_data *bhd;
	u32 domain;
	struct list_head *list;
};

static bool bore_io_flush_kcq(struct sbitmap *sb, unsigned int bitnr, void *data)
{
	struct bore_io_flush_data *fd = data;
	struct bore_io_ctx_queue *kcq = &fd->bhd->kcqs[bitnr];

	spin_lock(&kcq->lock);
	list_splice_tail_init(&kcq->rq_list[fd->domain], fd->list);
	sbitmap_clear_bit(sb, bitnr);
	spin_unlock(&kcq->lock);
	return true;
}

static int bore_io_get_token(struct bore_io_queue_data *bqd,
			     struct bore_io_hctx_data *bhd,
			     u32 domain)
{
	struct sbitmap_queue *tokens = &bqd->domain_tokens[domain];
	struct sbq_wait *wait = &bhd->domain_wait[domain];
	struct sbq_wait_state *ws;
	int nr = __sbitmap_queue_get(tokens);

	if (nr < 0 && list_empty_careful(&wait->wait.entry)) {
		ws = sbq_wait_ptr(tokens, &bhd->wait_index[domain]);
		bhd->domain_ws[domain] = ws;
		sbitmap_add_wait_queue(tokens, ws, wait);
		nr = __sbitmap_queue_get(tokens);
	}
	if (nr >= 0 && !list_empty_careful(&wait->wait.entry)) {
		ws = bhd->domain_ws[domain];
		spin_lock_irq(&ws->wait.lock);
		sbitmap_del_wait_queue(wait);
		spin_unlock_irq(&ws->wait.lock);
	}
	return nr;
}

static struct request *bore_io_dispatch_domain(struct bore_io_queue_data *bqd,
					       struct bore_io_hctx_data *bhd,
					       u32 domain)
{
	struct list_head *rqs = &bhd->rqs[domain];
	struct request *rq;
	int nr;

	rq = list_first_entry_or_null(rqs, struct request, queuelist);
	if (rq) {
		nr = bore_io_get_token(bqd, bhd, domain);
		if (nr >= 0) {
			rq_set_token_domain(rq, nr, domain);
			list_del_init(&rq->queuelist);
			return rq;
		}
		return NULL;
	}
	if (sbitmap_any_bit_set(&bhd->kcq_map[domain])) {
		nr = bore_io_get_token(bqd, bhd, domain);
		if (nr >= 0) {
			struct bore_io_flush_data fd = {
				.bhd = bhd,
				.domain = domain,
				.list = rqs,
			};
			sbitmap_for_each_set(&bhd->kcq_map[domain],
					     bore_io_flush_kcq, &fd);
			rq = list_first_entry_or_null(rqs, struct request, queuelist);
			if (unlikely(!rq)) {
				sbitmap_queue_clear(&bqd->domain_tokens[domain],
						    nr, raw_smp_processor_id());
				return NULL;
			}
			rq_set_token_domain(rq, nr, domain);
			list_del_init(&rq->queuelist);
			return rq;
		}
	}
	return NULL;
}

static struct request *bore_io_dispatch_request(struct blk_mq_hw_ctx *hctx)
{
	struct bore_io_queue_data *bqd = hctx->queue->elevator->elevator_data;
	struct bore_io_hctx_data *bhd = hctx->sched_data;
	u32 non_empty = 0, tried = 0, d;
	struct request *rq = NULL;

	spin_lock(&bhd->lock);
	for (d = 0; d < BORE_IO_NUM_DOMAINS; d++) {
		if (!list_empty(&bhd->rqs[d]) || sbitmap_any_bit_set(&bhd->kcq_map[d]))
			non_empty |= BIT(d);
	}

	while (non_empty & ~tried) {
		bool new_batch = false;
		u32 picked = ringo_io_rs_pick_domain(bhd->cur_domain,
						     bhd->batching,
						     non_empty & ~tried,
						     &new_batch);
		if (picked >= BORE_IO_NUM_DOMAINS)
			break;
		rq = bore_io_dispatch_domain(bqd, bhd, picked);
		if (rq) {
			bool iread_preempt = (picked == BORE_IO_INTERACTIVE_READ) &&
					     (bhd->cur_domain != BORE_IO_INTERACTIVE_READ);
			bhd->cur_domain = picked;
			bhd->batching = new_batch ? 1 : (bhd->batching + 1);
			ringo_io_rs_record_dispatch(picked, iread_preempt);
			break;
		}
		tried |= BIT(picked);
	}
	spin_unlock(&bhd->lock);
	return rq;
}

static bool bore_io_has_work(struct blk_mq_hw_ctx *hctx)
{
	struct bore_io_hctx_data *bhd = hctx->sched_data;
	u32 d;

	for (d = 0; d < BORE_IO_NUM_DOMAINS; d++) {
		if (!list_empty_careful(&bhd->rqs[d]) ||
		    sbitmap_any_bit_set(&bhd->kcq_map[d]))
			return true;
	}
	return false;
}

static struct elevator_type bore_io_sched = {
	.ops = {
		.init_sched		= bore_io_init_sched,
		.exit_sched		= bore_io_exit_sched,
		.init_hctx		= bore_io_init_hctx,
		.exit_hctx		= bore_io_exit_hctx,
		.alloc_sched_data	= bore_io_alloc_sched_data,
		.free_sched_data	= bore_io_free_sched_data,
		.limit_depth		= bore_io_limit_depth,
		.bio_merge		= bore_io_bio_merge,
		.prepare_request	= bore_io_prepare_request,
		.insert_requests	= bore_io_insert_requests,
		.finish_request		= bore_io_finish_request,
		.requeue_request	= bore_io_finish_request,
		.completed_request	= bore_io_completed_request,
		.dispatch_request	= bore_io_dispatch_request,
		.has_work		= bore_io_has_work,
		.depth_updated		= bore_io_depth_updated,
	},
	.elevator_name = "bore-io",
	.elevator_owner = THIS_MODULE,
};

#ifdef CONFIG_SYSCTL
static int ringo_io_max_bore = 39;
static int ringo_io_max_target_us = 100000;

static struct ctl_table ringo_io_sysctls[] = {
	{
		.procname	= "ringo_io_interactive_bore_max",
		.data		= &ringo_io_interactive_bore_max,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= &ringo_io_max_bore,
	},
	{
		.procname	= "ringo_io_iread_target_us",
		.data		= &ringo_io_iread_target_us,
		.maxlen		= sizeof(u32),
		.mode		= 0644,
		.proc_handler	= proc_douintvec_minmax,
		.extra1		= SYSCTL_ONE,
		.extra2		= &ringo_io_max_target_us,
	},
};

static int __init ringo_io_sysctl_init(void)
{
	register_sysctl_init("kernel", ringo_io_sysctls);
	return 0;
}
late_initcall(ringo_io_sysctl_init);
#endif

#ifdef CONFIG_PROC_FS
static int ringo_io_proc_show(struct seq_file *m, void *v)
{
	struct ringo_io_stats s;

	ringo_io_rs_get_stats(&s);
	seq_printf(m,
		   "# bore-io-rs %s interactive_bore_max=%u iread_target_us=%u\n"
		   "iread=%llu nread=%llu swrite=%llu awrite=%llu other=%llu iread_preempts=%llu throttles=%llu\n",
		   RINGO_IO_VERSION,
		   READ_ONCE(ringo_io_interactive_bore_max),
		   READ_ONCE(ringo_io_iread_target_us),
		   s.dispatched[0], s.dispatched[1], s.dispatched[2],
		   s.dispatched[3], s.dispatched[4],
		   s.iread_priority_picks, s.throttle_adjusts);
	return 0;
}

static int __init ringo_io_proc_init(void)
{
	return proc_create_single("ringo_io", 0444, NULL, ringo_io_proc_show) ? 0 : -ENOMEM;
}
fs_initcall(ringo_io_proc_init);
#endif

static int __init bore_io_init(void)
{
	return elv_register(&bore_io_sched);
}
module_init(bore_io_init);

#endif /* CONFIG_IOSCHED_BORE_RS */
