// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr1_a_page_table_that_became_empty_goes_back_while_its_process_runs
 *
 * An address space has a page in each of many page tables, and lets go of what is in the first half of them, as
 * an allocator of a program does with memory it does not need now. Those tables are freed at once, the
 * others stay and their pages hold what they did, and the pages of the first can be used again. A page that held
 * only freed tables (tables.c) goes to the host with the other small free blocks (small.c).
 *
 * nfr1_page_tables_take_a_small_part_of_a_page_each
 *
 * All tables that so few pages need take as many pages as they fill, and not one each.
 *
 * nfr1_what_is_free_between_page_tables_is_used_again
 *
 * Of the tables of many pages every other one is let go of. As many new ones take no other page, and each is
 * empty, whatever was in the one that was there. While somebody reads the tables without a lock, those that were
 * let go of stay as they were and none of them is a new one. Two address spaces never have tables in one page.
 */

#include <linux/completion.h>
#include <linux/err.h>
#include <linux/init.h>
#include <linux/kthread.h>
#include <linux/mm.h>
#include <linux/mman.h>
#include <linux/page-flags.h>
#include <linux/pgtable.h>
#include <linux/rcupdate.h>
#include <linux/sched/mm.h>
#include <linux/slab.h>
#include <linux/uaccess.h>

#include <asm/pgalloc.h>
#include <asm/report.h>

#include "../../../mm/internal.h"

#define AT	(1UL << 32)
/* Four pages of tables in each half. */
#define TABLES	((unsigned long)(4 * PAGE_SIZE / HOSTED_TABLE_LEAST))
#define HALF	(TABLES * PMD_SIZE)

/* The table of `at`, or NULL. Nobody else has the address space. */
static void *__init table_at(struct mm_struct *mm, unsigned long at)
{
	pmd_t *entry = hosted_pmd_of(mm, at, 0, NULL);
	pmd_t pmd = entry ? pmdp_get(entry) : __pmd(0);

	return pmd_none(pmd) || pmd_leaf(pmd) ? NULL : pmd_pgtable(pmd);
}

/* Whether the page is in a free block that the host has back. */
static bool __init host_has(struct page *page)
{
	unsigned long pfn = page_to_pfn(page);
	unsigned int order;

	for (order = 0; order < NR_PAGE_ORDERS; order++) {
		struct page *block = pfn_to_page(ALIGN_DOWN(pfn, 1UL << order));

		if (PageBuddy(block) && buddy_order(block) >= order)
			return PageReported(block);
	}
	return false;
}

/* A table that is let go of as a wait goes on has the next one. */
static void __init readers_done(void)
{
	rcu_barrier();
	rcu_barrier();
}

static const char *__init tables(struct mm_struct *mm)
{
	unsigned long at, before, word, pages = 0;
	struct page *middle;
	void *other, *last = NULL;

	if (vm_mmap(NULL, AT, 2 * HALF, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0) != AT)
		return "no memory was mapped";
	/* Small pages, so that there are tables. */
	if (IS_ENABLED(CONFIG_TRANSPARENT_HUGEPAGE) &&
	    do_madvise(mm, AT, 2 * HALF, MADV_NOHUGEPAGE))
		return "huge pages could not be turned off";
	for (at = AT; at < AT + 2 * HALF; at += PMD_SIZE)
		if (put_user(at, (unsigned long __user *)at))
			return "a page could not be written";
	for (at = AT; at < AT + 2 * HALF; at += PMD_SIZE) {
		void *table = table_at(mm, at);

		if (!table || table == last)
			return "there is not a table for each page";
		/* They are made in this order, some of those above in between. */
		pages += !last || virt_to_page(table) != virt_to_page(last);
		last = table;
	}
	if (pages > 2 * TABLES * HOSTED_TABLE_LEAST / PAGE_SIZE + 2)
		return "the tables take more pages than they fill";
	middle = virt_to_page(table_at(mm, AT + HALF / 2));
	other = table_at(mm, AT + HALF);
	before = mm_pgtables_bytes(mm);
	if (do_madvise(mm, AT, HALF, MADV_DONTNEED))
		return "the pages were not let go of";
	for (at = AT; at < AT + HALF; at += PMD_SIZE)
		if (table_at(mm, at))
			return "an empty table is there still";
	if (mm_pgtables_bytes(mm) != before - TABLES * HOSTED_TABLE_LEAST)
		return "the empty tables are counted still";
	if (table_at(mm, AT + HALF) != other)
		return "another table went";
	/* Whoever still read it is done, and then it is free. */
	readers_done();
	hosted_small_test();
	if (!host_has(middle))
		return "the host does not have the tables' memory back";
	for (at = AT + HALF; at < AT + 2 * HALF; at += PMD_SIZE)
		if (get_user(word, (unsigned long __user *)at) || word != at)
			return "a page of another table lost what it held";
	if (get_user(word, (unsigned long __user *)AT) || word)
		return "a page that was let go of does not read as zeros";
	if (put_user(AT, (unsigned long __user *)AT) ||
	    get_user(word, (unsigned long __user *)AT) || word != AT)
		return "a page that was let go of cannot be used again";
	return NULL;
}

#define MADE	((unsigned int)(16 * PAGE_SIZE / HOSTED_TABLE_LEAST))
#define WORDS	(HOSTED_TABLE_LEAST / sizeof(unsigned long))
#define WRITTEN	0xa5a5a5a5a5a5a5a5UL

static struct completion reads __initdata, is_done __initdata;
static bool go_on __initdata;

/* Reads as whoever walks tables without a lock does, for as long as it is to. */
static int __init reader(void *unused)
{
	rcu_read_lock();
	complete(&reads);
	while (!READ_ONCE(go_on))
		cpu_relax();
	rcu_read_unlock();
	complete(&is_done);
	return 0;
}

static bool __init all_are(const unsigned long *table, unsigned long word)
{
	unsigned int at;

	for (at = 0; at < WORDS; at++)
		if (READ_ONCE(table[at]) != word)
			return false;
	return true;
}

static bool __init is_among(void *const *tables, const void *table)
{
	unsigned int at;

	/* The others were let go of. */
	for (at = 0; at < MADE; at += 2)
		if (tables[at] == table)
			return true;
	return false;
}

static const char *__init used_again(struct mm_struct *mm, struct mm_struct *other, void **made, void **next)
{
	struct hosted_tables *tables = &mm->context.tables;
	struct task_struct *task;
	const char *wrong = NULL;
	unsigned int at, pages;

	for (at = 0; at < MADE; at++) {
		made[at] = hosted_table_make(mm, HOSTED_TABLE_LOW);
		if (!made[at])
			return "there is no memory for tables";
		memset(made[at], 0xa5, HOSTED_TABLE_LEAST);
	}
	pages = tables->pages;
	init_completion(&reads);
	init_completion(&is_done);
	task = kthread_run(reader, NULL, "hosted_table_reader");
	if (IS_ERR(task))
		return "there is no thread to read";
	wait_for_completion(&reads);
	for (at = 0; at < MADE; at += 2)
		hosted_table_free(mm, made[at], HOSTED_TABLE_LOW);
	/* The reader may be on any of them. */
	for (at = 0; at < MADE / 2; at++) {
		next[at] = hosted_table_make(mm, HOSTED_TABLE_LOW);
		if (!next[at] || is_among(made, next[at]))
			wrong = "a table that is read was made another";
	}
	for (at = 0; at < MADE; at += 2)
		if (!all_are(made[at], WRITTEN))
			wrong = "a table changed that is read";
	WRITE_ONCE(go_on, true);
	wait_for_completion(&is_done);
	if (wrong)
		return wrong;
	for (at = 0; at < MADE / 2; at++)
		hosted_table_free(mm, next[at], HOSTED_TABLE_LOW);
	readers_done();
	if (tables->pages != pages)
		return "pages with no table stay, or one with some went";

	/* Now all that was let go of is free. */
	next[0] = hosted_table_make(other, HOSTED_TABLE_LOW);
	if (!next[0] || is_among(made, next[0]))
		wrong = "a table is where another address space has its own";
	if (next[0])
		hosted_table_free(other, next[0], HOSTED_TABLE_LOW);
	for (at = 0; at < MADE; at += 2) {
		made[at] = hosted_table_make(mm, HOSTED_TABLE_LOW);
		if (!made[at] || !all_are(made[at], 0))
			return "a new table is not empty";
		memset(made[at], 0xa5, HOSTED_TABLE_LEAST);
	}
	if (tables->pages != pages)
		wrong = "what was free between tables was not used";
	for (at = 1; at < MADE; at += 2)
		if (!all_are(made[at], WRITTEN))
			wrong = "a table that is used was made another";
	for (at = 0; at < MADE; at++)
		hosted_table_free(mm, made[at], HOSTED_TABLE_LOW);
	readers_done();
	/* Only what the address space began with. */
	if (!wrong && tables->pages != 1)
		wrong = "pages without a table stay";
	return wrong;
}

static const char *__init again(struct mm_struct *mm)
{
	void **made = kcalloc(MADE, sizeof(*made), GFP_KERNEL), **next = kcalloc(MADE, sizeof(*next), GFP_KERNEL);
	struct mm_struct *other = mm_alloc();
	const char *wrong = "no memory for the test";

	if (made && next && other)
		wrong = used_again(mm, other, made, next);
	if (other)
		mmput(other);
	kfree(next);
	kfree(made);
	return wrong;
}

static int __init table_test(void)
{
	struct mm_struct *mm = mm_alloc();
	const char *wrong = "no address space";

	if (mm) {
		kthread_use_mm(mm);
		wrong = tables(mm);
		kthread_unuse_mm(mm);
		mmput(mm);
	}
	mm = wrong ? NULL : mm_alloc();
	if (mm) {
		wrong = again(mm);
		mmput(mm);
	}
	pr_info("hosted_table: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "small page tables lay together, and empty ones went back while their process ran");
	return 0;
}
late_initcall_sync(table_test);
