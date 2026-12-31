/* SPDX-License-Identifier: GPL-2.0 */
#ifndef _LINUX_RINGO_NTSYNC_H
#define _LINUX_RINGO_NTSYNC_H

#include <linux/types.h>

#define RINGO_NTSYNC_VERSION		"3.0.0-ringo4-gpucc"
#define RINGO_NTSYNC_STACK_WAIT_MAX	8

enum ringo_ntsync_type {
	RINGO_NTSYNC_TYPE_SEM	= 0,
	RINGO_NTSYNC_TYPE_MUTEX	= 1,
	RINGO_NTSYNC_TYPE_EVENT	= 2,
};

struct ringo_ntsync_obj_state {
	u32 kind;
	u32 count;
	u32 max;
	u32 owner;
	u8  ownerdead;
	u8  manual;
	u8  signaled;
	u8  _pad;
};

struct ringo_ntsync_stats {
	u64 wait_any_fast;
	u64 wait_any_slow;
	u64 wait_all_fast;
	u64 wait_all_slow;
	u64 bore_sleeps;
	u64 sem_releases;
	u64 mutex_unlocks;
	u64 event_sets;
	u64 spin_hits;
};

#ifdef CONFIG_NTSYNC_RINGO_RS

extern bool ringo_ntsync_rs_is_signaled(const struct ringo_ntsync_obj_state *st,
					u32 owner);
extern bool ringo_ntsync_rs_try_acquire(struct ringo_ntsync_obj_state *st,
					u32 owner, bool *ownerdead_out);
extern int  ringo_ntsync_rs_sem_release(struct ringo_ntsync_obj_state *st,
					u32 delta, u32 *prev_out);
extern int  ringo_ntsync_rs_mutex_unlock(struct ringo_ntsync_obj_state *st,
					 u32 owner, u32 *prev_out);
extern int  ringo_ntsync_rs_mutex_kill(struct ringo_ntsync_obj_state *st,
				       u32 owner);
extern u32  ringo_ntsync_rs_event_set(struct ringo_ntsync_obj_state *st,
				      bool pulse);
extern u32  ringo_ntsync_rs_event_reset(struct ringo_ntsync_obj_state *st);
extern bool ringo_ntsync_rs_sort_unique_addrs(uintptr_t *addrs, u32 len);
extern u64  ringo_ntsync_rs_spin_budget_ns(u8 bore_score, bool single_runnable);
extern void ringo_ntsync_rs_record_wait_ns(u64 wait_ns);
extern void ringo_ntsync_rs_stat_inc(u32 counter_id);
extern void ringo_ntsync_rs_get_stats(struct ringo_ntsync_stats *out);

enum ringo_ntsync_stat_id {
	RINGO_NTSYNC_STAT_WAIT_ANY_FAST	= 0,
	RINGO_NTSYNC_STAT_WAIT_ANY_SLOW	= 1,
	RINGO_NTSYNC_STAT_WAIT_ALL_FAST	= 2,
	RINGO_NTSYNC_STAT_WAIT_ALL_SLOW	= 3,
	RINGO_NTSYNC_STAT_BORE_SLEEPS	= 4,
	RINGO_NTSYNC_STAT_SEM_RELEASES	= 5,
	RINGO_NTSYNC_STAT_MUTEX_UNLOCKS	= 6,
	RINGO_NTSYNC_STAT_EVENT_SETS	= 7,
	RINGO_NTSYNC_STAT_SPIN_HITS	= 8,
};

#endif /* CONFIG_NTSYNC_RINGO_RS */

#endif /* _LINUX_RINGO_NTSYNC_H */
