// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * x_fr33_what_another_thread_took_is_gone_before_a_flush_ends
 *
 * A thread that lets go of memory finds nothing to do where another one took the pages out of the tables
 * a moment before. The other one has not told the host yet, and stands still here for as long as the test
 * wants. The first one's madvise() has the pages out of the host's process all the same when it returns.
 *
 * nfr4_a_flush_beside_another_tells_of_what_changed
 *
 * It tells of these pages, and of no other that the process has: the rest of the address space is not
 * gone through. When an address space ends the host hears once that nothing is left.
 *
 * nfr4_an_unmap_tells_of_its_pages_once
 *
 * An unmap that empties whole tables frees them after the host was told of the pages, and tells of nothing more.
 */

#include <linux/completion.h>
#include <linux/err.h>
#include <linux/init.h>
#include <linux/kthread.h>
#include <linux/mm.h>
#include <linux/mman.h>
#include <linux/pgtable.h>
#include <linux/sched/mm.h>
#include <linux/uaccess.h>

#include <asm/host.h>
#include <asm/spent.h>
#include <asm/tlb.h>

#include "../../../mm/internal.h"

#define AT	(1UL << 32)
/* In more than one table. */
#define PAGES	1024UL
/* What the other thread takes, in two tables, and what the first one takes besides. */
#define THEIRS	510UL
#define TAKEN	4UL
#define OURS	700UL
#define FREED	8UL

/* The host's calls, with what goes from one space watched. It stays: another processor may read it. */
static struct hosted_host watching;
static const struct hosted_host *real;
static unsigned long space;
/* How often the space heard that pages went, how many in all, and of those the other thread's. */
static atomic_long_t calls, went, theirs_went;

static DECLARE_COMPLETION(took);
static DECLARE_COMPLETION(goes_on);
static DECLARE_COMPLETION(done);

static void watch_unmap(unsigned long whose, unsigned long guest, unsigned long pages)
{
	unsigned long from = max(guest, AT + THEIRS * PAGE_SIZE);
	unsigned long to = min(guest + pages * PAGE_SIZE, AT + (THEIRS + TAKEN) * PAGE_SIZE);

	real->space_unmap(whose, guest, pages);
	if (whose != READ_ONCE(space))
		return;
	if (from < to)
		atomic_long_add((to - from) >> PAGE_SHIFT, &theirs_went);
	atomic_long_add(pages, &went);
	atomic_long_inc(&calls);
}

static void watch_again(void)
{
	atomic_long_set(&calls, 0);
	atomic_long_set(&went, 0);
	atomic_long_set(&theirs_went, 0);
}

static pte_t *entry_at(struct mm_struct *mm, unsigned long at, spinlock_t **lock)
{
	pud_t *pud = pud_offset(p4d_offset(pgd_offset(mm, at), at), at);

	return pte_offset_map_lock(mm, pmd_offset(pud, at), at, lock);
}

/* Takes pages as zap_pte_range() does, and puts them back before it tells the host of any of it. */
static int other(void *of)
{
	unsigned long at = AT + THEIRS * PAGE_SIZE, page;
	struct mm_struct *mm = of;
	struct vm_area_struct *vma;
	struct mmu_gather tlb;
	pte_t was[TAKEN], *pte;
	spinlock_t *lock;

	kthread_use_mm(mm);
	mmap_read_lock(mm);
	vma = vma_lookup(mm, AT);
	tlb_gather_mmu(&tlb, mm);
	tlb_start_vma(&tlb, vma);
	for (page = 0; page < TAKEN; page++) {
		was[page] = __pte(0);
		pte = entry_at(mm, at + page * PAGE_SIZE, &lock);
		if (!pte)
			continue;
		was[page] = ptep_get_and_clear(mm, at + page * PAGE_SIZE, pte);
		tlb_remove_tlb_entry(&tlb, pte, at + page * PAGE_SIZE);
		pte_unmap_unlock(pte, lock);
	}
	complete(&took);
	wait_for_completion(&goes_on);
	for (page = 0; page < TAKEN; page++) {
		pte = entry_at(mm, at + page * PAGE_SIZE, &lock);
		if (!pte)
			continue;
		set_pte_at(mm, at + page * PAGE_SIZE, pte, was[page]);
		pte_unmap_unlock(pte, lock);
	}
	tlb_end_vma(&tlb, vma);
	tlb_finish_mmu(&tlb);
	mmap_read_unlock(mm);
	kthread_unuse_mm(mm);
	mmput(mm);
	complete(&done);
	return 0;
}

/* Lets go of `pages` pages from `page`, and of what the host was to hear meanwhile. */
static const char *__init lets_go(struct mm_struct *mm, unsigned long page, unsigned long pages,
				  unsigned long gone)
{
	u64 told, known, told_now, known_now, all = hosted_spent_told_times(HOSTED_SPENT_FLUSH_ALL);
	u64 beside = hosted_spent_told_times(HOSTED_SPENT_FLUSH_BESIDE);

	hosted_spent_told_of(HOSTED_SPENT_FLUSH_BESIDE, &told, &known);
	watch_again();
	if (do_madvise(mm, AT + page * PAGE_SIZE, pages * PAGE_SIZE, MADV_DONTNEED))
		return "the pages were not let go of";
	if (atomic_long_read(&theirs_went) != TAKEN)
		return "a thread went on while the process had pages that another one took";
	if (hosted_spent_told_times(HOSTED_SPENT_FLUSH_BESIDE) == beside)
		return "the flush did not know of the other thread";
	hosted_spent_told_of(HOSTED_SPENT_FLUSH_BESIDE, &told_now, &known_now);
	pr_info("hosted_beside: %ld calls for %ld pages that went, %llu told of and %llu passed over\n",
		atomic_long_read(&calls), atomic_long_read(&went), told_now - told,
		known_now - known);
	if (atomic_long_read(&went) > gone || told_now != told || known_now != known ||
	    hosted_spent_told_times(HOSTED_SPENT_FLUSH_ALL) != all)
		return "the host was told of more than what changed";
	return NULL;
}

static const char *__init beside(struct mm_struct *mm)
{
	struct task_struct *task;
	unsigned long page, word;
	const char *wrong;

	if (vm_mmap(NULL, AT, PAGES * PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0) != AT)
		return "no memory was mapped";
	if (IS_ENABLED(CONFIG_TRANSPARENT_HUGEPAGE) &&
	    do_madvise(mm, AT, PAGES * PAGE_SIZE, MADV_NOHUGEPAGE))
		return "huge pages could not be turned off";
	for (page = 0; page < PAGES; page++)
		if (put_user(page + 1, (unsigned long __user *)(AT + page * PAGE_SIZE)))
			return "a page could not be written";
	/* The other thread's hold: it lets go of the address space itself. */
	mmget(mm);
	task = kthread_run(other, mm, "hosted_beside");
	if (IS_ERR(task)) {
		mmput(mm);
		return "no other thread";
	}
	wait_for_completion(&took);
	/* Just what the other one took: nothing is left there for this one to change. */
	wrong = lets_go(mm, THEIRS, TAKEN, TAKEN);
	/* And some elsewhere: the host hears of both, and of nothing between them. */
	if (!wrong)
		wrong = lets_go(mm, OURS, FREED, TAKEN + FREED);
	complete(&goes_on);
	wait_for_completion(&done);
	if (wrong)
		return wrong;
	for (page = 0; page < PAGES; page++) {
		unsigned long want = page >= OURS && page < OURS + FREED ? 0 : page + 1;

		if (get_user(word, (unsigned long __user *)(AT + page * PAGE_SIZE)) || word != want)
			return "a page holds something else";
	}
	/* All that was said is over: the host is not told of what the other one took once more. */
	watch_again();
	if (do_madvise(mm, AT, PAGE_SIZE, MADV_DONTNEED))
		return "a page was not let go of";
	if (atomic_long_read(&theirs_went) || atomic_long_read(&went) != 1)
		return "the host was told of what another thread did before";
	return NULL;
}

/* A mapping that begins in the middle of a table, with nothing before it there, and goes over some more. */
static const char *__init unmaps(struct mm_struct *mm)
{
	const unsigned long pages = 3 * PTRS_PER_PTE, at = AT + SZ_1G + 5 * PAGE_SIZE;
	unsigned long page;

	if (vm_mmap(NULL, at, pages * PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0) != at)
		return "no memory was mapped to be unmapped";
	for (page = 0; page < pages; page++)
		if (put_user(page, (unsigned long __user *)(at + page * PAGE_SIZE)))
			return "a page to be unmapped could not be written";
	watch_again();
	if (vm_munmap(at, pages * PAGE_SIZE))
		return "the memory was not unmapped";
	if (atomic_long_read(&calls) != 1 || atomic_long_read(&went) != pages) {
		pr_info("hosted_beside: %ld calls for %ld pages of %lu that were unmapped\n",
			atomic_long_read(&calls), atomic_long_read(&went), pages);
		return "an unmap told of more than its pages, or more than once";
	}
	return NULL;
}

static int __init beside_test(void)
{
	struct mm_struct *mm = mm_alloc();
	const char *wrong = "no address space";

	if (mm && mm->context.space) {
		u64 ended = hosted_spent_told_times(HOSTED_SPENT_FLUSH_ENDED);

		real = hosted_host;
		watching = *real;
		watching.space_unmap = watch_unmap;
		space = mm->context.space;
		smp_store_release(&hosted_host, &watching);
		kthread_use_mm(mm);
		wrong = beside(mm) ?: unmaps(mm);
		kthread_unuse_mm(mm);
		watch_again();
		mmput(mm);
		if (!wrong && (atomic_long_read(&calls) != 1 ||
			       atomic_long_read(&theirs_went) != TAKEN ||
			       hosted_spent_told_times(HOSTED_SPENT_FLUSH_ENDED) == ended))
			wrong = "the end of an address space was not told in one call";
		smp_store_release(&hosted_host, real);
	} else if (mm) {
		mmput(mm);
	}
	pr_info("hosted_beside: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "what another thread took was gone, and the host was told of nothing else");
	return 0;
}
late_initcall_sync(beside_test);
