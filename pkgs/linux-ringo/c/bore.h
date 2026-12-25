/* SPDX-License-Identifier: GPL-2.0 */
#ifndef _KERNEL_SCHED_BORE_H
#define _KERNEL_SCHED_BORE_H

#include <linux/jump_label.h>
#include <linux/sched.h>
#include <linux/types.h>
#include <uapi/linux/sched.h>

struct rq;

#define SCHED_BORE_AUTHOR   "Masahito Suzuki"
#define SCHED_BORE_PROGNAME "Ringo BORE-RS CPU Scheduler"
#define SCHED_BORE_VERSION  "7.1.0-ringo"

/*
 * Constants exposed cleanly to Rust via bindgen (macros with casts/shifts
 * can otherwise be skipped by bindgen).
 */
enum bore_consts {
	BORE_PF_KTHREAD		= PF_KTHREAD,
	BORE_MAX_RT_PRIO	= 100,
	BORE_NICE_WIDTH		= 40,
	BORE_CLONE_THREAD	= CLONE_THREAD,
	BORE_CLONE_PARENT	= CLONE_PARENT,
	BORE_FORCED_STOP_MASK	= TASK_UNINTERRUPTIBLE | TASK_RTLOCK_WAIT |
				  __TASK_STOPPED | __TASK_TRACED | TASK_FROZEN,
	BORE_SLEEP_FLAG_SLEEP	= 1U << 0,
	BORE_SLEEP_FLAG_AWAKE	= 1U << 1,
	BORE_KEY_BORE		= 0,
	BORE_KEY_INHERIT	= 1,
	BORE_KEY_ANCESTOR	= 2,
	BORE_KEY_PROTECT_COND	= 3,
	BORE_KEY_PROTECT_PREFER	= 4,
	BORE_KEY_CREDIT		= 5,
};

/*
 * Runtime tunables defined as #[no_mangle] AtomicU8/AtomicU32 statics in
 * kernel/sched/bore_rs.rs.
 */
extern u8   sched_bore;
extern u8   sched_burst_inherit_type;
extern u8   sched_burst_protect_slice_lv;
extern u8   sched_burst_smoothness;
extern u8   sched_burst_penalty_offset;
extern u32  sched_burst_penalty_scale;
extern u32  sched_burst_cache_lifetime;
extern u32  sched_credit_cap_us;

/* Static keys defined in kernel/sched/bore_ffi.c for zero-cost hot-path gating. */
DECLARE_STATIC_KEY_TRUE(sched_bore_key);
DECLARE_STATIC_KEY_TRUE(sched_burst_inherit_key);
DECLARE_STATIC_KEY_TRUE(sched_burst_ancestor_key);
DECLARE_STATIC_KEY_TRUE(sched_burst_protect_slice_cond_key);
DECLARE_STATIC_KEY_FALSE(sched_burst_protect_slice_prefer_key);
DECLARE_STATIC_KEY_FALSE(sched_credit_key);

#ifdef CONFIG_SCHED_BORE
static inline u8 bore_score(struct task_struct *p)
{
	return p->bore.penalty >> 8;
}

static inline void bore_futex_wait(bool waiting)
{
	current->bore.futex_waiting = waiting;
}

static inline bool bore_futex_waiting(struct task_struct *p)
{
	return p->bore.futex_waiting;
}
#endif

/* Rust scheduler entry points (implemented in kernel/sched/bore_rs.rs). */
extern void bore_load_weight(int prio, struct load_weight *lw);
extern u8   bore_prio(struct task_struct *p);
extern void bore_reweight_task(struct task_struct *p);
extern void bore_run(struct task_struct *p, u64 delta_exec);
extern void bore_sleep(struct task_struct *p, u32 bore_flags, u64 now);
extern void bore_wake(struct task_struct *p);
extern void bore_yield(struct task_struct *p);
extern void bore_switched_to_fair(struct task_struct *p);
extern void bore_fork(struct task_struct *p, struct task_struct *parent,
		      u64 clone_flags, u64 now);
extern void bore_init(void);
extern u32  bore_calc_base_slice(u32 min_base_slice_ns, u32 hz);
extern bool bore_allow_protect_slice(bool is_task, bool futex_waiting);
extern bool bore_do_preempt_weight(unsigned long pse_weight,
				   unsigned long se_weight,
				   bool pse_eligible,
				   bool pse_before_se,
				   bool se_eligible);
extern u64  bore_place_vslice(u64 vslice, bool is_initial_or_wakeup,
			      bool futex_waiting);
extern void bore_sysctl_apply_enabled(void);
extern void bore_sysctl_apply_inherit_type(void);
extern void bore_sysctl_apply_protect_slice_lv(void);
extern void bore_sysctl_apply_credit_cap(void);

/* Minimal C FFI primitives (implemented in kernel/sched/bore_ffi.c). */
extern void bore_ffi_set_static_key(u32 key_id, bool enable);
extern bool bore_ffi_task_is_idle_policy(struct task_struct *p);
extern bool bore_ffi_task_is_fair_eligible(struct task_struct *p);
extern bool bore_ffi_task_in_iowait(struct task_struct *p);
extern bool bore_ffi_task_cgroup_frozen(struct task_struct *p);
extern void bore_ffi_reweight_task_fair(struct task_struct *p,
					struct load_weight *lw);
extern void bore_ffi_set_load_weight(struct task_struct *p, bool update_load);
extern u64  bore_ffi_rq_clock(struct task_struct *p);
extern void bore_ffi_rcu_read_lock(void);
extern void bore_ffi_rcu_read_unlock(void);
extern struct task_struct *bore_ffi_real_parent_rcu(struct task_struct *p);
extern struct task_struct *bore_ffi_real_parent_access(struct task_struct *p);
extern struct task_struct *bore_ffi_first_child_rcu(struct task_struct *p);
extern struct task_struct *bore_ffi_next_child_rcu(struct task_struct *parent,
						   struct task_struct *child);
extern struct task_struct *bore_ffi_next_thread(struct task_struct *p);
extern struct task_struct *bore_ffi_init_task(void);
extern void bore_ffi_readjust_all_tasks(void);

/* Exposed from kernel/sched/fair.c so bore_ffi.c can delegate reweighting. */
extern void reweight_task_fair(struct rq *rq, struct task_struct *p,
			       const struct load_weight *lw);

#endif /* _KERNEL_SCHED_BORE_H */
