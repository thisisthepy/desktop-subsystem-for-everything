// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Memory the kernel has no use for goes back to the host.
 *
 * The kernel's memory is a range of addresses that the host gives memory to as the kernel
 * touches it. The host cannot see that the kernel freed a page, so it is told, and takes the
 * memory back until the page is used again. The kernel gathers what was freed for two seconds
 * first, so a page that is soon used again does not go to the host and back. The records of the
 * pages go back with them (records.c).
 *
 * While the host is told, the free blocks are off the allocator's lists, so that nobody uses them
 * meanwhile: up to 32 blocks of 64 KiB to 32 MiB at once, which is all the free memory of a small
 * kernel down to its last reserve. An allocation that may not fail and finds no memory then waits
 * for those blocks to come back, as it would wait for memory being reclaimed, instead of the
 * kernel being out of memory with most of it free.
 *
 * What a process has in memory of its own does not come here: it goes back as the process lets go
 * of it (arch_free_page()). This is for the kernel's own memory. Telling the host of each block at
 * once would have it take memory away that the kernel is about to use again, and give and clear it
 * anew. What waiting and the smallest size leave with the host's memory behind it can be read in
 * /proc/hosted_free.
 */

#include <linux/atomic.h>
#include <linux/completion.h>
#include <linux/init.h>
#include <linux/log2.h>
#include <linux/mm.h>
#include <linux/notifier.h>
#include <linux/oom.h>
#include <linux/page_reporting.h>
#include <linux/proc_fs.h>
#include <linux/sched.h>
#include <linux/scatterlist.h>
#include <linux/seq_file.h>
#include <linux/sizes.h>
#include <linux/wait.h>
#include <linux/workqueue.h>

#include <asm/aside.h>
#include <asm/host.h>
#include <asm/own.h>
#include <asm/records.h>
#include <asm/refused.h>
#include <asm/report.h>

static int give_back(struct page_reporting_dev_info *info, struct scatterlist *list,
		     unsigned int count);

static struct page_reporting_dev_info reporting = {
	.report	= give_back,
	/* A call costs about as much for 64 KiB as for a page, and most that is freed joins up. */
	.order	= ilog2(SZ_64K >> PAGE_SHIFT),
};

/* Pages of free blocks that reporting took off the allocator's lists and has not put back. */
static atomic_long_t held = ATOMIC_LONG_INIT(0);
/* Every page it put back so far, which wakes who waits for them. */
static atomic_long_t returned = ATOMIC_LONG_INIT(0);
static DECLARE_WAIT_QUEUE_HEAD(back);
/* How often the host was told of free memory, and of how many pages since the start. */
static atomic_long_t calls = ATOMIC_LONG_INIT(0);
static atomic_long_t given = ATOMIC_LONG_INIT(0);
/* What of `returned` an allocation that found no memory was told of. Under the OOM lock. */
static long told;

#ifdef CONFIG_HOSTED_TEST_MEMORY
static DECLARE_COMPLETION(holding);
static bool hold_asked, hold_done;
static bool waited;
static DECLARE_WAIT_QUEUE_HEAD(waited_for);

/*
 * The test (report_test.c) has its first report of at least this much keep its blocks until an
 * allocation waits for them, so that the allocation needs them. One before the test began would keep
 * them for nobody, and whoever waits for that round forever. Less would not do: once the test
 * has taken every other page, the zone is below its reserve (8 MiB at 4 GiB) by what the CPUs'
 * lists of free pages took past it, some MiB, and blocks that do not make up for both cannot let
 * the allocation through, whether it waits for them or not. Reports before it go on as usual.
 */
#define HOLD_AT	SZ_64M

static void hold_first(struct scatterlist *list, unsigned int count)
{
	struct scatterlist *one;
	unsigned long length = 0;
	unsigned int at;

	if (!READ_ONCE(hold_asked) || READ_ONCE(hold_done))
		return;
	for_each_sg(list, one, count, at)
		length += one->length;
	if (length < HOLD_AT)
		return;
	WRITE_ONCE(hold_done, true);
	complete(&holding);
	wait_event(waited_for, READ_ONCE(waited));
}

static void someone_waits(void)
{
	WRITE_ONCE(waited, true);
	wake_up_all(&waited_for);
}

void hosted_report_test_begins(void)
{
	WRITE_ONCE(hold_asked, true);
}

bool hosted_report_test_holding(unsigned long timeout)
{
	return wait_for_completion_timeout(&holding, timeout);
}

long hosted_report_test_held(void)
{
	return atomic_long_read(&held);
}

bool hosted_report_test_waited(void)
{
	return READ_ONCE(waited);
}

void hosted_report_test_release(void)
{
	someone_waits();
}
#else
static void hold_first(struct scatterlist *list, unsigned int count)
{
}

static void someone_waits(void)
{
}
#endif

static int give_back(struct page_reporting_dev_info *info, struct scatterlist *list,
		     unsigned int count)
{
	struct hosted_aside free[HOSTED_ASIDES] = {};
	struct scatterlist *one;
	unsigned int at;

	BUILD_BUG_ON(PAGE_REPORTING_CAPACITY > HOSTED_ASIDES);
	hold_first(list, count);
	for_each_sg(list, one, count, at) {
		hosted_used_goes(page_to_pfn(sg_page(one)), get_order(one->length), "reporting");
		free[at].what = HOSTED_ASIDE_MEMORY_FREE;
		free[at].at = sg_phys(one);
		free[at].length = one->length;
	}
	hosted_aside(free, count);
	/* Pages the host kept, and those after them, are offered again when more are freed. */
	for_each_sg(list, one, count, at) {
		if (!free[at].result)
			break;
		hosted_records_give_back(sg_page(one), get_order(one->length));
		atomic_long_inc(&calls);
		atomic_long_add(one->length >> PAGE_SHIFT, &given);
	}
	hosted_owners_give_back(list, at);
	if (at)
		hosted_room_came();
	return at == count ? 0 : -EIO;
}

/*
 * Where the kernel's own reporting queues its rounds (schedule_delayed_work()), and so everybody here. A work that
 * runs is not begun a second time meanwhile only where both come by the same queue: system_wq is another one, though
 * it goes by the same name.
 */
#define rounds	system_percpu_wq

/* It waits two seconds for more to be freed, which is no use to who has no memory. */
bool hosted_report_now(void)
{
	/* The round itself allocates, and would wait for the one after it. */
	if (current_work() == &reporting.work.work)
		return false;
	if (!delayed_work_pending(&reporting.work))
		return false;
	mod_delayed_work(rounds, &reporting.work, 0);
	return true;
}

/*
 * Whether the task takes or puts back a free block for reporting. Reclaim and compaction that the
 * work's own allocation does take free pages as well, with PF_MEMALLOC, and give them back their
 * own way: those are not reporting's.
 */
static bool reporting_now(void)
{
	return current_work() == &reporting.work.work && !(current->flags & PF_MEMALLOC);
}

/*
 * Every block that reporting takes off the allocator's lists, and puts back, comes here first
 * (--wrap in the Makefile), so the pages it holds are counted.
 */
int __real___isolate_free_page(struct page *page, unsigned int order);
void __real___putback_isolated_page(struct page *page, unsigned int order, int mt);
int __wrap___isolate_free_page(struct page *page, unsigned int order);
void __wrap___putback_isolated_page(struct page *page, unsigned int order, int mt);

int __wrap___isolate_free_page(struct page *page, unsigned int order)
{
	int pages;

	/* Reporting has it from the allocator's lists. Others look at each page of a piece or a block of pages. */
	if (!reporting_now() && hosted_records_inside(page, order))
		return 0;
	/* The allocator goes through the records of a large block as it takes it, and so may others until it is back. */
	hosted_records_taken(page, order);
	pages = __real___isolate_free_page(page, order);
	if (pages && reporting_now()) {
		atomic_long_add(pages, &held);
	} else if (pages) {
		/* Compaction splits the block itself, to move pages into it. */
		hosted_records_commit(page_to_pfn(page), 1UL << order);
	}
	return pages;
}

void __wrap___putback_isolated_page(struct page *page, unsigned int order, int mt)
{
	bool reporting = reporting_now();

	/*
	 * Reporting puts up to 32 blocks back one after another. Nobody else waits for the lock for more than one of
	 * them. The block is on no list yet, and its page block may be of another type after.
	 */
	if (reporting && hosted_records_go_under_lock(order)) {
		struct zone *zone = page_zone(page);

		spin_unlock_irq(&zone->lock);
		spin_lock_irq(&zone->lock);
		mt = get_pageblock_migratetype(page);
	}
	__real___putback_isolated_page(page, order, mt);
	if (!reporting)
		return;
	hosted_records_put_back(page, order);
	atomic_long_sub(1L << order, &held);
	/* Whoever sees the block in `returned` sees it gone from `held` (wait_for_reported()). */
	smp_mb__after_atomic();
	atomic_long_add(1L << order, &returned);
	if (wq_has_sleeper(&back))
		wake_up_all(&back);
}

/*
 * The kernel is about to be out of memory for an allocation that may not fail. Blocks that
 * reporting holds are free memory: the allocation waits until they are back, and the allocator
 * then tries again with them, as it does after reclaim. Reporting allocates nothing while it
 * holds any, so they come back. A block put back since the allocation last looked counts as
 * well, so one that came back just before this is not missed.
 */
static int wait_for_reported(struct notifier_block *block, unsigned long event, void *freed)
{
	long start = atomic_long_read(&returned);
	long pages;

	/*
	 * Read after `returned`: a block put back in between is in `returned` already or gone from
	 * `held` already, never counted in both, so the wait is for blocks still out.
	 */
	smp_rmb();
	pages = atomic_long_read(&held);
	if (pages > 0) {
		someone_waits();
		wait_event(back, atomic_long_read(&returned) - start >= pages);
	}
	start = atomic_long_read(&returned);
	*(unsigned long *)freed += start - told;
	told = start;
	/* So is memory that only waited for the host to have some for its records. */
	*(unsigned long *)freed += hosted_records_again();
	return NOTIFY_OK;
}

static struct notifier_block reported_back = {
	.notifier_call = wait_for_reported,
};

/* A round as reporting does it, which `round` calls. NULL until there can be one. */
static work_func_t reports;

#if defined(CONFIG_HOSTED_TEST_MEMORY) || defined(CONFIG_HOSTED_TEST_PAGES_USED)
/* The rounds that are under way, and whether there ever were two at once. */
static atomic_t under_way = ATOMIC_INIT(0);
static bool two_at_once;

bool hosted_report_test_two(void)
{
	return READ_ONCE(two_at_once);
}

static void round_begins(void)
{
	if (atomic_inc_return(&under_way) == 1)
		return;
	WRITE_ONCE(two_at_once, true);
	if (IS_ENABLED(CONFIG_HOSTED_TEST_PAGES_USED))
		panic("hosted: a round of reports begins while another one is under way\n");
}

static void round_ends(void)
{
	atomic_dec(&under_way);
}
#else
static inline void round_begins(void)
{
}

static inline void round_ends(void)
{
}
#endif

/*
 * A round of reports, and what is done once its blocks are back on the allocator's lists. There is one at a time:
 * the pieces that one holds (away.c) are kept in one place for all.
 */
static void round(struct work_struct *work)
{
	round_begins();
	hosted_records_tell_again();
	reports(work);
	hosted_lists_bound();
	hosted_small_give_back(reporting.order);
	hosted_lists_give_back();
	round_ends();
	if (hosted_records_stayed())
		hosted_report_round();
	/* Also when nothing went: who waited for the round goes on. */
	hosted_room_came();
}

/* As when a large block is freed: two seconds from now, or with the round that comes already. */
void hosted_report_round(void)
{
	if (smp_load_acquire(&reports))
		queue_delayed_work(rounds, &reporting.work, 2 * HZ);
}

#if defined(CONFIG_HOSTED_TEST_MEMORY) || defined(CONFIG_HOSTED_TEST_SHORTAGE)
void hosted_report_round_now(void)
{
	mod_delayed_work(rounds, &reporting.work, 0);
	flush_delayed_work(&reporting.work);
}
#endif

void hosted_report_free(struct hosted_reported *free)
{
	struct hosted_free small;
	struct zone *zone;
	unsigned int order, kind;
	struct page *page;

	/* Of smaller blocks there may be too many to go through with the zone's lock held. */
	hosted_free_count(&small);
	*free = (struct hosted_reported){ .small = small.held, .told = small.told };
	for_each_populated_zone(zone) {
		for (order = reporting.order; order < NR_PAGE_ORDERS; order++) {
			struct free_area *area = &zone->free_area[order];

			spin_lock_irq(&zone->lock);
			for (kind = 0; kind < MIGRATE_TYPES; kind++)
				list_for_each_entry(page, &area->free_list[kind], buddy_list)
					*(PageReported(page) ? &free->told : &free->waiting) +=
						1UL << order;
			spin_unlock_irq(&zone->lock);
		}
	}
	/* Out of the lists while the host is told of them. */
	free->waiting += atomic_long_read(&held);
}

/*
 * What of the kernel's free memory the host has back, and what not. Counted when somebody reads it.
 *
 * small	free in blocks under 64 KiB, of which the host was not told yet (small.c)
 * waiting	free in larger blocks, of which it will be within two seconds
 * told		the host has it back
 * calls, given	how often the host was told of a larger block, and of how much, since the start. What
 *		of `given` is not in `told` any more was used again, or joined a block of which the
 *		host was told anew.
 */
static int free_show(struct seq_file *file, void *unused)
{
	struct hosted_reported free;

	hosted_report_free(&free);
	seq_printf(file, "small: %lu kB\nwaiting: %lu kB\ntold: %lu kB\ncalls: %ld\ngiven: %ld kB\n",
		   free.small << (PAGE_SHIFT - 10), free.waiting << (PAGE_SHIFT - 10),
		   free.told << (PAGE_SHIFT - 10), atomic_long_read(&calls),
		   atomic_long_read(&given) << (PAGE_SHIFT - 10));
	return 0;
}

static int __init reporting_start(void)
{
	int error = register_oom_notifier(&reported_back);

	if (!proc_create_single("hosted_free", 0444, NULL, free_show))
		pr_warn("hosted_report: there is no /proc/hosted_free\n");

	if (error)
		return error;
	error = page_reporting_register(&reporting);
	if (error) {
		unregister_oom_notifier(&reported_back);
		return error;
	}
	/* The first round is two seconds away. */
	smp_store_release(&reports, reporting.work.work.func);
	WRITE_ONCE(reporting.work.work.func, round);
	hosted_records_unused_told();
	return 0;
}
late_initcall(reporting_start);
