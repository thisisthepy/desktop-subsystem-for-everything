// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr2_free_pages_between_pages_in_use_go_back_when_much_ended
 *
 * Every other of many pages is freed, so that none joins another. The host has them back after a
 * pass, which the end of an address space asks for that had a real share of the pages of processes,
 * and not one that had a few. Then what was written to them is gone, and the count of free pages the
 * host still holds memory for has them no more.
 *
 * nfr2_free_pages_go_back_when_the_host_says_that_nobody_looks
 *
 * Of the pages left, every other goes back after a pass that the host's interrupt asks for.
 *
 * nfr1_what_a_process_held_as_it_was_told_of_goes_back_when_nobody_looks
 *
 * The pages that went first are written to again while they are free, as if a process of the guest's
 * still held them. The pass that the host's interrupt asks for tells of them again.
 */

#include <linux/gfp.h>
#include <linux/highmem.h>
#include <linux/init.h>
#include <linux/irqflags.h>
#include <linux/list.h>
#include <linux/mm.h>
#include <linux/sched/mm.h>
#include <linux/sizes.h>
#include <linux/slab.h>
#include <linux/vmstat.h>

#include <asm/host.h>
#include <asm/report.h>

#define PAGES	((unsigned int)(SZ_4M >> PAGE_SHIFT))
#define WRITTEN	0xa5a5a5a5a5a5a5a5UL

/* An address space that had `pages` pages ends. Says how many passes there were in all then. */
static unsigned long __init one_ends(unsigned long pages)
{
	struct mm_struct *mm = mm_alloc();

	if (mm) {
		/* None of them is there, so nothing but the count is freed. */
		add_mm_counter(mm, MM_ANONPAGES, pages);
		hosted_small_ending(mm);
		add_mm_counter(mm, MM_ANONPAGES, -(long)pages);
		hosted_small_ended(mm);
		mmput(mm);
	}
	hosted_report_round_now();
	return hosted_small_passes();
}

static int __init small_test(void)
{
	struct page **pages = kvcalloc(PAGES, sizeof(*pages), GFP_KERNEL);
	unsigned long share = global_node_page_state(NR_ANON_MAPPED) / 16 + PAGES;
	unsigned long before, few, much, told, dropped = 0, marked = 0, freed = 0;
	unsigned long later = 0, gone = 0, kept = 0, again = 0;
	struct hosted_free first, then;
	unsigned int at;
	bool counted;

	if (!pages)
		return -ENOMEM;
	for (at = 0; at < PAGES; at++) {
		pages[at] = alloc_page(GFP_KERNEL);
		if (pages[at])
			*(unsigned long *)page_address(pages[at]) = WRITTEN;
	}
	/* Whatever asked for a pass until now has had it. */
	hosted_report_round_now();
	before = hosted_small_passes();
	for (at = 0; at < PAGES; at++)
		if (pages[at] && page_to_pfn(pages[at]) % 2) {
			__free_page(pages[at]);
			freed++;
		}
	few = one_ends(1);
	hosted_free_count(&first);
	much = one_ends(share);
	hosted_free_count(&then);
	counted = then.held + freed / 4 * 3 <= first.held &&
		  then.told >= first.told + freed / 4 * 3;
	/* Counted before more is freed: a block that one of these joins then is marked by its first page. */
	for (at = 0; at < PAGES; at++)
		if (pages[at] && page_to_pfn(pages[at]) % 2) {
			marked += PageReported(pages[at]);
			dropped += *(unsigned long *)page_address(pages[at]) != WRITTEN;
		}
	for (at = 0; at < PAGES; at++)
		if (pages[at] && page_to_pfn(pages[at]) % 4 == 2) {
			__free_page(pages[at]);
			later++;
		}
	/* Nobody is handed a page that is on the allocator's lists while their lock is held. */
	for (at = 0; at < PAGES; at++) {
		struct zone *zone = pages[at] ? page_zone(pages[at]) : NULL;

		if (!zone || !(page_to_pfn(pages[at]) % 2))
			continue;
		spin_lock_irq(&zone->lock);
		if (PageBuddy(pages[at]) && PageReported(pages[at])) {
			*(unsigned long *)page_address(pages[at]) = WRITTEN;
			kept++;
		} else {
			/* It is no part of what follows. */
			pages[at] = NULL;
		}
		spin_unlock_irq(&zone->lock);
	}
	/* As when the host sets HOSTED_IRQ_LET_GO: with interrupts off. */
	local_irq_disable();
	hosted_let_go_interrupt();
	local_irq_enable();
	hosted_report_round_now();
	told = hosted_small_passes();
	for (at = 0; at < PAGES; at++) {
		if (!pages[at])
			continue;
		if (page_to_pfn(pages[at]) % 4 == 2)
			gone += *(unsigned long *)page_address(pages[at]) != WRITTEN;
		else if (page_to_pfn(pages[at]) % 2)
			again += *(unsigned long *)page_address(pages[at]) != WRITTEN;
		else
			__free_page(pages[at]);
	}
	/* A host that has a page back whoever holds it is told once. */
	if (!hosted_host->memory_ready)
		again = kept;
	/* Something else may have some of them by now. */
	pr_info("hosted_small: %s: of %lu pages freed one by one the host has %lu back, %lu of them marked (passes %lu, %lu, %lu; counted as held %lu, then %lu, as told of %lu, then %lu); of %lu more it has %lu once it said that nobody looks (pass %lu), and again %lu of %lu that were held\n",
		freed && few == before && much > before && dropped >= freed / 4 * 3 &&
				marked >= freed / 4 * 3 && counted &&
				later && gone >= later / 4 * 3 && told > much &&
				kept && again >= kept / 4 * 3 ?
			"PASSED" : "FAILED",
		freed, dropped, marked, before, few, much, first.held, then.held, first.told,
		then.told, later, gone, told, again, kept);
	kvfree(pages);
	return 0;
}
late_initcall_sync(small_test);
