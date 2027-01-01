/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_PGALLOC_H
#define _ASM_HOSTED_PGALLOC_H

#include <linux/mm.h>

/*
 * A table of the kind for `mm`, with nothing in it, or NULL (mm/tables.c). It may wait for memory. And
 * its end: whoever still reads it without a lock, under RCU or with interrupts off, can go on.
 */
void *hosted_table_make(struct mm_struct *mm, enum hosted_table_kind kind);
void hosted_table_free(struct mm_struct *mm, void *table, enum hosted_table_kind kind);

/* `mm` begins, before it has any table, and is over, with `last`, a table above, the only one it still has. */
void hosted_tables_begin(struct mm_struct *mm);
void hosted_tables_end(struct mm_struct *mm, void *last);

/* How long a table of a kind is. */
static inline unsigned long hosted_table_bytes(enum hosted_table_kind kind)
{
	return kind == HOSTED_TABLE_ABOVE ? HOSTED_TABLE_MOST : HOSTED_TABLE_LEAST;
}

#define HOSTED_TABLE(name, up, entries, kind)								\
static inline name##_t *name##_make(struct mm_struct *mm)					\
{												\
	BUILD_BUG_ON((entries) * sizeof(name##_t) !=						\
		     ((kind) == HOSTED_TABLE_ABOVE ? HOSTED_TABLE_MOST : HOSTED_TABLE_LEAST));	\
	return hosted_table_make(mm, kind);							\
}												\
static inline void name##_free(struct mm_struct *mm, name##_t *table)				\
{												\
	hosted_table_free(mm, table, kind);							\
}												\
static inline void up##_set_table(up##_t *entry, const void *table)				\
{												\
	set_##up(entry, __##up(__pa(table) | _PAGE_TABLE));					\
}

HOSTED_TABLE(pte, pmd, PTRS_PER_PTE, HOSTED_TABLE_LOW)
HOSTED_TABLE(pmd, pud, PTRS_PER_PMD, HOSTED_TABLE_LOW)
HOSTED_TABLE(pud, p4d, PTRS_PER_PUD, HOSTED_TABLE_ABOVE)
HOSTED_TABLE(p4d, pgd, PTRS_PER_P4D, HOSTED_TABLE_ABOVE)

#define pte_alloc_one(mm)			pte_make(mm)
#define pte_alloc_one_kernel(mm)		pte_make(mm)
#define pte_free_kernel(mm, pte)		pte_free(mm, pte)
#define pmd_alloc_one(mm, address)		pmd_make(mm)
#define pud_alloc_one(mm, address)		pud_make(mm)
#define p4d_alloc_one(mm, address)		p4d_make(mm)

/* Who collapses pages into a huge one frees their table so: every table goes that way. */
#define pte_free_defer(mm, pte)			pte_free(mm, pte)

static inline void pmd_populate_kernel(struct mm_struct *mm, pmd_t *pmd, pte_t *pte)
{
	pmd_set_table(pmd, pte);
}

static inline void pmd_populate(struct mm_struct *mm, pmd_t *pmd, pgtable_t pte)
{
	pmd_set_table(pmd, pte);
}

static inline void pud_populate(struct mm_struct *mm, pud_t *pud, pmd_t *pmd)
{
	pud_set_table(pud, pmd);
}

static inline void p4d_populate(struct mm_struct *mm, p4d_t *p4d, pud_t *pud)
{
	p4d_set_table(p4d, pud);
}

static inline void pgd_populate(struct mm_struct *mm, pgd_t *pgd, p4d_t *p4d)
{
	pgd_set_table(pgd, p4d);
}

static inline pgd_t *pgd_alloc(struct mm_struct *mm)
{
	BUILD_BUG_ON(PTRS_PER_PGD * sizeof(pgd_t) != HOSTED_TABLE_MOST);
	hosted_tables_begin(mm);
	return hosted_table_make(mm, HOSTED_TABLE_ABOVE);
}

static inline void pgd_free(struct mm_struct *mm, pgd_t *pgd)
{
	hosted_tables_end(mm, pgd);
}

/* Nothing but the kernel's own code reads a table, so it need not wait for the host to hear of the change. */
#define __pte_free_tlb(tlb, pte, address)	pte_free((tlb)->mm, pte)
#define __pmd_free_tlb(tlb, pmd, address)	pmd_free((tlb)->mm, pmd)
#define __pud_free_tlb(tlb, pud, address)	pud_free((tlb)->mm, pud)
#define __p4d_free_tlb(tlb, p4d, address)	p4d_free((tlb)->mm, p4d)

#endif
