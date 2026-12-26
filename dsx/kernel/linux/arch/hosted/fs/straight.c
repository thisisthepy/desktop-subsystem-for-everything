// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Large reads of the host's files straight into a program's memory.
 *
 * What a program has for itself is in the memory of its own process of the host, which a read reaches with a copy
 * from the kernel's (mm/own.c). To take hold of such a page brings it into the kernel's memory and back again, so
 * there it would be two copies in place of one. But memory that a program lent a driver, or that io_uring
 * keeps, is in the kernel's memory already and stays there. The host reads the file into that itself.
 */

#include <linux/err.h>
#include <linux/kernel.h>
#include <linux/mm.h>
#include <linux/mmap_lock.h>
#include <linux/pagewalk.h>
#include <linux/sched.h>
#include <linux/slab.h>
#include <linux/uio.h>

#include <asm/host.h>
#include <asm/own.h>

#include "straight.h"

/* As small as the parts may be on the whole: a call of the host for each would cost more than the copy it saves. */
#define PART_LEAST	SZ_16K

/* Whether the page of the calling program at `address` is held by somebody, in the kernel's memory. */
static bool is_kept(unsigned long address)
{
	struct mm_struct *mm = current->mm;
	struct vm_area_struct *vma;
	struct folio_walk walk;
	struct folio *folio;
	bool kept = false;

	if (!mm || mmap_read_lock_killable(mm))
		return false;
	vma = vma_lookup(mm, untagged_addr(address));
	folio = vma ? folio_walk_start(&walk, vma, untagged_addr(address) & PAGE_MASK, 0) : NULL;
	if (folio) {
		kept = folio_maybe_dma_pinned(folio) &&
		       walk.page && !hosted_page_elsewhere(page_address(walk.page));
		folio_walk_end(&walk, vma);
	}
	mmap_read_unlock(mm);
	return kept;
}

/*
 * Whether the page is a file's: one of the host's files, which are behind the kernel's memory, or of hosted_data.
 * Who cuts such a file waits for whoever holds its page, and has what the read here waits for.
 */
static bool is_of_a_file(struct page *page)
{
	return page_to_phys(page) >= hosted_host->memory_size || hosted_data_page(page_address(page));
}

/* Puts the bytes of the `pages`, `length` from `offset` in the first, together where they lie side by side. */
static unsigned int gather(struct page **pages, size_t offset, size_t length, struct hosted_part *parts)
{
	unsigned int count = 0;

	for (; length; pages++, offset = 0) {
		size_t some = min_t(size_t, length, PAGE_SIZE - offset);
		void *at;

		hosted_page_here(page_address(*pages));
		at = page_address(*pages) + offset;
		if (count && parts[count - 1].at + parts[count - 1].length == at) {
			parts[count - 1].length += some;
		} else {
			parts[count].at = at;
			parts[count++].length = some;
		}
		length -= some;
	}
	return count;
}

ssize_t straight_read(struct iov_iter *to, loff_t pos, loff_t left, straight_fn *read, void *of)
{
	size_t length = min_t(size_t, iov_iter_count(to), clamp_t(loff_t, left, 0, STRAIGHT_MOST)), offset;
	struct hosted_part *parts = NULL;
	struct page **pages = NULL;
	unsigned int count, held, at;
	bool whole, fits;
	ssize_t got;
	long came = 0;

	if (length < STRAIGHT_LEAST || !user_backed_iter(to) ||
	    !is_kept((unsigned long)iter_iov_addr(to)))
		return 0;
	got = iov_iter_extract_pages(to, &pages, length, DIV_ROUND_UP(length, PAGE_SIZE) + 1, 0, &offset);
	if (got <= 0) {
		kvfree(pages);
		return 0;
	}
	held = DIV_ROUND_UP(offset + got, PAGE_SIZE);
	/* The page that the file or the read ends in goes the other way: past the cache there are only whole ones. */
	whole = !offset && PAGE_ALIGNED(pos);
	length = whole ? round_down(got, PAGE_SIZE) : got;
	/* Many small places of the program's are filled in the other way too. */
	fits = length >= STRAIGHT_LEAST - PAGE_SIZE;
	for (at = 0; at < held; at++)
		fits &= !is_of_a_file(pages[at]);
	if (fits)
		parts = kvmalloc_array(held, sizeof(*parts), GFP_KERNEL);
	if (parts) {
		count = gather(pages, offset, length, parts);
		if ((size_t)count * PART_LEAST <= length)
			came = read(of, pos, parts, count, length, whole);
	}
	unpin_user_pages_dirty_lock(pages, held, came > 0);
	kvfree(parts);
	kvfree(pages);
	/* What went wrong is said by the read that is done in its place. */
	came = clamp_t(long, came, 0, length);
	iov_iter_revert(to, got - came);
	return came;
}
