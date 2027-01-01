// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr4_a_page_that_was_written_is_not_taken_for_an_empty_one
 *
 * The host keeps for each page whether the kernel's memory holds nothing there (asm/host.h). A page
 * that is taken for a process alone keeps that. One that the kernel takes for something else says only
 * that it held nothing until then, and nothing at all once it is taken again: somebody may have written
 * there in between.
 *
 * nfr1_the_rest_of_a_piece_of_new_pages_goes_back_with_the_room_for_it
 *
 * What nobody took of a process's piece of new pages goes back to the allocator (hosted_room_ends()). Where the
 * process was told of the piece it has room for each of those pages, and the host is to take that back.
 *
 * nfr4_a_piece_that_a_process_has_again_is_one_that_it_is_told_of_anew
 *
 * What the kernel knows of a process's room in a piece is forgotten as the process takes that very piece once
 * more (hosted_room_anew()), and stays as it takes another one.
 *
 * And new pages for memory that processes share, many at once: they are zeros, and take no memory before they
 * are touched on a host that can have that (empties_for_all).
 */

#include <linux/gfp.h>
#include <linux/init.h>
#include <linux/list.h>
#include <linux/mm.h>
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/sched/mm.h>
#include <linux/slab.h>
#include <linux/string.h>

#include <asm/host.h>
#include <asm/own.h>
#include <asm/processor.h>

#define MARKS	(HOSTED_PAGE_EMPTY | HOSTED_PAGE_UNWRITTEN)
/* The page that was freed last is among the next few that are taken. */
#define TRIES	512

/* Takes the page `wanted` from the allocator again, for a process alone if `left`. */
static bool take(struct page *wanted, bool left)
{
	struct page *page, *next;
	LIST_HEAD(others);
	bool found = false;
	int at;

	for (at = 0; at < TRIES && !found; at++) {
		current->thread.leaves_page = left;
		page = alloc_page(GFP_HIGHUSER_MOVABLE);
		current->thread.leaves_page = false;
		if (!page)
			break;
		found = page == wanted;
		if (!found)
			list_add(&page->lru, &others);
	}
	list_for_each_entry_safe(page, next, &others, lru)
		__free_page(page);
	return found;
}

static const char *marks(void)
{
	struct page *page = alloc_page(GFP_HIGHUSER_MOVABLE);
	unsigned long at = page ? page_to_pfn(page) << PAGE_SHIFT : 0;
	struct hosted_owner *owner;

	if (!page || !hosted_host->page_owners_ready(at))
		return "no page, or no entry for it";
	owner = &hosted_host->page_owners[at >> PAGE_SHIFT];
	WRITE_ONCE(owner->guest, HOSTED_PAGE_EMPTY);
	__free_page(page);
	if (!take(page, true))
		return "the page did not come again";
	if ((READ_ONCE(owner->guest) & MARKS) != HOSTED_PAGE_EMPTY)
		return "a page for a process alone is let go of although it holds nothing";
	__free_page(page);
	if (!take(page, false))
		return "the page did not come a second time";
	if ((READ_ONCE(owner->guest) & MARKS) != HOSTED_PAGE_UNWRITTEN)
		return "the kernel's own page is taken for one that nobody writes";
	__free_page(page);
	if (!take(page, true))
		return "the page did not come a third time";
	if (READ_ONCE(owner->guest) & HOSTED_PAGE_EMPTY)
		return "a page that the kernel had is taken for one that holds nothing";
	__free_page(page);
	if (!take(page, false))
		return "the page did not come a fourth time";
	if (READ_ONCE(owner->guest) & MARKS)
		return "a page is taken for one that nobody wrote since the time before the last";
	__free_page(page);
	return NULL;
}

#if defined(CONFIG_HOSTED_DOOR) && defined(CONFIG_HOSTED_LOCK_WAIT) && defined(CONFIG_HOSTED_X86_64)
#define PIECE	16UL
#define TAKEN	3UL

static const struct hosted_host *real;
static struct hosted_host watching;
/* The piece's first byte, whose pages are said to be `had`'s, and those of them that the host took back. */
static unsigned long piece, had, taken_back;

static void watch_drop(unsigned long at, unsigned long pages)
{
	const struct hosted_owner *owner = &real->page_owners[at >> PAGE_SHIFT];

	if (READ_ONCE(piece) && at >= piece && at < piece + PIECE * PAGE_SIZE && pages == 1 &&
	    READ_ONCE(owner->space) == had)
		set_bit((at - piece) >> PAGE_SHIFT, &taken_back);
	real->page_drop(at, pages);
}

/* As if `mm` had taken the first pages of a piece. With `told` its process has room for all of it. */
static const char *__init room_goes(struct mm_struct *mm, bool told)
{
	struct page *pages = alloc_pages(GFP_HIGHUSER_MOVABLE, ilog2(PIECE));
	unsigned long at, wants = told ? GENMASK(PIECE - 1, TAKEN) : 0;

	if (!pages)
		return "no piece of memory";
	split_page(pages, ilog2(PIECE));
	mm->context.room = page_to_pfn(pages);
	mm->context.room_left = PIECE - TAKEN;
	mm->context.room_at = told ? page_to_pfn(pages) << PAGE_SHIFT : 0;
	had = mm->context.space - 1;
	taken_back = 0;
	WRITE_ONCE(piece, page_to_pfn(pages) << PAGE_SHIFT);
	hosted_room_ends(mm, false);
	/* Once more, there is nothing left of it. */
	hosted_room_ends(mm, false);
	WRITE_ONCE(piece, 0);
	for (at = 0; at < TAKEN; at++)
		__free_page(pages + at);
	if (mm->context.room_left)
		return "a piece that went is still there";
	if (READ_ONCE(taken_back) != wants)
		return told ? "a process keeps room for pages that are nobody's" :
			      "the host is asked for room that no process has";
	return NULL;
}

static const char *__init room_again(struct mm_struct *mm)
{
	const unsigned long first = 5 * PIECE, at = (first + TAKEN) << PAGE_SHIFT;

	mm->context.room_at = at;
	mm->context.room_entry = at | 1;
	hosted_room_anew(mm, first - PIECE);
	hosted_room_anew(mm, first + PIECE);
	if (mm->context.room_at != at || mm->context.room_entry != (at | 1))
		return "a process is taken for one without room as it has another piece";
	hosted_room_anew(mm, first);
	if (mm->context.room_at || mm->context.room_entry)
		return "a process is taken for one with room in a piece that it gave back";
	return NULL;
}

static const char *__init rooms(void)
{
	struct mm_struct *mm = mm_alloc();
	const char *wrong;

	if (!mm || !mm->context.space) {
		if (mm)
			mmput(mm);
		return "no address space";
	}
	real = hosted_host;
	watching = *real;
	watching.page_drop = watch_drop;
	WRITE_ONCE(hosted_host, &watching);
	wrong = room_goes(mm, true) ?: room_goes(mm, false) ?: room_again(mm);
	WRITE_ONCE(hosted_host, real);
	mmput(mm);
	return wrong;
}
#else
static const char *__init rooms(void)
{
	return NULL;
}
#endif

static void let_go(struct hosted_run *run)
{
	while (run->left) {
		run->left--;
		__free_page(run->pages++);
	}
}

static const char *shared(void)
{
	const unsigned long most = HOSTED_RUN_BYTES >> PAGE_SHIFT;
	struct hosted_run run = {};
	const char *wrong = NULL;
	unsigned long at;
	u8 *held;

	held = kmalloc(most, GFP_KERNEL);
	if (!held)
		return "no room for what the host holds";
	/* What was there before is not zeros. */
	if (!hosted_run_takes_shared(&run, most)) {
		wrong = "no pages that lie together";
		goto out;
	}
	memset(page_address(run.pages), 0xa5, run.left << PAGE_SHIFT);
	let_go(&run);
	if (!hosted_run_takes_shared(&run, most)) {
		wrong = "no pages that lie together a second time";
		goto out;
	}
	if (hosted_host->empties_for_all) {
		hosted_host->memory_held(__pa(page_address(run.pages)), run.left, held);
		for (at = 0; at < run.left; at++)
			if (held[at])
				wrong = "pages that nobody touched take memory";
	}
	if (memchr_inv(page_address(run.pages), 0, run.left << PAGE_SHIFT))
		wrong = "new pages to share are not zeros";
	let_go(&run);
out:
	kfree(held);
	return wrong;
}

static int __init own_test(void)
{
	const char *wrong;

	/* The page that was freed is on this processor's list. */
	migrate_disable();
	wrong = hosted_host->page_owners ? marks() : NULL;
	migrate_enable();
	pr_info("hosted_marks: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "a page that was written is not taken for an empty one");
	wrong = hosted_host->page_owners ? rooms() : NULL;
	pr_info("hosted_room: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "what is left of a piece of new pages goes back, with the room for it");
	wrong = shared();
	pr_info("hosted_shares: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "new pages to share are zeros, and take no memory where the host can have that");
	return 0;
}
late_initcall_sync(own_test);
