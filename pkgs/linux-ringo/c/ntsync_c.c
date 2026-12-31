// SPDX-License-Identifier: GPL-2.0
/*
 * Ringo NTSYNC-C — pure C in-kernel state machine, deadlock-free lock
 * ordering, and cache-line-aligned per-CPU telemetry for `/dev/ntsync`.
 */
#include <linux/atomic.h>
#include <linux/cache.h>
#include <linux/kernel.h>
#include <linux/ringo_ntsync.h>
#include <linux/smp.h>
#include <linux/string.h>
#include "ringo_ntsync_core.h"

#ifdef CONFIG_NTSYNC_RINGO_RS

#define PERCPU_NTSYNC_SLOTS 256U

struct percpu_ntsync_stats {
	atomic64_t wait_any_fast;
	atomic64_t wait_any_slow;
	atomic64_t wait_all_fast;
	atomic64_t wait_all_slow;
	atomic64_t bore_sleeps;
	atomic64_t sem_releases;
	atomic64_t mutex_unlocks;
	atomic64_t event_sets;
	atomic64_t spin_hits;
	atomic64_t wait_ewma_ns;
} ____cacheline_aligned_in_smp;

static struct percpu_ntsync_stats percpu_ntsync_stats[PERCPU_NTSYNC_SLOTS];

static inline struct percpu_ntsync_stats *ntsync_cpu_slot(void)
{
	return &percpu_ntsync_stats[raw_smp_processor_id() & (PERCPU_NTSYNC_SLOTS - 1U)];
}

bool ringo_ntsync_rs_is_signaled(const struct ringo_ntsync_obj_state *st, u32 owner)
{
	return ntsync_obj_is_signaled(st, owner);
}

bool ringo_ntsync_rs_try_acquire(struct ringo_ntsync_obj_state *st,
				 u32 owner, bool *ownerdead_out)
{
	return ntsync_obj_try_acquire(st, owner, ownerdead_out);
}

int ringo_ntsync_rs_sem_release(struct ringo_ntsync_obj_state *st,
				u32 delta, u32 *prev_out)
{
	return (int)ntsync_obj_sem_release(st, delta, prev_out);
}

int ringo_ntsync_rs_mutex_unlock(struct ringo_ntsync_obj_state *st,
				 u32 owner, u32 *prev_out)
{
	return (int)ntsync_obj_mutex_unlock(st, owner, prev_out);
}

int ringo_ntsync_rs_mutex_kill(struct ringo_ntsync_obj_state *st, u32 owner)
{
	return (int)ntsync_obj_mutex_kill(st, owner);
}

u32 ringo_ntsync_rs_event_set(struct ringo_ntsync_obj_state *st, bool pulse)
{
	return ntsync_obj_event_set(st, pulse);
}

u32 ringo_ntsync_rs_event_reset(struct ringo_ntsync_obj_state *st)
{
	return ntsync_obj_event_reset(st);
}

bool ringo_ntsync_rs_sort_unique_addrs(uintptr_t *addrs, u32 len)
{
	if (len <= 1U)
		return true;
	if (!addrs)
		return false;
	return ntsync_sort_unique_addrs((size_t *)addrs, len);
}

u64 ringo_ntsync_rs_spin_budget_ns(u8 bore_score, bool single_runnable)
{
	u64 ewma = (u64)atomic64_read(&ntsync_cpu_slot()->wait_ewma_ns);

	return ntsync_calc_adaptive_spin_ns(ewma, bore_score,
					    NTSYNC_INTERACTIVE_BORE_MAX,
					    single_runnable);
}

void ringo_ntsync_rs_record_wait_ns(u64 wait_ns)
{
	struct percpu_ntsync_stats *slot = ntsync_cpu_slot();
	u64 prev = (u64)atomic64_read(&slot->wait_ewma_ns);

	atomic64_set(&slot->wait_ewma_ns,
		     (s64)ntsync_update_wait_ewma_ns(prev, wait_ns));
}

void ringo_ntsync_rs_stat_inc(u32 counter_id)
{
	struct percpu_ntsync_stats *slot = ntsync_cpu_slot();

	switch (counter_id) {
	case RINGO_NTSYNC_STAT_WAIT_ANY_FAST:
		atomic64_inc(&slot->wait_any_fast);
		break;
	case RINGO_NTSYNC_STAT_WAIT_ANY_SLOW:
		atomic64_inc(&slot->wait_any_slow);
		break;
	case RINGO_NTSYNC_STAT_WAIT_ALL_FAST:
		atomic64_inc(&slot->wait_all_fast);
		break;
	case RINGO_NTSYNC_STAT_WAIT_ALL_SLOW:
		atomic64_inc(&slot->wait_all_slow);
		break;
	case RINGO_NTSYNC_STAT_BORE_SLEEPS:
		atomic64_inc(&slot->bore_sleeps);
		break;
	case RINGO_NTSYNC_STAT_SEM_RELEASES:
		atomic64_inc(&slot->sem_releases);
		break;
	case RINGO_NTSYNC_STAT_MUTEX_UNLOCKS:
		atomic64_inc(&slot->mutex_unlocks);
		break;
	case RINGO_NTSYNC_STAT_EVENT_SETS:
		atomic64_inc(&slot->event_sets);
		break;
	case RINGO_NTSYNC_STAT_SPIN_HITS:
		atomic64_inc(&slot->spin_hits);
		break;
	default:
		break;
	}
}

void ringo_ntsync_rs_get_stats(struct ringo_ntsync_stats *out)
{
	u32 i;

	if (!out)
		return;
	memset(out, 0, sizeof(*out));
	for (i = 0; i < PERCPU_NTSYNC_SLOTS; i++) {
		out->wait_any_fast += (u64)atomic64_read(&percpu_ntsync_stats[i].wait_any_fast);
		out->wait_any_slow += (u64)atomic64_read(&percpu_ntsync_stats[i].wait_any_slow);
		out->wait_all_fast += (u64)atomic64_read(&percpu_ntsync_stats[i].wait_all_fast);
		out->wait_all_slow += (u64)atomic64_read(&percpu_ntsync_stats[i].wait_all_slow);
		out->bore_sleeps += (u64)atomic64_read(&percpu_ntsync_stats[i].bore_sleeps);
		out->sem_releases += (u64)atomic64_read(&percpu_ntsync_stats[i].sem_releases);
		out->mutex_unlocks += (u64)atomic64_read(&percpu_ntsync_stats[i].mutex_unlocks);
		out->event_sets += (u64)atomic64_read(&percpu_ntsync_stats[i].event_sets);
		out->spin_hits += (u64)atomic64_read(&percpu_ntsync_stats[i].spin_hits);
	}
}

#endif /* CONFIG_NTSYNC_RINGO_RS */
