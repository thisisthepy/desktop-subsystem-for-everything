// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Whether what programs have mapped is theirs still, for a kernel that is made to be tested
 * (CONFIG_HOSTED_TEST_SHORTAGE).
 *
 * A page that is freed while a program's table names it goes to somebody else, and what is wrong is seen much later
 * and somewhere else: a program finds what it did not write, the counts of an address space that ends do not add up,
 * or a list of pages has one twice. Here every entry of every table is compared with the record of its page. While
 * the lock of the table is held, the record of a page that is there says that it is mapped, and of what: of the
 * same file at the same place, or of the same family of processes. So one that does not is wrong at that moment.
 *
 * Memory of drivers is passed over, as its pages have no such record.
 */

#include <linux/fs.h>
#include <linux/mm.h>
#include <linux/mmap_lock.h>
#include <linux/pagemap.h>
#include <linux/pagewalk.h>
#include <linux/pid.h>
#include <linux/pid_namespace.h>
#include <linux/printk.h>
#include <linux/rcupdate.h>
#include <linux/rmap.h>
#include <linux/sched.h>
#include <linux/sched/mm.h>
#include <linux/sched/task.h>

#include <asm/report.h>

#include "../../../mm/internal.h"

/* So many are told of one by one, since the start. The others are counted. */
#define MOST	32

struct look {
	const char *when;
	struct task_struct *task;
	unsigned long entries, wrong;
};

static unsigned int told;

/* What is wrong with `page` being mapped at `address` of `vma`, or NULL. With the lock of the table. */
static const char *wrong(struct vm_area_struct *vma, unsigned long address, struct page *page)
{
	struct folio *folio = page_folio(page);
	pgoff_t index = folio->index + folio_page_idx(folio, page);
	const struct anon_vma *family;

	if (PageBuddy(page))
		return "is free";
	if (!folio_ref_count(folio))
		return "is held by nobody";
	if (!folio_mapped(folio))
		return "is mapped nowhere";
	if (folio_test_ksm(folio))
		return NULL;
	if (folio_test_anon(folio)) {
		if (!vma->anon_vma)
			return "is a process's own, in a mapping that has none";
		family = folio_anon_vma(folio);
		if (family->root != vma->anon_vma->root)
			return "is of another family of processes";
		return index == linear_page_index(vma, address) ? NULL : "is of another address";
	}
	if (!vma->vm_file || !S_ISREG(file_inode(vma->vm_file)->i_mode) || !folio->mapping)
		return NULL;
	if (folio->mapping != vma->vm_file->f_mapping)
		return "is of another file";
	return index == linear_page_index(vma, address) ? NULL : "is of another place in the file";
}

static int look_at_table(pmd_t *pmd, unsigned long address, unsigned long end, struct mm_walk *walk)
{
	struct look *look = walk->private;
	pte_t *first, *pte;
	spinlock_t *lock;

	first = pte_offset_map_lock(walk->mm, pmd, address, &lock);
	if (!first)
		return 0;
	/* An entry that is wrong may name a page whose record leads to a family that is gone. */
	rcu_read_lock();
	for (pte = first; address < end; address += PAGE_SIZE, pte++) {
		pte_t entry = ptep_get(pte);
		struct page *page = pte_present(entry) ? vm_normal_page(walk->vma, address, entry) : NULL;
		struct folio *folio;
		const char *what;

		if (!page)
			continue;
		look->entries++;
		what = wrong(walk->vma, address, page);
		if (!what)
			continue;
		look->wrong++;
		if (told++ >= MOST)
			continue;
		folio = page_folio(page);
		pr_emerg("BUG: hosted_shortage: %s, %s[%d] has at %#lx (flags of the mapping %#lx, page %lu of it, %s) entry %#llx, whose page %s: %d users, mapped %d times, flags %#lx, of %px at %lu\n",
			 look->when, look->task->comm, task_tgid_nr(look->task), address,
			 walk->vma->vm_flags, linear_page_index(walk->vma, address),
			 walk->vma->vm_file ? "a file" : "no file",
			 (unsigned long long)pte_val(entry), what, page_ref_count(page),
			 folio_mapcount(folio), page->flags.f, folio->mapping, folio->index);
	}
	rcu_read_unlock();
	pte_unmap_unlock(first, lock);
	cond_resched();
	return 0;
}

static int look_into(unsigned long start, unsigned long end, struct mm_walk *walk)
{
	return walk->vma->vm_flags & (VM_PFNMAP | VM_MIXEDMAP | VM_IO) || vma_is_dax(walk->vma);
}

static const struct mm_walk_ops ops = {
	.pmd_entry = look_at_table,
	.test_walk = look_into,
	.walk_lock = PGWALK_RDLOCK,
};

/* The next process whose number is `*number` or more, held; NULL after the last. */
static struct task_struct *next_process(int *number)
{
	struct task_struct *task = NULL;
	struct pid *pid;

	rcu_read_lock();
	while (!task && (pid = find_ge_pid(*number, &init_pid_ns))) {
		*number = pid_nr(pid) + 1;
		task = pid_task(pid, PIDTYPE_TGID);
	}
	if (task)
		get_task_struct(task);
	rcu_read_unlock();
	return task;
}

void hosted_shortage_look(const char *when)
{
	struct look look = { .when = when };
	unsigned int processes = 0;
	int number = 1;

	while ((look.task = next_process(&number))) {
		struct mm_struct *mm = get_task_mm(look.task);

		if (mm) {
			mmap_read_lock(mm);
			walk_page_range(mm, 0, TASK_SIZE, &ops, &look);
			mmap_read_unlock(mm);
			mmput_async(mm);
			processes++;
		}
		put_task_struct(look.task);
	}
	pr_info("hosted_shortage: %s, %lu of %lu entries of %u processes are wrong\n", when, look.wrong,
		look.entries, processes);
}
