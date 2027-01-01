// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What the host does aside (mm/aside.c): it is done and answered once hosted_aside() returns, and the task slept
 * meanwhile, so its processor was free.
 */

#include <linux/gfp.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/mm.h>
#include <linux/sched.h>

#include <asm/aside.h>
#include <asm/host.h>

#define TIMES	100

static int __init aside_test(void)
{
	unsigned int order = get_order(HOSTED_SHARE_PIECE);
	unsigned long slept = 0, answered = 0, wrong = 0, before;
	bool waits = hosted_host->memory_waits;
	unsigned int time, at;

	for (time = 0; time < TIMES; time++) {
		struct hosted_aside calls[3];
		struct page *pieces[2];

		for (at = 0; at < 2; at++) {
			pieces[at] = alloc_pages(GFP_KERNEL | __GFP_NOFAIL, order);
			memset(page_address(pieces[at]), 0x5a, HOSTED_SHARE_PIECE);
			calls[at] = (struct hosted_aside){
				.what = HOSTED_ASIDE_MEMORY_FREE,
				.at = page_to_phys(pieces[at]),
				.length = HOSTED_SHARE_PIECE,
			};
		}
		/* One that the host does not know does nothing, and says so. */
		calls[2] = (struct hosted_aside){ .what = ULONG_MAX, .result = 0 };
		before = current->nvcsw;
		hosted_aside(calls, 3);
		slept += current->nvcsw != before;
		answered += !!calls[0].result + !!calls[1].result;
		wrong += calls[2].result;
		for (at = 0; at < 2; at++)
			__free_pages(pieces[at], order);
	}
	/* The host may be done before the task sleeps, now and then. */
	pr_info("hosted_aside: %s: %lu of %u calls answered, and the task slept in %lu of %u trips\n",
		answered == 2 * TIMES && !wrong && (waits ? slept > 0 : !slept) ? "PASSED" : "FAILED",
		answered, 2 * TIMES, slept, TIMES);
	return 0;
}
late_initcall_sync(aside_test);
