// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr1_what_was_shown_of_a_file_goes_as_nobody_looks_and_comes_back_the_same
 *
 * A page of a disk is read as a file system reads it that uses the host's own cache. The kernel's processor has
 * the page while the host says that nobody looks at the guest: it stays where it is. The next time nobody has it,
 * and what shows it goes, with the records of the pages around it. Then it is read again, and it holds what it
 * did, with a record that is as new. The disk is the one named "rest", of 20 pieces of 64 KiB or more.
 */

#include <linux/blkdev.h>
#include <linux/dax.h>
#include <linux/err.h>
#include <linux/file.h>
#include <linux/init.h>
#include <linux/mm.h>
#include <linux/printk.h>
#include <linux/slab.h>
#include <linux/string.h>

#include <asm/host.h>

#include "places.h"

/* So many pieces that their records are not all in the page of the first ones, which stays. */
#define MANY		20
#define LAST		((MANY - 1) * PIECE_PAGES + (MANY - 1) % PIECE_PAGES)

static struct dax_device *disk __initdata;

/* Page `page` of the disk, for as long as the caller has dax_read_lock(). */
static const char *__init look(pgoff_t page, unsigned long *pfn)
{
	void *address;

	return dax_direct_access(disk, page, 1, DAX_ACCESS, &address, pfn) >= 1 ? address : NULL;
}

/* Reads one page of each of the first pieces. Whether they are what they were, or `bytes` has them from now on. */
static bool __init read_all(char *bytes, bool compares, unsigned long *pfn)
{
	bool right = true;
	unsigned int at;

	for (at = 0; at < MANY && right; at++, bytes += PAGE_SIZE) {
		int lock = dax_read_lock();
		const char *page = look(at * PIECE_PAGES + at % PIECE_PAGES, pfn);

		right = page && (!compares || !memcmp(bytes, page, PAGE_SIZE));
		if (page && !compares)
			memcpy(bytes, page, PAGE_SIZE);
		dax_read_unlock(lock);
	}
	return right;
}

static const char *__init rest(char *bytes)
{
	unsigned long before, after, went, stays, pfn, same;
	const char *page;
	bool held;
	int lock;

	if (!read_all(bytes, false, &pfn))
		return "it could not be read";
	lock = dax_read_lock();
	page = look(LAST, &pfn);
	stays = hosted_pieces_rest();
	held = page && !memcmp(bytes + (MANY - 1) * PAGE_SIZE, page, PAGE_SIZE);
	held &= look(LAST, &same) == page && same == pfn;
	dax_read_unlock(lock);
	if (!held)
		return "a page went that was in use";
	if (stays != MANY - 1)
		return "not all others went";

	if (!read_all(bytes, true, &pfn))
		return "it was not the same after others went";
	before = places_records();
	went = hosted_pieces_rest();
	after = places_records();
	pr_info("hosted_pieces_rest: %lu pieces went, and of %lu bytes of records %lu stayed\n", went, before, after);
	if (went != MANY)
		return "not all went";
	/* The records are given a page at a time, and one of a test kernel's may be no whole part of it. */
	if (is_power_of_2(sizeof(struct page)) ? after >= before : after != before)
		return "the records of what went are not as they should be";
	if (!read_all(bytes, true, &pfn))
		return "it was not the same after all went";
	if (page_ref_count(pfn_to_page(pfn)) || pfn_to_page(pfn)->mapping || !is_zone_device_page(pfn_to_page(pfn)))
		return "the record of a page that came back is not as new";
	return NULL;
}

static int __init rest_test(void)
{
	char *bytes = kvmalloc_array(MANY, PAGE_SIZE, GFP_KERNEL);
	const char *wrong = "there is no such disk";
	struct file *file = NULL;
	dev_t number;
	u64 start;

	if (bytes && !early_lookup_bdev("/dev/rest", &number))
		file = bdev_file_open_by_dev(number, BLK_OPEN_READ, NULL, NULL);
	if (!IS_ERR_OR_NULL(file)) {
		wrong = "the disk is not used as it is in the host's cache";
		disk = fs_dax_get_by_bdev(file_bdev(file), &start, NULL, NULL);
		if (disk) {
			wrong = rest(bytes);
			fs_put_dax(disk, NULL);
		}
		fput(file);
	}
	pr_info("hosted_pieces_rest: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "what nobody used went as nobody looked, and came back the same");
	kvfree(bytes);
	return 0;
}
late_initcall_sync(rest_test);
