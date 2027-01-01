// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr1_an_object_takes_no_more_room_than_it_needs_to_begin_with_a_cache_line
 *
 * A record of an area of a process's memory takes about its own length, though its maker would have it begin with
 * a line of the processor's cache. An object that loses less than an eighth by that still does, and one whose
 * maker names an alignment has it.
 */

#include <linux/init.h>
#include <linux/mm.h>
#include <linux/printk.h>
#include <linux/slab.h>

#include "../../../mm/slab.h"

static void __init nothing(void *object)
{
}

/* The room that an object of `size` bytes takes of a cache that is to begin with lines, or 0. */
static unsigned int __init takes(const char *name, unsigned int size, unsigned int align)
{
	/* A cache whose objects are made ready is shared with no other. */
	struct kmem_cache *cache = kmem_cache_create(name, size, align, SLAB_HWCACHE_ALIGN, nothing);
	unsigned int room;

	if (!cache)
		return 0;
	room = cache->size;
	kmem_cache_destroy(cache);
	return room;
}

static int __init lines_test(void)
{
	unsigned int much = takes("hosted_lines_144", 144, 0), little = takes("hosted_lines_184", 184, 0);
	unsigned int asked = takes("hosted_lines_72", 72, 64), area = 0;
	struct vm_area_struct *vma = vm_area_alloc(&init_mm);

	if (vma) {
		area = virt_to_slab(vma)->slab_cache->size;
		vm_area_free(vma);
	}
	/* The word that links free objects may be behind one that is made ready. */
	pr_info("hosted_lines: %s: an object of 144 bytes takes %u, one of 184 %u, one of 72 at multiples of 64 %u, and an area of %zu %u\n",
		much && much <= 152 && IS_ALIGNED(little, 64) && asked == 128 && area &&
				area - sizeof(*vma) < sizeof(*vma) / 8 ?
			"PASSED" : "FAILED",
		much, little, asked, sizeof(*vma), area);
	return 0;
}
late_initcall_sync(lines_test);
