// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The part of a sleeping thread's kernel stack that holds nothing goes back to the host.
 *
 * A stack is 16 KiB, and the kernel writes all of it as it makes the thread. A thread that sleeps
 * mostly stands in the last page of it: below its stack pointer nothing is in use, and nobody reads
 * there. Android has some 850 threads at rest, nearly all asleep, so that is about three quarters of
 * what their stacks hold. The pages stay the stack's own. The host has their memory until the thread
 * goes that deep again, and what is in them then is undefined.
 *
 * It is part of the pass of small.c, so it is done when an app ended or the screen went off. A thread
 * that did not run since the last pass has used nothing since, and the host is not asked again.
 */

#include <linux/kernel.h>
#include <linux/ktime.h>
#include <linux/minmax.h>
#include <linux/mm.h>
#include <linux/pid.h>
#include <linux/pid_namespace.h>
#include <linux/rcupdate.h>
#include <linux/sched.h>
#include <linux/sched/task.h>
#include <linux/sched/task_stack.h>
#include <linux/wait.h>

#include <asm/host.h>
#include <asm/report.h>
#include <asm/stack.h>
#include <asm/vmalloc.h>

/* Only the round of reports writes them, one at a time: the pages the host was given. */
static unsigned long given;
/* How long the last pass took, and the longest that a wake-up could have waited for one. */
static unsigned long took_us, longest_ns;

/*
 * The task neither starts nor stops running meanwhile (task_call_func()): it must not wake while the
 * host takes what is below its stack pointer, as it would use that then. Its wake-up waits for this,
 * with interrupts off, so there is one call to the host in it, which waits for nobody.
 *
 * One that is to run has nothing to give for long, and the lock of its whole processor is held for it
 * here. One that is not left its stack pointer in thread.sp before on_cpu said so, so that is read
 * first: a stack pointer from before the switch may be above what is in use.
 */
static int give_unused(struct task_struct *task, void *again)
{
	unsigned long switches = task->nvcsw + task->nivcsw;
	unsigned long low = (unsigned long)task_stack_page(task);
	unsigned long sp, end, went;
	ktime_t start;

	if (READ_ONCE(task->on_rq) || smp_load_acquire(&task->on_cpu) ||
	    (task->thread.stack_given == switches && !again))
		return 0;
	sp = task->thread.sp;
	if (sp < low || sp >= low + THREAD_SIZE)
		return 0;
	/* The kernel looks for a mark in the last word of a stack only with this option. */
	if (IS_ENABLED(CONFIG_SCHED_STACK_END_CHECK))
		low += PAGE_SIZE;
	/* A host with larger pages has a stack in one of them, so all of it is in use. */
	low = HOSTED_GRANULE_ALIGN(low);
	end = sp & HOSTED_GRANULE_MASK;
	if (low < end) {
		start = ktime_get();
		went = hosted_host->memory_empty(__pa(low), end - low);
		longest_ns = max_t(unsigned long, longest_ns, ktime_to_ns(ktime_sub(ktime_get(), start)));
		if (!went)
			return 0;
	}
	task->thread.stack_given = switches;
	return low < end ? (end - low) >> PAGE_SHIFT : 0;
}

/* The thread with the lowest number from `*number` on, held, or NULL after the last. */
static struct task_struct *next_thread_from(int *number)
{
	struct task_struct *task = NULL;
	struct pid *pid;

	rcu_read_lock();
	while (!task) {
		pid = find_ge_pid(*number, &init_pid_ns);
		if (!pid)
			break;
		*number = pid_nr(pid) + 1;
		/* A number may be only a group's still, whose first thread has ended. */
		task = get_pid_task(pid, PIDTYPE_PID);
	}
	rcu_read_unlock();
	return task;
}

/*
 * Between two threads nothing is held, so nobody waits for the whole walk. With `again` also of threads
 * that did not run since the host was given what they do not use (small.c).
 */
void hosted_stacks_give_back(bool again)
{
	ktime_t start = ktime_get();
	struct task_struct *task;
	int number = 1;

	while ((task = next_thread_from(&number))) {
		/* The stack of one that ended may be gone already. */
		if (try_get_task_stack(task)) {
			WRITE_ONCE(given, given + task_call_func(task, give_unused, again ? &again : NULL));
			put_task_stack(task);
		}
		put_task_struct(task);
		cond_resched();
	}
	took_us = ktime_us_delta(ktime_get(), start);
}

/*
 * A thread that ran again since uses little more of its stack than it did, so those that the host was given
 * something of once are not counted. They are looked at as they are: one that wakes meanwhile is counted too.
 */
unsigned long hosted_stacks_new(void)
{
	struct task_struct *task;
	unsigned long pages = 0;
	int number = 1;

	while ((task = next_thread_from(&number))) {
		if (!READ_ONCE(task->thread.stack_given) && !READ_ONCE(task->on_rq) &&
		    !READ_ONCE(task->on_cpu) && try_get_task_stack(task)) {
			unsigned long low = HOSTED_GRANULE_ALIGN((unsigned long)task_stack_page(task));
			unsigned long end = READ_ONCE(task->thread.sp) & HOSTED_GRANULE_MASK;

			if (end > low && end < low + THREAD_SIZE)
				pages += (end - low) >> PAGE_SHIFT;
			put_task_stack(task);
		}
		put_task_struct(task);
		cond_resched();
	}
	return pages;
}

unsigned long hosted_stacks_there(void)
{
	unsigned char held[THREAD_SIZE >> PAGE_SHIFT];
	struct task_struct *task;
	unsigned long there = 0;
	int number = 1, at;

	while ((task = next_thread_from(&number))) {
		if (try_get_task_stack(task)) {
			hosted_host->memory_held(__pa(task_stack_page(task)), ARRAY_SIZE(held), held);
			for (at = 0; at < ARRAY_SIZE(held); at++)
				there += held[at];
			put_task_stack(task);
		}
		put_task_struct(task);
		cond_resched();
	}
	return there;
}

unsigned long hosted_stacks_given(void)
{
	return READ_ONCE(given);
}

unsigned long hosted_stacks_us(void)
{
	return READ_ONCE(took_us);
}

unsigned long hosted_stacks_longest_ns(void)
{
	return READ_ONCE(longest_ns);
}
