// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Files that a program lends a program of the host where it has them in its memory (asm/hosted_link.h).
 *
 * The program of the host reads the host's file itself then, and no page of it is brought into the memory of the
 * guest's program. What it may read is what the guest's program can read there: the file was opened by it and is
 * mapped, and only the part that is behind the addresses it names is lent. A page that the program wrote in a
 * mapping of its own is not the file's any more, so a loan ends before the first of those.
 */

#include <linux/file.h>
#include <linux/fs.h>
#include <linux/mm.h>
#include <linux/mmap_lock.h>
#include <linux/pagewalk.h>
#include <linux/uaccess.h>
#include <linux/userfaultfd_k.h>

#include <asm/host.h>
#include <asm/hosted_link.h>
#include <asm/pass.h>

#include "../fs/data.h"
#include "link_file.h"

/* Where the first page is that is not the file's, or the last such page ends. */
struct changed {
	unsigned long from;
	unsigned long to;
};

/* Whether what is in the table is a page of the program's own. */
static bool is_own(struct vm_area_struct *vma, unsigned long address, pte_t pte)
{
	struct page *page;

	if (pte_none(pte))
		return false;
	/* Written out, on its way to another place, or marked: whatever it is, the file is not asked. */
	if (!pte_present(pte))
		return true;
	page = vm_normal_page(vma, address, pte);
	return !page || PageAnon(page);
}

static int find_own(pte_t *entry, unsigned long address, unsigned long next, struct mm_walk *walk)
{
	struct changed *changed = walk->private;

	if (is_own(walk->vma, address, ptep_get(entry))) {
		if (changed->from == changed->to)
			changed->from = address;
		changed->to = next;
		return 0;
	}
	return changed->from != changed->to;
}

/* What has no table is the file's. */
static int find_hole(unsigned long address, unsigned long next, int depth, struct mm_walk *walk)
{
	struct changed *changed = walk->private;

	return changed->from != changed->to;
}

static const struct mm_walk_ops find_changed = {
	.pte_entry	= find_own,
	.pte_hole	= find_hole,
	.walk_lock	= PGWALK_RDLOCK,
};

/* The host's file with what `file` holds. `past`: the host's disk has all of it. */
static int file_of(struct file *file, unsigned long *open, bool *past)
{
	*past = false;
	/* Programs of the host write those as well, so what is in its cache is asked. */
	if (hosted_folder_open(file, open))
		return 0;
	return hosted_data_lent(file, open, past);
}

long hosted_link_lend_file(unsigned long link, struct hosted_link_file __user *user)
{
	struct mm_struct *mm = current->mm;
	struct vm_area_struct *vma;
	struct changed changed = {};
	struct hosted_link_file loan;
	struct file *file = NULL;
	unsigned long open, end;
	loff_t from = 0, size;
	bool past;
	long error;

	if (copy_from_user(&loan, user, sizeof(loan)))
		return -EFAULT;
	loan.address = untagged_addr(loan.address);
	if (!loan.length || loan.address + loan.length < loan.address)
		return -EINVAL;
	end = loan.address + loan.length;
	error = mmap_read_lock_killable(mm);
	if (error)
		return error;
	vma = vma_lookup(mm, loan.address);
	if (!vma) {
		mmap_read_unlock(mm);
		return -EFAULT;
	}
	end = min(end, vma->vm_end);
	/* Its pages may be what no table says, as with userfaultfd's. */
	if (vma->vm_file && vma->vm_flags & VM_READ && !userfaultfd_armed(vma)) {
		file = get_file(vma->vm_file);
		from = ((loff_t)vma->vm_pgoff << PAGE_SHIFT) + (loan.address - vma->vm_start);
		if (vma->anon_vma)
			walk_page_range(mm, loan.address & PAGE_MASK, PAGE_ALIGN(end), &find_changed, &changed);
	}
	mmap_read_unlock(mm);

	loan.lent = 0;
	if (changed.from != changed.to && changed.from <= loan.address) {
		/* It begins with pages of the program's own. */
		end = min(end, changed.to);
		goto told;
	}
	if (changed.from != changed.to)
		end = min(end, changed.from);
	if (!file)
		goto told;
	size = i_size_read(file_inode(file));
	if (from >= size)
		goto told;
	end = min_t(u64, end, loan.address + (size - from));
	loan.length = end - loan.address;
	if (loan.length < loan.least || file_of(file, &open, &past))
		goto told;
	error = hosted_host->link_lend_file(link, open, from, loan.length, loan.address,
					    (const unsigned long *)loan.key, past);
	loan.lent = !error;
	/* What the host does not lend, the program reads as it always did. */
	if (error && error != -EOPNOTSUPP)
		pr_info_ratelimited("hosted: a file that %s has in its memory is not lent to the host: %ld\n",
				    current->comm, error);
	error = 0;
told:
	if (file)
		fput(file);
	loan.length = end - loan.address;
	return copy_to_user(user, &loan, sizeof(loan)) ? -EFAULT : 0;
}
