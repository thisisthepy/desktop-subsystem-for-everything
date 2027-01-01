// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * x_fr33_a_take_that_somebody_came_beside_is_left_to_the_process
 *
 * The kernel's code takes pages out of a program's tables by itself (hosted_queue_takes()), and the host's thread
 * takes some out for a while at the same time. That is a matter of a few instructions, which no test would meet by
 * running both often. So the code is here once more with entries that are this test's own, and the host's thread
 * comes in the middle of it each time: one that stays, one that is gone again by the end, and none. Only after
 * none is it noted that the pages are gone.
 */

#include <linux/compiler.h>
#include <linux/init.h>
#include <linux/irqflags.h>
#include <linux/minmax.h>
#include <linux/mm.h>
#include <linux/printk.h>
#include <linux/slab.h>
#include <linux/spinlock.h>

#include <asm/barrier.h>
#include <asm/host.h>
#include <asm/page.h>
#include <asm/processor.h>

#ifdef CONFIG_HOSTED_LOCK_WAIT

/* What the code asks for the program's tables, asked of this test. */
static bool test_entry_taken(unsigned long guest);
static bool test_entry_unwritten(unsigned long guest);
#define hosted_entry_taken	test_entry_taken
#define hosted_entry_unwritten	test_entry_unwritten
#define HOSTED_QUEUE_CODE
#include <asm/change_queue.h>

#define PAGES	4

/* Whether each page is in the tables, and which the host's thread has out of them. */
static bool there[PAGES], hidden[PAGES];
static struct hosted_queue *queue;

enum comes { NOBODY, AND_STAYS, AND_GOES };
static enum comes comes;

static bool test_entry_taken(unsigned long guest)
{
	unsigned long page = guest >> PAGE_SHIFT;

	/* It takes page 2 out just before the kernel's code comes to that. */
	if (page == 2 && comes != NOBODY) {
		queue->entered++;
		hidden[2] = there[2];
		there[2] = false;
	}
	there[page] = false;
	/* And has it be there again behind that. */
	if (page == 3 && comes == AND_GOES) {
		there[2] |= hidden[2];
		queue->left++;
	}
	return true;
}

static bool test_entry_unwritten(unsigned long guest)
{
	return true;
}

static const char *__init takes(enum comes who)
{
	unsigned long flags, page;
	bool done;

	memset(queue, 0, PAGE_SIZE);
	queue->open = 1;
	queue->capacity = 16;
	/* This thread is in the compartment. */
	queue->entered = 1;
	for (page = 0; page < PAGES; page++)
		there[page] = true;
	memset(hidden, 0, sizeof(hidden));
	comes = who;
	local_irq_save(flags);
	done = hosted_queue_takes(queue, 0, PAGES, true);
	local_irq_restore(flags);

	if (queue->took != 1)
		return "the processors are not told that something was taken";
	if (who == NOBODY)
		return done && queue->written == 1 && !queue->needed && queue->changes[0].pages == PAGES ?
			       NULL : "pages that were taken alone were not noted";
	if (done || queue->written)
		return who == AND_STAYS ? "a take was noted with somebody there" :
					  "a take was noted beside one who came and went, and a page is there again";
	return NULL;
}

static int __init takes_test(void)
{
	const char *wrong;

	queue = kzalloc(PAGE_SIZE, GFP_KERNEL);
	if (!queue)
		return -ENOMEM;
	wrong = takes(NOBODY) ?: takes(AND_STAYS) ?: takes(AND_GOES);
	pr_info("hosted_takes: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "what somebody came beside was left to the process");
	kfree(queue);
	return 0;
}
late_initcall_sync(takes_test);

#endif
