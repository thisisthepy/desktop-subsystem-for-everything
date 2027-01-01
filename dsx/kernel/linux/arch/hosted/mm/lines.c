// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The kernel's objects are not made larger to begin with a cache line of the processor.
 *
 * Whoever makes a cache of objects can ask that each of them begins with one (SLAB_HWCACHE_ALIGN), so
 * that two processors do not write to one line for two objects. Each is then as long as a whole number
 * of lines. The record of an area of a process's memory is 144 bytes and takes 192 that way. A guest at rest
 * has some 35000 of them, more memory than any other object takes, and they are written one process
 * at a time.
 *
 * So the wish is not followed where it takes an eighth of the object or more. What an object needs to be
 * right is another thing, which its maker gives as its alignment, and that stays. No object needs less
 * than its maker says, so nothing but the time of two processors that meet in a line depends on this.
 */

#include <linux/align.h>
#include <linux/cache.h>
#include <linux/slab.h>

/* What the allocator makes of `size` bytes that are to begin with a line, as calculate_alignment() does. */
static unsigned int in_lines(unsigned int size)
{
	unsigned int line = cache_line_size();

	/* Several small ones share a line, and none is in two. */
	while (size <= line / 2)
		line /= 2;
	return ALIGN(size, line);
}

/* Whether beginning with a line costs an object of `size` bytes less than an eighth of itself. */
static bool costs_little(unsigned int size)
{
	return in_lines(size) - size < size / 8;
}

/* Every cache but the allocator's own first ones is made here (--wrap in the Makefile). */
struct kmem_cache *__real___kmem_cache_create_args(const char *name, unsigned int object_size,
						   struct kmem_cache_args *args, slab_flags_t flags);
struct kmem_cache *__wrap___kmem_cache_create_args(const char *name, unsigned int object_size,
						   struct kmem_cache_args *args, slab_flags_t flags);

struct kmem_cache *__wrap___kmem_cache_create_args(const char *name, unsigned int object_size,
						   struct kmem_cache_args *args, slab_flags_t flags)
{
	if ((flags & SLAB_HWCACHE_ALIGN) && !costs_little(object_size))
		flags &= ~SLAB_HWCACHE_ALIGN;
	return __real___kmem_cache_create_args(name, object_size, args, flags);
}
