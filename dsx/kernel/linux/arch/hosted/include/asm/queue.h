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
 * False when the host is to be told. `holds` says whether that is so for every thread of it already, or is
 * waited for. With mm->context.lock held.
 *
 * With `files` there may be pages of a file of the host's among them. The process has such a page anew then, from a
 * mapping of the file that nobody writes to, and changes its entry for that: so the kernel's code changes none.
 */
bool hosted_queue_read_only(struct mm_struct *mm, unsigned long guest, unsigned long pages, bool files,
			    bool *holds);
/*
 * In the compartment of `mm`: has its process have nothing in the `pages` pages from `guest` any more, for a
 * call that takes them away there (door.takes_from). False when the host is to be told: it knows
 * where a program has the memory of a device, which is not taken so.
 */
bool hosted_queue_unmap(struct mm_struct *mm, unsigned long guest, unsigned long pages);
/*
 * In the compartment of `mm`: has its process give the host back its own `pages` pages from `at` of the kernel's
 * memory, which are in the program's tables no more and which the caller has to itself. False when the host is
 * to be told.
 */
bool hosted_queue_drop(struct mm_struct *mm, unsigned long at, unsigned long pages);
/* In the compartment of `mm`: whether its process has changes to apply that were queued so far. */
bool hosted_queue_waits(struct mm_struct *mm);
/*
 * In the compartment of `mm`: copies the page that the program has at `from` to the place in its process's memory of
 * the new page at `at` of the kernel's, which is of the piece that the process was told of. As hosted_direct_fill().
 */
bool hosted_queue_fill(struct mm_struct *mm, unsigned long at, unsigned long from, bool *begun);
/*
 * In the compartment of `mm`: has its process do that in its turn among the changes, with its own page at `from` of
 * the kernel's memory. False when there is no room for that.
 */
bool hosted_queue_copy(struct mm_struct *mm, unsigned long at, unsigned long from);
#else
static inline unsigned long hosted_queue_own(struct mm_struct *mm, unsigned long guest,
					     unsigned long pages, unsigned long at,
					     unsigned int access)
{
	return 0;
}
static inline bool hosted_queue_read_only(struct mm_struct *mm, unsigned long guest,
					  unsigned long pages, bool files, bool *holds)
{
	return false;
}
static inline bool hosted_queue_unmap(struct mm_struct *mm, unsigned long guest, unsigned long pages)
{
	return false;
}
static inline bool hosted_queue_drop(struct mm_struct *mm, unsigned long at, unsigned long pages)
{
	return false;
}
static inline bool hosted_queue_waits(struct mm_struct *mm)
{
	return false;
}
#endif

#endif
