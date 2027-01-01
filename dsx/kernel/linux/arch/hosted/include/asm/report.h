/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_REPORT_H
#define _ASM_HOSTED_REPORT_H

#include <linux/types.h>

struct mm_struct;

/* The kernel's free memory, in pages (/proc/hosted_free says what each is). */
struct hosted_reported {
	unsigned long small;
	unsigned long waiting;
	unsigned long told;
};

void hosted_report_free(struct hosted_reported *free);

/* Has the free pages that the processors keep for themselves join the rest (mm/lists.c). */
void hosted_lists_give_back(void);
/* Keeps the processors from holding many (mm/lists.c). */
void hosted_lists_bound(void);

/* Has a round of reports follow, as when a large block was freed (mm/report.c). */
void hosted_report_round(void);

/*
 * Free pages in blocks smaller than a piece of 64 KiB (mm/census.c): how many the host was told of,
 * and how many it was not and may still have memory for. Of these, how many are in its memory: only
 * the census asks that.
 */
struct hosted_free {
	unsigned long held;
	unsigned long told;
	unsigned long in_memory;
	/* Of those held, how many the processors keep on lists of their own. */
	unsigned long kept;
};
void hosted_free_count(struct hosted_free *free);

/* Says in the log what the kernel's memory is used for, by name (mm/resident.c). */
#ifdef CONFIG_HOSTED_TEST_RESIDENT
void hosted_resident_say(void);
#else
static inline void hosted_resident_say(void)
{
}
#endif

/*
 * Gives the host the pages of sleeping threads' kernel stacks that hold nothing (mm/stacks.c), and says
 * how many it was given in all.
 */
void hosted_stacks_give_back(bool again);
unsigned long hosted_stacks_given(void);
/* How many pages of threads' kernel stacks the host has in memory now. It is asked for each thread. */
unsigned long hosted_stacks_there(void);
/* How many pages the next hosted_stacks_give_back() gives of threads that slept for the first time since. */
unsigned long hosted_stacks_new(void);
/* How long the last walk over the threads took, and the longest call to the host for one of them. */
unsigned long hosted_stacks_us(void);
unsigned long hosted_stacks_longest_ns(void);

/*
 * Closes the pieces of the kernel's memory in which each page is free or in a process's own memory
 * (mm/away.c), and says how many. And how many were closed in all.
 */
unsigned long hosted_away_give_back(void);
unsigned long hosted_away_closed(void);

/* Tells the host of the free blocks below 2^`order` pages, if that was asked for (mm/small.c). */
void hosted_small_give_back(unsigned int order);
/* Has a pass over the small blocks follow, as nobody looks at the guest (mm/small.c). */
void hosted_small_let_go(void);
/*
 * As that, at once, as the host's memory is short: the kernel dropped `dropped` pages (mm/shortage.c). Nothing
 * follows when it is less than `worth` pages with all else that a pass would give back.
 */
void hosted_small_shortage(unsigned long dropped, unsigned long worth);
/* The least that is worth taking as the host's memory is short, in pages (mm/shortage.c). */
#ifdef CONFIG_PAGE_REPORTING
unsigned long hosted_shortage_worth(void);
#else
static inline unsigned long hosted_shortage_worth(void)
{
	return ULONG_MAX;
}
#endif
#ifdef CONFIG_PAGE_REPORTING
/* An address space is about to let go of its pages, and is gone. */
void hosted_small_ending(struct mm_struct *mm);
void hosted_small_ended(struct mm_struct *mm);
#else
static inline void hosted_small_ending(struct mm_struct *mm)
{
}

static inline void hosted_small_ended(struct mm_struct *mm)
{
}
#endif
/*
 * For the test of mm/small.c: how many passes there were, a round now, and one with a pass, which are
 * over when these return.
 */
unsigned long hosted_small_passes(void);
void hosted_report_round_now(void);
void hosted_small_test(void);
/*
 * Has the host refuse every small free block in the 2 MiB at `block` from here on, or none more for
 * NULL. How many it refused since the last call.
 */
unsigned long hosted_small_test_refuse(struct page *block);

/*
 * Has the free blocks that wait to be given back go to the host now (mm/report.c). False when none
 * does. hosted_room_came() says when some went.
 */
#ifdef CONFIG_PAGE_REPORTING
bool hosted_report_now(void);
#else
static inline bool hosted_report_now(void)
{
	return false;
}
#endif

/* For the test of mm/report.c: whether there ever were two rounds of reports at once. */
bool hosted_report_test_two(void);

/* For the test of mm/shortage.c: what the host's word asked for is done when this returns. */
void hosted_shortage_test_wait(void);
/* For the same: how many shortages had a pass over the small blocks follow, and how many had none (mm/small.c). */
void hosted_small_test_shortages(unsigned long *passes, unsigned long *left);
/*
 * Looks at every page that a program has mapped, and says in the log which entry of a table names a page that its own
 * record says is not mapped there (mm/shortage_look.c, CONFIG_HOSTED_TEST_SHORTAGE). `when` is a few words for the log.
 */
void hosted_shortage_look(const char *when);
/* For the test of mm/let_go.c: whether files go too. Returns whether they did before. */
bool hosted_let_go_test_files(bool now);
/* As that, for names and inodes alone. */
bool hosted_let_go_test_names(bool now);
/* What the host's word asked for is done when this returns. */
void hosted_let_go_test_wait(void);
/* Whether the last pass is still to come. */
bool hosted_let_go_test_waits(void);
/* Has it come now, or, `is_moved`, as when the host's word came as it was due. */
void hosted_let_go_test_last(bool is_moved);

/*
 * For the test of mm/report.c, in a kernel with CONFIG_HOSTED_TEST_MEMORY: once it began, the
 * first report of 64 MiB or more keeps its blocks until an allocation waits for them, or until the test lets it
 * go.
 */
void hosted_report_test_begins(void);
bool hosted_report_test_holding(unsigned long timeout);
long hosted_report_test_held(void);
bool hosted_report_test_waited(void);
void hosted_report_test_release(void);
/* How many free pages the processors keep, and how many one refill for each brings. */
unsigned long hosted_lists_test_hold(unsigned long *refill);
void hosted_lists_test_unbound(int most);

#endif
