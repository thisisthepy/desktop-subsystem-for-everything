// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr1_what_a_processor_keeps_of_slabs_goes_when_nobody_looks
 *
 * Objects of a kind of their own are made, and all but one are freed. The processor keeps a slab of them,
 * and the kind keeps some that are empty. After the host's word that nobody looks, no slab is theirs but
 * the one with the object that is still in use, whose content is as it was, and another can be made.
 */

#include <linux/gfp.h>
#include <linux/init.h>
#include <linux/irqflags.h>
#include <linux/mm.h>
#include <linux/slab.h>
#include <linux/string.h>

#include <asm/host.h>
#include <asm/report.h>

#include "../../../mm/slab.h"

#define OBJECTS	64
#define SIZE	1000
#define WRITTEN	0x5a

/* How many of the places are in a slab of `cache`, by the records of their pages. */
static unsigned int __init in_slabs(struct kmem_cache *cache, void **places)
{
	unsigned int at, count = 0;

	for (at = 0; at < OBJECTS; at++) {
		struct slab *slab = virt_to_slab(places[at]);

		count += slab && READ_ONCE(slab->slab_cache) == cache;
	}
	return count;
}

static int __init let_go_slabs_test(void)
{
	bool files = hosted_let_go_test_files(false), names = hosted_let_go_test_names(true);
	unsigned int at = 0, before, after, beside = 0;
	static void *places[OBJECTS] __initdata;
	struct kmem_cache *cache;
	bool whole;
	void *more;

	/* Not one with others of its size, whose objects would keep the slabs. */
	cache = kmem_cache_create("hosted_let_go_slabs", SIZE, 0, SLAB_NO_MERGE, NULL);
	while (cache && at < OBJECTS) {
		places[at] = kmem_cache_alloc(cache, GFP_KERNEL);
		if (!places[at])
			break;
		memset(places[at++], WRITTEN, SIZE);
	}
	if (at < OBJECTS) {
		pr_info("hosted_let_go_slabs: FAILED: no memory for %u objects\n", OBJECTS);
		while (at)
			kmem_cache_free(cache, places[--at]);
		goto out;
	}
	for (at = 1; at < OBJECTS; at++)
		kmem_cache_free(cache, places[at]);
	before = in_slabs(cache, places);

	local_irq_disable();
	hosted_let_go_interrupt();
	local_irq_enable();
	hosted_let_go_test_wait();

	after = in_slabs(cache, places);
	for (at = 0; at < OBJECTS; at++)
		beside += virt_to_slab(places[at]) == virt_to_slab(places[0]);
	whole = !memchr_inv(places[0], WRITTEN, SIZE);
	more = kmem_cache_alloc(cache, GFP_KERNEL);
	pr_info("hosted_let_go_slabs: %s: of %u objects %u were in slabs once all but one were freed, and %u after the host said that nobody looks, %u of them in the slab of the one in use, which is %s; another %s made\n",
		before > after && after && after == beside && whole && more ? "PASSED" : "FAILED",
		OBJECTS, before, after, beside, whole ? "as it was" : "changed",
		more ? "was" : "could not be");
	if (more)
		kmem_cache_free(cache, more);
	kmem_cache_free(cache, places[0]);
out:
	kmem_cache_destroy(cache);
	hosted_let_go_test_names(names);
	hosted_let_go_test_files(files);
	return 0;
}
late_initcall(let_go_slabs_test);
