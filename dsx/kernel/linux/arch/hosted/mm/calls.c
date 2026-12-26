// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What a process in front waits for in another one is not done behind the user's other programs.
 *
 * A call through binder is answered by a thread of the process called. When the caller waits for
 * the answer, and the user notices the caller, the process called is told to the host as one in
 * front too, from the call to its answer (mm/state.c). It is so for whatever that process waits
 * for in turn. No list says which processes these are: each call does.
 *
 * binder hands the caller's priority to the thread that answers in the same way, but a nice value
 * does not say it: the main thread of an app in front and that of a cached one may both have 0,
 * and binder changes nothing between equals.
 *
 * Every call comes through here, so one that changes nothing costs a few reads: one of a process
 * that is not in front, one to a process that is in front by itself, which nearly all are, one that
 * nobody waits for (TF_ONE_WAY), and an answer. Only a call that puts another process in front is
 * remembered until it ends. binder's record of a call has no room for that: the fields it leaves to
 * others come with room in every other structure of the kernel (ANDROID_VENDOR_OEM_DATA).
 */

#include <linux/hashtable.h>
#include <linux/init.h>
#include <linux/mm_types.h>
#include <linux/sched.h>
#include <linux/sched/mm.h>
#include <linux/slab.h>
#include <linux/spinlock.h>

#include <uapi/linux/android/binder.h>

#include <asm/host.h>
#include <asm/state.h>

#include "binder_internal.h"
#include "binder_trace.h"

/* A call that has the process called in front until it ends. */
struct awaited {
	struct hlist_node node;
	/* Only compared. */
	const struct binder_transaction *call;
	/* The address space of the process called, whose record is held. */
	struct mm_struct *called;
};

/* Those under way, by their call. The lock is for changes and for a look at more than a head. */
static DEFINE_HASHTABLE(awaited_calls, 6);
static DEFINE_SPINLOCK(awaited_lock);

static void call_begins(void *data, bool reply, struct binder_transaction *call,
			struct binder_node *node)
{
	struct awaited *awaited;
	struct mm_struct *called;

	if (reply || (call->flags & TF_ONE_WAY) || !current->mm)
		return;
	/* binder holds the process called until this returns, and that one its address space. */
	called = call->to_proc->alloc.mm;
	if (hosted_in_front(READ_ONCE(called->context.own)) ||
	    !hosted_in_front(READ_ONCE(current->mm->context.state)))
		return;
	/* Without the memory the call only takes longer. */
	awaited = kmalloc(sizeof(*awaited), GFP_ATOMIC | __GFP_NOWARN);
	if (!awaited)
		return;
	awaited->call = call;
	awaited->called = called;
	mmgrab(called);
	spin_lock(&awaited_lock);
	hash_add(awaited_calls, &awaited->node, (unsigned long)call);
	spin_unlock(&awaited_lock);
	hosted_state_awaited(called);
}

/* The call was answered, or failed, or one of the two is gone: binder frees it in each case. */
static void call_ends(void *data, struct binder_transaction *call, int from_proc, int from_thread,
		      int to_proc, int to_thread)
{
	struct hlist_head *head =
		&awaited_calls[hash_min((unsigned long)call, HASH_BITS(awaited_calls))];
	struct awaited *awaited;

	/* What this very call added is seen here: binder's locks lie between the two. */
	if (hlist_empty(head))
		return;
	spin_lock(&awaited_lock);
	hlist_for_each_entry(awaited, head, node) {
		if (awaited->call == call) {
			hash_del(&awaited->node);
			break;
		}
	}
	spin_unlock(&awaited_lock);
	/* NULL when it came to the end of the list. */
	if (!awaited)
		return;
	hosted_state_answered(awaited->called);
	mmdrop(awaited->called);
	kfree(awaited);
}

static int __init hosted_calls_start(void)
{
	/* The end first, so that no call begins whose end is not heard. */
	int failed = register_trace_binder_txn_latency_free(call_ends, NULL);

	return failed ?: register_trace_binder_transaction(call_begins, NULL);
}
early_initcall(hosted_calls_start);
