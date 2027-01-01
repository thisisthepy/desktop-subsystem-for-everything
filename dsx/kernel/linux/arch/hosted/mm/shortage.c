// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The host's memory is short, and the kernel drops pages of files that nobody used lately.
 *
 * The pages of files that this kernel keeps are memory of its process. The host cannot see that
 * they are only copies of what is on the disk: when its memory is short it writes them to its own
 * swap file, and reads them back when they are wanted. The kernel can drop them, which writes
 * nothing. It never needs to for itself, as it has all the room the host has, so it does when the
 * host says that its memory began to be short (HOSTED_PRESSURE_SHORT).
 *
 * That is once for each shortage: the host says it when the shortage begins and not again before it
 * ended, so while the host stays short the programs here keep what they read since. A host that is
 * about as full as that is short and is not, by turns, and says so every second or two. By then there
 * is little left that could go, and to take it costs the programs more than the host gets: each has to
 * be brought back that is used after all, and every processor lets go of the free pages that it was
 * about to use. So nothing is done for less than is worth it (hosted_shortage_worth()), for each of
 * the three things that a shortage starts by itself. What gathers meanwhile goes the next time that
 * there is enough of it, however long the host stays short. What goes is as
 * much as is on the list of pages of files that were not used again since they were read, or not for
 * long, as that list is at that moment. Linux's own reclaim takes it, in its own order: such pages
 * first, and with them their share of the inodes and names that nobody holds. Pages that programs
 * use stay for as long as there are others. Changed pages stay until the disk has them, which their
 * own writeback sees to. Memory of programs, and files that are only in memory, stay as well: this
 * kernel has no swap.
 *
 * A program that reads a page that went reads it from the disk again. None of them waits for the
 * pass itself, which is work of the kernel's own beside them.
 */

#include <linux/gfp.h>
#include <linux/init.h>
#include <linux/irqflags.h>
#include <linux/jiffies.h>
#include <linux/kstrtox.h>
#include <linux/ktime.h>
#include <linux/mmzone.h>
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/sched/mm.h>
#include <linux/string.h>
#include <linux/swap.h>
#include <linux/vmstat.h>
#include <linux/workqueue.h>

#include <asm/host.h>
#include <asm/report.h>
#include <asm/walks.h>

/* What a shortage starts: files are dropped, unused pages of walks go back, a round of reports comes at once. */
#define DROPS_FILES	1U
#define LETS_WALKS_GO	2U
#define REPORTS_NOW	4U
/* For a kernel made to be tested: files that were used lately go too, and what programs have mapped is looked at. */
#define DROPS_USED	8U
#define LOOKS		16U

#if defined(CONFIG_HOSTED_TEST_SHORTAGE) || defined(CONFIG_HOSTED_TEST_MEMORY)
static unsigned int does __ro_after_init = DROPS_FILES | LETS_WALKS_GO | REPORTS_NOW;
/* The command line said what a shortage starts: it does so each time, however little there is. */
static bool always __ro_after_init;

/*
 * `hosted_shortage_test=files,walks,round`, or fewer of them, or `none`: a kernel made to be tested does those alone.
 * `used` has all pages of files go that can, also those that programs have mapped and used lately, and `look` has
 * the tables of all programs looked at before the files go, after that and after the round (shortage_look.c).
 */
static int __init shortage_ask(char *what)
{
	unsigned int asked = 0;
	char *one;

	while ((one = strsep(&what, ","))) {
		if (!strcmp(one, "files"))
			asked |= DROPS_FILES;
		else if (!strcmp(one, "walks"))
			asked |= LETS_WALKS_GO;
		else if (!strcmp(one, "round"))
			asked |= REPORTS_NOW;
		else if (!strcmp(one, "used"))
			asked |= DROPS_FILES | DROPS_USED;
		else if (!strcmp(one, "look"))
			asked |= LOOKS;
		else if (strcmp(one, "none"))
			return 0;
	}
	does = asked;
	always = true;
	return 1;
}
__setup("hosted_shortage_test=", shortage_ask);
#else
static const unsigned int does = DROPS_FILES | LETS_WALKS_GO | REPORTS_NOW;
static const bool always;
#endif

/*
 * The least that is worth taking for the host, in pages: a 4096th of the memory there is, 8 MiB of 32 GiB. Less
 * than that changes little for the host.
 */
unsigned long hosted_shortage_worth(void)
{
	if (always)
		return 0;
	return max(PFN_DOWN(hosted_host->memory_size) / 4096, (unsigned long)SZ_1M >> PAGE_SHIFT);
}

static inline bool looks(void)
{
	return IS_ENABLED(CONFIG_HOSTED_TEST_SHORTAGE) && (does & LOOKS);
}

static void drop(struct work_struct *work)
{
	unsigned long worth = hosted_shortage_worth(), unused, dropped = 0, some;
	unsigned int noreclaim;
	u64 start;

	if (looks())
		hosted_shortage_look("before files go");
	unused = does & DROPS_FILES ? global_node_page_state(NR_INACTIVE_FILE) : 0;
	if (does & DROPS_USED)
		unused += global_node_page_state(NR_ACTIVE_FILE);
	if (unused < worth)
		unused = 0;
	start = ktime_get_ns();
	while (dropped < unused) {
		noreclaim = memalloc_noreclaim_save();
		some = try_to_free_pages(node_zonelist(numa_node_id(), GFP_KERNEL), 0, GFP_KERNEL,
					 NULL);
		memalloc_noreclaim_restore(noreclaim);
		if (!some)
			break;
		dropped += some;
		cond_resched();
	}
	if (unused)
		pr_info("hosted_shortage: the host's memory is short: dropped %lu kB, of %lu kB of files not used lately, in %llu us\n",
			dropped << (PAGE_SHIFT - 10), unused << (PAGE_SHIFT - 10),
			(ktime_get_ns() - start) / NSEC_PER_USEC);
	if (looks())
		hosted_shortage_look("after files went");
	if (does & REPORTS_NOW)
		hosted_small_shortage(dropped, worth);
	if (looks() && (does & REPORTS_NOW)) {
		hosted_report_round_now();
		hosted_shortage_look("after the round");
	}
}

static DECLARE_WORK(dropping, drop);

/* From the interrupt. */
void hosted_shortage(void)
{
	queue_work(system_unbound_wq, &dropping);
	if (does & LETS_WALKS_GO)
		hosted_walks_shortage();
}

#ifdef CONFIG_HOSTED_TEST_SHORTAGE
/*
 * `hosted_shortage_again=5000`: the kernel is told every so many milliseconds that the host's memory is short,
 * whatever the host has. It fills none of the host's memory, and the host does nothing of its own then.
 */
static unsigned int again __initdata;

static int __init again_ask(char *how_often)
{
	return !kstrtouint(how_often, 10, &again);
}
__setup("hosted_shortage_again=", again_ask);

static void tell(struct work_struct *work);
static DECLARE_DELAYED_WORK(telling, tell);
static unsigned long between __ro_after_init;

static void tell(struct work_struct *work)
{
	/* As from the interrupt. */
	local_irq_disable();
	hosted_shortage();
	local_irq_enable();
	queue_delayed_work(system_unbound_wq, &telling, between);
}

static int __init again_start(void)
{
	between = msecs_to_jiffies(again);
	if (between)
		queue_delayed_work(system_unbound_wq, &telling, between);
	return 0;
}
late_initcall(again_start);
#endif

#ifdef CONFIG_HOSTED_TEST_MEMORY
void hosted_shortage_test_wait(void)
{
	flush_work(&dropping);
}
#endif
