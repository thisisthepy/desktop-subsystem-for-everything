// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * xfr38_a_file_that_goes_changes_no_page_that_its_entries_do_not_name
 *
 * A file's entry that is no page says which page of a device is there, in a file of a device alone. In any other
 * it says when a page went as memory was short, or where it is in swap. Here is such a file, in memory, with an
 * entry that would name a page of the kernel's if it were a device's. The file goes, and the page stays as it is.
 * An entry of a page that went is such a number too, but mostly names a page that does not exist: the kernel ended
 * as it touched that. This one shows the same without ending it.
 */

#include <linux/err.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/gfp.h>
#include <linux/init.h>
#include <linux/mm.h>
#include <linux/pagemap.h>
#include <linux/printk.h>
#include <linux/shmem_fs.h>
#include <linux/xarray.h>

#include "dax-offsets.h"

#define STAYS	1234

void __wrap_dax_break_layout_final(struct inode *inode);

static int __init marks_test(void)
{
	struct file *file = shmem_kernel_file_setup("hosted_file_marks", PAGE_SIZE, 0);
	struct page *page = alloc_page(GFP_KERNEL);
	struct address_space *mapping;
	bool put, stayed = false;
	struct folio *folio;
	void *entry;

	if (IS_ERR(file) || !page) {
		pr_info("hosted_file_marks: FAILED: there was no memory for the file\n");
		goto out;
	}
	folio = page_folio(page);
	mapping = file->f_mapping;
	entry = xa_mk_value(page_to_pfn(page) << DAX_ENTRY_SHIFT);
	put = !xa_err(xa_store_irq(&mapping->i_pages, 0, entry, GFP_KERNEL));
	folio->mapping = mapping;
	folio->index = STAYS;
	__wrap_dax_break_layout_final(file_inode(file));
	stayed = put && folio->index == STAYS && xa_load(&mapping->i_pages, 0) == entry;
	folio->mapping = NULL;
	folio->index = 0;
	xa_erase_irq(&mapping->i_pages, 0);
	pr_info("hosted_file_marks: %s: the file %s, and the page that its entry is no word of %s\n",
		stayed ? "PASSED" : "FAILED", put ? "had the entry" : "had no entry",
		stayed ? "stayed as it was" : "was changed as the file went");
out:
	if (page)
		__free_page(page);
	if (!IS_ERR(file))
		fput(file);
	return 0;
}
late_initcall(marks_test);
