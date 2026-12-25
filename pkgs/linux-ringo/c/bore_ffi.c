// SPDX-License-Identifier: GPL-2.0
/*
 * Minimal C FFI bridge for the Ringo BORE-RS Rust CPU scheduler.
 *
 * Contains NO scheduling algorithm or policy logic: every scheduling decision,
 * burst calculation, penalty smoothing, cache average, and inheritance walk
 * executes in kernel/sched/bore_rs.rs. This file only wraps private kernel
 * macros/inline helpers, static keys, sysctl plumbing, and /proc/bore output.
 */
#include <linux/cpuset.h>
#include <linux/idr.h>
#include <linux/pid_namespace.h>
#include <linux/proc_fs.h>
#include <linux/rcupdate.h>
#include <linux/sched/bore.h>
#include <linux/sched/task.h>
#include <linux/seq_file.h>
#include <linux/sysctl.h>
#include "sched.h"

#ifdef CONFIG_SCHED_BORE

DEFINE_STATIC_KEY_TRUE(sched_bore_key);
DEFINE_STATIC_KEY_TRUE(sched_burst_inherit_key);
DEFINE_STATIC_KEY_TRUE(sched_burst_ancestor_key);
DEFINE_STATIC_KEY_TRUE(sched_burst_protect_slice_cond_key);
DEFINE_STATIC_KEY_FALSE(sched_burst_protect_slice_prefer_key);
DEFINE_STATIC_KEY_FALSE(sched_credit_key);

static int __maybe_unused bore_maxval_6_bits    = 63;
static int __maybe_unused bore_maxval_12_bits   = 4095;
static int __maybe_unused bore_maxval_1_million = 1000000;

static void bore_set_key(struct static_key *key, bool enable)
{
	if (enable)
		static_key_enable(key);
	else
		static_key_disable(key);
}

void bore_ffi_set_static_key(u32 key_id, bool enable)
{
	switch (key_id) {
	case BORE_KEY_BORE:
		bore_set_key(&sched_bore_key.key, enable);
		break;
	case BORE_KEY_INHERIT:
		bore_set_key(&sched_burst_inherit_key.key, enable);
		break;
	case BORE_KEY_ANCESTOR:
		bore_set_key(&sched_burst_ancestor_key.key, enable);
		break;
	case BORE_KEY_PROTECT_COND:
		bore_set_key(&sched_burst_protect_slice_cond_key.key, enable);
		break;
	case BORE_KEY_PROTECT_PREFER:
		bore_set_key(&sched_burst_protect_slice_prefer_key.key, enable);
		break;
	case BORE_KEY_CREDIT:
		bore_set_key(&sched_credit_key.key, enable);
		break;
	default:
		break;
	}
}

bool bore_ffi_task_is_idle_policy(struct task_struct *p)
{
	return task_has_idle_policy(p);
}

bool bore_ffi_task_is_fair_eligible(struct task_struct *p)
{
	return p && p->sched_class == &fair_sched_class && !p->exit_state;
}

bool bore_ffi_task_in_iowait(struct task_struct *p)
{
	return p->in_iowait;
}

bool bore_ffi_task_cgroup_frozen(struct task_struct *p)
{
	return cgroup_task_frozen(p);
}

void bore_ffi_reweight_task_fair(struct task_struct *p, struct load_weight *lw)
{
	reweight_task_fair(task_rq(p), p, lw);
}

void bore_ffi_set_load_weight(struct task_struct *p, bool update_load)
{
	set_load_weight(p, update_load);
}

u64 bore_ffi_rq_clock(struct task_struct *p)
{
	return rq_clock(task_rq(p));
}

void bore_ffi_rcu_read_lock(void)
{
	rcu_read_lock();
}

void bore_ffi_rcu_read_unlock(void)
{
	rcu_read_unlock();
}

struct task_struct *bore_ffi_real_parent_rcu(struct task_struct *p)
{
	return rcu_dereference(p->real_parent);
}

struct task_struct *bore_ffi_real_parent_access(struct task_struct *p)
{
	return rcu_access_pointer(p->real_parent);
}

struct task_struct *bore_ffi_first_child_rcu(struct task_struct *p)
{
	return list_first_or_null_rcu(&p->children, struct task_struct, sibling);
}

struct task_struct *bore_ffi_next_child_rcu(struct task_struct *parent,
					    struct task_struct *child)
{
	struct list_head *next = rcu_dereference(child->sibling.next);

	if (next == &parent->children)
		return NULL;
	return list_entry(next, struct task_struct, sibling);
}

struct task_struct *bore_ffi_next_thread(struct task_struct *p)
{
	return next_thread(p);
}

struct task_struct *bore_ffi_init_task(void)
{
	return &init_task;
}

void bore_ffi_readjust_all_tasks(void)
{
	struct task_struct *process, *task;
	struct rq *rq;
	struct rq_flags rf;

	scoped_guard(write_lock_irq, &tasklist_lock)
	for_each_process_thread(process, task) {
		if (!bore_ffi_task_is_fair_eligible(task))
			continue;
		rq = task_rq_lock(task, &rf);
		update_rq_clock(rq);
		bore_reweight_task(task);
		task_rq_unlock(rq, task, &rf);
	}
}

#ifdef CONFIG_SYSCTL
static int sched_bore_update_handler(const struct ctl_table *table,
				     int write, void __user *buffer,
				     size_t *lenp, loff_t *ppos)
{
	int ret = proc_dou8vec_minmax(table, write, buffer, lenp, ppos);

	if (ret || !write)
		return ret;
	bore_sysctl_apply_enabled();
	return 0;
}

static int sched_burst_inherit_type_update_handler(const struct ctl_table *table,
						   int write, void __user *buffer,
						   size_t *lenp, loff_t *ppos)
{
	int ret = proc_dou8vec_minmax(table, write, buffer, lenp, ppos);

	if (ret || !write)
		return ret;
	bore_sysctl_apply_inherit_type();
	return 0;
}

static int sched_burst_protect_slice_lv_update_handler(const struct ctl_table *table,
						       int write, void __user *buffer,
						       size_t *lenp, loff_t *ppos)
{
	int ret = proc_dou8vec_minmax(table, write, buffer, lenp, ppos);

	if (ret || !write)
		return ret;
	bore_sysctl_apply_protect_slice_lv();
	return 0;
}

static int sched_credit_cap_us_update_handler(const struct ctl_table *table,
					      int write, void __user *buffer,
					      size_t *lenp, loff_t *ppos)
{
	int ret = proc_douintvec_minmax(table, write, buffer, lenp, ppos);

	if (ret || !write)
		return ret;
	bore_sysctl_apply_credit_cap();
	return 0;
}

static struct ctl_table sched_bore_sysctls[] = {
	{
		.procname	= "sched_bore",
		.data		= &sched_bore,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= sched_bore_update_handler,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_ONE,
	},
	{
		.procname	= "sched_burst_inherit_type",
		.data		= &sched_burst_inherit_type,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= sched_burst_inherit_type_update_handler,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_TWO,
	},
	{
		.procname	= "sched_burst_smoothness",
		.data		= &sched_burst_smoothness,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_THREE,
	},
	{
		.procname	= "sched_burst_penalty_offset",
		.data		= &sched_burst_penalty_offset,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= &bore_maxval_6_bits,
	},
	{
		.procname	= "sched_burst_penalty_scale",
		.data		= &sched_burst_penalty_scale,
		.maxlen		= sizeof(u32),
		.mode		= 0644,
		.proc_handler	= proc_douintvec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= &bore_maxval_12_bits,
	},
	{
		.procname	= "sched_burst_cache_lifetime",
		.data		= &sched_burst_cache_lifetime,
		.maxlen		= sizeof(u32),
		.mode		= 0644,
		.proc_handler	= proc_douintvec,
	},
	{
		.procname	= "sched_burst_protect_slice_lv",
		.data		= &sched_burst_protect_slice_lv,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= sched_burst_protect_slice_lv_update_handler,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_THREE,
	},
	{
		.procname	= "sched_credit_cap_us",
		.data		= &sched_credit_cap_us,
		.maxlen		= sizeof(u32),
		.mode		= 0644,
		.proc_handler	= sched_credit_cap_us_update_handler,
		.extra1		= SYSCTL_ZERO,
		.extra2		= &bore_maxval_1_million,
	},
};

static int __init sched_bore_sysctl_init(void)
{
	register_sysctl_init("kernel", sched_bore_sysctls);
	return 0;
}
late_initcall(sched_bore_sysctl_init);
#endif /* CONFIG_SYSCTL */

#ifdef CONFIG_PROC_FS
struct bore_seq {
	int cursor;
};

static struct task_struct *bore_seq_get(struct seq_file *m, loff_t *pos)
{
	struct pid_namespace *ns = proc_pid_ns(file_inode(m->file)->i_sb);
	struct bore_seq *b = m->private;

	for (;;) {
		int nr = b->cursor;
		struct pid *pid = idr_get_next(&ns->idr, &nr);
		struct task_struct *p;

		if (!pid)
			return NULL;
		b->cursor = nr + 1;
		*pos = nr;
		p = pid_task(pid, PIDTYPE_PID);
		if (p && (fair_policy(p->policy) || idle_policy(p->policy)))
			return p;
		++*pos;
	}
}

static void *bore_seq_start(struct seq_file *m, loff_t *pos)
	__acquires(RCU)
{
	struct bore_seq *b = m->private;

	b->cursor = *pos;
	rcu_read_lock();
	return *pos ? bore_seq_get(m, pos) : SEQ_START_TOKEN;
}

static void bore_seq_stop(struct seq_file *m, void *v)
	__releases(RCU)
{
	rcu_read_unlock();
}

static void *bore_seq_next(struct seq_file *m, void *v, loff_t *pos)
{
	++*pos;
	return bore_seq_get(m, pos);
}

static int bore_seq_show(struct seq_file *m, void *v)
{
	struct pid_namespace *ns = proc_pid_ns(file_inode(m->file)->i_sb);
	struct task_struct *p = v;
	char comm[TASK_COMM_LEN];
	pid_t nr;

	if (v == SEQ_START_TOKEN) {
		seq_printf(m, "# bore-rs %s enabled=%u offset=%u scale=%u smoothness=%u\n",
			   SCHED_BORE_VERSION, READ_ONCE(sched_bore),
			   READ_ONCE(sched_burst_penalty_offset),
			   READ_ONCE(sched_burst_penalty_scale),
			   READ_ONCE(sched_burst_smoothness));
		seq_puts(m, "pid cpu state policy nice score burst_ns prev comm\n");
		return 0;
	}

	nr = task_pid_nr_ns(p, ns);
	if (!nr)
		return SEQ_SKIP;

	get_task_comm(comm, p);
	seq_put_decimal_ll(m, "", nr);
	seq_put_decimal_ull(m, " ", task_cpu(p));
	seq_putc(m, ' ');
	seq_putc(m, task_state_to_char(p));
	seq_put_decimal_ull(m, " ", p->policy);
	seq_put_decimal_ll(m, " ", task_nice(p));
	seq_put_decimal_ull(m, " ", bore_score(p));
	seq_put_decimal_ull(m, " ", READ_ONCE(p->bore.burst_time));
	seq_put_decimal_ull(m, " ", READ_ONCE(p->bore.prev_penalty) >> 8);
	seq_putc(m, ' ');
	if (unlikely(strpbrk(comm, "\n\\")))
		seq_escape(m, comm, "\n\\");
	else
		seq_puts(m, comm);
	seq_putc(m, '\n');
	return 0;
}

static const struct seq_operations bore_seq_ops = {
	.start = bore_seq_start,
	.next  = bore_seq_next,
	.stop  = bore_seq_stop,
	.show  = bore_seq_show,
};

static int __init bore_proc_init(void)
{
	return proc_create_seq_private("bore", 0400, NULL, &bore_seq_ops,
				       sizeof(struct bore_seq), NULL) ? 0 : -ENOMEM;
}
fs_initcall(bore_proc_init);
#endif /* CONFIG_PROC_FS */

#endif /* CONFIG_SCHED_BORE */
