/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_TLB_H
#define _ASM_HOSTED_TLB_H

/*
 * How the kernel gathers what it changes in a program's tables, to tell of it at once. Where its code
 * runs in the program's compartment, it looks at what the changes come to: most of an mprotect() ends
 * there, as the host has nothing to do for it, or only has to have pages written no more (mm/space.c).
 *
 * The kernel asks for a flush of the whole address space when more than one task changed it at the same
 * time: each may have found an entry that the other one took away and has not told of yet, and is to go on
 * only once the process has nothing there. It does not know where the others are, so it takes all. Here
 * each says where it is as it changes an entry, and that is what a flush of all goes through.
 */

#include <asm/page.h>
#include <asm/tlbflush.h>
#include <asm/walks.h>

struct mmu_gather;
#define tlb_flush tlb_flush
static inline void tlb_flush(struct mmu_gather *tlb);

#ifdef HOSTED_CHANGES_INSIDE

/* The entry of a page went from `was` to `is`: whether the host is to hear of it. */
bool hosted_entry_changed(pte_t was, pte_t is);
/* An entry was taken out of its table. */
void hosted_entry_gone(void);
/*
 * The pages whose entries changed from `start` to `end` lost at most the right to be written, and the
 * program's process hears of that without the host. False when the host is to be told as of any change.
 */
bool hosted_space_not_written(struct mm_struct *mm, unsigned long start, unsigned long end);
/*
 * Has the program's process give back the pages of its own that `tlb` is about to free, once the host was told
 * that they are gone from where they were. Those that the host has more to do with stay for it, as each is freed
 * (mm/own.c).
 */
void hosted_pages_leave(struct mmu_gather *tlb);

#define pte_needs_flush(was, is)			hosted_entry_changed(was, is)

#else

static inline void hosted_entry_gone(void)
{
}

static inline void hosted_pages_leave(struct mmu_gather *tlb)
{
}

static inline bool hosted_space_not_written(struct mm_struct *mm, unsigned long start,
					    unsigned long end)
{
	return false;
}

#endif

/* An entry was taken out of its table, whose lock is held. */
#define __tlb_remove_tlb_entry(tlb, ptep, address)					\
	do {										\
		(void)(ptep);								\
		hosted_entry_gone();							\
		hosted_gather_add((tlb)->mm, address, (address) + PAGE_SIZE);		\
	} while (0)
#define __tlb_remove_pmd_tlb_entry(tlb, pmdp, address)					\
	hosted_gather_add((tlb)->mm, address, (address) + PMD_SIZE)

#include <asm-generic/tlb.h>

static inline void tlb_flush(struct mmu_gather *tlb)
{
	/* Nobody but an architecture's own code asks for need_flush_all, and this one does not. */
	if (tlb->fullmm) {
		hosted_gather_flush_all(tlb);
		return;
	}
	if (!tlb->end)
		return;
	/* The pages are only not to be written. */
	if (tlb->cleared_ptes && !tlb->cleared_pmds && !tlb->cleared_puds && !tlb->cleared_p4ds &&
	    !tlb->freed_tables && !tlb->unshared_tables &&
	    hosted_space_not_written(tlb->mm, tlb->start, tlb->end)) {
		hosted_gather_told(tlb->mm, tlb->start, tlb->end);
		return;
	}
	hosted_walks_gone(tlb->mm, tlb->start, tlb->end);
	/*
	 * Tables that are empty go, and what was in them was told of with the mapping that it was of. No processor of a
	 * program's reads these tables, so there is nothing to say. The range is that of whole tables besides, and may
	 * begin before what the call names.
	 */
	if (tlb->freed_tables && !tlb->cleared_ptes && !hosted_gathers(tlb->mm))
		return;
	hosted_gather_flush(tlb, tlb->start, tlb->end);
	if (tlb->active && tlb->active->nr)
		hosted_pages_go();
}

#endif
