// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr4_the_host_is_told_of_a_page_once
 *
 * A flush of a part of an address space tells the host of what changed there, and not again of every page
 * the tables hold. What did change is told of whatever the host knew: a page that may not be written any
 * more, one that is somewhere else, and one whose entry was written with what it said before.
 *
 * Memory that nobody touched, or whose pages all went, is empty, and is not with a single page at its end.
 */

#include <linux/init.h>
#include <linux/kthread.h>
#include <linux/mm.h>
#include <linux/mman.h>
#include <linux/pgtable.h>
#include <linux/sched/mm.h>
#include <linux/uaccess.h>

#include <asm/spent.h>
#include <asm/tlbflush.h>

#include "../../../mm/internal.h"

#define AT	(1UL << 32)
#define PAGES	64UL
#define END	(AT + PAGES * PAGE_SIZE)

static u64 told_before __initdata, known_before __initdata;

/* Whether the host was told of `told` pages and not of `known` others since this was asked last. */
static bool __init said(enum hosted_spent_why why, u64 told, u64 known)
{
	u64 told_now, known_now;
	bool right;

	hosted_spent_told_of(why, &told_now, &known_now);
	right = told_now - told_before == told && known_now - known_before == known;
	if (!right)
		pr_info("hosted_told: %llu pages and %llu known, not %llu and %llu\n",
			told_now - told_before, known_now - known_before, told, known);
	told_before = told_now;
	known_before = known_now;
	return right;
}

/* Writes the entry of the page at `at` again, changed by `change`. */
static void __init rewrite(struct mm_struct *mm, unsigned long at, pte_t (*change)(pte_t))
{
	pud_t *pud = pud_offset(p4d_offset(pgd_offset(mm, at), at), at);
	spinlock_t *lock;
	pte_t *pte = pte_offset_map_lock(mm, pmd_offset(pud, at), at, &lock);

	if (!pte)
		return;
	set_pte_at(mm, at, pte, change(ptep_get(pte)));
	pte_unmap_unlock(pte, lock);
}

static pte_t __init as_it_was(pte_t pte)
{
	return pte;
}

static pte_t __init only_read(pte_t pte)
{
	return pte_wrprotect(pte);
}

/*
 * A driver entered one more page of its memory in the tables, and the program came for it: the host is told
 * of that one. When the program comes for it once more, the host has less than it was told, and hears of all.
 */
static const char *__init given(struct mm_struct *mm)
{
	const enum hosted_spent_why why = HOSTED_SPENT_FAULT;
	const unsigned long page = AT + 5 * PAGE_SIZE;
	struct vm_area_struct *vma = vma_lookup(mm, AT);
	const char *wrong = NULL;

	vm_flags_set(vma, VM_MIXEDMAP);
	rewrite(mm, page, as_it_was);
	said(why, 0, 0);
	if (!hosted_space_given(vma, page, false) || !said(why, 1, PAGES - 1))
		wrong = "the host was told of more of a driver's memory than it did not know";
	else if (!hosted_space_given(vma, page, true) || !said(why, 0, PAGES))
		wrong = "the host was told again of a driver's memory that the fault told it of";
	else if (!hosted_space_given(vma, page, false) || !said(why, PAGES, 0))
		wrong = "the host was not told of a driver's memory that it lost";
	vm_flags_clear(vma, VM_MIXEDMAP);
	return wrong;
}

static const char *__init told(struct mm_struct *mm)
{
	const enum hosted_spent_why why = HOSTED_SPENT_FLUSH_RANGE;
	struct vm_area_struct *vma;
	unsigned long at, word;
	const char *wrong;

	if (vm_mmap(NULL, AT, PAGES * PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0) != AT)
		return "no memory was mapped";
	if (IS_ENABLED(CONFIG_TRANSPARENT_HUGEPAGE) &&
	    do_madvise(mm, AT, PAGES * PAGE_SIZE, MADV_NOHUGEPAGE))
		return "huge pages could not be turned off";
	if (!hosted_space_empty(mm, AT, END) || !hosted_space_empty(mm, 0, TASK_SIZE))
		return "memory that nobody touched is not empty";
	if (put_user(1UL, (unsigned long __user *)(END - PAGE_SIZE)))
		return "a page could not be written";
	if (hosted_space_empty(mm, AT, END) || hosted_space_empty(mm, 0, TASK_SIZE) ||
	    !hosted_space_empty(mm, AT, END - PAGE_SIZE) || !hosted_space_empty(mm, END, TASK_SIZE))
		return "memory with one page is taken for empty, or that beside it is not";
	for (at = AT; at < END; at += PAGE_SIZE)
		if (put_user(at, (unsigned long __user *)at))
			return "a page could not be written";
	mmap_read_lock(mm);
	vma = vma_lookup(mm, AT);
	/* From here on the host knows each. */
	flush_tlb_range(vma, AT, END);
	said(why, 0, 0);
	flush_tlb_range(vma, AT, END);
	if (!said(why, 0, PAGES)) {
		mmap_read_unlock(mm);
		return "the host was told again of pages it knew";
	}
	rewrite(mm, AT + 3 * PAGE_SIZE, only_read);
	rewrite(mm, AT + 40 * PAGE_SIZE, as_it_was);
	flush_tlb_range(vma, AT, END);
	if (!said(why, 2, PAGES - 2)) {
		mmap_read_unlock(mm);
		return "the host was not told of just the two entries that were written";
	}
	/* Whoever changes what is behind an entry has all of it told. */
	hosted_space_sync(mm, AT, END);
	mmap_read_unlock(mm);
	mmap_write_lock(mm);
	wrong = given(mm);
	mmap_write_unlock(mm);
	if (wrong)
		return wrong;
	/* Pages that are not there any more are no pages the host is told of, or knows. */
	if (do_madvise(mm, AT, 8 * PAGE_SIZE, MADV_DONTNEED))
		return "the pages were not let go of";
	if (!hosted_space_empty(mm, AT, AT + 8 * PAGE_SIZE) || hosted_space_empty(mm, AT, END))
		return "pages that went are there, or those that stayed are not";
	mmap_read_lock(mm);
	said(why, 0, 0);
	flush_tlb_range(vma_lookup(mm, AT), AT, END);
	mmap_read_unlock(mm);
	if (!said(why, 0, PAGES - 8))
		return "a page that went is taken for one the host knows";
	if (get_user(word, (unsigned long __user *)AT) || word ||
	    get_user(word, (unsigned long __user *)(END - PAGE_SIZE)) || word != END - PAGE_SIZE)
		return "a page holds something else";
	return NULL;
}

static int __init told_test(void)
{
	struct mm_struct *mm = mm_alloc();
	const char *wrong = "no address space";

	if (mm) {
		kthread_use_mm(mm);
		wrong = told(mm);
		kthread_unuse_mm(mm);
		mmput(mm);
	}
	pr_info("hosted_told: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "the host was told of a page once");
	return 0;
}
late_initcall_sync(told_test);
