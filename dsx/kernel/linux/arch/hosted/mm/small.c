// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Free blocks that are smaller than what is reported go back to the host too.
 *
 * Page reporting (report.c) tells the host of free blocks of 64 KiB and more as they come. Most
 * that is freed joins up to such blocks. What does not is free pages between pages in use, and the
 * host has its memory behind each. Telling it of them as they come would cost a call for a page
 * that is mostly used again at once. So all of them are told in one pass, and only when much was
 * freed that nobody is about to use again:
 *
 * - address spaces have ended that together had a real share of the memory of processes: an app was
 *   closed, whatever else is still open;
 * - Android lets go of a wake lock, which it does each time the screen goes off;
 * - the host says that nobody looks at the guest any more (HOSTED_IRQ_LET_GO), as it does when it
 *   has the guest's processes let go of what they only keep;
 * - the host's memory ran short, and there is enough to give back, with the pages of files that the
 *   kernel dropped for it (shortage.c). This one does not wait for the two seconds below.
 *
 * The pass is part of the round of reports that follows, which comes two seconds after memory was
 * freed, so what ends together makes one pass. A block that was told is marked as reporting marks
 * its own, and is passed over until it was used.
 *
 * On a host that keeps the memory of a page for as long as any process holds it, a block that was told of
 * while a process of the guest's held it is still in memory: the kernel's code runs in those processes,
 * and touched it there. The host has all of them let go before it says that nobody looks at the guest
 * any more. So the pass for that tells of the blocks again that others told of since the last such pass.
 *
 * What sleeping threads do not use of their kernel stacks goes in the same pass (stacks.c), and the
 * pieces that hold nothing any more are closed after it (away.c).
 */

#include <linux/atomic.h>
#include <linux/bitops.h>
#include <linux/errno.h>
#include <linux/ktime.h>
#include <linux/list.h>
#include <linux/log2.h>
#include <linux/mm.h>
#include <linux/mm_types.h>
#include <linux/mmzone.h>
#include <linux/page-isolation.h>
#include <linux/proc_fs.h>
#include <linux/sched.h>
#include <linux/seq_file.h>
#include <linux/sizes.h>
#include <linux/vmstat.h>

#include <asm/aside.h>
#include <asm/host.h>
#include <asm/own.h>
#include <asm/records.h>
#include <asm/refused.h>
#include <asm/report.h>

#include "../../../mm/internal.h"

/* Blocks that are off the allocator's lists at once, as many as reporting takes. */
#define AT_ONCE		32
/*
 * Blocks looked at before the zone's lock is let go, so that nobody waits long for it. A kernel that ends where such
 * a list is wrong looks at fewer: the list is turned each time, and that is what goes wrong or not.
 */
#define LOOK_AT		(IS_ENABLED(CONFIG_HOSTED_TEST_PAGES_USED) ? 32 : 1024)
/* The part of the pages of processes that has to end for a pass, and the least that is worth one. */
#define REAL_SHARE	32
#define LEAST		((unsigned long)(SZ_1M >> PAGE_SHIFT))

/* The pages of processes that ended since the last pass. */
static atomic_long_t ended = ATOMIC_LONG_INIT(0);
static bool wanted;
/* No process holds a page of the kernel's memory: the host saw to that before it asked for the pass. */
static bool alone;
/* A pass told of blocks that a process may have held then. Only the passes use it, one at a time. */
static bool told_held;

/* What /proc/hosted_small says. */
static atomic_long_t asked_by_ends = ATOMIC_LONG_INIT(0);
static atomic_long_t asked_by_rest = ATOMIC_LONG_INIT(0);
static atomic_long_t asked_by_host = ATOMIC_LONG_INIT(0);
static atomic_long_t asked_by_shortage = ATOMIC_LONG_INIT(0);
/* The shortages with too little to give back for a pass. */
static atomic_long_t shortages_left = ATOMIC_LONG_INIT(0);
static struct {
	unsigned long passes, blocks, pages, refused, looked, last_us, longest_us, closed, close_us;
} done;

static void ask(atomic_long_t *by)
{
	atomic_long_inc(by);
	WRITE_ONCE(wanted, true);
	hosted_report_round();
}

/* `mm` is about to let go of its pages. */
void hosted_small_ending(struct mm_struct *mm)
{
	mm->context.had = get_mm_counter(mm, MM_ANONPAGES);
}

/* `mm` is gone, and its pages are free. */
void hosted_small_ended(struct mm_struct *mm)
{
	unsigned long all = global_node_page_state(NR_ANON_MAPPED);
	unsigned long had = mm->context.had;

	if (!had)
		return;
	mm->context.had = 0;
	had = atomic_long_add_return(had, &ended);
	/* What ended is not in `all` any more. */
	if (had >= max((all + had) / REAL_SHARE, LEAST) && !READ_ONCE(wanted))
		ask(&asked_by_ends);
}

/* Nobody looks at the guest any more (let_go.c). With the wake lock of then it makes one pass. */
void hosted_small_let_go(void)
{
	WRITE_ONCE(alone, true);
	ask(&asked_by_host);
}

/* How many pages are free in blocks that a pass tells of, whether the host was told of them or not. */
static unsigned long small_free(void)
{
	unsigned int at, order = ilog2(SZ_64K >> PAGE_SHIFT);
	unsigned long pages = 0;
	struct zone *zone;

	for_each_populated_zone(zone)
		for (at = 0; at < order; at++)
			pages += READ_ONCE(zone->free_area[at].nr_free) << at;
	return pages;
}

/*
 * The kernel dropped what it could, and the host waits for the memory. Larger free blocks go by themselves within
 * two seconds. What the processors keep is not counted: they take as much again at once.
 */
void hosted_small_shortage(unsigned long dropped, unsigned long worth)
{
	struct hosted_free free;

	if (dropped < worth)
		dropped += hosted_stacks_new();
	/* Those that the host was not told of are only looked for where there may be enough. */
	if (dropped < worth && dropped + small_free() >= worth) {
		hosted_free_count(&free);
		dropped += free.held - free.kept;
	}
	if (dropped < worth) {
		atomic_long_inc(&shortages_left);
		return;
	}
	ask(&asked_by_shortage);
	hosted_report_now();
}

#ifdef CONFIG_PM_WAKELOCKS
int __real_pm_wake_unlock(const char *name);
int __wrap_pm_wake_unlock(const char *name);

/*
 * A program of the guest lets go of a wake lock (--wrap in the Makefile). Android writes one as the
 * screen goes off whether it held it or not, so the answer says nothing here but for who may not.
 */
int __wrap_pm_wake_unlock(const char *name)
{
	int error = __real_pm_wake_unlock(name);

	if (error != -EPERM)
		ask(&asked_by_rest);
	return error;
}
#endif

/*
 * Takes blocks off one list that the host was not told of, up to AT_ONCE. `left` is how many are to
 * be looked at still, and 0 once the end of the list was reached.
 */
static unsigned int take(struct zone *zone, unsigned int order, int type, struct page **blocks,
			 unsigned long *left)
{
	struct list_head *list = &zone->free_area[order].free_list[type];
	unsigned long looked = 0;
	unsigned int count = 0;
	struct page *page, *next;

	spin_lock_irq(&zone->lock);
	list_for_each_entry_safe(page, next, list, buddy_list) {
		if (count == AT_ONCE || looked == LOOK_AT) {
			/* The next look starts here. What was passed over is behind it then. */
			if (!list_is_first(&page->buddy_list, list))
				list_rotate_to_front(&page->buddy_list, list);
			*left -= min(*left, looked);
			goto out;
		}
		looked++;
		if (PageReported(page))
			continue;
		/* The zone is down to its reserve: nothing more is taken from it. */
		if (!__isolate_free_page(page, order))
			break;
		blocks[count++] = page;
	}
	*left = 0;
out:
	spin_unlock_irq(&zone->lock);
	done.looked += looked;
	return count;
}

/* `told` has a bit for each block that the host took. */
static void put_back(struct zone *zone, unsigned int order, struct page **blocks,
		     unsigned int count, unsigned long told)
{
	unsigned int at;

	spin_lock_irq(&zone->lock);
	for (at = 0; at < count; at++) {
		__putback_isolated_page(blocks[at], order, get_pageblock_migratetype(blocks[at]));
		/* One that joined another is a block the host was not told of as a whole. */
		if (test_bit(at, &told) && PageBuddy(blocks[at]) && buddy_order(blocks[at]) == order)
			__SetPageReported(blocks[at]);
	}
	spin_unlock_irq(&zone->lock);
}

#ifdef CONFIG_HOSTED_TEST_MEMORY
/* The 2 MiB that the test has the host refuse to take blocks of, and how many it refused. */
static struct page *test_refused;
static unsigned long test_refusals;

unsigned long hosted_small_test_refuse(struct page *block)
{
	unsigned long before = test_refusals;

	test_refusals = 0;
	WRITE_ONCE(test_refused, block);
	return before;
}

static bool test_refuses(struct page *page)
{
	struct page *block = READ_ONCE(test_refused);

	if (!block || page < block || page >= block + (SZ_2M >> PAGE_SHIFT))
		return false;
	test_refusals++;
	return true;
}
#else
static inline bool test_refuses(struct page *page)
{
	return false;
}
#endif

/*
 * Tells the host of each block on one list. One that it refuses stays as it is until the next pass,
 * and says nothing of the others.
 */
static void tell_list(struct zone *zone, unsigned int order, int type)
{
	unsigned long left = READ_ONCE(zone->free_area[order].nr_free);
	struct page *blocks[AT_ONCE];
	struct hosted_aside free[AT_ONCE];
	unsigned int count, asks, at;
	unsigned long told, asked;

	while (left) {
		count = take(zone, order, type, blocks, &left);
		told = 0;
		for (at = 0; at < count; at++)
			hosted_used_goes(page_to_pfn(blocks[at]), order, "the pass of small blocks");
		asked = 0;
		asks = 0;
		for (at = 0; at < count; at++) {
			if (test_refuses(blocks[at]))
				continue;
			free[asks++] = (struct hosted_aside){
				.what = HOSTED_ASIDE_MEMORY_FREE,
				.at = page_to_phys(blocks[at]),
				.length = PAGE_SIZE << order,
			};
			__set_bit(at, &asked);
		}
		hosted_aside(free, asks);
		asks = 0;
		for_each_set_bit(at, &asked, count)
			if (free[asks++].result)
				__set_bit(at, &told);
		if (count)
			put_back(zone, order, blocks, count, told);
		if (told)
			hosted_room_came();
		at = hweight_long(told);
		done.blocks += at;
		done.pages += (unsigned long)at << order;
		done.refused += count - at;
		cond_resched();
	}
}

/*
 * Forgets that the host was told of the free blocks below 2^`order` pages, for the pass that follows. The
 * lock is let go after each block of pages, so nobody waits long for it.
 */
static void forget_told(unsigned int order)
{
	unsigned long end = PFN_DOWN(hosted_host->memory_size), block, pfn, pages;
	struct zone *zone;

	for (block = 0; block < end; block += pageblock_nr_pages) {
		cond_resched();
		/* Inside a larger free block, and its records may not be there. */
		if (!pfn_to_online_page(block))
			continue;
		zone = page_zone(pfn_to_page(block));
		spin_lock_irq(&zone->lock);
		/* As it is with the lock: it may have joined one meanwhile. */
		for (pfn = block; pfn_to_online_page(block) && pfn < block + pageblock_nr_pages; pfn += pages) {
			struct page *page = pfn_to_page(pfn);

			pages = 1;
			if (!PageBuddy(page))
				continue;
			pages = 1UL << buddy_order(page);
			if (buddy_order(page) < order)
				__ClearPageReported(page);
		}
		spin_unlock_irq(&zone->lock);
	}
}

/* A round of reports is over, and `order` is the smallest it told of. */
void hosted_small_give_back(unsigned int order)
{
	struct zone *zone;
	unsigned int at;
	unsigned long took;
	bool nobody_holds, again;
	ktime_t start, closing;
	int type;

	if (!READ_ONCE(wanted))
		return;
	/* Other hosts have the memory back whoever holds it. */
	nobody_holds = xchg(&alone, false) || !hosted_host->memory_ready;
	again = nobody_holds && told_held;
	told_held = !nobody_holds;
	/* Who ends from here on asks again. */
	atomic_long_set(&ended, 0);
	xchg(&wanted, false);
	start = ktime_get();
	hosted_stacks_give_back(again);
	/* What the processors keep joins the rest first. */
	drain_all_pages(NULL);
	if (again)
		forget_told(order);
	for_each_populated_zone(zone)
		for (at = 0; at < order; at++)
			for (type = 0; type < MIGRATE_TYPES; type++)
				if (!is_migrate_isolate(type))
					tell_list(zone, at, type);
	closing = ktime_get();
	done.closed += hosted_away_give_back();
	done.close_us = ktime_us_delta(ktime_get(), closing);
	took = ktime_us_delta(ktime_get(), start);
	done.passes++;
	done.last_us = took;
	done.longest_us = max(done.longest_us, took);
}

unsigned long hosted_away_closed(void)
{
	return READ_ONCE(done.closed);
}

#ifdef CONFIG_HOSTED_TEST_MEMORY
unsigned long hosted_small_passes(void)
{
	return READ_ONCE(done.passes);
}

void hosted_small_test_shortages(unsigned long *passes, unsigned long *left)
{
	*passes = atomic_long_read(&asked_by_shortage);
	*left = atomic_long_read(&shortages_left);
}

void hosted_small_test(void)
{
	WRITE_ONCE(wanted, true);
	hosted_report_round_now();
}
#endif

static int small_show(struct seq_file *out, void *unused)
{
	unsigned long records, records_ns, records_longest;

	hosted_records_emptied(&records, &records_ns, &records_longest);
	/* The host is asked once for each block. */
	seq_printf(out, "passes %lu\nasked_by_ends %lu\nasked_by_rest %lu\nasked_by_host %lu\nasked_by_shortage %lu\nshortages_left %lu\nblocks %lu\npages %lu\nlooked_at %lu\nlast_us %lu\nlongest_us %lu\nstack_pages %lu\nclosed %lu\nclose_us %lu\nmade_again %lu\nstacks_us %lu\nstack_longest_ns %lu\nrefused %lu\nrecords_under_lock %lu\nrecords_us %lu\nrecords_longest_ns %lu\n",
		   done.passes, atomic_long_read(&asked_by_ends), atomic_long_read(&asked_by_rest),
		   atomic_long_read(&asked_by_host), atomic_long_read(&asked_by_shortage),
		   atomic_long_read(&shortages_left), done.blocks, done.pages, done.looked, done.last_us, done.longest_us,
		   hosted_stacks_given(), done.closed, done.close_us, hosted_pieces_again(),
		   hosted_stacks_us(), hosted_stacks_longest_ns(), done.refused, records,
		   records_ns / NSEC_PER_USEC, records_longest);
	return 0;
}

static int __init small_start(void)
{
	return proc_create_single("hosted_small", 0444, NULL, small_show) ? 0 : -ENOMEM;
}
late_initcall(small_start);
