// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What the kernel's code in a program's compartment has the program's process change in its memory,
 * without leaving the compartment (asm/change_queue.h): new pages that the process has for itself, what may
 * be done with those it has, and that pages are not written any more. Everything else goes through the host.
 */

#include <linux/compiler.h>
#include <linux/irqflags.h>
#include <linux/mm_types.h>
#include <linux/sched.h>
#include <linux/spinlock.h>

#include <asm/barrier.h>
#include <asm/host.h>
#include <asm/inside.h>
#include <asm/own.h>
#include <asm/page.h>
#include <asm/processor.h>
#include <asm/queue.h>
#include <asm/spent.h>

#ifdef CONFIG_HOSTED_LOCK_WAIT

#define HOSTED_QUEUE_CODE
#include <asm/change_queue.h>

unsigned long hosted_queue_own(struct mm_struct *mm, unsigned long guest, unsigned long pages,
			       unsigned long at, unsigned int access)
{
	struct hosted_queue *queue = (struct hosted_queue *)mm->context.queue;
	struct hosted_door *door = &current->thread.door;
	/* The host counts from 0, and the kernel's numbers for the same spaces are one higher. */
	unsigned long space = mm->context.space - 1;
	unsigned long flags, done;

	if (!hosted_is_inside() || mm != current->mm)
		return 0;
	/* These bring what is touched below as well. With the lock it would not come (asm/door.h). */
	if (!READ_ONCE(queue->open) || !hosted_page_may_go(at, space, guest)) {
		hosted_spent_queued(queue, space, guest, pages, at, 0);
		return 0;
	}
	local_irq_save(flags);
	WRITE_ONCE(door->turn, 1);
	done = hosted_queue_new(queue, space, guest, pages, at, access);
	WRITE_ONCE(door->turn, 0);
	local_irq_restore(flags);
	hosted_spent_queued(queue, space, guest, pages, at, done);
	/* It could not be told of them as the thread left with the lock (hosted_pages_behind()). */
	if (!hosted_is_inside())
		hosted_pages_behind();
	return done;
}

bool hosted_queue_read_only(struct mm_struct *mm, unsigned long guest, unsigned long pages)
{
	struct hosted_queue *queue = (struct hosted_queue *)mm->context.queue;
	struct hosted_door *door = &current->thread.door;
	unsigned long flags;
	bool done;

	/* As above, the look brings the queue. */
	if (!hosted_is_inside() || mm != current->mm || !READ_ONCE(queue->open))
		return false;
	local_irq_save(flags);
	WRITE_ONCE(door->turn, 1);
	done = hosted_queue_no_writes(queue, guest, pages);
	WRITE_ONCE(door->turn, 0);
	local_irq_restore(flags);
	return done;
}

bool hosted_queue_unmap(struct mm_struct *mm, unsigned long guest, unsigned long pages)
{
	struct hosted_queue *queue = (struct hosted_queue *)mm->context.queue;
	struct hosted_door *door = &current->thread.door;
	unsigned long flags;
	bool done;

	if (!hosted_is_inside() || mm != current->mm || guest < door->files_from ||
	    guest + (pages << PAGE_SHIFT) > door->files_to || !READ_ONCE(queue->open))
		return false;
	local_irq_save(flags);
	WRITE_ONCE(door->turn, 1);
	done = hosted_queue_nothing(queue, guest, pages);
	WRITE_ONCE(door->turn, 0);
	local_irq_restore(flags);
	return done;
}

bool hosted_queue_waits(struct mm_struct *mm)
{
	const struct hosted_queue *queue = (const struct hosted_queue *)mm->context.queue;

	return hosted_is_inside() && hosted_queue_behind(queue);
}

#endif
