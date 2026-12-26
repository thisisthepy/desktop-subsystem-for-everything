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
 * ended, so while the host stays short the programs here keep what they read since. What goes is as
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
#include <linux/ktime.h>
#include <linux/mmzone.h>
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/sched/mm.h>
#include <linux/swap.h>
#include <linux/vmstat.h>
#include <linux/workqueue.h>

#include <asm/host.h>
#include <asm/report.h>
#include <asm/walks.h>

static void drop(struct work_struct *work)
{
	unsigned long unused = global_node_page_state(NR_INACTIVE_FILE);
	unsigned long dropped = 0, some;
	unsigned int noreclaim;
	u64 start = ktime_get_ns();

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
	pr_info("hosted_shortage: the host's memory is short: dropped %lu kB, of %lu kB of files not used lately, in %llu us\n",
		dropped << (PAGE_SHIFT - 10), unused << (PAGE_SHIFT - 10),
		(ktime_get_ns() - start) / NSEC_PER_USEC);
	hosted_small_shortage();
}

static DECLARE_WORK(dropping, drop);

/* From the interrupt. */
void hosted_shortage(void)
{
	queue_work(system_unbound_wq, &dropping);
	hosted_walks_let_go();
}

#ifdef CONFIG_HOSTED_TEST_MEMORY
void hosted_shortage_test_wait(void)
{
	flush_work(&dropping);
}
#endif
