// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The host's process of a child that ended may be the next child's of the same program, once nothing
 * of the first is left in it: that saves the host making one, which takes it milliseconds. The host does
 * the emptying. This is what only the kernel knows: that the child ended by itself, that it could do
 * what its maker can and nothing else, that all the kernel had to do for it is done, and that the next
 * child is still like it.
 */

#include <linux/capability.h>
#include <linux/cgroup_namespace.h>
#include <linux/cred.h>
#include <linux/ipc_namespace.h>
#include <linux/mm.h>
#include <linux/mnt_namespace.h>
#include <linux/ns_common.h>
#include <linux/nsproxy.h>
#include <linux/pid_namespace.h>
#include <linux/rcupdate.h>
#include <linux/sched.h>
#include <linux/sched/mm.h>
#include <linux/sched/signal.h>
#include <linux/sched/task.h>
#include <linux/seccomp.h>
#include <linux/security.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/time_namespace.h>
#include <linux/utsname.h>
#include <net/net_namespace.h>

#include <asm/host.h>
#include <asm/leave.h>
#include <asm/mmu_context.h>
#include <asm/own.h>

#define ID(ns) ((ns) ? to_ns_common(ns)->ns_id : 0)

/* How many filters of system calls the task has. They are only ever added. */
static int filters_of(const struct task_struct *task)
{
#ifdef CONFIG_SECCOMP
	return atomic_read(&task->seccomp.filter_count);
#else
	return 0;
#endif
}

static int mode_of(const struct task_struct *task)
{
#ifdef CONFIG_SECCOMP
	return READ_ONCE(task->seccomp.mode);
#else
	return 0;
#endif
}

/*
 * What `task` may do and sees, in the namespaces and with the filters of `like`: another task than
 * `task` only for one that is being made by it and has none of its own yet. False for a task that has
 * no namespaces any more. The caller lets go of it with hosted_leave_drop().
 */
bool hosted_leave_take(struct task_struct *task, struct task_struct *like, struct hosted_leave *is)
{
	struct nsproxy *in;

	task_lock(like);
	in = like->nsproxy;
	if (in) {
		is->namespaces[0] = ID(in->uts_ns);
		is->namespaces[1] = ID(in->ipc_ns);
		is->namespaces[2] = in->mnt_ns ? from_mnt_ns(in->mnt_ns)->ns_id : 0;
		is->namespaces[3] = ID(in->pid_ns_for_children);
		is->namespaces[4] = ID(in->net_ns);
		is->namespaces[5] = ID(in->time_ns);
		is->namespaces[6] = ID(in->time_ns_for_children);
		is->namespaces[7] = ID(in->cgroup_ns);
	}
	task_unlock(like);
	if (!in)
		return false;
	is->filters = filters_of(like);
	is->mode = mode_of(like);
	is->no_new_privs = task_no_new_privs(like);
	is->cred = get_task_cred(task);
	return true;
}

void hosted_leave_drop(struct hosted_leave *is)
{
	put_cred(is->cred);
}

static bool same_groups(const struct group_info *one, const struct group_info *other)
{
	return one == other ||
	       (one->ngroups == other->ngroups &&
		!memcmp(one->gid, other->gid, one->ngroups * sizeof(one->gid[0])));
}

static bool same_cred(const struct cred *one, const struct cred *other)
{
	struct lsm_prop label, others;

	if (one == other)
		return true;
	if (!uid_eq(one->uid, other->uid) || !uid_eq(one->euid, other->euid) ||
	    !uid_eq(one->suid, other->suid) || !uid_eq(one->fsuid, other->fsuid) ||
	    !gid_eq(one->gid, other->gid) || !gid_eq(one->egid, other->egid) ||
	    !gid_eq(one->sgid, other->sgid) || !gid_eq(one->fsgid, other->fsgid))
		return false;
	if (one->user_ns != other->user_ns || one->securebits != other->securebits ||
	    !same_groups(one->group_info, other->group_info))
		return false;
	if (one->cap_inheritable.val != other->cap_inheritable.val ||
	    one->cap_permitted.val != other->cap_permitted.val ||
	    one->cap_effective.val != other->cap_effective.val ||
	    one->cap_bset.val != other->cap_bset.val ||
	    one->cap_ambient.val != other->cap_ambient.val)
		return false;
	lsmprop_init(&label);
	lsmprop_init(&others);
	security_cred_getlsmprop(one, &label);
	security_cred_getlsmprop(other, &others);
	return !memcmp(&label, &others, sizeof(label));
}

bool hosted_leave_same(const struct hosted_leave *one, const struct hosted_leave *other)
{
	return one->filters == other->filters && one->mode == other->mode &&
	       one->no_new_privs == other->no_new_privs &&
	       !memcmp(one->namespaces, other->namespaces, sizeof(one->namespaces)) &&
	       same_cred(one->cred, other->cred);
}

/* How many filters the process of the new `mm` begins with, which `task` is to have. */
void hosted_leave_begin(struct task_struct *task, struct mm_struct *mm)
{
	struct mm_struct *before = current->mm;
	int filters = filters_of(current);

	/* A new program: the process had some from its maker, which only waits for it while it has its memory. */
	if (task == current && before) {
		if (current->vfork_done) {
			rcu_read_lock();
			filters = filters_of(rcu_dereference(current->real_parent));
			rcu_read_unlock();
		} else {
			filters = before->context.filters;
		}
	}
	mm->context.filters = filters;
	mm->context.leaves = NULL;
	mm->context.maker = NULL;
	mm->context.kept = NULL;
	mm->context.goes_on = false;
}

/*
 * The host has, or is to have, a process of a child of `maker`'s that ended, and `now` is what a child
 * is that ends or begins. One that it has of a child that was something else is not for this one: the
 * host lets go of it. With `keep` the next is measured by `now`, which is the caller's no more.
 */
void hosted_leave_like(struct mm_struct *maker, struct hosted_leave *now, bool keep)
{
	struct hosted_leave *gone = NULL;

	spin_lock(&maker->context.lock);
	if (!maker->context.kept) {
		if (keep)
			maker->context.kept = now;
	} else if (hosted_leave_same(maker->context.kept, now)) {
		if (keep)
			gone = now;
	} else {
		gone = maker->context.kept;
		maker->context.kept = keep ? now : NULL;
		hosted_host->space_waits(maker->context.space);
	}
	spin_unlock(&maker->context.lock);
	if (gone) {
		hosted_leave_drop(gone);
		kfree(gone);
	}
}

/* The program of `maker` makes `task`, before the host hears of it. */
void hosted_leave_next(struct task_struct *task, struct mm_struct *maker)
{
	struct hosted_leave now;

	if (!READ_ONCE(maker->context.kept) || !hosted_leave_take(task, current, &now))
		return;
	hosted_leave_like(maker, &now, false);
	hosted_leave_drop(&now);
}

/* The maker of the task that ends, and the address space of its program, held, if the host asks. */
static struct mm_struct *maker_of(struct task_struct *task, struct task_struct **parent)
{
	struct mm_struct *mm;

	rcu_read_lock();
	*parent = rcu_dereference(task->real_parent);
	get_task_struct(*parent);
	rcu_read_unlock();
	task_lock(*parent);
	mm = (*parent)->flags & PF_KTHREAD ? NULL : (*parent)->mm;
	/* Nobody wants to know of a program that starts none after another, or waits for something. */
	if (mm && mm->context.space && READ_ONCE(mm->context.ahead))
		mmgrab(mm);
	else
		mm = NULL;
	task_unlock(*parent);
	return mm;
}

/*
 * The last user of `mm` ends. Its namespaces are still there, which are gone when its host thread is
 * (hosted_leave_over()). A program that a signal ended may have been anywhere.
 */
void hosted_leave_look(struct mm_struct *mm)
{
	struct task_struct *task = current, *parent;
	struct hosted_leave *is, makers;
	struct mm_struct *maker;
	bool same = false;

	if (!(task->flags & PF_EXITING) || task->thread.guest_mm != mm || !task->thread.guest ||
	    atomic_read(&task->signal->live) || (task->exit_code & 0xff))
		return;
	maker = maker_of(task, &parent);
	is = maker ? kmalloc(sizeof(*is), GFP_KERNEL | __GFP_NOWARN) : NULL;
	if (is && hosted_leave_take(task, task, is)) {
		if (hosted_leave_take(parent, parent, &makers)) {
			/* As many as it began with: neither has got one since. */
			same = is->filters == mm->context.filters &&
			       hosted_leave_same(is, &makers);
			hosted_leave_drop(&makers);
		}
		if (!same)
			hosted_leave_drop(is);
	}
	put_task_struct(parent);
	if (same) {
		mm->context.leaves = is;
		mm->context.maker = maker;
		return;
	}
	kfree(is);
	if (maker)
		mmdrop(maker);
}

/*
 * The only thread of the program in `mm` is about to be let go of on the host, and nothing of the
 * kernel's is left to be done for it: its files are closed, and whoever else would need its process
 * has a hold on the space, or its driver has pages of it. The host says whether the process is kept.
 */
void hosted_leave_over(struct mm_struct *mm)
{
	struct mm_struct *maker = mm->context.maker;
	struct hosted_leave *is = mm->context.leaves;
	unsigned long space;

	if (!is)
		return;
	mm->context.leaves = NULL;
	mm->context.maker = NULL;
	space = READ_ONCE(maker->context.space);
	/*
	 * Pages that a child of its own still shares are brought out of the process as its space is closed
	 * (space_end()), before it is told to let go of anything.
	 */
	if (space && atomic_read(&mm->context.needed) == 1 && !mm->context.barriers &&
	    !mm->context.device_holds) {
		/* First: its maker may be about to make the next one. */
		hosted_leave_like(maker, is, true);
		mm->context.goes_on = hosted_host->space_leaves(mm->context.space, space);
	} else {
		hosted_leave_drop(is);
		kfree(is);
	}
	mmdrop(maker);
}

/* Nobody has `mm` any more. */
void hosted_leave_end(struct mm_struct *mm)
{
	if (!mm->context.kept)
		return;
	hosted_leave_drop(mm->context.kept);
	kfree(mm->context.kept);
	mm->context.kept = NULL;
}
