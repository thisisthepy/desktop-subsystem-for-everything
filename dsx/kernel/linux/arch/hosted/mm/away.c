// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Pieces of the kernel's memory that hold nothing are closed, though their pages are in use.
 *
 * A page that one process alone uses is in that process's own memory (own.c). Its place in the
 * kernel's memory holds nothing, but a host that sets memory aside before it is used (Windows' commit)
 * keeps that of the whole piece of 64 KiB around it, a second time beside the process's own. The same
 * goes for a piece whose free pages lie between such places: none of its free blocks is large enough
 * for reporting to tell of the piece (report.c).
 *
 * So the pass that tells the host of small free blocks (small.c) ends with this one. A piece in which
 * each page is free or a process's own is closed: the host has back all that it set aside for it. The
 * pages stay in use, as those of a piece that was never made ready are, which a new page of a process
 * is in as a rule (arch_alloc_page()). The piece is made again when a page of it is brought into the
 * kernel's memory (hosted_page_bring()) or a free one is handed out, and the host may refuse it then,
 * as it may any other piece.
 *
 * While a piece is looked at, its free pages are off the allocator's lists and each other one is held,
 * so that none of them is handed out to somebody else. The host sees to it that none is brought.
 */

#include <linux/mm.h>
#include <linux/mmzone.h>
#include <linux/page-isolation.h>
#include <linux/sched.h>

#include <asm/aside.h>
#include <asm/host.h>
#include <asm/own.h>
#include <asm/records.h>
#include <asm/report.h>

#include "../../../mm/internal.h"

#define PIECE_ORDER	(HOSTED_READY_SHIFT - PAGE_SHIFT)
#define PIECE_PAGES	(1U << PIECE_ORDER)
/* Pieces that are held at once, for one call of the host. */
#define AT_ONCE		32

struct held {
	unsigned long pfn;
	/* A bit for each page: one that is held, the first of a free block, and one the host had back. */
	unsigned long away, free, told;
	unsigned char order[PIECE_PAGES];
};

/* The pass is part of a round of reports, of which there is one at a time. */
static struct held held[AT_ONCE];
static unsigned long asked[AT_ONCE][2];

/* Whether nothing is in the piece, as far as can be seen without holding its pages. */
static bool nothing_in(unsigned long pfn)
{
	unsigned int at, order;

	/* The records of a large free block may not be there, and reporting closes its pieces. */
	if (!pfn_to_online_page(pfn))
		return false;
	for (at = 0; at < PIECE_PAGES;) {
		struct page *page = pfn_to_page(pfn + at);

		if (PageBuddy(page)) {
			order = buddy_order_unsafe(page);
			if (order >= PIECE_ORDER)
				return false;
			at += 1U << order;
		} else if (hosted_page_elsewhere(page_address(page)) &&
			   !hosted_page_lost(page_address(page))) {
			at++;
		} else {
			return false;
		}
	}
	return true;
}

/* Holds a page that is a process's own, so that it is nobody else's meanwhile. */
static bool hold(struct page *page)
{
	struct folio *folio = page_folio(page);

	if (!folio_try_get(folio))
		return false;
	if (page_folio(page) == folio && hosted_page_elsewhere(page_address(page)))
		return true;
	folio_put(folio);
	return false;
}

static void let_go(struct held *it, bool told)
{
	struct zone *zone = page_zone(pfn_to_page(it->pfn));
	unsigned long bit;

	if (it->free) {
		spin_lock_irq(&zone->lock);
		for_each_set_bit(bit, &it->free, PIECE_PAGES) {
			struct page *page = pfn_to_page(it->pfn + bit);

			__putback_isolated_page(page, it->order[bit], get_pageblock_migratetype(page));
			/* One that joined another is a block the host was not told of as a whole. */
			if ((told || test_bit(bit, &it->told)) && PageBuddy(page) &&
			    buddy_order(page) == it->order[bit])
				__SetPageReported(page);
		}
		spin_unlock_irq(&zone->lock);
	}
	for_each_set_bit(bit, &it->away, PIECE_PAGES)
		folio_put(page_folio(pfn_to_page(it->pfn + bit)));
}

/* Has the piece to itself: its free pages, and the others held. */
static bool take(struct held *it, unsigned long pfn)
{
	struct zone *zone = page_zone(pfn_to_page(pfn));
	unsigned long others = 0;
	unsigned int at, order;
	unsigned long bit;

	*it = (struct held){ .pfn = pfn };
	spin_lock_irq(&zone->lock);
	for (at = 0; at < PIECE_PAGES;) {
		struct page *page = pfn_to_page(pfn + at);

		if (!PageBuddy(page)) {
			__set_bit(at++, &others);
			continue;
		}
		order = buddy_order(page);
		if (order >= PIECE_ORDER)
			break;
		if (PageReported(page))
			__set_bit(at, &it->told);
		/* The zone may be down to its reserve: nothing more is taken from it. */
		if (!__isolate_free_page(page, order))
			break;
		__set_bit(at, &it->free);
		it->order[at] = order;
		at += 1U << order;
	}
	spin_unlock_irq(&zone->lock);
	if (at < PIECE_PAGES)
		goto not;
	for_each_set_bit(bit, &others, PIECE_PAGES) {
		if (!hold(pfn_to_page(pfn + bit)))
			goto not;
		__set_bit(bit, &it->away);
	}
	return true;
not:
	let_go(it, false);
	return false;
}

/* Has the host close the `count` pieces that are held, and lets go of them. How many went. */
static unsigned long close_held(unsigned int count)
{
	unsigned long went;
	unsigned int at;

	if (!count)
		return 0;
	for (at = 0; at < count; at++) {
		unsigned long bit;

		for_each_set_bit(bit, &held[at].free, PIECE_PAGES)
			hosted_used_goes(held[at].pfn + bit, held[at].order[bit], "the pass of whole pieces");
		asked[at][0] = held[at].pfn << PAGE_SHIFT;
		asked[at][1] = held[at].away;
	}
	went = hosted_aside_one(HOSTED_ASIDE_PIECES_AWAY, (unsigned long)&asked[0][0], count);
	for (at = 0; at < count; at++)
		let_go(&held[at], !asked[at][1]);
	return went;
}

/* Closes each piece that holds nothing, and says how many there were. */
unsigned long hosted_away_give_back(void)
{
	unsigned long pieces = hosted_host->memory_size >> HOSTED_READY_SHIFT;
	const unsigned long *ready = hosted_host->memory_ready;
	unsigned long piece, went = 0;
	unsigned int count = 0;

	/* Other hosts set nothing aside, or keep every page of a process in the kernel's memory. */
	if (!ready || !hosted_host->page_owners)
		return 0;
	for_each_set_bit(piece, ready, pieces) {
		unsigned long pfn = piece << PIECE_ORDER;

		cond_resched();
		if (!nothing_in(pfn) || !take(&held[count], pfn))
			continue;
		if (++count == AT_ONCE) {
			went += close_held(count);
			count = 0;
		}
	}
	return went + close_held(count);
}
