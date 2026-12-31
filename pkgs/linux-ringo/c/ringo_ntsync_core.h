/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Pure, allocation-free C state machine for the Ringo `/dev/ntsync` driver.
 */
#ifndef _LINUX_RINGO_NTSYNC_CORE_H
#define _LINUX_RINGO_NTSYNC_CORE_H

#ifdef __KERNEL__
#include <linux/ringo_core_types.h>
#include <linux/ringo_ntsync.h>
#else
#include "ringo_core_types.h"
#endif

#ifndef NTSYNC_STACK_WAIT_MAX
#define NTSYNC_STACK_WAIT_MAX		8U
#endif
#define NTSYNC_CORE_MAX_WAIT_COUNT	64U

#define NTSYNC_SPIN_BASE_COST_NS	4000ULL
#define NTSYNC_SPIN_MAX_NS		8000ULL
#define NTSYNC_INTERACTIVE_BORE_MAX	12U
#define NTSYNC_WAIT_EWMA_CLAMP_NS	10000000ULL

#define NTSYNC_EPERM			(-1)
#define NTSYNC_EOVERFLOW		(-75)
#define NTSYNC_EINVAL			(-22)

#define NTSYNC_KIND_SEM			0U
#define NTSYNC_KIND_MUTEX		1U
#define NTSYNC_KIND_EVENT		2U

#ifndef _LINUX_RINGO_NTSYNC_H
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
#endif

static inline u64 ntsync_update_wait_ewma_ns(u64 prev_ns, u64 sample_ns)
{
	u64 s = sample_ns > NTSYNC_WAIT_EWMA_CLAMP_NS ? NTSYNC_WAIT_EWMA_CLAMP_NS : sample_ns;

	return ringo_ewma_u64_alpha4(prev_ns, s);
}

static inline u64 ntsync_calc_adaptive_spin_ns(u64 wait_ewma_ns,
						 u8 score,
						 u8 interactive_max,
						 bool single_runnable)
{
	if (!single_runnable || score > interactive_max)
		return 0ULL;
	if (wait_ewma_ns == 0ULL)
		return NTSYNC_SPIN_BASE_COST_NS;
	if (wait_ewma_ns <= NTSYNC_SPIN_BASE_COST_NS * 2ULL) {
		u64 est = wait_ewma_ns + 1000ULL;

		if (est < 2000ULL)
			return 2000ULL;
		if (est > NTSYNC_SPIN_MAX_NS)
			return NTSYNC_SPIN_MAX_NS;
		return est;
	}
	if (wait_ewma_ns > NTSYNC_SPIN_BASE_COST_NS * 4ULL)
		return 0ULL;
	return NTSYNC_SPIN_BASE_COST_NS >> 1;
}

static inline bool ntsync_obj_is_signaled(const struct ringo_ntsync_obj_state *s, u32 owner)
{
	if (!s)
		return false;
	if (s->kind == NTSYNC_KIND_SEM)
		return s->count > 0U;
	if (s->kind == NTSYNC_KIND_MUTEX) {
		if (s->owner != 0U && s->owner != owner)
			return false;
		return s->count < RINGO_U32_MAX;
	}
	if (s->kind == NTSYNC_KIND_EVENT)
		return s->signaled != 0U;
	return false;
}

static inline bool ntsync_obj_try_acquire(struct ringo_ntsync_obj_state *s,
					  u32 owner, bool *ownerdead_out)
{
	if (!s)
		return false;
	if (s->kind == NTSYNC_KIND_SEM) {
		if (s->count == 0U)
			return false;
		s->count--;
		if (ownerdead_out)
			*ownerdead_out = false;
		return true;
	}
	if (s->kind == NTSYNC_KIND_MUTEX) {
		bool dead;

		if (s->owner != 0U && s->owner != owner)
			return false;
		if (s->count == RINGO_U32_MAX)
			return false;
		dead = s->ownerdead != 0U;
		s->ownerdead = 0U;
		s->count++;
		s->owner = owner;
		if (ownerdead_out)
			*ownerdead_out = dead;
		return true;
	}
	if (s->kind == NTSYNC_KIND_EVENT) {
		if (s->signaled == 0U)
			return false;
		if (s->manual == 0U)
			s->signaled = 0U;
		if (ownerdead_out)
			*ownerdead_out = false;
		return true;
	}
	return false;
}

static inline s32 ntsync_obj_sem_release(struct ringo_ntsync_obj_state *s,
					 u32 delta, u32 *prev_out)
{
	u32 prev;

	if (!s || s->kind != NTSYNC_KIND_SEM)
		return NTSYNC_EINVAL;
	prev = s->count;
	if (delta > RINGO_U32_MAX - prev)
		return NTSYNC_EOVERFLOW;
	if (prev + delta > s->max)
		return NTSYNC_EOVERFLOW;
	s->count = prev + delta;
	if (prev_out)
		*prev_out = prev;
	return 0;
}

static inline s32 ntsync_obj_mutex_unlock(struct ringo_ntsync_obj_state *s,
					  u32 owner, u32 *prev_out)
{
	u32 prev;

	if (!s || s->kind != NTSYNC_KIND_MUTEX)
		return NTSYNC_EINVAL;
	if (s->owner != owner)
		return NTSYNC_EPERM;
	prev = s->count;
	s->count--;
	if (s->count == 0U)
		s->owner = 0U;
	if (prev_out)
		*prev_out = prev;
	return 0;
}

static inline s32 ntsync_obj_mutex_kill(struct ringo_ntsync_obj_state *s, u32 owner)
{
	if (!s || s->kind != NTSYNC_KIND_MUTEX)
		return NTSYNC_EINVAL;
	if (s->owner != owner)
		return NTSYNC_EPERM;
	s->ownerdead = 1U;
	s->owner = 0U;
	s->count = 0U;
	return 0;
}

static inline u32 ntsync_obj_event_set(struct ringo_ntsync_obj_state *s, bool pulse)
{
	u32 prev;

	if (!s || s->kind != NTSYNC_KIND_EVENT)
		return 0U;
	prev = s->signaled ? 1U : 0U;
	s->signaled = pulse ? 0U : 1U;
	return prev;
}

static inline u32 ntsync_obj_event_reset(struct ringo_ntsync_obj_state *s)
{
	u32 prev;

	if (!s || s->kind != NTSYNC_KIND_EVENT)
		return 0U;
	prev = s->signaled ? 1U : 0U;
	s->signaled = 0U;
	return prev;
}

static inline bool ntsync_sort_unique_addrs(size_t *addrs, u32 n)
{
	u32 i, k;

	if (n <= 1U)
		return true;
	if (!addrs)
		return false;

	for (i = 1U; i < n; i++) {
		size_t key = addrs[i];
		u32 j = i;

		while (j > 0U && addrs[j - 1U] > key) {
			addrs[j] = addrs[j - 1U];
			j--;
		}
		if (j > 0U && addrs[j - 1U] == key)
			return false;
		addrs[j] = key;
	}
	for (k = 1U; k < n; k++) {
		if (addrs[k - 1U] == addrs[k])
			return false;
	}
	return true;
}

#endif /* _LINUX_RINGO_NTSYNC_CORE_H */
