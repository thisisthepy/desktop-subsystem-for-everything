// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr2_memory_a_report_holds_comes_back_to_an_allocation_that_needs_it
 *
 * While the host is told of free blocks, they are off the allocator's lists (report.c). Here the
 * first report of 64 MiB or more since the test began keeps them, everything else that is free is
 * taken, and an allocation that may not fail then needs those blocks: it waits for them and gets one.
 * Without that it finds no memory, and as nothing can be killed to make some, the kernel stops: "System
 * is deadlocked on memory".
 *
 * nfr2_what_of_the_free_memory_the_host_has_not_back_is_counted
 *
 * Memory just freed is counted as free, whether the host was told of it by then or not.
 *
 * x_nfr7_one_round_of_reports_is_under_way_at_a_time
 *
 * While that report keeps its blocks, every processor asks for another round, at once, as a shortage of the
 * host's memory does. None begins before the first one is over.
 */

#include <linux/cpu.h>
#include <linux/gfp.h>
#include <linux/init.h>
#include <linux/jiffies.h>
#include <linux/list.h>
#include <linux/mm.h>
#include <linux/sched.h>
#include <linux/workqueue.h>

#include <asm/report.h>

/* As much as the kernel's stack for a new process, which is what failed this way. */
#define NEEDED_ORDER	2

static long asks_for_a_round(void *unused)
{
	hosted_report_round();
	return hosted_report_now();
}

static long does_nothing(void *unused)
{
	return 0;
}

/* A round is under way, and does not go on before this returns. */
static void __init two_test(void)
{
	unsigned int asked = 0, processors = 0, cpu;

	cpus_read_lock();
	for_each_online_cpu(cpu) {
		processors++;
		asked += work_on_cpu(cpu, asks_for_a_round, NULL);
		/* What was queued on that processor before this has begun by the time this is through. */
		work_on_cpu(cpu, does_nothing, NULL);
	}
	cpus_read_unlock();
	pr_info("hosted_report: %s: %u of %u processors asked for a round while one was under way, and %s\n",
		asked && !hosted_report_test_two() ? "PASSED" : "FAILED", asked, processors,
		hosted_report_test_two() ? "two were at once" : "none began meanwhile");
}

static int __init report_test(void)
{
	struct hosted_reported before, after;
	unsigned long taken = 0, freed = 0;
	struct page *page, *next;
	struct page *blocks[4];
	struct page *needed;
	LIST_HEAD(pages);
	unsigned int i;
	long held;

	/*
	 * The host is not told of memory that nobody used, so some is used here: what is freed before
	 * reporting starts, two seconds after it is set up, is in its first reports. The blocks are of
	 * 32 MiB, and two of the four are in one report however the reports divide them.
	 */
	current->thread.leaves_page = true;
	for (i = 0; i < ARRAY_SIZE(blocks); i++)
		blocks[i] = alloc_pages(GFP_KERNEL | __GFP_NOWARN, MAX_PAGE_ORDER);
	current->thread.leaves_page = false;
	hosted_report_test_begins();
	hosted_report_free(&before);
	for (i = 0; i < ARRAY_SIZE(blocks); i++) {
		if (!blocks[i])
			continue;
		__free_pages(blocks[i], MAX_PAGE_ORDER);
		freed += 1UL << MAX_PAGE_ORDER;
	}
	hosted_report_free(&after);
	/* Half of it: others use memory meanwhile. */
	pr_info("hosted_report: %s: of %lu pages freed, %ld more are counted\n",
		after.waiting + after.told >= before.waiting + before.told + freed / 2 ? "PASSED" :
											 "FAILED",
		freed, (long)(after.waiting + after.told - before.waiting - before.told));
	if (!hosted_report_test_holding(30 * HZ)) {
		pr_info("hosted_report: FAILED: no report of free memory began\n");
		return 0;
	}
	two_test();
	held = hosted_report_test_held();
	/*
	 * Everything else that is free, down to the reserve, without memory of the host behind
	 * it: these pages are never touched.
	 */
	current->thread.leaves_page = true;
	while ((page = alloc_page(GFP_KERNEL | __GFP_NORETRY | __GFP_NOWARN))) {
		list_add(&page->lru, &pages);
		taken++;
	}
	current->thread.leaves_page = false;
	/*
	 * An allocation elsewhere that found no memory meanwhile waited for the blocks already, and
	 * the loop took them as they came back: what was taken goes back first, so that this one
	 * finds memory, as the other did.
	 */
	if (hosted_report_test_waited()) {
		list_for_each_entry_safe(page, next, &pages, lru) {
			list_del(&page->lru);
			__free_page(page);
		}
	}
	needed = alloc_pages(GFP_KERNEL | __GFP_NOWARN, NEEDED_ORDER);
	/* Lets the report go on in every case, so that nothing else waits for it. */
	hosted_report_test_release();
	list_for_each_entry_safe(page, next, &pages, lru) {
		list_del(&page->lru);
		__free_page(page);
	}
	if (needed)
		__free_pages(needed, NEEDED_ORDER);
	pr_info("hosted_report: %s: a report held %ld pages, %lu other free pages were taken, and an allocation of %lu pages %s\n",
		held > 0 && needed ? "PASSED" : "FAILED", held, taken, 1UL << NEEDED_ORDER,
		needed ? "got them" : "found none");
	return 0;
}
late_initcall_sync(report_test);
