// SPDX-License-Identifier: GPL-2.0-only
/*
 * Ringo NTSYNC-RS driver: /dev/ntsync miscdevice with Rust state machine,
 * stack-allocated wait fast paths (<= 8 objs, zero kmalloc), deadlock-free
 * ascending-address wait_all fast path (bypassing global dev->wait_all_lock),
 * and direct BORE-RS futex_waiting / power-governor wake coupling.
 *
 * Based on Linux 7.4 drivers/misc/ntsync.c (Copyright (C) 2024 Elizabeth Figura).
 */
#include <linux/anon_inodes.h>
#include <linux/atomic.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/hrtimer.h>
#include <linux/ktime.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/overflow.h>
#include <linux/proc_fs.h>
#include <linux/ringo_ntsync.h>
#ifdef CONFIG_RINGO_POWER_RS
#include <linux/ringo_power.h>
#endif
#include <linux/sched.h>
#ifdef CONFIG_SCHED_BORE
#include <linux/sched/bore.h>
#endif
#include <linux/sched/signal.h>
#include <linux/sched/stat.h>
#include <linux/seq_file.h>
#include <linux/slab.h>
#include <linux/spinlock.h>
#include <linux/time_namespace.h>
#include <uapi/linux/ntsync.h>

#define NTSYNC_NAME	"ntsync"

struct ntsync_obj {
	spinlock_t lock;
	int dev_locked;

	struct ringo_ntsync_obj_state state;

	struct file *file;
	struct ntsync_device *dev;

	struct list_head any_waiters;
	struct list_head all_waiters;

	atomic_t all_hint;
};

struct ntsync_q_entry {
	struct list_head node;
	struct ntsync_q *q;
	struct ntsync_obj *obj;
	__u32 index;
};

struct ntsync_q {
	struct task_struct *task;
	__u32 owner;
	atomic_t signaled;
	bool all;
	bool ownerdead;
	__u32 count;
	struct ntsync_q_entry entries[];
};

struct ntsync_q_stack {
	struct ntsync_q q;
	struct ntsync_q_entry entries[RINGO_NTSYNC_STACK_WAIT_MAX];
};

struct ntsync_device {
	struct mutex wait_all_lock;
	struct file *file;
};

static void dev_lock_obj(struct ntsync_device *dev, struct ntsync_obj *obj)
{
	lockdep_assert_held(&dev->wait_all_lock);
	spin_lock(&obj->lock);
	obj->dev_locked = 1;
	spin_unlock(&obj->lock);
}

static void dev_unlock_obj(struct ntsync_device *dev, struct ntsync_obj *obj)
{
	lockdep_assert_held(&dev->wait_all_lock);
	spin_lock(&obj->lock);
	obj->dev_locked = 0;
	spin_unlock(&obj->lock);
}

static void obj_lock(struct ntsync_obj *obj)
{
	struct ntsync_device *dev = obj->dev;

	for (;;) {
		spin_lock(&obj->lock);
		if (likely(!obj->dev_locked))
			break;

		spin_unlock(&obj->lock);
		mutex_lock(&dev->wait_all_lock);
		spin_lock(&obj->lock);
		lockdep_assert(!obj->dev_locked);
		spin_unlock(&obj->lock);
		mutex_unlock(&dev->wait_all_lock);
	}
}

static void obj_unlock(struct ntsync_obj *obj)
{
	spin_unlock(&obj->lock);
}

static bool ntsync_lock_obj(struct ntsync_device *dev, struct ntsync_obj *obj)
{
	bool all;

	obj_lock(obj);
	all = atomic_read(&obj->all_hint);
	if (unlikely(all)) {
		obj_unlock(obj);
		mutex_lock(&dev->wait_all_lock);
		dev_lock_obj(dev, obj);
	}

	return all;
}

static void ntsync_unlock_obj(struct ntsync_device *dev, struct ntsync_obj *obj, bool all)
{
	if (all) {
		dev_unlock_obj(dev, obj);
		mutex_unlock(&dev->wait_all_lock);
	} else {
		obj_unlock(obj);
	}
}

static void try_wake_all(struct ntsync_device *dev, struct ntsync_q *q,
			 struct ntsync_obj *locked_obj)
{
	__u32 count = q->count;
	bool can_wake = true;
	int signaled = -1;
	__u32 i;

	lockdep_assert_held(&dev->wait_all_lock);

	for (i = 0; i < count; i++) {
		if (q->entries[i].obj != locked_obj)
			dev_lock_obj(dev, q->entries[i].obj);
	}

	for (i = 0; i < count; i++) {
		if (!ringo_ntsync_rs_is_signaled(&q->entries[i].obj->state, q->owner)) {
			can_wake = false;
			break;
		}
	}

	if (can_wake && atomic_try_cmpxchg(&q->signaled, &signaled, 0)) {
		for (i = 0; i < count; i++) {
			bool dead = false;

			ringo_ntsync_rs_try_acquire(&q->entries[i].obj->state,
						    q->owner, &dead);
			if (dead)
				q->ownerdead = true;
		}
		wake_up_process(q->task);
	}

	for (i = 0; i < count; i++) {
		if (q->entries[i].obj != locked_obj)
			dev_unlock_obj(dev, q->entries[i].obj);
	}
}

static void try_wake_all_obj(struct ntsync_device *dev, struct ntsync_obj *obj)
{
	struct ntsync_q_entry *entry;

	lockdep_assert_held(&dev->wait_all_lock);
	list_for_each_entry(entry, &obj->all_waiters, node)
		try_wake_all(dev, entry->q, obj);
}

static void try_wake_any_obj(struct ntsync_obj *obj)
{
	struct ntsync_q_entry *entry;

	list_for_each_entry(entry, &obj->any_waiters, node) {
		struct ntsync_q *q = entry->q;
		int signaled = -1;

		if (!ringo_ntsync_rs_is_signaled(&obj->state, q->owner)) {
			if (obj->state.kind != RINGO_NTSYNC_TYPE_MUTEX)
				break;
			continue;
		}

		if (atomic_try_cmpxchg(&q->signaled, &signaled, entry->index)) {
			bool dead = false;

			ringo_ntsync_rs_try_acquire(&obj->state, q->owner, &dead);
			if (dead)
				q->ownerdead = true;
			wake_up_process(q->task);
		}
	}
}

static int ntsync_sem_release(struct ntsync_obj *sem, void __user *argp)
{
	struct ntsync_device *dev = sem->dev;
	__u32 __user *user_args = argp;
	__u32 prev_count = 0;
	__u32 args;
	bool all;
	int ret;

	if (copy_from_user(&args, argp, sizeof(args)))
		return -EFAULT;
	if (sem->state.kind != RINGO_NTSYNC_TYPE_SEM)
		return -EINVAL;

	all = ntsync_lock_obj(dev, sem);
	ret = ringo_ntsync_rs_sem_release(&sem->state, args, &prev_count);
	if (!ret) {
		if (all)
			try_wake_all_obj(dev, sem);
		try_wake_any_obj(sem);
		ringo_ntsync_rs_stat_inc(RINGO_NTSYNC_STAT_SEM_RELEASES);
	}
	ntsync_unlock_obj(dev, sem, all);

	if (!ret && put_user(prev_count, user_args))
		ret = -EFAULT;
	return ret;
}

static int ntsync_mutex_unlock(struct ntsync_obj *mutex, void __user *argp)
{
	struct ntsync_mutex_args __user *user_args = argp;
	struct ntsync_device *dev = mutex->dev;
	struct ntsync_mutex_args args;
	__u32 prev_count = 0;
	bool all;
	int ret;

	if (copy_from_user(&args, argp, sizeof(args)))
		return -EFAULT;
	if (!args.owner || mutex->state.kind != RINGO_NTSYNC_TYPE_MUTEX)
		return -EINVAL;

	all = ntsync_lock_obj(dev, mutex);
	ret = ringo_ntsync_rs_mutex_unlock(&mutex->state, args.owner, &prev_count);
	if (!ret) {
		if (all)
			try_wake_all_obj(dev, mutex);
		try_wake_any_obj(mutex);
		ringo_ntsync_rs_stat_inc(RINGO_NTSYNC_STAT_MUTEX_UNLOCKS);
	}
	ntsync_unlock_obj(dev, mutex, all);

	if (!ret && put_user(prev_count, &user_args->count))
		ret = -EFAULT;
	return ret;
}

static int ntsync_mutex_kill(struct ntsync_obj *mutex, void __user *argp)
{
	struct ntsync_device *dev = mutex->dev;
	__u32 owner;
	bool all;
	int ret;

	if (get_user(owner, (__u32 __user *)argp))
		return -EFAULT;
	if (!owner || mutex->state.kind != RINGO_NTSYNC_TYPE_MUTEX)
		return -EINVAL;

	all = ntsync_lock_obj(dev, mutex);
	ret = ringo_ntsync_rs_mutex_kill(&mutex->state, owner);
	if (!ret) {
		if (all)
			try_wake_all_obj(dev, mutex);
		try_wake_any_obj(mutex);
	}
	ntsync_unlock_obj(dev, mutex, all);

	return ret;
}

static int ntsync_event_set(struct ntsync_obj *event, void __user *argp, bool pulse)
{
	struct ntsync_device *dev = event->dev;
	__u32 prev_state;
	bool all;

	if (event->state.kind != RINGO_NTSYNC_TYPE_EVENT)
		return -EINVAL;

	all = ntsync_lock_obj(dev, event);
	prev_state = ringo_ntsync_rs_event_set(&event->state, false);
	if (all)
		try_wake_all_obj(dev, event);
	try_wake_any_obj(event);
	if (pulse)
		ringo_ntsync_rs_event_reset(&event->state);
	ringo_ntsync_rs_stat_inc(RINGO_NTSYNC_STAT_EVENT_SETS);
	ntsync_unlock_obj(dev, event, all);

	if (put_user(prev_state, (__u32 __user *)argp))
		return -EFAULT;
	return 0;
}

static int ntsync_event_reset(struct ntsync_obj *event, void __user *argp)
{
	struct ntsync_device *dev = event->dev;
	__u32 prev_state;
	bool all;

	if (event->state.kind != RINGO_NTSYNC_TYPE_EVENT)
		return -EINVAL;

	all = ntsync_lock_obj(dev, event);
	prev_state = ringo_ntsync_rs_event_reset(&event->state);
	ntsync_unlock_obj(dev, event, all);

	if (put_user(prev_state, (__u32 __user *)argp))
		return -EFAULT;
	return 0;
}

static int ntsync_sem_read(struct ntsync_obj *sem, void __user *argp)
{
	struct ntsync_sem_args args;
	bool all;

	if (sem->state.kind != RINGO_NTSYNC_TYPE_SEM)
		return -EINVAL;

	all = ntsync_lock_obj(sem->dev, sem);
	args.count = sem->state.count;
	args.max = sem->state.max;
	ntsync_unlock_obj(sem->dev, sem, all);

	return copy_to_user(argp, &args, sizeof(args)) ? -EFAULT : 0;
}

static int ntsync_mutex_read(struct ntsync_obj *mutex, void __user *argp)
{
	struct ntsync_mutex_args args;
	bool all;
	int ret;

	if (mutex->state.kind != RINGO_NTSYNC_TYPE_MUTEX)
		return -EINVAL;

	all = ntsync_lock_obj(mutex->dev, mutex);
	args.count = mutex->state.count;
	args.owner = mutex->state.owner;
	ret = mutex->state.ownerdead ? -EOWNERDEAD : 0;
	ntsync_unlock_obj(mutex->dev, mutex, all);

	if (copy_to_user(argp, &args, sizeof(args)))
		return -EFAULT;
	return ret;
}

static int ntsync_event_read(struct ntsync_obj *event, void __user *argp)
{
	struct ntsync_event_args args;
	bool all;

	if (event->state.kind != RINGO_NTSYNC_TYPE_EVENT)
		return -EINVAL;

	all = ntsync_lock_obj(event->dev, event);
	args.manual = event->state.manual;
	args.signaled = event->state.signaled;
	ntsync_unlock_obj(event->dev, event, all);

	return copy_to_user(argp, &args, sizeof(args)) ? -EFAULT : 0;
}

static void ntsync_free_obj(struct ntsync_obj *obj)
{
	fput(obj->dev->file);
	kfree(obj);
}

static int ntsync_obj_release(struct inode *inode, struct file *file)
{
	ntsync_free_obj(file->private_data);
	return 0;
}

static long ntsync_obj_ioctl(struct file *file, unsigned int cmd,
			     unsigned long parm)
{
	struct ntsync_obj *obj = file->private_data;
	void __user *argp = (void __user *)parm;

	switch (cmd) {
	case NTSYNC_IOC_SEM_RELEASE:
		return ntsync_sem_release(obj, argp);
	case NTSYNC_IOC_SEM_READ:
		return ntsync_sem_read(obj, argp);
	case NTSYNC_IOC_MUTEX_UNLOCK:
		return ntsync_mutex_unlock(obj, argp);
	case NTSYNC_IOC_MUTEX_KILL:
		return ntsync_mutex_kill(obj, argp);
	case NTSYNC_IOC_MUTEX_READ:
		return ntsync_mutex_read(obj, argp);
	case NTSYNC_IOC_EVENT_SET:
		return ntsync_event_set(obj, argp, false);
	case NTSYNC_IOC_EVENT_RESET:
		return ntsync_event_reset(obj, argp);
	case NTSYNC_IOC_EVENT_PULSE:
		return ntsync_event_set(obj, argp, true);
	case NTSYNC_IOC_EVENT_READ:
		return ntsync_event_read(obj, argp);
	default:
		return -ENOIOCTLCMD;
	}
}

static const struct file_operations ntsync_obj_fops = {
	.owner		= THIS_MODULE,
	.release	= ntsync_obj_release,
	.unlocked_ioctl	= ntsync_obj_ioctl,
	.compat_ioctl	= compat_ptr_ioctl,
};

static struct ntsync_obj *ntsync_alloc_obj(struct ntsync_device *dev, u32 kind)
{
	struct ntsync_obj *obj;

	obj = kzalloc_obj(*obj);
	if (!obj)
		return NULL;
	obj->state.kind = kind;
	obj->dev = dev;
	get_file(dev->file);
	spin_lock_init(&obj->lock);
	INIT_LIST_HEAD(&obj->any_waiters);
	INIT_LIST_HEAD(&obj->all_waiters);
	atomic_set(&obj->all_hint, 0);
	return obj;
}

static int ntsync_obj_get_fd(struct ntsync_obj *obj)
{
	FD_PREPARE(fdf, O_CLOEXEC,
		   anon_inode_getfile("ntsync", &ntsync_obj_fops, obj, O_RDWR));
	if (fdf->fd < 0)
		return fdf->fd;
	obj->file = fdf->file;
	return fd_publish(fdf);
}

static int ntsync_create_sem(struct ntsync_device *dev, void __user *argp)
{
	struct ntsync_sem_args args;
	struct ntsync_obj *sem;
	int fd;

	if (copy_from_user(&args, argp, sizeof(args)))
		return -EFAULT;
	if (args.count > args.max)
		return -EINVAL;

	sem = ntsync_alloc_obj(dev, RINGO_NTSYNC_TYPE_SEM);
	if (!sem)
		return -ENOMEM;
	sem->state.count = args.count;
	sem->state.max = args.max;
	fd = ntsync_obj_get_fd(sem);
	if (fd < 0)
		ntsync_free_obj(sem);
	return fd;
}

static int ntsync_create_mutex(struct ntsync_device *dev, void __user *argp)
{
	struct ntsync_mutex_args args;
	struct ntsync_obj *mutex;
	int fd;

	if (copy_from_user(&args, argp, sizeof(args)))
		return -EFAULT;
	if (!args.owner != !args.count)
		return -EINVAL;

	mutex = ntsync_alloc_obj(dev, RINGO_NTSYNC_TYPE_MUTEX);
	if (!mutex)
		return -ENOMEM;
	mutex->state.count = args.count;
	mutex->state.owner = args.owner;
	fd = ntsync_obj_get_fd(mutex);
	if (fd < 0)
		ntsync_free_obj(mutex);
	return fd;
}

static int ntsync_create_event(struct ntsync_device *dev, void __user *argp)
{
	struct ntsync_event_args args;
	struct ntsync_obj *event;
	int fd;

	if (copy_from_user(&args, argp, sizeof(args)))
		return -EFAULT;

	event = ntsync_alloc_obj(dev, RINGO_NTSYNC_TYPE_EVENT);
	if (!event)
		return -ENOMEM;
	event->state.manual = args.manual ? 1 : 0;
	event->state.signaled = args.signaled ? 1 : 0;
	fd = ntsync_obj_get_fd(event);
	if (fd < 0)
		ntsync_free_obj(event);
	return fd;
}

static struct ntsync_obj *get_obj(struct ntsync_device *dev, int fd)
{
	struct file *file = fget(fd);
	struct ntsync_obj *obj;

	if (!file)
		return NULL;
	if (file->f_op != &ntsync_obj_fops) {
		fput(file);
		return NULL;
	}
	obj = file->private_data;
	if (obj->dev != dev) {
		fput(file);
		return NULL;
	}
	return obj;
}

static void put_obj(struct ntsync_obj *obj)
{
	fput(obj->file);
}

static int ntsync_schedule(const struct ntsync_q *q, const struct ntsync_wait_args *args)
{
	ktime_t timeout = ns_to_ktime(args->timeout);
	clockid_t clock = CLOCK_MONOTONIC;
	ktime_t *timeout_ptr;
	u64 spin_budget = 0;
	u64 wait_start = 0;
	u8 score = 0;
	int ret = 0;

	timeout_ptr = (args->timeout == U64_MAX ? NULL : &timeout);
	if (args->flags & NTSYNC_WAIT_REALTIME)
		clock = CLOCK_REALTIME;
	else
		timeout = timens_ktime_to_host(clock, timeout);

#ifdef CONFIG_SCHED_BORE
	score = bore_score(current);
#endif
	if (timeout_ptr == NULL || ktime_compare(timeout, ktime_get()) > 0) {
		if (!signal_pending(current) && !need_resched())
			spin_budget = ringo_ntsync_rs_spin_budget_ns(score, single_task_running());
	}

	if (spin_budget > 0) {
		u64 start = ktime_get_mono_fast_ns();
		u64 elapsed = 0;

		wait_start = start;
		do {
			if (atomic_read(&q->signaled) != -1) {
				ringo_ntsync_rs_stat_inc(RINGO_NTSYNC_STAT_SPIN_HITS);
				ringo_ntsync_rs_record_wait_ns(ktime_get_mono_fast_ns() - start);
				return 0;
			}
			if (signal_pending(current) || need_resched())
				break;
			cpu_relax();
			elapsed = ktime_get_mono_fast_ns() - start;
		} while (elapsed < spin_budget);
	} else {
		wait_start = ktime_get_mono_fast_ns();
	}

	ringo_ntsync_rs_stat_inc(RINGO_NTSYNC_STAT_BORE_SLEEPS);
	do {
		if (signal_pending(current)) {
			ret = -ERESTARTSYS;
			break;
		}

		set_current_state(TASK_INTERRUPTIBLE);
		if (atomic_read(&q->signaled) != -1) {
			ret = 0;
			break;
		}
#ifdef CONFIG_SCHED_BORE
		bore_futex_wait(true);
#endif
#ifdef CONFIG_RINGO_POWER_RS
		ringo_power_notify_cpu_interactive_now();
#endif
		ret = schedule_hrtimeout_range_clock(timeout_ptr, 0, HRTIMER_MODE_ABS, clock);
#ifdef CONFIG_SCHED_BORE
		bore_futex_wait(false);
#endif
	} while (ret < 0);
	__set_current_state(TASK_RUNNING);

	if (wait_start != 0)
		ringo_ntsync_rs_record_wait_ns(ktime_get_mono_fast_ns() - wait_start);

	return ret;
}

static int setup_wait(struct ntsync_device *dev,
		      const struct ntsync_wait_args *args, bool all,
		      struct ntsync_q_stack *stack_buf,
		      struct ntsync_q **ret_q, bool *heap_alloc)
{
	int fds[NTSYNC_MAX_WAIT_COUNT + 1];
	const __u32 count = args->count;
	size_t size = array_size(count, sizeof(fds[0]));
	struct ntsync_q *q;
	__u32 total_count;
	__u32 i, j, k;

	if (args->pad || (args->flags & ~NTSYNC_WAIT_REALTIME))
		return -EINVAL;
	if (!args->owner)
		return -EINVAL;
	if (size >= sizeof(fds))
		return -EINVAL;

	total_count = count + (args->alert ? 1 : 0);

	if (copy_from_user(fds, u64_to_user_ptr(args->objs), size))
		return -EFAULT;
	if (args->alert)
		fds[count] = args->alert;

	if (total_count <= RINGO_NTSYNC_STACK_WAIT_MAX) {
		q = &stack_buf->q;
		*heap_alloc = false;
	} else {
		q = kmalloc_flex(*q, entries, total_count);
		if (!q)
			return -ENOMEM;
		*heap_alloc = true;
	}

	q->task = current;
	q->owner = args->owner;
	atomic_set(&q->signaled, -1);
	q->all = all;
	q->ownerdead = false;
	q->count = count;

	for (i = 0; i < total_count; i++) {
		struct ntsync_q_entry *entry = &q->entries[i];
		struct ntsync_obj *obj = get_obj(dev, fds[i]);

		if (!obj)
			goto err;

		entry->obj = obj;
		entry->q = q;
		entry->index = i;
	}

	if (all && total_count > 1) {
		uintptr_t addrs[NTSYNC_MAX_WAIT_COUNT + 1];

		for (k = 0; k < count; k++)
			addrs[k] = (uintptr_t)q->entries[k].obj;
		if (!ringo_ntsync_rs_sort_unique_addrs(addrs, count))
			goto err;
		if (args->alert) {
			for (k = 0; k < count; k++) {
				if (q->entries[count].obj == q->entries[k].obj)
					goto err;
			}
		}
	}

	*ret_q = q;
	return 0;

err:
	for (j = 0; j < i; j++)
		put_obj(q->entries[j].obj);
	if (*heap_alloc)
		kfree(q);
	return -EINVAL;
}

static int ntsync_wait_any(struct ntsync_device *dev, void __user *argp)
{
	struct ntsync_q_stack stack_buf;
	struct ntsync_wait_args args;
	__u32 i, total_count;
	bool heap_alloc = false;
	struct ntsync_q *q;
	int signaled;
	bool all;
	int ret;

	if (copy_from_user(&args, argp, sizeof(args)))
		return -EFAULT;

	ret = setup_wait(dev, &args, false, &stack_buf, &q, &heap_alloc);
	if (ret < 0)
		return ret;

	total_count = args.count + (args.alert ? 1 : 0);

	/* Fast path: check already-signaled objects without touching waiter lists. */
	for (i = 0; i < total_count; i++) {
		struct ntsync_obj *obj = q->entries[i].obj;
		bool dead = false;
		bool got;

		all = ntsync_lock_obj(dev, obj);
		got = list_empty(&obj->any_waiters) &&
		      ringo_ntsync_rs_try_acquire(&obj->state, q->owner, &dead);
		ntsync_unlock_obj(dev, obj, all);
		if (got) {
			struct ntsync_wait_args __user *user_args = argp;
			__u32 j;

			for (j = 0; j < total_count; j++)
				put_obj(q->entries[j].obj);
			if (heap_alloc)
				kfree(q);
			ringo_ntsync_rs_stat_inc(RINGO_NTSYNC_STAT_WAIT_ANY_FAST);
			ret = dead ? -EOWNERDEAD : 0;
			if (put_user((int)i, &user_args->index))
				ret = -EFAULT;
			return ret;
		}
	}

	ringo_ntsync_rs_stat_inc(RINGO_NTSYNC_STAT_WAIT_ANY_SLOW);

	for (i = 0; i < total_count; i++) {
		struct ntsync_q_entry *entry = &q->entries[i];
		struct ntsync_obj *obj = entry->obj;

		all = ntsync_lock_obj(dev, obj);
		list_add_tail(&entry->node, &obj->any_waiters);
		ntsync_unlock_obj(dev, obj, all);
	}

	for (i = 0; i < total_count; i++) {
		struct ntsync_obj *obj = q->entries[i].obj;

		if (atomic_read(&q->signaled) != -1)
			break;
		all = ntsync_lock_obj(dev, obj);
		try_wake_any_obj(obj);
		ntsync_unlock_obj(dev, obj, all);
	}

	ret = ntsync_schedule(q, &args);

	for (i = 0; i < total_count; i++) {
		struct ntsync_q_entry *entry = &q->entries[i];
		struct ntsync_obj *obj = entry->obj;

		all = ntsync_lock_obj(dev, obj);
		list_del(&entry->node);
		ntsync_unlock_obj(dev, obj, all);
		put_obj(obj);
	}

	signaled = atomic_read(&q->signaled);
	if (signaled != -1) {
		struct ntsync_wait_args __user *user_args = argp;

		ret = q->ownerdead ? -EOWNERDEAD : 0;
		if (put_user(signaled, &user_args->index))
			ret = -EFAULT;
	} else if (!ret) {
		ret = -ETIMEDOUT;
	}

	if (heap_alloc)
		kfree(q);
	return ret;
}

/*
 * Lock-ordered wait_all fast path: acquires per-object spinlocks in strictly
 * ascending pointer order (deadlock-free) and bypasses dev->wait_all_lock
 * completely whenever none of the target objects is currently in a slow-path
 * wait_all. Returns 1 if satisfied, 0 if slow path is needed, or -errno.
 */
static int ntsync_wait_all_fast(struct ntsync_q *q, __u32 count, bool *ownerdead_out)
{
	uintptr_t addrs[NTSYNC_MAX_WAIT_COUNT];
	struct ntsync_obj *objs[NTSYNC_MAX_WAIT_COUNT];
	__u32 i, locked = 0;
	bool can_acquire = true;

	if (!count || count > NTSYNC_MAX_WAIT_COUNT)
		return 0;

	for (i = 0; i < count; i++)
		addrs[i] = (uintptr_t)q->entries[i].obj;

	if (!ringo_ntsync_rs_sort_unique_addrs(addrs, count))
		return -EINVAL;

	for (i = 0; i < count; i++) {
		struct ntsync_obj *obj = (struct ntsync_obj *)addrs[i];

		objs[i] = obj;
		spin_lock(&obj->lock);
		locked++;
		if (unlikely(obj->dev_locked || atomic_read(&obj->all_hint))) {
			can_acquire = false;
			goto unlock_abort;
		}
		if (!ringo_ntsync_rs_is_signaled(&obj->state, q->owner)) {
			can_acquire = false;
			break;
		}
	}

	if (can_acquire) {
		bool any_dead = false;

		for (i = 0; i < count; i++) {
			bool dead = false;

			ringo_ntsync_rs_try_acquire(&objs[i]->state, q->owner, &dead);
			if (dead)
				any_dead = true;
		}
		*ownerdead_out = any_dead;
		while (locked > 0)
			spin_unlock(&objs[--locked]->lock);
		return 1;
	}

unlock_abort:
	while (locked > 0)
		spin_unlock(&objs[--locked]->lock);
	return 0;
}

static int ntsync_wait_all(struct ntsync_device *dev, void __user *argp)
{
	struct ntsync_q_stack stack_buf;
	struct ntsync_wait_args args;
	bool heap_alloc = false;
	bool fast_dead = false;
	struct ntsync_q *q;
	int signaled;
	int fast_ret;
	__u32 i;
	int ret;

	if (copy_from_user(&args, argp, sizeof(args)))
		return -EFAULT;

	ret = setup_wait(dev, &args, true, &stack_buf, &q, &heap_alloc);
	if (ret < 0)
		return ret;

	fast_ret = ntsync_wait_all_fast(q, args.count, &fast_dead);
	if (fast_ret < 0) {
		__u32 total = args.count + (args.alert ? 1 : 0);

		for (i = 0; i < total; i++)
			put_obj(q->entries[i].obj);
		if (heap_alloc)
			kfree(q);
		return fast_ret;
	}
	if (fast_ret > 0) {
		struct ntsync_wait_args __user *user_args = argp;
		__u32 total = args.count + (args.alert ? 1 : 0);

		for (i = 0; i < total; i++)
			put_obj(q->entries[i].obj);
		if (heap_alloc)
			kfree(q);
		ringo_ntsync_rs_stat_inc(RINGO_NTSYNC_STAT_WAIT_ALL_FAST);
		ret = fast_dead ? -EOWNERDEAD : 0;
		if (put_user(0, &user_args->index))
			ret = -EFAULT;
		return ret;
	}

	ringo_ntsync_rs_stat_inc(RINGO_NTSYNC_STAT_WAIT_ALL_SLOW);

	mutex_lock(&dev->wait_all_lock);
	for (i = 0; i < args.count; i++) {
		struct ntsync_q_entry *entry = &q->entries[i];
		struct ntsync_obj *obj = entry->obj;

		atomic_inc(&obj->all_hint);
		list_add_tail(&entry->node, &obj->all_waiters);
	}
	if (args.alert) {
		struct ntsync_q_entry *entry = &q->entries[args.count];
		struct ntsync_obj *obj = entry->obj;

		dev_lock_obj(dev, obj);
		list_add_tail(&entry->node, &obj->any_waiters);
		dev_unlock_obj(dev, obj);
	}

	try_wake_all(dev, q, NULL);
	mutex_unlock(&dev->wait_all_lock);

	if (args.alert) {
		struct ntsync_obj *obj = q->entries[args.count].obj;

		if (atomic_read(&q->signaled) == -1) {
			bool all = ntsync_lock_obj(dev, obj);

			try_wake_any_obj(obj);
			ntsync_unlock_obj(dev, obj, all);
		}
	}

	ret = ntsync_schedule(q, &args);

	mutex_lock(&dev->wait_all_lock);
	for (i = 0; i < args.count; i++) {
		struct ntsync_q_entry *entry = &q->entries[i];
		struct ntsync_obj *obj = entry->obj;

		list_del(&entry->node);
		atomic_dec(&obj->all_hint);
		put_obj(obj);
	}
	mutex_unlock(&dev->wait_all_lock);

	if (args.alert) {
		struct ntsync_q_entry *entry = &q->entries[args.count];
		struct ntsync_obj *obj = entry->obj;
		bool all = ntsync_lock_obj(dev, obj);

		list_del(&entry->node);
		ntsync_unlock_obj(dev, obj, all);
		put_obj(obj);
	}

	signaled = atomic_read(&q->signaled);
	if (signaled != -1) {
		struct ntsync_wait_args __user *user_args = argp;

		ret = q->ownerdead ? -EOWNERDEAD : 0;
		if (put_user(signaled, &user_args->index))
			ret = -EFAULT;
	} else if (!ret) {
		ret = -ETIMEDOUT;
	}

	if (heap_alloc)
		kfree(q);
	return ret;
}

static int ntsync_char_open(struct inode *inode, struct file *file)
{
	struct ntsync_device *dev = kzalloc_obj(*dev);

	if (!dev)
		return -ENOMEM;
	mutex_init(&dev->wait_all_lock);
	file->private_data = dev;
	dev->file = file;
	return nonseekable_open(inode, file);
}

static int ntsync_char_release(struct inode *inode, struct file *file)
{
	kfree(file->private_data);
	return 0;
}

static long ntsync_char_ioctl(struct file *file, unsigned int cmd,
			      unsigned long parm)
{
	struct ntsync_device *dev = file->private_data;
	void __user *argp = (void __user *)parm;

	switch (cmd) {
	case NTSYNC_IOC_CREATE_EVENT:
		return ntsync_create_event(dev, argp);
	case NTSYNC_IOC_CREATE_MUTEX:
		return ntsync_create_mutex(dev, argp);
	case NTSYNC_IOC_CREATE_SEM:
		return ntsync_create_sem(dev, argp);
	case NTSYNC_IOC_WAIT_ALL:
		return ntsync_wait_all(dev, argp);
	case NTSYNC_IOC_WAIT_ANY:
		return ntsync_wait_any(dev, argp);
	default:
		return -ENOIOCTLCMD;
	}
}

static const struct file_operations ntsync_fops = {
	.owner		= THIS_MODULE,
	.open		= ntsync_char_open,
	.release	= ntsync_char_release,
	.unlocked_ioctl	= ntsync_char_ioctl,
	.compat_ioctl	= compat_ptr_ioctl,
};

static struct miscdevice ntsync_misc = {
	.minor		= MISC_DYNAMIC_MINOR,
	.name		= NTSYNC_NAME,
	.fops		= &ntsync_fops,
	.mode		= 0666,
};

#ifdef CONFIG_PROC_FS
static int ringo_ntsync_proc_show(struct seq_file *m, void *v)
{
	struct ringo_ntsync_stats s;

	ringo_ntsync_rs_get_stats(&s);
	seq_printf(m,
		   "# ringo-ntsync-rs %s\n"
		   "wait_any_fast=%llu wait_any_slow=%llu wait_all_fast=%llu wait_all_slow=%llu bore_sleeps=%llu sem_releases=%llu mutex_unlocks=%llu event_sets=%llu spin_hits=%llu\n",
		   RINGO_NTSYNC_VERSION,
		   s.wait_any_fast, s.wait_any_slow,
		   s.wait_all_fast, s.wait_all_slow,
		   s.bore_sleeps, s.sem_releases,
		   s.mutex_unlocks, s.event_sets, s.spin_hits);
	return 0;
}

static int __init ringo_ntsync_proc_init(void)
{
	return proc_create_single("ringo_ntsync", 0444, NULL, ringo_ntsync_proc_show) ? 0 : -ENOMEM;
}
fs_initcall(ringo_ntsync_proc_init);
#endif

static int __init ringo_ntsync_init(void)
{
	return misc_register(&ntsync_misc);
}
device_initcall(ringo_ntsync_init);
