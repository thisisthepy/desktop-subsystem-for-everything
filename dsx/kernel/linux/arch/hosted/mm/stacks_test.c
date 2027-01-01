// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr1_a_sleeping_threads_unused_stack_goes_back
 *
 * A thread writes to its whole kernel stack and goes to sleep. After a pass, what it wrote below its
 * stack pointer is gone, and what is above is as it was: the thread wakes, finds its own variables and
 * uses the whole stack again. Between two passes that it slept through, the host is not asked for it.
 */

#include <linux/completion.h>
#include <linux/err.h>
#include <linux/init.h>
#include <linux/kthread.h>
#include <linux/mm.h>
#include <linux/sched.h>
#include <linux/sched/task.h>
#include <linux/sched/task_stack.h>

#include <asm/host.h>
#include <asm/report.h>
#include <asm/stack.h>
#include <asm/vmalloc.h>

#define WRITTEN		0xa5a5a5a5a5a5a5a5UL
#define KEPT		0x5ac3c35a5ac3c35aUL

static DECLARE_COMPLETION(sleeps);
static DECLARE_COMPLETION(wakes);

/* Where the whole pages end that are below `sp`, as the host has pages. */
static unsigned long __init unused_end(unsigned long sp)
{
	return sp & HOSTED_GRANULE_MASK;
}

/* Writes below the thread's frames, a page away from them: no call is made meanwhile. */
static bool __init noinline fill(void)
{
	unsigned long low = (unsigned long)task_stack_page(current);
	unsigned long end = (hosted_stack_pointer & PAGE_MASK) - PAGE_SIZE;
	unsigned long at;
	bool right = true;

	for (at = low; at < end; at += sizeof(at))
		WRITE_ONCE(*(unsigned long *)at, WRITTEN);
	for (at = low; at < end; at += sizeof(at))
		right &= READ_ONCE(*(unsigned long *)at) == WRITTEN;
	return right;
}

static int __init sleeper(void *unused)
{
	volatile unsigned long kept[8];
	unsigned int at;
	bool right;

	for (at = 0; at < ARRAY_SIZE(kept); at++)
		kept[at] = KEPT + at;
	right = fill();
	complete(&sleeps);
	wait_for_completion(&wakes);
	for (at = 0; at < ARRAY_SIZE(kept); at++)
		right &= kept[at] == KEPT + at;
	right &= fill();
	while (!kthread_should_stop()) {
		set_current_state(TASK_INTERRUPTIBLE);
		if (!kthread_should_stop())
			schedule();
		__set_current_state(TASK_RUNNING);
	}
	return right;
}

/* How many words from `low` up to `end` are what the thread wrote. */
static unsigned long __init still_written(unsigned long low, unsigned long end)
{
	unsigned long count = 0;

	for (; low < end; low += sizeof(low))
		count += READ_ONCE(*(unsigned long *)low) == WRITTEN;
	return count;
}

/* How many pages of the stack at `low` the host has in memory. */
static unsigned long __init stack_there(unsigned long low)
{
	unsigned char held[THREAD_SIZE >> PAGE_SHIFT];
	unsigned long there = 0;
	unsigned int at;

	hosted_host->memory_held(__pa(low), ARRAY_SIZE(held), held);
	for (at = 0; at < ARRAY_SIZE(held); at++)
		there += held[at];
	return there;
}

static int __init stacks_test(void)
{
	struct task_struct *task = kthread_create(sleeper, NULL, "stacks_test");
	unsigned long low, end, words, before, after, again = 0, given, there, stays;
	bool asleep, right;

	if (IS_ERR(task)) {
		pr_info("hosted_stacks: FAILED: no thread\n");
		return 0;
	}
	get_task_struct(task);
	wake_up_process(task);
	wait_for_completion(&sleeps);
	asleep = wait_task_inactive(task, TASK_UNINTERRUPTIBLE);
	low = (unsigned long)task_stack_page(task);
	/* What the thread did not write to is a page below its frames. */
	end = unused_end(task->thread.sp);
	end = end > low + PAGE_SIZE ? end - PAGE_SIZE : low;
	words = (end - low) / sizeof(unsigned long);
	before = still_written(low, end);
	there = stack_there(low);

	given = hosted_stacks_given();
	hosted_small_test();
	given = hosted_stacks_given() - given;
	stays = stack_there(low);
	after = still_written(low, end);

	/* It sleeps on, so this stays. */
	if (low < end) {
		*(unsigned long *)low = WRITTEN;
		hosted_small_test();
		again = *(unsigned long *)low;
	}
	complete(&wakes);
	right = kthread_stop(task) == 1;
	put_task_struct(task);
	/* On a host with pages as large as a stack there is nothing to give. */
	pr_info("hosted_stacks: %s: of %lu words a sleeping thread had written below its stack pointer %lu were there, then %lu (%lu pages given in all, asleep %d, woke whole %d; the walk took %lu us, the longest call for a thread %lu ns; of its pages %lu were in memory, then %lu)\n",
		asleep && right && before * 2 >= words && !after &&
				(HOSTED_GRANULE_MASK != PAGE_MASK ||
				 (words && given && again == WRITTEN && stays < there &&
				  hosted_stacks_there() >= stays)) ?
			"PASSED" : "FAILED",
		words, before, after, given, asleep, right, hosted_stacks_us(),
		hosted_stacks_longest_ns(), there, stays);
	return 0;
}
late_initcall_sync(stacks_test);
