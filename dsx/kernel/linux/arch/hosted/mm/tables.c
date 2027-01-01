// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The tables of an address space lie together in pages of its own.
 *
 * A table takes 512 bytes, or 2 KiB in the upper levels (asm/pgtable.h): a part of a page, or four side by side.
 * A process made by fork has all its tables made in one go, and they fill their pages. Of those it then lets go of
 * many, one here and one there. What is free in a page is used for the next table, or it would stay for as
 * long as any other table of the page.
 *
 * Whoever walks the tables without a lock does it under RCU or with interrupts off. So a table that was taken out of
 * the one above stays as it was, and nothing is made in its place, until a grace period is over. It is
 * empty then, but whoever makes the next one there clears it all the same: an entry that stayed would show a
 * program a page that is not its own. A page is never shared by two address spaces, as a fork takes the
 * lock of a table of each. An address space whose last user is gone needs no table any more: its pages go as
 * their last table does, each a grace period later.
 *
 * Linux keeps the lock of a table of pages in the record of its page, so the tables of a page share one. Whoever
 * takes the locks of two tables looks whether they are the same, as it does where all tables share one. The
 * lock of a table of tables is the address space's here (page_table_lock), and always comes first. It must not be one
 * in the record too: with parts that are used again, a page could have a table of tables of one place and a
 * table of pages of another, and a second page the other two, and two processors would wait for each other.
 *
 * The record of a page (struct ptdesc) says what its parts are. A page with a free part has its place in the list in
 * that part. The wait for the readers is one for the address space, whatever number of tables it is for, and
 * nothing is allocated to free a table.
 */

#include <linux/bitops.h>
#include <linux/gfp.h>
#include <linux/list.h>
#include <linux/mm.h>
#include <linux/pgtable.h>
#include <linux/rcupdate.h>
#include <linux/sched/mm.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <linux/workqueue.h>

#include <asm/pgalloc.h>

#ifdef CONFIG_SPLIT_PMD_PTLOCKS
#error "the lock of a table of tables would be in a page with tables of pages"
#endif

/*
 * What `pt_index` of a page's record holds, under the lock of its address space: a bit for each part in each of these,
 * and the kind of its tables above them.
 */
#define PARTS		(PAGE_SIZE / HOSTED_TABLE_LEAST)
#define ALL_PARTS	((1UL << PARTS) - 1)
/* A table. */
#define USED		0
/* It was one, and was let go of since the wait under way began, or before that wait. */
#define LEFT		PARTS
#define WAITS		(2 * PARTS)
/* A table can be made there. */
#define OPEN		(3 * PARTS)
#define KIND		(4 * PARTS)
/* It is among those that changed. */
#define CHANGED		(1UL << (KIND + 2))

static unsigned long parts_in(const struct ptdesc *page, unsigned int state)
{
	return page->pt_index >> state & ALL_PARTS;
}

static void parts_go(struct ptdesc *page, unsigned int from, unsigned int to, unsigned long parts)
{
	page->pt_index = (page->pt_index & ~(parts << from)) | parts << to;
}

/* The kernel's own, for what vmalloc maps. */
static struct hosted_tables of_kernel = {
	.lock = __SPIN_LOCK_UNLOCKED(of_kernel.lock),
	.open = {
		LIST_HEAD_INIT(of_kernel.open[0]),
		LIST_HEAD_INIT(of_kernel.open[1]),
	},
};

static struct hosted_tables *tables_of(struct mm_struct *mm)
{
	return mm == &init_mm ? &of_kernel : &mm->context.tables;
}

/* The parts that the table at `table` takes. */
static unsigned long parts_of(const void *table, enum hosted_table_kind kind)
{
	unsigned long parts = (1UL << hosted_table_bytes(kind) / HOSTED_TABLE_LEAST) - 1;

	return parts << offset_in_page(table) / HOSTED_TABLE_LEAST;
}

static void *lowest(const struct ptdesc *page, unsigned long parts)
{
	return ptdesc_address(page) + __ffs(parts) * HOSTED_TABLE_LEAST;
}

/*
 * The open parts of the page are others than `before` now. The place in the list is in the lowest one, which nobody
 * reads any more.
 */
static void opened(struct hosted_tables *tables, struct ptdesc *page, unsigned long before)
{
	unsigned long now = parts_in(page, OPEN);
	struct list_head *old = before ? lowest(page, before) : NULL;
	struct list_head *place = now ? lowest(page, now) : NULL;

	if (old == place)
		return;
	if (old && place)
		list_replace(old, place);
	else if (old)
		list_del(old);
	else
		list_add_tail(place, &tables->open[page->pt_index >> KIND & 3]);
}

/* A page with nothing in it, whose parts are all open. */
static struct ptdesc *page_make(struct mm_struct *mm, enum hosted_table_kind kind)
{
	gfp_t how = GFP_KERNEL | __GFP_ZERO | (mm == &init_mm ? 0 : __GFP_ACCOUNT);
	struct ptdesc *page = pagetable_alloc(how, 0);

	BUILD_BUG_ON(KIND + 3 > BITS_PER_LONG || HOSTED_TABLE_KINDS > 4);
	if (!page)
		return NULL;
	if (!pagetable_pte_ctor(mm, page)) {
		pagetable_free(page);
		return NULL;
	}
	if (mm == &init_mm)
		ptdesc_set_kernel(page);
	page->pt_index = (unsigned long)kind << KIND | ALL_PARTS << OPEN;
	return page;
}

/* Has a table in an open part of a page, under the lock, or NULL when no page has one. */
static void *table_take(struct hosted_tables *tables, enum hosted_table_kind kind)
{
	struct ptdesc *page;
	unsigned long before, parts;
	void *table;

	if (list_empty(&tables->open[kind]))
		return NULL;
	page = virt_to_ptdesc(tables->open[kind].next);
	before = parts_in(page, OPEN);
	table = lowest(page, before);
	parts = parts_of(table, kind);
	parts_go(page, OPEN, USED, parts);
	opened(tables, page, before);
	tables->used += hweight_long(parts);
	return table;
}

void *hosted_table_make(struct mm_struct *mm, enum hosted_table_kind kind)
{
	struct hosted_tables *tables = tables_of(mm);
	struct ptdesc *page;
	unsigned long flags;
	void *table;

	spin_lock_irqsave(&tables->lock, flags);
	table = table_take(tables, kind);
	spin_unlock_irqrestore(&tables->lock, flags);
	if (!table) {
		page = page_make(mm, kind);
		if (!page)
			return NULL;
		spin_lock_irqsave(&tables->lock, flags);
		opened(tables, page, 0);
		tables->pages++;
		/* It may be another page's, where another thread made or left one meanwhile. */
		table = table_take(tables, kind);
		spin_unlock_irqrestore(&tables->lock, flags);
	}
	return memset(table, 0, hosted_table_bytes(kind));
}

/* The page has no table, and is in no list. */
static void page_goes(struct ptdesc *page)
{
	page->__page_mapping = 0;
	page->pt_index = 0;
	pagetable_dtor_free(page);
}

static void page_goes_later(struct rcu_head *head)
{
	page_goes(container_of(head, struct ptdesc, pt_rcu_head));
}

static void mm_goes(struct work_struct *work)
{
	__mmdrop(container_of(work, struct mm_struct, async_put_work));
}

/* As mmdrop(), from where the last one may not end the address space: its end takes locks as a task does. */
static void mm_let_go(struct mm_struct *mm)
{
	if (mm == &init_mm || !atomic_dec_and_test(&mm->mm_count))
		return;
	INIT_WORK(&mm->async_put_work, mm_goes);
	schedule_work(&mm->async_put_work);
}

/* Whoever read what was let go of before the wait began is done. */
static void readers_done(struct rcu_head *head)
{
	struct hosted_tables *tables = container_of(head, struct hosted_tables, readers);
	struct mm_struct *mm = tables == &of_kernel ? &init_mm :
			       container_of(tables, struct mm_struct, context.tables);
	struct ptdesc *page, *next, *go = NULL, *stay = NULL;
	unsigned long flags, before;

	spin_lock_irqsave(&tables->lock, flags);
	for (page = tables->changed; page; page = next) {
		next = (struct ptdesc *)page->__page_mapping;
		before = parts_in(page, OPEN);
		parts_go(page, WAITS, OPEN, parts_in(page, WAITS));
		parts_go(page, LEFT, WAITS, parts_in(page, LEFT));
		if (parts_in(page, USED) || parts_in(page, WAITS)) {
			opened(tables, page, before);
		} else {
			/* Nothing is made in it from here on. */
			page->pt_index &= ~(ALL_PARTS << OPEN);
			opened(tables, page, before);
			tables->pages--;
			page->__page_mapping = (unsigned long)go;
			go = page;
			continue;
		}
		page->__page_mapping = 0;
		if (parts_in(page, WAITS)) {
			page->__page_mapping = (unsigned long)stay;
			stay = page;
		} else {
			page->pt_index &= ~CHANGED;
		}
	}
	tables->changed = stay;
	tables->waits = stay;
	spin_unlock_irqrestore(&tables->lock, flags);

	for (page = go; page; page = next) {
		next = (struct ptdesc *)page->__page_mapping;
		page_goes(page);
	}
	/* The address space is there until this was called for the last time. */
	if (stay)
		call_rcu(&tables->readers, readers_done);
	else
		mm_let_go(mm);
}

/* `is_over`: no table is made for the address space any more. */
static void table_leaves(struct mm_struct *mm, void *table, enum hosted_table_kind kind, bool is_over)
{
	struct hosted_tables *tables = tables_of(mm);
	struct ptdesc *page = virt_to_ptdesc(table);
	unsigned long parts = parts_of(table, kind), before, flags;
	bool goes = false, wait = false;

	spin_lock_irqsave(&tables->lock, flags);
	WARN_ON_ONCE((parts_in(page, USED) & parts) != parts);
	tables->used -= hweight_long(parts);
	if (is_over && !(page->pt_index & CHANGED)) {
		page->pt_index &= ~(parts << USED);
		goes = !parts_in(page, USED);
		if (goes) {
			before = parts_in(page, OPEN);
			page->pt_index &= ~(ALL_PARTS << OPEN);
			opened(tables, page, before);
			tables->pages--;
		}
	} else {
		/* The wait that this begins is for all who may read it. One under way may have begun before. */
		parts_go(page, USED, tables->waits ? LEFT : WAITS, parts);
		if (!(page->pt_index & CHANGED)) {
			page->pt_index |= CHANGED;
			page->__page_mapping = (unsigned long)tables->changed;
			tables->changed = page;
		}
		wait = !tables->waits;
		tables->waits = true;
	}
	spin_unlock_irqrestore(&tables->lock, flags);

	if (goes)
		call_rcu(&page->pt_rcu_head, page_goes_later);
	if (wait) {
		if (mm != &init_mm)
			mmgrab(mm);
		call_rcu(&tables->readers, readers_done);
	}
}

void hosted_table_free(struct mm_struct *mm, void *table, enum hosted_table_kind kind)
{
	table_leaves(mm, table, kind, !atomic_read(&mm->mm_users));
}

void hosted_tables_begin(struct mm_struct *mm)
{
	struct hosted_tables *tables = &mm->context.tables;
	unsigned int kind;

	/* What is there is a copy of the maker's. */
	*tables = (struct hosted_tables){};
	spin_lock_init(&tables->lock);
	for (kind = 0; kind < HOSTED_TABLE_KINDS; kind++)
		INIT_LIST_HEAD(&tables->open[kind]);
}

/* No wait is under way, which would hold the address space. */
void hosted_tables_end(struct mm_struct *mm, void *last)
{
	table_leaves(mm, last, HOSTED_TABLE_ABOVE, true);
	WARN_ON_ONCE(mm->context.tables.pages || mm->context.tables.waits);
}

pmd_t *hosted_pmd_of(struct mm_struct *mm, unsigned long address, unsigned long end, unsigned long *next)
{
	pgd_t *pgd = pgd_offset(mm, address);
	p4d_t *p4d;
	pud_t *pud;

	if (pgd_none(pgdp_get(pgd))) {
		if (next)
			*next = pgd_addr_end(address, end);
		return NULL;
	}
	p4d = p4d_offset(pgd, address);
	if (p4d_none(p4dp_get(p4d))) {
		if (next)
			*next = p4d_addr_end(address, end);
		return NULL;
	}
	pud = pud_offset(p4d, address);
	if (pud_none(pudp_get(pud))) {
		if (next)
			*next = pud_addr_end(address, end);
		return NULL;
	}
	return pmd_offset(pud, address);
}

#ifdef CONFIG_TRANSPARENT_HUGEPAGE
/* The tables of `mm` that huge pages keep are in a list whose links are in the tables themselves. */
void pgtable_trans_huge_deposit(struct mm_struct *mm, pmd_t *pmdp, pgtable_t pgtable)
{
	struct list_head *link = (struct list_head *)pgtable;

	assert_spin_locked(pmd_lockptr(mm, pmdp));
	if (!pmd_huge_pte(mm, pmdp))
		INIT_LIST_HEAD(link);
	else
		list_add(link, (struct list_head *)pmd_huge_pte(mm, pmdp));
	pmd_huge_pte(mm, pmdp) = pgtable;
}

pgtable_t pgtable_trans_huge_withdraw(struct mm_struct *mm, pmd_t *pmdp)
{
	pgtable_t pgtable;
	struct list_head *link;

	assert_spin_locked(pmd_lockptr(mm, pmdp));
	pgtable = pmd_huge_pte(mm, pmdp);
	link = (struct list_head *)pgtable;
	if (list_empty(link)) {
		pmd_huge_pte(mm, pmdp) = NULL;
	} else {
		pmd_huge_pte(mm, pmdp) = (pgtable_t)link->next;
		list_del(link);
	}
	/* It is a table with nothing in it again. */
	memset(link, 0, sizeof(*link));
	return pgtable;
}
#endif
