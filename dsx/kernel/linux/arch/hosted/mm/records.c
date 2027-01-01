// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The records of free pages hold no memory.
 *
 * The kernel keeps a record (struct page) of every page of its memory, used or not. All of its
 * memory is there from the start, so for memory it never uses the records would be most of what
 * it holds: 128 MiB for 8 GiB. But the record of a page inside a free block says nothing the
 * block's first record does not: the allocator reads only that one until it splits the block,
 * and writes each record it then needs.
 *
 * So the records are not in the kernel's memory, which would need records again. They are at
 * addresses of their own (vmemmap) that the host puts memory behind as the kernel asks
 * (kernel_commit), and that take nothing before:
 *
 * - A block of the largest size that is free as a whole, and was so from the start, has none of its
 *   records there. A bit for each block says that it is one (`unused`).
 * - When a part of such a block is used, or it is taken off the allocator's lists, all its records
 *   come, in one call of the host. A page of records that is there and was never touched takes no
 *   memory; the host only promises it.
 * - When a free block goes back to the host, the memory of the pages of records that only describe
 *   its other pages goes back with it (kernel_free).
 *
 * A page of records that is there stays there: the host takes the memory in it, and it can still be
 * read. Much of the kernel looks at records of pages that are not its own, some of it without a
 * lock, between a look at the page and a look at its neighbour: nothing says when nobody does.
 *
 * So there is one rule: the records of a block of the largest size are all there, or the block is
 * one free block that is on no list of the allocator, and none of them is. The step from the second
 * to the first is under the zone's lock, before the block goes on the allocator's lists. The records
 * of a block of 4 MiB are 64 KiB, which is what a host gives or takes at once.
 * There is no step back. Whoever looks at a record comes to it in one of four ways:
 *
 * - From a page that is or was used, or from a smaller free block. Everything the allocator does
 *   with such a page stays inside the block of the largest size around it: joining it with its
 *   neighbours, moving its page block to another type, looking for the free block it is in. Those
 *   records are all there.
 * - From the allocator's lists, with the zone's lock. What is on them has its records.
 * - By walking memory in order. A walk asks for each page block first (pfn_to_online_page()), and
 *   is told that one inside a free block that nobody used, or that went back to the host, is no memory
 *   it can use. Compaction walks like that by itself now and then. It would find nothing in there,
 *   and what it reads would take memory again that nothing gives back: the free block has gone back
 *   already. So such a page block is only walked again once a part of it is used.
 * - By isolating page blocks, to take memory away, which has the records of all of them first.
 *
 * The addresses of records that went back can stay a cost to the host without memory in them
 * (Windows counts them against what it can promise). That is 1/64 of the most memory that was in
 * use at once since the start, in blocks of the largest size, for the blocks that were used are
 * used again before others, and the kernel's end gives it back.
 *
 * The host may have no memory left for records, and the allocator cannot wait for some, nor go back
 * once it has chosen a block. So of the blocks that nobody used it has two at a time, whose records
 * are there: what the host promised for them is 512 KiB each, and takes no memory until they are
 * written. As one leaves the lists, whatever for, another one comes with its records, before the
 * lock is let go. Two, as the allocator also looks without the lock whether there is a large block
 * at all: the lists are not without one meanwhile. The rest are free memory by every count. When the
 * host refuses the records of the next one, the rest are not counted any more: the allocator then
 * finds no more memory than the kernel can use, and goes on as it does when memory runs out. They
 * come back once the host has some (hosted_records_again()). The next one is always the one at the
 * lowest address, so it does not matter in which order the lists are, which reporting and others
 * change as they like.
 *
 * A host that has all of it there from the start (memory_ready is NULL) is only told what goes back.
 *
 * What is in a record page whose memory the host took is not known: zeros, what it held, or what it
 * held some time before that. Windows says that it is undefined, and it may have an older copy in its
 * swap file. A record of then can say that its page is the first of a free block, with neighbours on a
 * list that are somebody else's by now. So nobody goes by a record inside a free block, and each is
 * made anew (made_anew()) before that.
 *
 * Who walks records steps over a free block from its first one, and has the lock of the zone where it matters. So a
 * record inside may say anything for as long as the block is on the allocator's lists, and not a moment longer:
 *
 * - Those in the page of records that the first one is in are right all the time, and so are those at the end that
 *   share a page with the records of others. Such a page never goes back, and they are made anew as a block becomes
 *   one of its own: as the allocator splits the one around it (__wrap___set_page_guard()), and as page blocks are
 *   isolated (commit_around()). A block of 64 pages or less has all of its records there. Whether a page has a whole
 *   number of records depends on what the kernel is built with.
 * - The others of a larger block (says_nothing()) are made anew as it leaves the lists, whoever takes it and whatever
 *   for, before the lock is let go of (hosted_records_taken()). The allocator looks at every one of them where it takes
 *   a block off by itself (__isolate_free_page()), so they are made anew before that.
 * - They go back while the block is on the lists again, under the lock (hosted_records_put_back()). Only those of
 *   whole page blocks go before, as nobody walks these then. The processes that have them too let go of them first,
 *   with what is in them still there, as that takes longer.
 *
 * Who comes to a page by its place, and not from the allocator's lists, asks whether it is inside a larger free
 * block before it takes it for the first of one (hosted_records_inside()).
 *
 * Compaction walks a page block without the lock, record after record, and takes pages of it. A block may be freed,
 * and join others, right under it. So all records of a page block are made anew as compaction comes to it, if some may
 * say anything (`hollow`), and none goes back for as long as any compaction runs. The free blocks whose records stayed
 * for that are told of again once it is over.
 *
 * All of this writes next to what the allocator writes at that moment, so it costs no memory and next to no
 * time. The checks that read the records of free pages (debugging, poisoning, clearing at alloc or
 * free) keep them instead.
 */

#include <linux/atomic.h>
#include <linux/bitmap.h>
#include <linux/memblock.h>
#include <linux/memory_hotplug.h>
#include <linux/mm.h>
#include <linux/mm_types.h>
#include <linux/mmzone.h>
#include <linux/page-flags.h>
#include <linux/page-isolation.h>
#include <linux/pageblock-flags.h>
#include <linux/printk.h>
#include <linux/sched/clock.h>
#include <linux/spinlock.h>
#include <linux/vmstat.h>
#include <trace/events/kmem.h>

#include <asm/aside.h>
#include <asm/host.h>
#include <asm/records.h>
#include <asm/refused.h>
#include <asm/report.h>

#include "../../../mm/internal.h"

/* It speaks of what is in the one above. */
#include <trace/events/compaction.h>

/* A bit for each page of records of the kernel's own memory that is there, or NULL: all are. */
static unsigned long *there __ro_after_init;
/* The pages that `there` and `walked` speak of the records of. */
static unsigned long covered __ro_after_init;
/*
 * A bit for each page block of those whose records are in use: a part of it was used since its
 * records last went back to the host, if they did. They are all there then.
 */
static unsigned long *walked __ro_after_init;

#ifndef CONFIG_SMP
#error "Without CONFIG_SMP nothing says that a block left the allocator's lists."
#endif

/* How many take memory away now. */
static atomic_t taking_away = ATOMIC_INIT(0);
/* How many compact memory now, and walk page blocks without the zone's lock. */
static atomic_t compacting = ATOMIC_INIT(0);
/*
 * On a host that may leave anything in what went back, or NULL: a bit for each page block some of whose records may
 * say anything, and one for each whose records stayed as compaction ran.
 */
static unsigned long *hollow __ro_after_init, *stayed __ro_after_init;
static bool some_stayed;

#define NO_BLOCK	ULONG_MAX

/* A bit for each free block that nobody used and whose records are not there. */
static unsigned long *unused __ro_after_init;
/* How many there are. All that is said of them here is under the lock of their zone. */
static long unused_blocks;
/* The zone they are of: all memory is of one. NULL when there never were any. */
static struct zone *unused_in;
/* The blocks nobody used that are on the allocator's lists. The first is the next to be used. */
static unsigned long ahead[2] = { NO_BLOCK, NO_BLOCK };
/* The host has no memory for the records of the next one, and they do not count as free. */
static bool withheld;
/* The host was told of all it has something behind: a block with nothing need not be. */
static bool all_told;

/* Whether something reads a record of a page that is free or being allocated in full. */
static bool records_are_read(void)
{
	return IS_ENABLED(CONFIG_DEBUG_VM) || want_init_on_free() || want_init_on_alloc(0) ||
	       page_poisoning_enabled_static() || debug_pagealloc_enabled_static();
}

/*
 * For a kernel that is made to be tested: says how often a record that is about to be made anew has what the
 * kernel never left there, that its page is the first of a free block or is used. The host had an older copy of
 * it then. The zone's lock may be held.
 */
static noinline void look_at_old(const struct page *page)
{
	static atomic_t found = ATOMIC_INIT(0);
	unsigned int times;

	if (!PageBuddy(page) && !page_ref_count(page))
		return;
	times = atomic_inc_return(&found);
	if (is_power_of_2(times))
		printk_deferred(KERN_WARNING "hosted_records: %u records read as they were long before: that of page %#lx has type %#x, order %lu, %d users, flags %#lx, and is between %px and %px\n",
				times, page_to_pfn(page), page->page_type, page_private(page),
				page_ref_count(page), page->flags.f, page->lru.prev, page->lru.next);
}

/*
 * Has the record of `page` say what a page's does that nobody uses: it is on no list, is not the first of a
 * free block and has no user. The zone and the node of all memory are 0. Nothing of it was known before.
 */
static __always_inline void made_anew(struct page *page)
{
	if (IS_ENABLED(CONFIG_DEBUG_LIST))
		look_at_old(page);
	memset(page, 0, sizeof(*page));
	atomic_set(&page->_mapcount, -1);
}

/* The pages of the records of the 2^`order` pages at `page` that hold no other's, nor the first. */
static bool inside(struct page *page, unsigned int order, unsigned long *from, unsigned long *end)
{
	*from = PAGE_ALIGN((unsigned long)(page + 1));
	*end = (unsigned long)(page + (1UL << order)) & PAGE_MASK;
	return !records_are_read() && *from < *end;
}

/*
 * The records inside the free block of 2^`order` pages at `page` that may say anything while it is on the allocator's
 * lists, as pages of records that they are in go back, counted from its first one: from `first` to before `past`. A
 * record need not end with its page. False when there are none.
 */
static bool says_nothing(struct page *page, unsigned int order, unsigned long *first, unsigned long *past)
{
	unsigned long from, end;

	if (!inside(page, order, &from, &end))
		return false;
	*first = (from - (unsigned long)page) / sizeof(*page);
	*past = DIV_ROUND_UP(end - (unsigned long)page, sizeof(*page));
	return true;
}

static void made_from(struct page *page, unsigned long from, unsigned long end)
{
	for (; from < end; from++)
		made_anew(page + from);
}

/* As the block of 2^`order` pages at `page` gets to be one of its own: all but what may say anything there. */
static void made_first(struct page *page, unsigned int order)
{
	unsigned long count = 1UL << order, first = count, past = count;

	says_nothing(page, order, &first, &past);
	made_from(page, 0, first);
	made_from(page, past, count);
}

/*
 * The half of 2^`order` pages at `page` stays what its block was the first half of. What might say anything in that and
 * may not in the half is made anew.
 */
static void made_half(struct page *page, unsigned int order)
{
	unsigned long count = 1UL << order, from, end, first = count, past = count;

	if (!says_nothing(page, order + 1, &from, &end))
		return;
	says_nothing(page, order, &first, &past);
	made_from(page, from, min(first, count));
	made_from(page, max(from, past), min(end, count));
}

/* The page of records, counted from the first, that the record of page `pfn` begins in. */
static unsigned long page_of(unsigned long pfn)
{
	return (pfn * sizeof(struct page)) >> PAGE_SHIFT;
}

static unsigned long address_of(unsigned long index)
{
	return (unsigned long)vmemmap + (index << PAGE_SHIFT);
}

/* Has the pages of records from `at` to before `end` be there. False when the host refuses some. */
static bool bring_pages(unsigned long at, unsigned long end)
{
	unsigned long from;
	bool all = true;

	for (from = find_next_zero_bit(there, end, at); from < end;
	     from = find_next_zero_bit(there, end, at)) {
		at = find_next_bit(there, end, from);
		if (!hosted_commit_records(address_of(from), (at - from) << PAGE_SHIFT)) {
			all = false;
			continue;
		}
		smp_mb__before_atomic();
		for (; from < at; from++)
			set_bit(from, there);
	}
	/* What is there is read after this. */
	smp_rmb();
	return all;
}

/*
 * Has all records of the blocks of the largest size that `count` pages from page `pfn` are in be
 * there.
 */
static bool bring(unsigned long pfn, unsigned long count)
{
	unsigned long start = ALIGN_DOWN(pfn, MAX_ORDER_NR_PAGES);
	unsigned long end = min(ALIGN(pfn + count, MAX_ORDER_NR_PAGES), covered);

	if (!there || start >= end)
		return true;
	return bring_pages(page_of(start), page_of(end - 1) + 1);
}

static void no_records(unsigned long pfn);

/* Whether all records of the page block that page `pfn` is in are there. */
static bool block_there(unsigned long pfn)
{
	unsigned long at = page_of(pageblock_start_pfn(pfn));
	unsigned long end = page_of(pageblock_end_pfn(pfn) - 1) + 1;

	if (there && find_next_zero_bit(there, end, at) < end)
		return false;
	/* What is there is read after this (bring()). */
	smp_rmb();
	return true;
}

/*
 * The free block of more than 2^`order` pages that `page` is in and is not the first of, or NULL.
 *
 * The first page of a free block of 2^n pages is at a multiple of that, so there is one place to look at for each
 * size. What is there is right also where it is itself inside a free block and its record says nothing: a block
 * around it is of 2^n pages at least, or that page would be its first, and has `page` in it too.
 */
static struct page *block_around(struct page *page, unsigned int order)
{
	unsigned long pfn = page_to_pfn(page), first;
	struct page *block;

	while (++order < NR_PAGE_ORDERS) {
		first = ALIGN_DOWN(pfn, 1UL << order);
		/* The first record of a free block is always there. */
		if (first == pfn || (there && first < covered && !test_bit(page_of(first), there)))
			continue;
		block = pfn_to_page(first);
		if (PageBuddy(block) && buddy_order(block) >= order)
			return block;
	}
	return NULL;
}

bool hosted_records_inside(struct page *page, unsigned int order)
{
	unsigned long pfn = page_to_pfn(page);

	/* Nobody walks the page block: it is free, or on its way to be or from it. */
	if (pfn < covered && !atomic_read(&taking_away) && !test_bit(pfn >> pageblock_order, walked))
		return true;
	return block_around(page, order);
}

/*
 * The records of `blocks` more page blocks are in use, or of less than none. /proc/vmstat
 * (nr_memmap_boot_pages) says what they take, not what those of all memory would. The one page of
 * records that each free block that went back keeps for its first is not in it.
 */
static void records_in_use(long blocks)
{
	memmap_boot_pages_add(blocks * (long)((pageblock_nr_pages * sizeof(struct page)) / PAGE_SIZE));
}

/*
 * Has the records of `count` pages from page `pfn` be there before they are used, with those of the
 * blocks of the largest size that the pages are in. Whole page blocks of the pages can be walked
 * from then on. False when the host has no memory for some of them.
 */
bool hosted_records_commit(unsigned long pfn, unsigned long count)
{
	unsigned long block;
	bool all;

	if (pfn >= covered)
		return true;
	count = min(count, covered - pfn);
	all = bring(pfn, count);
	for (; count >= pageblock_nr_pages; pfn += pageblock_nr_pages, count -= pageblock_nr_pages) {
		block = pfn >> pageblock_order;
		if (test_bit(block, walked) || !block_there(pfn))
			continue;
		/* Orders as smp_mb__before_atomic() would, and says who was first. */
		if (!test_and_set_bit(block, walked))
			records_in_use(1);
	}
	return all;
}

/* Has the records of the whole page block that page `pfn` is in be there. */
static void commit_block(unsigned long pfn)
{
	hosted_records_commit(pageblock_start_pfn(pfn), pageblock_nr_pages);
}

/* How many pages of records are there. */
unsigned long hosted_records_there(void)
{
	return there ? bitmap_weight(there, page_of(covered)) : page_of(covered);
}

/*
 * The addresses for the records are the host's from here on, and the first section's records are
 * there: the kernel writes those as it starts, and nobody else's (DEFERRED_STRUCT_PAGE_INIT).
 */
int __init hosted_records_start(unsigned long pages)
{
	unsigned long start = (unsigned long)vmemmap;

	if (!hosted_host->kernel_own(start, hosted_vmemmap_end - start))
		return -ENOMEM;
	covered = ALIGN(pages, PAGES_PER_SECTION);
	walked = memblock_alloc(BITS_TO_LONGS(covered >> pageblock_order) * sizeof(long),
				SMP_CACHE_BYTES);
	if (!walked)
		return -ENOMEM;
	if (hosted_host->memory_ready) {
		there = memblock_alloc(BITS_TO_LONGS(page_of(covered)) * sizeof(long),
				       SMP_CACHE_BYTES);
		unused = memblock_alloc(BITS_TO_LONGS(covered >> MAX_PAGE_ORDER) * sizeof(long),
					SMP_CACHE_BYTES);
		if (!there || !unused)
			return -ENOMEM;
	}
	if (hosted_host->kernel_undefined) {
		hollow = memblock_alloc(BITS_TO_LONGS(covered >> pageblock_order) * sizeof(long),
					SMP_CACHE_BYTES);
		stayed = memblock_alloc(BITS_TO_LONGS(covered >> pageblock_order) * sizeof(long),
					SMP_CACHE_BYTES);
		if (!hollow || !stayed)
			return -ENOMEM;
	}
	/* The kernel counts those of all memory as it lays them out (sparse_init()). */
	records_in_use(-(long)(covered >> pageblock_order));
	if (!hosted_records_commit(0, PAGES_PER_SECTION))
		return -ENOMEM;
	/* Freeing the last pages looks for free ones after them to join. */
	if (!IS_ALIGNED(pages, MAX_ORDER_NR_PAGES))
		hosted_records_commit(pages, 1);
	return 0;
}

/* The records from `start` to `end`, of memory that comes later, are all used at once. */
int hosted_records_later(unsigned long start, unsigned long end)
{
	if (start < (unsigned long)(vmemmap + covered))
		return 0;
	return hosted_host->kernel_commit(start, end - start) ? 0 : -ENOMEM;
}

/*
 * Whether the records of a block of 2^`order` pages go back only as it is on the allocator's lists again: its page
 * block is walked meanwhile, and the host may leave anything in what went.
 */
static bool goes_later(unsigned int order)
{
	return there && order < pageblock_order && hosted_host->kernel_undefined;
}

/* Whether the records of such a block go as it is put back, which is under the zone's lock. */
bool hosted_records_go_under_lock(unsigned int order)
{
	return goes_later(order) && sizeof(struct page) << order > PAGE_SIZE;
}

/* Marks in `bits` each page block that some of the 2^`order` pages at `page` are in. */
static void mark(unsigned long *bits, struct page *page, unsigned int order)
{
	unsigned long at = page_to_pfn(page) >> pageblock_order;
	unsigned long end = (page_to_pfn(page) + (1UL << order) - 1) >> pageblock_order;

	for (; bits && at <= end && at < covered >> pageblock_order; at++)
		set_bit(at, bits);
}

/*
 * Whether the records inside the free block of 2^`order` pages at `page` may go: nobody walks them without the lock.
 * Who begins to says so before it asks whether they are there, and sees that they say nothing. If not, the block is
 * told of again when that is over.
 */
static bool may_go(struct page *page, unsigned int order)
{
	mark(hollow, page, order);
	/* Pairs with compaction_begins() and __wrap_start_isolate_page_range(). */
	smp_mb();
	if (!atomic_read(&taking_away) && !atomic_read(&compacting))
		return true;
	if (stayed) {
		mark(stayed, page, order);
		WRITE_ONCE(some_stayed, true);
	}
	return false;
}

/*
 * Has each record of the page block at page `pfn` that may say anything say what one of a page does that nobody uses.
 * Who walks there finds nothing in free blocks then, whatever becomes of them meanwhile.
 */
static void fill(unsigned long pfn)
{
	struct page *page = pfn_to_page(pfn);
	struct zone *zone = page_zone(page);
	unsigned long flags, at, first, past;

	spin_lock_irqsave(&zone->lock, flags);
	if (!test_bit(pfn >> pageblock_order, hollow))
		goto out;
	if (block_around(page, pageblock_order)) {
		made_from(page, 0, pageblock_nr_pages);
	} else {
		/* From one free block to the next. All others are right. */
		for (at = 0; at < pageblock_nr_pages; at++) {
			struct page *block = page + at;

			if (!PageBuddy(block))
				continue;
			if (says_nothing(block, buddy_order(block), &first, &past))
				made_from(block, first, min(past, pageblock_nr_pages - at));
			at += (1UL << buddy_order(block)) - 1;
		}
	}
	clear_bit(pfn >> pageblock_order, hollow);
out:
	spin_unlock_irqrestore(&zone->lock, flags);
}

/*
 * The free blocks whose records stayed while somebody walked count as ones that the host was not told of. The round of
 * reports that this comes before tells of them, and their records go.
 */
void hosted_records_tell_again(void)
{
	struct page *page, *block;
	unsigned long flags, at, i;
	struct zone *zone;

	if (!stayed || atomic_read(&compacting) || atomic_read(&taking_away) || !xchg(&some_stayed, false))
		return;
	for_each_set_bit(at, stayed, covered >> pageblock_order) {
		clear_bit(at, stayed);
		page = pfn_to_page(at << pageblock_order);
		zone = page_zone(page);
		spin_lock_irqsave(&zone->lock, flags);
		block = block_around(page, pageblock_order);
		if (block)
			__ClearPageReported(block);
		for (i = 0; !block && i < pageblock_nr_pages; i++) {
			if (!PageBuddy(page + i))
				continue;
			if (sizeof(struct page) << buddy_order(page + i) > PAGE_SIZE)
				__ClearPageReported(page + i);
			i += (1UL << buddy_order(page + i)) - 1;
		}
		spin_unlock_irqrestore(&zone->lock, flags);
		cond_resched();
	}
}

/* As a round of reports ends: who walked may have been done before it could see that some had to stay. */
bool hosted_records_stayed(void)
{
	/* Pairs with who walks as it ends, which counts down before it looks at that. */
	smp_mb();
	return READ_ONCE(some_stayed) && !atomic_read(&compacting) && !atomic_read(&taking_away);
}

/*
 * Gives back the memory of the pages of the records of the free block of 2^`order` pages at `page`,
 * all but the one its first record is in, and says of how many it went. They can be read, and say nothing.
 * Whoever calls this has the block to itself: it is off the allocator's lists, and nothing writes
 * its records meanwhile. Those that go later (goes_later()) go with hosted_records_put_back(), and are counted here.
 */
long hosted_records_give_back(struct page *page, unsigned int order)
{
	unsigned long from, end, at, stop, first;
	long given = 0;

	if (!inside(page, order, &from, &end))
		return 0;
	/* Nobody walks them again, so that they take no memory while the block is free. */
	first = page_to_pfn(page);
	for (at = 0; first < covered && at + pageblock_nr_pages <= 1UL << order;
	     at += pageblock_nr_pages)
		if (test_and_clear_bit((first + at) >> pageblock_order, walked))
			records_in_use(-1);
	/* Who isolates page blocks or compacts memory just had these made, or is about to walk them. */
	if (!goes_later(order) && !may_go(page, order)) {
		hosted_records_commit(first, 1UL << order);
		return 0;
	}
	if (!there) {
		if (!hosted_aside_one(HOSTED_ASIDE_KERNEL_FREE, from, end - from))
			return 0;
		return (end - from) >> PAGE_SHIFT;
	}
	at = (from - (unsigned long)vmemmap) >> PAGE_SHIFT;
	end = (end - (unsigned long)vmemmap) >> PAGE_SHIFT;
	if (goes_later(order)) {
		/* All of them are there, since the page block they are in was split. */
		if (!hosted_aside_one(HOSTED_ASIDE_KERNEL_APART, address_of(at), (end - at) << PAGE_SHIFT))
			return 0;
		return end - at;
	}
	for (at = find_next_bit(there, end, at); at < end; at = find_next_bit(there, end, stop)) {
		stop = find_next_zero_bit(there, end, at);
		if (hosted_aside_one(HOSTED_ASIDE_KERNEL_FREE, address_of(at), (stop - at) << PAGE_SHIFT))
			given += stop - at;
	}
	return given;
}

/*
 * Every walk of memory asks for the first page of a block this way before it looks at the rest
 * of it. A page block whose records are not in use is inside a free block. Taking memory away
 * isolates that as well, and looks for where the rest of it ends, so it counts there (taking_away).
 */

struct page *__real_pfn_to_online_page(unsigned long pfn);
struct page *__wrap_pfn_to_online_page(unsigned long pfn);
struct page *__wrap_pfn_to_online_page(unsigned long pfn)
{
	if (pfn < covered && !test_bit_acquire(pfn >> pageblock_order, walked)) {
		if (!atomic_read(&taking_away))
			return NULL;
		commit_block(pfn);
	}
	/* The records are walked without the lock from here on. */
	if (hollow && pfn < covered && in_task() && current->thread.walks &&
	    test_bit(pfn >> pageblock_order, hollow))
		fill(pageblock_start_pfn(pfn));
	return __real_pfn_to_online_page(pfn);
}

#ifdef CONFIG_COMPACTION
/* The task begins to compact memory, before it asks for the first page block. */
static void compaction_begins(void *unused, struct compact_control *cc, unsigned long start,
			      unsigned long end, bool sync)
{
	current->thread.walks = true;
	atomic_inc(&compacting);
	/* Pairs with may_go(). */
	smp_mb__after_atomic();
}

static void compaction_ends(void *unused, struct compact_control *cc, unsigned long start,
			    unsigned long end, bool sync, int status)
{
	current->thread.walks = false;
	if (atomic_dec_and_test(&compacting) && READ_ONCE(some_stayed))
		hosted_report_round();
}
#endif

void __real___mod_zone_page_state(struct zone *zone, enum zone_stat_item item, long delta);
void __wrap___mod_zone_page_state(struct zone *zone, enum zone_stat_item item, long delta);

/* `blocks` more free blocks of the largest size count as free, or less. */
static void count_blocks(long blocks)
{
	unused_in->free_area[MAX_PAGE_ORDER].nr_free += blocks;
	__real___mod_zone_page_state(unused_in, NR_FREE_PAGES, blocks * MAX_ORDER_NR_PAGES);
	__real___mod_zone_page_state(unused_in, NR_FREE_PAGES_BLOCKS, blocks * MAX_ORDER_NR_PAGES);
}

/* The first page of the block of `unused` that is the next to be used. There is one. */
static unsigned long next_unused(void)
{
	return find_first_bit(unused, covered >> MAX_PAGE_ORDER) << MAX_PAGE_ORDER;
}

/* Whether the host has memory behind some of the block of the largest size at page `pfn`. */
static bool something_behind(unsigned long pfn)
{
	unsigned long parts = (PAGE_SIZE << MAX_PAGE_ORDER) >> HOSTED_READY_SHIFT;
	unsigned long part = (pfn << PAGE_SHIFT) >> HOSTED_READY_SHIFT;

	return find_next_bit(hosted_host->memory_ready, part + parts, part) < part + parts;
}

/*
 * Has the records of the block of `unused` at page `pfn` be there and gives it to the allocator,
 * last on its list. False when the host has no memory for them.
 */
static bool hand_over(unsigned long pfn)
{
	struct page *page = pfn_to_page(pfn);

	if (!bring(pfn, 1))
		return false;
	__clear_bit(pfn >> MAX_PAGE_ORDER, unused);
	unused_blocks--;
	/* It counted as free already, and does so again as it goes on the list. */
	count_blocks(-1);
	/* All its records are zeros, as the host has just made them. */
	atomic_set(&page->_mapcount, -1);
	__putback_isolated_page(page, MAX_PAGE_ORDER, get_pageblock_migratetype(page));
	/* Nobody touched it, so reporting has nothing to tell of it. */
	if (all_told && !something_behind(pfn))
		__SetPageReported(page);
	return true;
}

/* Others come for the blocks of `ahead` that left the allocator's lists. */
static void fill_ahead(void)
{
	unsigned long pfn;
	unsigned int at;

	for (at = 0; at < ARRAY_SIZE(ahead); at++)
		if (ahead[at] != NO_BLOCK && !PageBuddy(pfn_to_page(ahead[at])))
			ahead[at] = NO_BLOCK;
	if (ahead[0] == NO_BLOCK)
		swap(ahead[0], ahead[1]);
	for (at = 0; at < ARRAY_SIZE(ahead); at++) {
		if (ahead[at] != NO_BLOCK)
			continue;
		if (withheld || !unused_blocks)
			return;
		pfn = next_unused();
		if (!hand_over(pfn)) {
			WRITE_ONCE(withheld, true);
			count_blocks(-unused_blocks);
			pr_warn_ratelimited("hosted: the host has no memory for the records of %ld more blocks\n",
					    unused_blocks);
			return;
		}
		ahead[at] = pfn;
	}
}

/*
 * The allocator says this of each free block of a page block or more that leaves its lists, once it
 * left and with the zone's lock, whether it is split, allocated as a whole or taken off for another
 * reason (__del_page_from_free_list()). Nobody can look for a block before another one is there.
 */
#ifdef CONFIG_COMPACTION
/*
 * Who compacts memory for a block of its own takes one as it comes free, which may have joined others whose records
 * went back. It is off the lists as fewer free pages are counted, still under the lock.
 */
static void captured(long delta)
{
	const struct capture_control *mine = current->capture_control;
	struct page *page = mine ? READ_ONCE(mine->page) : NULL;

	if (page && delta == -(1L << mine->cc->order))
		hosted_records_taken(page, mine->cc->order);
}
#else
static inline void captured(long delta)
{
}
#endif

void __wrap___mod_zone_page_state(struct zone *zone, enum zone_stat_item item, long delta)
{
	if (item == NR_FREE_PAGES && delta < 0)
		captured(delta);
	/* Every other count, and nearly all are. */
	if (likely(item != NR_FREE_PAGES_BLOCKS)) {
		__real___mod_zone_page_state(zone, item, delta);
		return;
	}
	__real___mod_zone_page_state(zone, item, delta);
	if (delta == -(long)MAX_ORDER_NR_PAGES && zone == unused_in)
		fill_ahead();
}

/*
 * Has the allocator get the blocks that nobody used again if the host has memory for records now.
 * How many pages came back. From any context.
 */
unsigned long hosted_records_again(void)
{
	unsigned long flags;
	long blocks = 0;

	if (!READ_ONCE(withheld))
		return 0;
	spin_lock_irqsave(&unused_in->lock, flags);
	if (withheld && bring(next_unused(), 1)) {
		blocks = unused_blocks;
		count_blocks(blocks);
		WRITE_ONCE(withheld, false);
		fill_ahead();
		/* It may have memory for the first and none for the second. */
		if (withheld)
			blocks -= unused_blocks;
	}
	spin_unlock_irqrestore(&unused_in->lock, flags);
	return blocks * MAX_ORDER_NR_PAGES;
}

#if defined(CONFIG_MEMORY_ISOLATION) || defined(CONFIG_MEMORY_HOTREMOVE)
/*
 * Page blocks are about to be isolated, which goes through every record of theirs, and looks for a
 * free block they are inside from where the largest one could begin. Only what is on the
 * allocator's lists can be isolated, and what is isolated is nobody's next.
 */
static bool commit_around(unsigned long start, unsigned long end)
{
	unsigned long flags, pfn;
	unsigned int at;
	bool all = true;

	start = ALIGN_DOWN(start, MAX_ORDER_NR_PAGES);
	end = ALIGN(end, MAX_ORDER_NR_PAGES);
	hosted_records_again();
	if (unused_in) {
		spin_lock_irqsave(&unused_in->lock, flags);
		all = !withheld;
		for (pfn = start; all && pfn < min(end, covered); pfn += MAX_ORDER_NR_PAGES)
			if (test_bit(pfn >> MAX_PAGE_ORDER, unused))
				all = hand_over(pfn);
		for (at = 0; all && at < ARRAY_SIZE(ahead); at++)
			if (ahead[at] >= start && ahead[at] < end)
				ahead[at] = NO_BLOCK;
		fill_ahead();
		spin_unlock_irqrestore(&unused_in->lock, flags);
	}
	all = all && hosted_records_commit(start, end - start);
	/* A block is split where a page block in it begins, whose record is asked for first. */
	for (pfn = start; all && pfn < min(end, covered); pfn += pageblock_nr_pages) {
		struct page *block = pfn_to_page(ALIGN_DOWN(pfn, MAX_ORDER_NR_PAGES));
		struct page *page = pfn_to_page(pfn);
		struct zone *zone = page_zone(block);

		if (page == block)
			continue;
		spin_lock_irqsave(&zone->lock, flags);
		if (PageBuddy(block) && buddy_order(block) == MAX_PAGE_ORDER)
			made_first(page, pageblock_order);
		spin_unlock_irqrestore(&zone->lock, flags);
	}
	/* Every record of these is looked at. */
	for (pfn = start; hollow && all && pfn < min(end, covered); pfn += pageblock_nr_pages)
		fill(pfn);
	return all;
}
#endif

#ifdef CONFIG_MEMORY_ISOLATION
int __real_start_isolate_page_range(unsigned long start_pfn, unsigned long end_pfn,
				    enum pb_isolate_mode mode);
int __wrap_start_isolate_page_range(unsigned long start_pfn, unsigned long end_pfn,
				    enum pb_isolate_mode mode);
int __wrap_start_isolate_page_range(unsigned long start_pfn, unsigned long end_pfn,
				    enum pb_isolate_mode mode)
{
	int error = -ENOMEM;

	atomic_inc(&taking_away);
	/* Pairs with may_go(). */
	smp_mb__after_atomic();
	if (commit_around(start_pfn, end_pfn))
		error = __real_start_isolate_page_range(start_pfn, end_pfn, mode);
	if (atomic_dec_and_test(&taking_away) && READ_ONCE(some_stayed))
		hosted_report_round();
	return error;
}
#endif

#ifdef CONFIG_MEMORY_HOTREMOVE
/* This looks at the range's last record before it isolates anything. */
int __real_offline_pages(unsigned long start_pfn, unsigned long nr_pages, struct zone *zone,
			 struct memory_group *group);
int __wrap_offline_pages(unsigned long start_pfn, unsigned long nr_pages, struct zone *zone,
			 struct memory_group *group);
int __wrap_offline_pages(unsigned long start_pfn, unsigned long nr_pages, struct zone *zone,
			 struct memory_group *group)
{
	int error = -ENOMEM;

	atomic_inc(&taking_away);
	/* Pairs with may_go(). */
	smp_mb__after_atomic();
	if (commit_around(start_pfn, start_pfn + nr_pages))
		error = __real_offline_pages(start_pfn, nr_pages, zone, group);
	if (atomic_dec_and_test(&taking_away) && READ_ONCE(some_stayed))
		hosted_report_round();
	return error;
}
#endif

/*
 * The records of a block that is in use already are not there, and there is no way back from here.
 * Nothing comes to this: what the allocator has on its lists has its records.
 */
static void no_records(unsigned long pfn)
{
	panic("hosted: the host refuses memory for the records of the block at page %#lx, which is in use\n",
	      pfn);
}

/*
 * The allocator asks this of each half it is about to put back as it splits a block, before it
 * writes the half's first record (debug_guardpage_enabled(), which memblock_free_all() below turns
 * on). It never leaves a half out here, which is what the question is for.
 *
 * A page block comes past its half before a smaller part of it is used, and can be walked from
 * there on.
 *
 * The half was inside the block until now, so its first record says nothing, nor does what is at the end of the
 * other one where a page of records has some of both.
 */
bool __wrap___set_page_guard(struct zone *zone, struct page *page, unsigned int order);
bool __wrap___set_page_guard(struct zone *zone, struct page *page, unsigned int order)
{
	struct page *other;

	if (order == MAX_PAGE_ORDER - 1) {
		unsigned long pfn = ALIGN_DOWN(page_to_pfn(page), MAX_ORDER_NR_PAGES);

		if (!bring(pfn, 1))
			no_records(pfn);
	}
	if (order == pageblock_order - 1)
		commit_block(page_to_pfn(page));
	made_first(page, order);
	other = pfn_to_page(page_to_pfn(page) ^ (1UL << order));
	/* The allocator keeps the lower half, but as it looks for one bad page. */
	if (other < page)
		made_half(other, order);
	else
		made_first(other, order);
	return false;
}

/* As the block leaves the allocator's lists, with the zone's lock held: all that might say anything on them. */
void hosted_records_taken(struct page *page, unsigned int order)
{
	unsigned long first, past;

	if (!says_nothing(page, order, &first, &past))
		return;
	/* Those of whole page blocks may not be there. Nobody walks them before hosted_records_ready(). */
	if (order >= pageblock_order && !bring(page_to_pfn(page), 1UL << order))
		no_records(page_to_pfn(page));
	made_from(page, first, past);
}

/* The allocator says of each block that it takes for somebody, still with the lock, that it does (kmem.h). */
static void taken_here(void *unused, struct page *page, unsigned int order, int type, int refill)
{
	hosted_records_taken(page, order);
}

static void taken_of_another_type(void *unused, struct page *page, int order, int had, int type, int its)
{
	hosted_records_taken(page, order);
}

static int __init taken_start(void)
{
	/* Nothing went back to the host before this. Without it anything could be in what did. */
	if (register_trace_mm_page_alloc_zone_locked(taken_here, NULL) ||
	    register_trace_mm_page_alloc_extfrag(taken_of_another_type, NULL))
		panic("hosted: the kernel cannot hear which pages are allocated\n");
#ifdef CONFIG_COMPACTION
	if (hollow && (register_trace_mm_compaction_begin(compaction_begins, NULL) ||
		       register_trace_mm_compaction_end(compaction_ends, NULL)))
		panic("hosted: the kernel cannot hear when memory is compacted\n");
#endif
	return 0;
}
early_initcall(taken_start);

/* The records of memory that is in use as the kernel starts are written now. */
void __real_reserve_bootmem_region(phys_addr_t start, phys_addr_t end, int nid);
void __wrap_reserve_bootmem_region(phys_addr_t start, phys_addr_t end, int nid);
void __init __wrap_reserve_bootmem_region(phys_addr_t start, phys_addr_t end, int nid)
{
	unsigned long from = pageblock_start_pfn(PFN_DOWN(start));

	/* With those of the pages around it in its page blocks. */
	if (start < end)
		hosted_records_commit(from, pageblock_align(PFN_UP(end)) - from);
	__real_reserve_bootmem_region(start, end, nid);
}

/*
 * The free block of the largest size at page `pfn` is one that nobody used, and has no records. It
 * is free and counts as such, but the allocator gets it when it is the next.
 */
static void __init leave_unused(unsigned long pfn, int nid)
{
	struct zone *zone = NODE_DATA(nid)->node_zones;
	unsigned long flags, at;

	while (!zone_spans_pfn(zone, pfn))
		zone++;
	/* What the type of a page block is, is not in the records. */
	for (at = 0; at < MAX_ORDER_NR_PAGES; at += pageblock_nr_pages)
		init_pageblock_migratetype(pfn_to_page(pfn + at), MIGRATE_MOVABLE, false);
	atomic_long_add(MAX_ORDER_NR_PAGES, &zone->managed_pages);
	spin_lock_irqsave(&zone->lock, flags);
	unused_in = zone;
	__set_bit(pfn >> MAX_PAGE_ORDER, unused);
	unused_blocks++;
	count_blocks(1);
	spin_unlock_irqrestore(&zone->lock, flags);
}

/*
 * A free block becomes the allocator's as the kernel starts. The kernel would write the records
 * of all its pages first. Past the first section only its first record is written: the rest
 * are zeros, as those of a block whose memory the host took are. Of a block of the largest size not
 * even that one is, until it is about to be used.
 */
void __real_memblock_free_pages(struct page *page, unsigned long pfn, unsigned int order);
void __wrap_memblock_free_pages(struct page *page, unsigned long pfn, unsigned int order);
void __init __wrap_memblock_free_pages(struct page *page, unsigned long pfn, unsigned int order)
{
	int nid = early_pfn_to_nid(pfn);
	unsigned long count = 1UL << order;
	unsigned long flags, at;
	struct zone *zone;

	if (pfn < NODE_DATA(nid)->first_deferred_pfn) {
		__real_memblock_free_pages(page, pfn, order);
		return;
	}
	if (records_are_read()) {
		hosted_records_commit(pfn, count);
		for (at = 0; at < count; at++)
			init_deferred_page(pfn + at, nid);
		__free_pages_core(page, order, MEMINIT_EARLY);
		return;
	}
	if (order < pageblock_order)
		commit_block(pfn);
	else if (order < MAX_PAGE_ORDER || !there || block_there(pfn))
		bring(pfn, count);
	else {
		leave_unused(pfn, nid);
		return;
	}
	init_deferred_page(pfn, nid);
	set_page_count(page, 0);
	for (at = pageblock_nr_pages; at < count; at += pageblock_nr_pages)
		init_pageblock_migratetype(page + at, MIGRATE_MOVABLE, false);
	zone = page_zone(page);
	atomic_long_add(count, &zone->managed_pages);
	spin_lock_irqsave(&zone->lock, flags);
	__putback_isolated_page(page, order, get_pageblock_migratetype(page));
	spin_unlock_irqrestore(&zone->lock, flags);
}

#ifdef CONFIG_DEBUG_VM
/*
 * Linux writes to memory it set aside for records as it starts, to find who reads one that nobody made. The
 * records here are elsewhere, and are zeros from the start: the host would only have to find memory for what
 * nobody uses.
 */
void __wrap_page_init_poison(struct page *page, size_t size);
void __wrap_page_init_poison(struct page *page, size_t size)
{
}
#endif

void __real_memblock_free_all(void);
void __wrap_memblock_free_all(void);
void __init __wrap_memblock_free_all(void)
{
	unsigned long flags;
	pg_data_t *node;

	static_branch_enable(&_debug_guardpage_enabled);
	__real_memblock_free_all();
	if (unused_in) {
		spin_lock_irqsave(&unused_in->lock, flags);
		fill_ahead();
		spin_unlock_irqrestore(&unused_in->lock, flags);
	}
	/* All of memory is the allocator's now: no section is left for later. */
	for_each_online_pgdat(node)
		node->first_deferred_pfn = ULONG_MAX;
}

/*
 * The host has nothing behind the memory of a block that nobody used, so it need not be told of it.
 * What the start used for a while and freed is told as any other, which is once it is on the
 * allocator's lists. That is once reporting has started, whose first look at them comes later.
 */
void hosted_records_unused_told(void)
{
	unsigned long flags, block;
	unsigned int at;
	struct zone *zone;

	/* Compaction asks for no page block of a zone that is one piece, and would walk any. */
	for_each_populated_zone(zone)
		zone->contiguous = false;
	if (!unused_in)
		return;
	spin_lock_irqsave(&unused_in->lock, flags);
	all_told = true;
	for (at = 0; at < ARRAY_SIZE(ahead); at++)
		if (ahead[at] != NO_BLOCK && !something_behind(ahead[at]))
			__SetPageReported(pfn_to_page(ahead[at]));
	for_each_set_bit(block, unused, covered >> MAX_PAGE_ORDER)
		if (!withheld && something_behind(block << MAX_PAGE_ORDER))
			hand_over(block << MAX_PAGE_ORDER);
	spin_unlock_irqrestore(&unused_in->lock, flags);
}

/* How often records went back under the lock, how long that took, and the longest, in ns. All under the lock. */
static struct { unsigned long calls, ns, longest; } emptied;

void hosted_records_emptied(unsigned long *calls, unsigned long *ns, unsigned long *longest)
{
	*calls = READ_ONCE(emptied.calls);
	*ns = READ_ONCE(emptied.ns);
	*longest = READ_ONCE(emptied.longest);
}

/*
 * The block of 2^`order` pages at `page` is on the allocator's lists, by itself or as a part of a larger one, and the
 * zone's lock is held. The host has the memory of its records now, but for that of the page of the first.
 */
static void empty_inside(struct page *page, unsigned int order)
{
	unsigned long from, end, took;
	u64 start;

	if (!inside(page, order, &from, &end) || !may_go(page, order))
		return;
	start = local_clock();
	/* What the host keeps stays as it is. */
	hosted_host->kernel_empty(from, end - from);
	took = local_clock() - start;
	WRITE_ONCE(emptied.calls, emptied.calls + 1);
	WRITE_ONCE(emptied.ns, emptied.ns + took);
	if (took > emptied.longest)
		WRITE_ONCE(emptied.longest, took);
	if (IS_ENABLED(CONFIG_HOSTED_TEST_PAGES_USED) && is_power_of_2(emptied.calls))
		printk_deferred(KERN_INFO "hosted_records: went back %lu times under the zone's lock, in %lu us, the longest %lu ns\n",
				emptied.calls, emptied.ns / NSEC_PER_USEC, emptied.longest);
}

/*
 * The free block at `page` went back on the allocator's lists after the host was told of it, last on
 * its list. If it is of the largest size it goes before those that nobody used: memory that was
 * used is used again first, so there are records for as much memory as was in use at once, and not
 * in the end for all of it. The caller has the zone's lock.
 */
void hosted_records_put_back(struct page *page, unsigned int order)
{
	unsigned long pfn = ALIGN_DOWN(page_to_pfn(page), MAX_ORDER_NR_PAGES);
	struct page *block = pfn_to_page(pfn);
	struct page *first;

	if (goes_later(order))
		empty_inside(page, order);
	if (ahead[0] == NO_BLOCK || pfn >= covered || pfn == ahead[0] || pfn == ahead[1] ||
	    page_zone(block) != unused_in || !block_there(pfn) || !PageBuddy(block) ||
	    buddy_order(block) != MAX_PAGE_ORDER)
		return;
	first = pfn_to_page(ahead[0]);
	if (get_pageblock_migratetype(first) == get_pageblock_migratetype(block))
		list_move_tail(&block->buddy_list, &first->buddy_list);
}

/* Has the records of the 2^`order` pages at `page` say what a newly allocated page's do. */
void hosted_records_ready(struct page *page, unsigned int order)
{
	unsigned long count = 1UL << order;
	unsigned long i;

	/* Those of a smaller block are there, and its page block can be walked, since the split. */
	if (order >= pageblock_order && !hosted_records_commit(page_to_pfn(page), count))
		no_records(page_to_pfn(page));
	/* The first one was the allocator's: it is a free block's no more, and says so. */
	if (!data_race(page->page_type))
		atomic_set(&page->_mapcount, -1);
	for (i = 1; i < count; i++)
		made_anew(page + i);
}

#ifdef CONFIG_HOSTED_TEST_MEMORY
/*
 * How many blocks of the largest size lack a record although somebody used them, or they are on the
 * allocator's lists, where any of them can be the next that is used. A block that nobody used and
 * that has one of its records but not all counts too: that one takes the host's memory for nothing.
 */
unsigned long hosted_records_test_missing(void)
{
	unsigned long flags, pfn, end, missing = 0;
	struct zone *zone;
	struct page *page;
	int type;

	if (!there)
		return 0;
	for_each_populated_zone(zone) {
		spin_lock_irqsave(&zone->lock, flags);
		for (type = 0; type < MIGRATE_PCPTYPES; type++)
			list_for_each_entry(page, &zone->free_area[MAX_PAGE_ORDER].free_list[type],
					    buddy_list)
				if (page_to_pfn(page) < covered && !block_there(page_to_pfn(page)))
					missing++;
		spin_unlock_irqrestore(&zone->lock, flags);
		for (pfn = ALIGN(zone->zone_start_pfn, MAX_ORDER_NR_PAGES);
		     pfn + MAX_ORDER_NR_PAGES <= min(zone_end_pfn(zone), covered);
		     pfn += MAX_ORDER_NR_PAGES) {
			end = page_of(pfn + MAX_ORDER_NR_PAGES - 1) + 1;
			spin_lock_irqsave(&zone->lock, flags);
			if (find_next_zero_bit(there, end, page_of(pfn)) < end &&
			    (!test_bit(pfn >> MAX_PAGE_ORDER, unused) ||
			     find_next_bit(there, end, page_of(pfn)) < end))
				missing++;
			spin_unlock_irqrestore(&zone->lock, flags);
		}
	}
	return missing;
}

/*
 * Has the task come to the page block of `page`, some of whose records may say anything, as compaction does. False
 * on a host that leaves nothing of that kind.
 */
bool hosted_records_test_walk(struct page *page)
{
	if (!hollow)
		return false;
	set_bit(page_to_pfn(page) >> pageblock_order, hollow);
	current->thread.walks = true;
	pfn_to_online_page(pageblock_start_pfn(page_to_pfn(page)));
	current->thread.walks = false;
	return true;
}

bool hosted_records_test_withheld(void)
{
	return READ_ONCE(withheld);
}
#endif
