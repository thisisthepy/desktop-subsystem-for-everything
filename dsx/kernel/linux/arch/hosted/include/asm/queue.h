/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_QUEUE_H
#define _ASM_HOSTED_QUEUE_H

/*
 * The queue of what a program's process is to change in its memory (mm->context.queue), as the kernel's
 * code writes it in the program's compartment (mm/queue.c). What it is and how it is written is in
 * asm/change_queue.h.
 */

#include <linux/types.h>

#include <asm/change_queue.h>

struct mm_struct;

#if defined(CONFIG_HOSTED_DOOR) && defined(CONFIG_HOSTED_LOCK_WAIT)
/*
 * In the compartment of `mm`: has its process get the first of the `pages` pages from `at` of the
 * kernel's memory at `guest`, new ones or its own there already, and returns how many. The host is to be told of the others. None anywhere
 * else. With mm->context.lock held.
 */
unsigned long hosted_queue_own(struct mm_struct *mm, unsigned long guest, unsigned long pages,
			       unsigned long at, unsigned int access);
/*
 * In the compartment of `mm`: has its process write nothing in the `pages` pages from `guest` any more.
 * False when the host is to be told. With mm->context.lock held.
 */
bool hosted_queue_read_only(struct mm_struct *mm, unsigned long guest, unsigned long pages);
/*
 * In the compartment of `mm`: has its process have nothing in the `pages` pages from `guest` any more, for a
 * call that takes files away there alone (door.files_from). False when the host is to be told: it knows
 * where a program has the memory of a device, which is not taken so.
 */
bool hosted_queue_unmap(struct mm_struct *mm, unsigned long guest, unsigned long pages);
/* In the compartment of `mm`: whether its process has changes to apply that were queued so far. */
bool hosted_queue_waits(struct mm_struct *mm);
#else
static inline unsigned long hosted_queue_own(struct mm_struct *mm, unsigned long guest,
					     unsigned long pages, unsigned long at,
					     unsigned int access)
{
	return 0;
}
static inline bool hosted_queue_read_only(struct mm_struct *mm, unsigned long guest,
					  unsigned long pages)
{
	return false;
}
static inline bool hosted_queue_unmap(struct mm_struct *mm, unsigned long guest, unsigned long pages)
{
	return false;
}
static inline bool hosted_queue_waits(struct mm_struct *mm)
{
	return false;
}
#endif

#endif
