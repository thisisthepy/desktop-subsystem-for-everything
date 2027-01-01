// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Taking the kernel's memory from guest processes without holding a processor up.
 *
 * What goes back to the host is taken out of every guest process that has it, and the host may be busy with one of
 * those: it takes the memory of a process that ends apart for up to seconds. A processor that waits in the host takes
 * no interrupts. Whoever waits for all processors then, as synchronize_rcu_expedited() does, waits as long, and with
 * it the first thread of Android's system. So the host does it on a thread of its own and the task sleeps, as for any
 * slow device.
 */

#include <linux/kernel.h>
#include <linux/sched.h>
#include <linux/sched/task.h>

#include <asm/aside.h>
#include <asm/host.h>

static void make(struct hosted_aside *call)
{
	switch (call->what) {
	case HOSTED_ASIDE_MEMORY_FREE:
		call->result = hosted_host->memory_free(call->at, call->length);
		break;
	case HOSTED_ASIDE_MEMORY_RETIRE:
		hosted_host->memory_retire(call->at, call->length);
		break;
	case HOSTED_ASIDE_KERNEL_FREE:
		call->result = hosted_host->kernel_free(call->at, call->length);
		break;
	case HOSTED_ASIDE_KERNEL_APART:
		call->result = hosted_host->kernel_apart(call->at, call->length);
		break;
	case HOSTED_ASIDE_PIECES_AWAY:
		call->result = hosted_host->pieces_away((unsigned long *)call->at, call->length);
		break;
	case HOSTED_ASIDE_OWNERS_FREE:
		hosted_host->page_owners_free(call->at, call->length);
		break;
	}
}

void hosted_aside(struct hosted_aside *calls, unsigned int count)
{
	unsigned long done = 0;
	unsigned int at;

	might_sleep();
	if (!count)
		return;
	if (!hosted_host->memory_waits) {
		for (at = 0; at < count; at++)
			make(&calls[at]);
		return;
	}
	BUILD_BUG_ON(sizeof(*calls) != 4 * sizeof(unsigned long));
	/* The host holds the task while it keeps it, for the interrupt that wakes it. */
	get_task_struct(current);
	if (hosted_host->memory_aside((unsigned long *)calls, count, &done, (unsigned long)current) !=
	    HOSTED_WAIT_KEPT) {
		put_task_struct(current);
		return;
	}
	for (;;) {
		set_current_state(TASK_IDLE);
		/* Pairs with the host's store after the last call. */
		if (smp_load_acquire(&done))
			break;
		schedule();
	}
	__set_current_state(TASK_RUNNING);
}
