/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_WALKS_H
#define _ASM_HOSTED_WALKS_H

/*
 * New memory that a program writes from one end to the other (mm/walks.c). The kernel brings the pages
 * after the one it touched with it, the more the longer it goes on, and takes back those it never used.
 */

#include <linux/log2.h>
#include <linux/sizes.h>
#include <linux/types.h>

#include <asm/page.h>

struct hosted_run;
struct mm_struct;
struct vm_area_struct;

/*
 * A new page of a walk may bring as many bytes with it as a quarter of what the program wrote there
 * without a gap, in one of these steps. So of a whole walk no more than that is there and not used, and
 * no more than the largest step. The first ones are a few pages: most programs take their memory in parts of
 * some 100 KiB, which are over before a step of 64 KiB would come.
 */
#define HOSTED_WALK_SHARE	4

static inline unsigned long hosted_walk_step(unsigned long walked)
{
	unsigned long most = walked / HOSTED_WALK_SHARE;

	if (most >= SZ_2M)
		return SZ_2M;
	if (most >= SZ_256K)
		return SZ_256K;
	if (most >= SZ_64K)
		return SZ_64K;
	return most >= 2 * PAGE_SIZE ? rounddown_pow_of_two(most) : 0;
}

/*
 * How many walks of a process are known at once: those that began not long ago, and those that bring as much at a
 * time as the host has in one part (64 KiB) or more.
 */
#define HOSTED_WALKS_YOUNG	8
#define HOSTED_WALKS_GROWN	8

struct hosted_walk {
	/* The address that goes on with it, 0 for no walk, and how many bytes before that are its. */
	unsigned long next, walked;
	/* From here to `next` pages came that nobody touched yet, as far as is known. */
	unsigned long unused;
	/*
	 * What was between `next` and here went back where it held nothing, or 0. The program may have come past `next`
	 * by then: it touches pages that are there without a word to the kernel.
	 */
	unsigned long went;
	/* It went on since a place for another was last looked for here. */
	bool lately;
};

#ifndef CONFIG_HOSTED_WASM
/*
 * A thread is about to get the new page at `address` of `vma`, which it writes to. True when the pages
 * after it are to come with it: `run` says how many, and is the task's until hosted_walk_over(). With the
 * lock of the address space.
 */
bool hosted_walk_begins(struct vm_area_struct *vma, unsigned long address, struct hosted_run *run);
/* The page at `address` came: brings the others. With the same lock. */
void hosted_walk_goes_on(struct vm_area_struct *vma, unsigned long address, struct hosted_run *run);
/*
 * The same where the lock was let go of meanwhile and is held again: something else may be there by now, and
 * then no others come.
 */
void hosted_walk_goes_on_again(struct mm_struct *mm, unsigned long address, struct hosted_run *run);
/*
 * Ends the run, however it went. With `held` the caller has the lock of the address space, and else the run
 * may take it.
 */
void hosted_walk_over(struct mm_struct *mm, struct hosted_run *run, bool held);
/*
 * The kernel brought the new pages from `from` to `to` because it writes there for a call, as a read of a
 * file does. That is a step of a walk as well, and may bring the pages behind them.
 */
void hosted_walk_wrote(struct mm_struct *mm, unsigned long from, unsigned long to);

/*
 * A program touched the file that `vma` maps, and the kernel put what it has there from `from` to `to` in the
 * program's tables. How many bytes behind `to` are to come as well: 0 where the program does not read the
 * file from one end to the other, or has not for long. With the lock of the address space.
 */
unsigned long hosted_walk_reads(struct vm_area_struct *vma, unsigned long from, unsigned long to);
/* They came, from `to` to `end`: the next touch behind them goes on with it. */
void hosted_walk_read(struct mm_struct *mm, unsigned long to, unsigned long end);

/*
 * The process of `mm` has nothing of what was there from `start` to `end` any more, as after munmap() or
 * MADV_DONTNEED. What comes at these addresses next is other memory, and goes on with nothing. Called before
 * the addresses can be anything else, maybe with the lock of a table.
 */
void hosted_walks_gone(struct mm_struct *mm, unsigned long start, unsigned long end);

/* The process is not in front any more: what it did not use of its walks goes, a moment later. */
void hosted_walks_rest(struct mm_struct *mm);
/* The same for every process, as nobody looks at the guest. */
void hosted_walks_let_go(void);
/* As that, as the host's memory is short, if they have as much of it as is worth taking (mm/shortage.c). */
void hosted_walks_shortage(void);
/* What the walks brought, and what of it nobody used, in the log. */
void hosted_walks_say(void);
/* The address space is over. */
void hosted_walks_end(struct mm_struct *mm);
#else
static inline bool hosted_walk_begins(struct vm_area_struct *vma, unsigned long address,
				      struct hosted_run *run)
{
	return false;
}
static inline void hosted_walk_goes_on(struct vm_area_struct *vma, unsigned long address,
				       struct hosted_run *run) { }
static inline void hosted_walk_goes_on_again(struct mm_struct *mm, unsigned long address,
					     struct hosted_run *run) { }
static inline void hosted_walk_over(struct mm_struct *mm, struct hosted_run *run, bool held) { }
static inline void hosted_walk_wrote(struct mm_struct *mm, unsigned long from, unsigned long to) { }
static inline unsigned long hosted_walk_reads(struct vm_area_struct *vma, unsigned long from,
					      unsigned long to)
{
	return 0;
}
static inline void hosted_walk_read(struct mm_struct *mm, unsigned long to, unsigned long end) { }
static inline void hosted_walks_gone(struct mm_struct *mm, unsigned long start, unsigned long end) { }
static inline void hosted_walks_rest(struct mm_struct *mm) { }
static inline void hosted_walks_let_go(void) { }
static inline void hosted_walks_shortage(void) { }
static inline void hosted_walks_say(void) { }
static inline void hosted_walks_end(struct mm_struct *mm) { }
#endif

#endif
