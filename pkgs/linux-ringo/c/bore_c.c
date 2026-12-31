// SPDX-License-Identifier: GPL-2.0
/*
 * Ringo BORE-C CPU Scheduler — pure C in-kernel implementation of the
 * Burst-Oriented Response Enhancer (BORE) scheduler for Linux 7.4.
 */
#include <linux/kernel.h>
#include <linux/rculist.h>
#include <linux/rcupdate.h>
#include <linux/sched/bore.h>
#include <linux/sched/signal.h>
#include <linux/sched/task.h>
#ifdef CONFIG_RINGO_POWER_RS
#include <linux/ringo_power.h>
#endif
#include "sched.h"
#include "bore_core.h"

#ifdef CONFIG_SCHED_BORE

u8  sched_bore			= DEFAULT_SCHED_BORE;
u8  sched_burst_inherit_type	= DEFAULT_BURST_INHERIT_TYPE;
u8  sched_burst_protect_slice_lv = DEFAULT_BURST_PROTECT_SLICE_LV;
u8  sched_burst_smoothness	= DEFAULT_BURST_SMOOTHNESS;
u8  sched_burst_penalty_offset	= DEFAULT_BURST_PENALTY_OFFSET;
u32 sched_burst_penalty_scale	= DEFAULT_BURST_PENALTY_SCALE;
u32 sched_burst_cache_lifetime	= DEFAULT_BURST_CACHE_LIFETIME_NS;
u32 sched_credit_cap_us		= DEFAULT_CREDIT_CAP_US;
u8  sched_bore_cache_bias	= DEFAULT_BORE_CACHE_BIAS;
u8  sched_bore_math_opt		= DEFAULT_BORE_MATH_OPT;

static inline bool bore_enabled(void)
{
	return static_branch_likely(&sched_bore_key);
}

static inline bool protect_slice_cond_enabled(void)
{
	return static_branch_likely(&sched_burst_protect_slice_cond_key);
}

static inline bool protect_slice_prefer_enabled(void)
{
	return static_branch_unlikely(&sched_burst_protect_slice_prefer_key);
}

static inline bool bore_task_is_idle_policy(const struct task_struct *p)
{
	return p->policy == BORE_SCHED_IDLE;
}

static inline bool bore_task_is_fair_eligible(const struct task_struct *p)
{
	return p && p->sched_class == &fair_sched_class && !p->exit_state;
}

static inline bool bore_task_cgroup_frozen(const struct task_struct *p)
{
#ifdef CONFIG_CGROUPS
	return p->frozen != 0;
#else
	(void)p;
	return false;
#endif
}

static inline struct task_struct *bore_first_child_rcu(const struct task_struct *p)
{
	struct list_head *next = rcu_dereference(p->children.next);

	if (!next || next == &p->children)
		return NULL;
	return list_entry(next, struct task_struct, sibling);
}

static inline struct task_struct *bore_next_child_rcu(const struct task_struct *parent,
						      const struct task_struct *child)
{
	struct list_head *next = rcu_dereference(child->sibling.next);

	if (!next || next == &parent->children)
		return NULL;
	return list_entry(next, struct task_struct, sibling);
}

static inline struct task_struct *bore_next_thread_rcu(const struct task_struct *p)
{
	struct signal_struct *sig = rcu_dereference(p->signal);
	struct list_head *next;

	if (!sig)
		return NULL;
	next = rcu_dereference(p->thread_node.next);
	if (!next || next == &sig->thread_head)
		return rcu_dereference(p->group_leader);
	return list_entry(next, struct task_struct, thread_node);
}

static inline void bore_notify_power_interactive(void)
{
#ifdef CONFIG_RINGO_POWER_RS
	ringo_power_notify_cpu_interactive_now();
#endif
}

static inline u8 task_bore_prio(const struct task_struct *p)
{
	return bore_calc_effective_prio(p->static_prio,
					(s32)BORE_MAX_RT_PRIO,
					p->bore.penalty,
					bore_enabled());
}

static void reweight_task_by_prio(struct task_struct *p, u8 prio)
{
	struct load_weight lw;
	u64 w = 0;
	u32 inv_w = 0;

	if (bore_task_is_idle_policy(p))
		return;

	bore_calc_load_weight((s32)prio, &w, &inv_w);
	lw.weight = (unsigned long)w;
	lw.inv_weight = inv_w;

	if (p->se.on_rq) {
		p->bore.stop_update = true;
		bore_ffi_reweight_task_fair(p, &lw);
		p->bore.stop_update = false;
	} else {
		p->se.load.weight = lw.weight;
		p->se.load.inv_weight = lw.inv_weight;
	}
}

static void update_penalty(struct task_struct *p)
{
	u8 prev_prio = task_bore_prio(p);
	u8 new_prio;
	bool is_kthread = (p->flags & BORE_PF_KTHREAD) != 0;

	p->bore.penalty = bore_calc_updated_penalty(p->bore.curr_penalty,
						    p->bore.prev_penalty,
						    is_kthread);
	new_prio = task_bore_prio(p);
	if (new_prio != prev_prio)
		reweight_task_by_prio(p, new_prio);
}

static void restart_burst(struct task_struct *p)
{
	u8 smoothness = READ_ONCE(sched_burst_smoothness);
	bool math_opt = READ_ONCE(sched_bore_math_opt) != 0;
	u16 curr_p = p->bore.curr_penalty;
	u16 prev_p = p->bore.prev_penalty;
	u64 burst_time = p->bore.burst_time;
	u32 prev_run = p->bore.run_ewma_us;
	u32 sleep_ewma = p->bore.sleep_ewma_us;
	u16 prev_mad = p->bore.penalty_mad;
	u64 shifted = burst_time >> 10;
	u32 run_sample_us = (u32)(shifted > 1000000ULL ? 1000000ULL : shifted);
	u32 new_run = bore_ewma_u32_alpha4(prev_run, run_sample_us);
	u16 mad_sample = curr_p >= prev_p ? (curr_p - prev_p) : (prev_p - curr_p);
	u16 new_mad = bore_ewma_u16_alpha4(prev_mad, mad_sample);
	u8 duty_q8 = bore_calc_duty_cycle_q8(new_run, sleep_ewma);
	u16 smoothed = (u16)bore_smooth_penalty_v3((u32)curr_p, (u32)prev_p,
						  smoothness, duty_q8,
						  new_mad, math_opt);

	p->bore.run_ewma_us = new_run;
	p->bore.penalty_mad = new_mad;
	p->bore.duty_q8 = duty_q8;
	p->bore.prev_penalty = smoothed;
	p->bore.curr_penalty = 0;
	p->bore.burst_time = 0;
	update_penalty(p);
}

static inline bool stop_is_voluntary(const struct task_struct *p)
{
	unsigned int state;

	if (p->in_iowait)
		return true;
	state = READ_ONCE(p->__state);
	if ((state & BORE_FORCED_STOP_MASK) != 0)
		return false;
	return !bore_task_cgroup_frozen(p);
}

static bool has_more_children(struct task_struct *p, u32 limit)
{
	struct task_struct *thread = p;
	u32 count = 0;
	u32 thread_count = 0;

	for (;;) {
		struct task_struct *child = bore_first_child_rcu(thread);

		while (child) {
			if (rcu_dereference(child->real_parent) != thread)
				break;
			count++;
			if (count > limit)
				return true;
			child = bore_next_child_rcu(thread, child);
		}
		thread = bore_next_thread_rcu(thread);
		thread_count++;
		if (!thread || thread == p || thread_count >= BURST_CACHE_THREAD_LIMIT)
			break;
	}
	return false;
}

static void update_burst_cache(struct bore_bc *bc, struct task_struct *leader,
			       u32 count, u32 total, u32 active_count,
			       u32 active_total, u64 now)
{
	u16 leader_penalty = leader->bore.penalty;
	u64 new_val;

	if (READ_ONCE(sched_bore_math_opt) != 0)
		new_val = bore_bc_updated_value_v3(leader_penalty, count, total,
						   active_count, active_total, now);
	else
		new_val = bore_bc_updated_value(leader_penalty, count, total, now);
	WRITE_ONCE(bc->value, new_val);
}

static void update_subtree_cache(struct task_struct *p, bool use_leaves, u64 now)
{
	struct task_struct *leader = p->group_leader;
	struct task_struct *thread = p;
	u32 count = 0, total = 0, active_count = 0, active_total = 0;
	u32 scan_count = 0, thread_count = 0;

	if (!leader)
		return;

	for (;;) {
		struct task_struct *child = bore_first_child_rcu(thread);

		while (child) {
			struct task_struct *sample;

			if (rcu_dereference(child->real_parent) != thread)
				break;
			if (count >= BURST_CACHE_SAMPLE_LIMIT ||
			    scan_count >= BURST_CACHE_SCAN_LIMIT)
				goto done;
			scan_count++;

			sample = child;
			if (use_leaves) {
				u32 depth = 0;

				while (depth < BURST_CACHE_SCAN_LIMIT) {
					struct task_struct *next = bore_first_child_rcu(sample);

					if (!next)
						break;
					sample = next;
					depth++;
				}
			}

			if (bore_task_is_fair_eligible(sample)) {
				u32 pen = (u32)sample->bore.penalty;

				count++;
				total += pen;
				if (pen > 0) {
					active_count++;
					active_total += pen;
				}
			}

			child = bore_next_child_rcu(thread, child);
		}

		thread = bore_next_thread_rcu(thread);
		thread_count++;
		if (!thread || thread == p || thread_count >= BURST_CACHE_THREAD_LIMIT)
			break;
	}

done:
	update_burst_cache(&leader->bore.subtree, leader, count, total,
			   active_count, active_total, now);
}

static u32 inherit_from_parent(struct task_struct *parent, u64 clone_flags, u64 now)
{
	struct task_struct *leader;
	struct bore_bc *bc;
	u32 lifetime;
	u64 raw;

	if ((clone_flags & (u64)BORE_CLONE_PARENT) != 0ULL)
		parent = rcu_dereference(parent->real_parent);
	if (!parent)
		return 0;
	leader = parent->group_leader;
	if (!leader)
		return 0;
	lifetime = READ_ONCE(sched_burst_cache_lifetime);
	bc = &leader->bore.subtree;
	raw = READ_ONCE(bc->value);
	if (bore_bc_is_expired(raw, now, lifetime))
		update_subtree_cache(parent, false, now);
	return (u32)bore_bc_penalty(READ_ONCE(bc->value));
}

static u32 inherit_from_ancestor_hub(struct task_struct *parent, u64 clone_flags, u64 now)
{
	u32 lifetime = READ_ONCE(sched_burst_cache_lifetime);
	struct task_struct *ancestor = parent;
	struct task_struct *leader;
	struct bore_bc *bc;
	u32 known_children = 0;
	u32 steps = 0;
	u64 raw;

	if ((clone_flags & (u64)BORE_CLONE_PARENT) != 0ULL) {
		ancestor = rcu_dereference(ancestor->real_parent);
		known_children = 1;
	}

	while (ancestor && steps < BURST_CACHE_SCAN_LIMIT) {
		struct task_struct *next = rcu_dereference(ancestor->real_parent);
		struct task_struct *anc_leader;

		if (!next || next == ancestor)
			break;
		anc_leader = ancestor->group_leader;
		if (!anc_leader)
			break;
		raw = READ_ONCE(anc_leader->bore.subtree.value);
		if (!bore_bc_is_expired(raw, now, lifetime))
			break;
		if (has_more_children(ancestor, known_children))
			break;
		ancestor = next;
		known_children = 1;
		steps++;
	}

	if (!ancestor)
		return 0;
	leader = ancestor->group_leader;
	if (!leader)
		return 0;
	bc = &leader->bore.subtree;
	raw = READ_ONCE(bc->value);
	if (bore_bc_is_expired(raw, now, lifetime))
		update_subtree_cache(ancestor, true, now);
	return (u32)bore_bc_penalty(READ_ONCE(bc->value));
}

static u32 inherit_from_thread_group(struct task_struct *parent, u64 now)
{
	struct task_struct *leader = parent->group_leader;
	struct bore_bc *bc;
	u32 lifetime;
	u64 raw;

	if (!leader)
		return 0;
	lifetime = READ_ONCE(sched_burst_cache_lifetime);
	bc = &leader->bore.group;
	raw = READ_ONCE(bc->value);

	if (bore_bc_is_expired(raw, now, lifetime)) {
		struct task_struct *sibling = leader;
		u32 count = 0, total = 0, active_count = 0, active_total = 0;
		u32 scan_count = 0;

		for (;;) {
			if (count >= BURST_CACHE_SAMPLE_LIMIT ||
			    scan_count >= BURST_CACHE_SCAN_LIMIT)
				break;
			scan_count++;
			if (bore_task_is_fair_eligible(sibling)) {
				u32 pen = (u32)sibling->bore.penalty;

				count++;
				total += pen;
				if (pen > 0) {
					active_count++;
					active_total += pen;
				}
			}
			sibling = bore_next_thread_rcu(sibling);
			if (!sibling || sibling == leader)
				break;
		}
		update_burst_cache(bc, leader, count, total,
				   active_count, active_total, now);
	}
	return (u32)bore_bc_penalty(READ_ONCE(bc->value));
}

static u32 inherited_penalty(struct task_struct *parent, u64 clone_flags, u64 now)
{
	if ((clone_flags & (u64)BORE_CLONE_THREAD) != 0ULL)
		return inherit_from_thread_group(parent, now);
	if (!static_branch_likely(&sched_burst_inherit_key))
		return 0;
	if (static_branch_likely(&sched_burst_ancestor_key))
		return inherit_from_ancestor_hub(parent, clone_flags, now);
	return inherit_from_parent(parent, clone_flags, now);
}

void bore_load_weight(int prio, struct load_weight *lw)
{
	u64 w = 0;
	u32 inv_w = 0;

	if (!lw)
		return;
	bore_calc_load_weight(prio, &w, &inv_w);
	lw->weight = (unsigned long)w;
	lw->inv_weight = inv_w;
}

u8 bore_prio(struct task_struct *p)
{
	if (!p)
		return 20;
	return task_bore_prio(p);
}

void bore_reweight_task(struct task_struct *p)
{
	if (!p)
		return;
	reweight_task_by_prio(p, task_bore_prio(p));
}

void bore_run(struct task_struct *p, u64 delta_exec)
{
	u64 burst_time;
	u8 offset;
	u32 scale;
	u16 curr_penalty;

	if (!p || p->bore.stop_update)
		return;

	burst_time = p->bore.burst_time + delta_exec;
	p->bore.burst_time = burst_time;

	offset = READ_ONCE(sched_burst_penalty_offset);
	scale = READ_ONCE(sched_burst_penalty_scale);
	curr_penalty = (u16)bore_calc_burst_penalty(burst_time, offset, scale);
	p->bore.curr_penalty = curr_penalty;
	if (curr_penalty > p->bore.prev_penalty)
		update_penalty(p);
}

void bore_sleep(struct task_struct *p, u32 bore_flags, u64 now)
{
	if (!p)
		return;
	if ((bore_flags & BORE_SLEEP_FLAG_SLEEP) == 0 ||
	    (bore_flags & BORE_SLEEP_FLAG_AWAKE) != 0)
		return;

	p->bore.sleep_start = now;
	if (stop_is_voluntary(p)) {
		u8 score;

		restart_burst(p);
		score = bore_score_from_penalty(p->bore.penalty);
		if (p->bore.futex_waiting || score <= DEFAULT_BORE_INTERACTIVE_MAX)
			bore_notify_power_interactive();
	}
}

void bore_wake(struct task_struct *p, u64 now)
{
	u64 sleep_start, shifted, credit;
	u16 penalty;
	bool futex_waiting, math_opt;
	s64 slept;
	u32 sleep_sample_us, prev_sleep, run_ewma, new_sleep;
	u8 duty_q8;

	if (!p)
		return;

	sleep_start = p->bore.sleep_start;
	penalty = p->bore.penalty;
	futex_waiting = p->bore.futex_waiting;
	if (futex_waiting || bore_score_from_penalty(penalty) <= DEFAULT_BORE_INTERACTIVE_MAX)
		bore_notify_power_interactive();
	if (sleep_start == 0ULL)
		return;

	slept = (s64)(now - sleep_start);
	if (slept <= 0)
		return;

	shifted = ((u64)slept) >> 10;
	sleep_sample_us = (u32)(shifted > 1000000ULL ? 1000000ULL : shifted);
	math_opt = READ_ONCE(sched_bore_math_opt) != 0;
	prev_sleep = p->bore.sleep_ewma_us;
	run_ewma = p->bore.run_ewma_us;
	new_sleep = bore_ewma_u32_alpha4(prev_sleep, sleep_sample_us);
	duty_q8 = bore_calc_duty_cycle_q8(run_ewma, new_sleep);

	p->bore.sleep_start = 0ULL;
	p->bore.sleep_ewma_us = new_sleep;
	p->bore.duty_q8 = duty_q8;

	credit = bore_calc_sleep_credit_concave_ns(slept,
						   READ_ONCE(sched_credit_cap_us),
						   duty_q8,
						   math_opt);
	if (credit != 0ULL && p->se.deadline > credit)
		p->se.deadline -= credit;
}

void bore_yield(struct task_struct *p)
{
	s64 vremain;
	u8 old_prio, new_prio;

	if (!p)
		return;

	vremain = (s64)(p->se.deadline - p->se.vruntime);
	old_prio = task_bore_prio(p);
	restart_burst(p);
	new_prio = task_bore_prio(p);

	if (old_prio > new_prio) {
		u64 abs_rem = vremain < 0 ? (u64)(-vremain) : (u64)vremain;
		u64 rescaled = bore_rescale_slice(abs_rem, old_prio, new_prio);
		u64 vscaled = vremain < 0 ? (0ULL - rescaled) : rescaled;

		p->se.deadline = p->se.vruntime + vscaled;
	}
}

void bore_switched_to_fair(struct task_struct *p)
{
	if (!p)
		return;
	bore_ffi_set_load_weight(p, true);
}

void bore_fork(struct task_struct *p, struct task_struct *parent,
	       u64 clone_flags, u64 now)
{
	u32 inherited;
	u16 prev;

	if (!bore_enabled() || !p || !parent)
		return;
	if (!bore_task_is_fair_eligible(p))
		return;

	rcu_read_lock();
	inherited = inherited_penalty(parent, clone_flags, now);
	rcu_read_unlock();

	prev = (u16)((u32)p->bore.prev_penalty > inherited ?
		     (u32)p->bore.prev_penalty : inherited);
	p->bore.prev_penalty = prev;
	p->bore.curr_penalty = 0;
	p->bore.burst_time = 0;
	p->bore.sleep_start = 0;
	p->bore.stop_update = false;
	p->bore.futex_waiting = false;
	p->bore.run_ewma_us = 0;
	p->bore.sleep_ewma_us = 0;
	p->bore.penalty_mad = 0;
	p->bore.duty_q8 = 0;
	p->bore._pad = 0;
	p->bore.subtree.value = 0;
	p->bore.group.value = 0;
	update_penalty(p);
}

void bore_init(void)
{
	struct task_struct *init;

	pr_info("%s %s (pure C v4: minimax log2 + EOQ vslice + concave credit + MAD Kalman hysteresis + active BC + Intel hybrid guard, based on BORE by %s)\n",
		SCHED_BORE_PROGNAME, SCHED_BORE_VERSION, SCHED_BORE_AUTHOR);

	init = bore_ffi_init_task();
	if (init) {
		init->bore.burst_time = 0;
		init->bore.sleep_start = 0;
		init->bore.prev_penalty = 0;
		init->bore.curr_penalty = 0;
		init->bore.penalty = 0;
		init->bore.stop_update = false;
		init->bore.futex_waiting = false;
		init->bore.run_ewma_us = 0;
		init->bore.sleep_ewma_us = 0;
		init->bore.penalty_mad = 0;
		init->bore.duty_q8 = 0;
		init->bore._pad = 0;
		init->bore.subtree.value = 0;
		init->bore.group.value = 0;
	}

	bore_sysctl_apply_inherit_type();
	bore_sysctl_apply_protect_slice_lv();
	bore_sysctl_apply_credit_cap();
}

u32 bore_calc_base_slice(u32 min_base_slice_ns, u32 hz)
{
	return bore_calc_base_slice_ns(min_base_slice_ns, hz);
}

bool bore_allow_protect_slice(bool is_task, bool futex_waiting)
{
	return bore_should_allow_protect_slice(bore_enabled(),
					       protect_slice_cond_enabled(),
					       protect_slice_prefer_enabled(),
					       is_task, futex_waiting);
}

bool bore_do_preempt_weight(unsigned long pse_weight,
			    unsigned long se_weight,
			    bool pse_eligible,
			    bool pse_before_se,
			    bool se_eligible)
{
	return bore_should_preempt_weight(bore_enabled(),
					  protect_slice_cond_enabled(),
					  protect_slice_prefer_enabled(),
					  (u64)pse_weight,
					  (u64)se_weight,
					  pse_eligible,
					  pse_before_se,
					  se_eligible);
}

u64 bore_place_vslice(u64 vslice, bool is_initial_or_wakeup,
		      bool futex_waiting, u8 bore_score)
{
	return bore_calc_place_vslice_v3(vslice,
					 bore_enabled(),
					 READ_ONCE(sched_bore_math_opt) != 0,
					 is_initial_or_wakeup,
					 futex_waiting,
					 bore_score);
}

bool bore_prefer_prev_llc(struct task_struct *p)
{
	bool bias_on;

	if (!p || !bore_enabled())
		return false;
	bias_on = READ_ONCE(sched_bore_cache_bias) != 0;
	return bore_should_prefer_prev_llc(bore_score_from_penalty(p->bore.penalty),
					   p->bore.futex_waiting,
					   bias_on,
					   DEFAULT_BORE_INTERACTIVE_MAX);
}

void bore_sysctl_apply_enabled(void)
{
	bore_ffi_set_static_key(BORE_KEY_BORE, READ_ONCE(sched_bore) != 0);
	bore_ffi_readjust_all_tasks();
}

void bore_sysctl_apply_inherit_type(void)
{
	bool inherit = false, ancestor = false;

	bore_compute_inherit_key_states(READ_ONCE(sched_burst_inherit_type),
					&inherit, &ancestor);
	bore_ffi_set_static_key(BORE_KEY_INHERIT, inherit);
	bore_ffi_set_static_key(BORE_KEY_ANCESTOR, ancestor);
}

void bore_sysctl_apply_protect_slice_lv(void)
{
	bool cond = false, prefer = false;

	bore_compute_protect_slice_key_states(READ_ONCE(sched_burst_protect_slice_lv),
					      &cond, &prefer);
	bore_ffi_set_static_key(BORE_KEY_PROTECT_COND, cond);
	bore_ffi_set_static_key(BORE_KEY_PROTECT_PREFER, prefer);
}

void bore_sysctl_apply_credit_cap(void)
{
	bore_ffi_set_static_key(BORE_KEY_CREDIT, READ_ONCE(sched_credit_cap_us) != 0);
}

#endif /* CONFIG_SCHED_BORE */
