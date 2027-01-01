// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Where the host shows pieces of its files: behind the kernel's physical memory.
 *
 * The kernel has the pages there as the pages of a device: with a record each, but never to
 * hand out for anything else.
 */

#include <linux/align.h>
#include <linux/bitmap.h>
#include <linux/memremap.h>
#include <linux/mm.h>
#include <linux/mmzone.h>
#include <linux/mutex.h>
#include <linux/rcupdate.h>
#include <linux/sched/mm.h>
#include <linux/slab.h>
#include <linux/workqueue.h>
#include <linux/xarray.h>

#include <asm/aside.h>
#include <asm/host.h>
#include <asm/vmalloc.h>

#include "places.h"

/*
 * Places for pieces are made a chunk at a time, with the records of their pages: 64 bytes for
 * a page of 4096. Making one has the whole kernel wait for a moment, so it is not smaller than
 * the kernel keeps records for anyway.
 */
#define CHUNK_SIZE	(1UL << SECTION_SIZE_BITS)
#define CHUNK_PIECES	(CHUNK_SIZE >> PIECE_SHIFT)

/*
 * The records of a chunk are 2 MiB, and all of them are written as it is made. Those of places that nothing is
 * shown in say nothing, so their memory goes back when the guest comes to rest (places_rest()), a group of places
 * at a time: as many as have their records in one page of the host's. The first group of a chunk stays, by which
 * the kernel finds what the chunk is as it goes. With some options of a test kernel's a record is no whole part of
 * a page, and all of them stay.
 */
#define GROUP_PIECES	max(HOSTED_GRANULE / sizeof(struct page) / PIECE_PAGES, 1UL)
#define GROUP_PAGES	(GROUP_PIECES * PIECE_PAGES)
#define GROUPS		(CHUNK_PIECES / GROUP_PIECES)
#define GROUPS_GO	(GROUP_PAGES * sizeof(struct page) == HOSTED_GRANULE)

struct chunk {
	struct dev_pagemap pages;
	DECLARE_BITMAP(used, CHUNK_PIECES);
	/* The groups whose records are not there, and those whose records are on their way out. */
	DECLARE_BITMAP(gone, CHUNK_PIECES);
	DECLARE_BITMAP(going, CHUNK_PIECES);
	unsigned int count;
	/* Whoever reads the records of its pages (hosted_places_mapped): they stay meanwhile. */
	unsigned int readers;
};

/* The chunks by where they are, marked when a place in them is free. */
static DEFINE_XARRAY_ALLOC(chunks);
#define HAS_PLACE	XA_MARK_1
static DEFINE_MUTEX(chunks_lock);
/* Held by who reads the records of many places, and by who takes some away. Taken before chunks_lock. */
static DEFINE_MUTEX(records_lock);

/* Where the chunks begin: after memory, where a record of a section can begin. */
static unsigned long chunks_at(void)
{
	return ALIGN(hosted_host->memory_size, CHUNK_SIZE);
}

static unsigned long chunks_most(void)
{
	unsigned long end = hosted_host->memory_size + hosted_host->file_room;

	return end > chunks_at() ? (end - chunks_at()) / CHUNK_SIZE : 0;
}

bool places_exist(void)
{
	return chunks_most();
}

unsigned long place_at(unsigned long place)
{
	return chunks_at() + (place << PIECE_SHIFT);
}

static struct chunk *chunk_make(unsigned long *index)
{
	unsigned long most = chunks_most();
	struct chunk *chunk;
	void *made;
	int error;
	u32 id;

	if (!most)
		return ERR_PTR(-ENOMEM);
	chunk = kzalloc(sizeof(*chunk), GFP_KERNEL);
	if (!chunk)
		return ERR_PTR(-ENOMEM);
	error = xa_alloc(&chunks, &id, chunk, XA_LIMIT(0, most - 1), GFP_KERNEL);
	if (error) {
		kfree(chunk);
		return ERR_PTR(-ENOMEM);
	}
	chunk->pages.type = MEMORY_DEVICE_FS_DAX;
	chunk->pages.nr_range = 1;
	chunk->pages.range.start = chunks_at() + id * CHUNK_SIZE;
	chunk->pages.range.end = chunk->pages.range.start + CHUNK_SIZE - 1;
	made = memremap_pages(&chunk->pages, NUMA_NO_NODE);
	if (IS_ERR(made)) {
		xa_erase(&chunks, id);
		kfree(chunk);
		return ERR_CAST(made);
	}
	xa_set_mark(&chunks, id, HAS_PLACE);
	*index = id;
	return chunk;
}

/* A place of the chunk that can be taken now, or CHUNK_PIECES. */
static unsigned long place_free(struct chunk *chunk)
{
	unsigned long place = 0;

	while ((place = find_next_zero_bit(chunk->used, CHUNK_PIECES, place)) < CHUNK_PIECES &&
	       test_bit(place / GROUP_PIECES, chunk->going))
		place = (place / GROUP_PIECES + 1) * GROUP_PIECES;
	return min(place, CHUNK_PIECES);
}

/* Has the records of the place be there and right. */
static void place_ready(struct chunk *chunk, unsigned long place)
{
	unsigned long group = place / GROUP_PIECES, first = PHYS_PFN(chunk->pages.range.start);

	if (!test_bit(group, chunk->gone))
		return;
	memmap_init_zone_device(page_zone(pfn_to_page(first)), first + group * GROUP_PAGES, GROUP_PAGES,
				&chunk->pages);
	__clear_bit(group, chunk->gone);
}

long place_take(void)
{
	/* To make room, the kernel might end an inode, which gives back places. */
	unsigned int flags = memalloc_nofs_save();
	unsigned long index = 0;
	struct chunk *chunk;
	unsigned long place;

	mutex_lock(&chunks_lock);
	xa_for_each_marked(&chunks, index, chunk, HAS_PLACE)
		if (place_free(chunk) < CHUNK_PIECES)
			break;
	if (!chunk)
		chunk = chunk_make(&index);
	if (IS_ERR(chunk)) {
		mutex_unlock(&chunks_lock);
		memalloc_nofs_restore(flags);
		return PTR_ERR(chunk);
	}
	place = place_free(chunk);
	place_ready(chunk, place);
	__set_bit(place, chunk->used);
	if (++chunk->count == CHUNK_PIECES)
		xa_clear_mark(&chunks, index, HAS_PLACE);
	mutex_unlock(&chunks_lock);
	memalloc_nofs_restore(flags);
	return index * CHUNK_PIECES + place;
}

/* The last chunk that nothing is in, out of reach of place_take, or NULL if it is the only one. */
static struct chunk *chunk_spare(unsigned long *index)
{
	struct chunk *chunk, *spare = NULL;
	unsigned long at, empty = 0;

	mutex_lock(&chunks_lock);
	xa_for_each_marked(&chunks, at, chunk, HAS_PLACE) {
		if (chunk->count || chunk->readers)
			continue;
		empty++;
		spare = chunk;
		*index = at;
	}
	if (empty < 2)
		spare = NULL;
	else
		xa_clear_mark(&chunks, *index, HAS_PLACE);
	mutex_unlock(&chunks_lock);
	return spare;
}

/*
 * Gives back the records of the chunks that nothing is in, but for one to use next. Each takes
 * tens of milliseconds, so nobody who needs a place is kept waiting for it: the chunk keeps its
 * number until its records are gone, and no other is made where it is.
 */
static void chunks_shrink(struct work_struct *work)
{
	unsigned int flags = memalloc_nofs_save();
	struct chunk *chunk;
	unsigned long index = 0;

	while ((chunk = chunk_spare(&index))) {
		memunmap_pages(&chunk->pages);
		xa_erase(&chunks, index);
		kfree(chunk);
	}
	memalloc_nofs_restore(flags);
}
static DECLARE_WORK(shrink, chunks_shrink);

void place_give(unsigned long place)
{
	unsigned long index = place / CHUNK_PIECES;
	struct chunk *chunk;

	mutex_lock(&chunks_lock);
	chunk = xa_load(&chunks, index);
	__clear_bit(place % CHUNK_PIECES, chunk->used);
	xa_set_mark(&chunks, index, HAS_PLACE);
	/* Whoever unmaps a file does not wait for that. */
	if (!--chunk->count)
		schedule_work(&shrink);
	mutex_unlock(&chunks_lock);
}

/* The next chunk from `*index` on, which stays until chunk_done(). None that is on its way out as a whole. */
static struct chunk *chunk_next(unsigned long *index)
{
	struct chunk *chunk;

	mutex_lock(&chunks_lock);
	xa_for_each_start(&chunks, *index, chunk, *index)
		if (chunk->count || xa_get_mark(&chunks, *index, HAS_PLACE))
			break;
	if (chunk)
		chunk->readers++;
	mutex_unlock(&chunks_lock);
	return chunk;
}

static void chunk_done(struct chunk *chunk)
{
	mutex_lock(&chunks_lock);
	if (!--chunk->readers && !chunk->count)
		schedule_work(&shrink);
	mutex_unlock(&chunks_lock);
}

/*
 * The first run of groups of the chunk from `*group` on whose records can go. No place of them is taken from here
 * on. Returns its end, or 0.
 */
static unsigned long groups_go(struct chunk *chunk, unsigned long *group)
{
	unsigned long at, end = 0;

	mutex_lock(&chunks_lock);
	for (at = max(*group, 1UL); at < GROUPS; at++) {
		unsigned long next = (at + 1) * GROUP_PIECES;

		if (test_bit(at, chunk->gone) || find_next_bit(chunk->used, next, at * GROUP_PIECES) < next) {
			if (end)
				break;
			continue;
		}
		if (!end)
			*group = at;
		__set_bit(at, chunk->going);
		end = at + 1;
	}
	mutex_unlock(&chunks_lock);
	return end;
}

static unsigned long chunk_rests(struct chunk *chunk)
{
	struct page *records = pfn_to_page(PHYS_PFN(chunk->pages.range.start));
	unsigned long group = 0, end, given = 0;

	while ((end = groups_go(chunk, &group))) {
		unsigned long length = (end - group) * GROUP_PAGES * sizeof(struct page);
		bool went = hosted_aside_one(HOSTED_ASIDE_KERNEL_FREE,
					     (unsigned long)(records + group * GROUP_PAGES), length);

		mutex_lock(&chunks_lock);
		/* Those that the host refused are as they were. */
		if (went)
			bitmap_set(chunk->gone, group, end - group);
		bitmap_clear(chunk->going, group, end - group);
		mutex_unlock(&chunks_lock);
		if (went)
			given += length;
		group = end;
		cond_resched();
	}
	return given;
}

unsigned long places_rest(void)
{
	unsigned long index = 0, given = 0;
	struct chunk *chunk;

	if (!GROUPS_GO)
		return 0;
	mutex_lock(&records_lock);
	/* Who found such a page by a program's table, with interrupts off, is done with its record. */
	synchronize_rcu();
	for (; (chunk = chunk_next(&index)); index++) {
		given += chunk_rests(chunk);
		chunk_done(chunk);
	}
	mutex_unlock(&records_lock);
	return given;
}

unsigned long places_records(void)
{
	unsigned long index, groups = 0;
	struct chunk *chunk;

	mutex_lock(&chunks_lock);
	xa_for_each(&chunks, index, chunk)
		groups += GROUPS - bitmap_weight(chunk->gone, GROUPS);
	mutex_unlock(&chunks_lock);
	return groups * GROUP_PAGES * sizeof(struct page);
}

/*
 * The pages that some program has in its memory, each once. The records of a chunk are read with
 * no lock held, since whoever maps a file waits for a place under it: the chunk is only kept.
 */
unsigned long hosted_places_mapped(void)
{
	unsigned long index = 0, mapped = 0, place, at;
	struct chunk *chunk;

	/* The records of a place that is given back meanwhile stay as they are. */
	mutex_lock(&records_lock);
	for (; (chunk = chunk_next(&index)); index++) {
		for_each_set_bit(place, chunk->used, CHUNK_PIECES) {
			struct page *first = pfn_to_page(PHYS_PFN(chunk->pages.range.start +
								  (place << PIECE_SHIFT)));

			for (at = 0; at < PIECE_PAGES; at++)
				mapped += folio_mapped(page_folio(first + at));
			cond_resched();
		}
		chunk_done(chunk);
	}
	mutex_unlock(&records_lock);
	return mapped;
}
