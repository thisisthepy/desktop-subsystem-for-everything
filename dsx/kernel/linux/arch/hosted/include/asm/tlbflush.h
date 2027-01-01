/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_TLBFLUSH_H
#define _ASM_HOSTED_TLBFLUSH_H

/*
 * No processor reads the kernel's page tables: they are the kernel's record of what an
 * address space holds. What takes the place of the translation cache is the memory attached
 * to a compartment, so "flush" here means "detach what the tables no longer say".
 */

#include <linux/types.h>

struct hosted_mapped;
struct hosted_run;
struct mm_struct;
struct page;
struct vm_area_struct;

/*
 * Make what the host holds for `mm` from `start` to `end` what the tables say. A page the
 * tables hold is attached only for what the kernel has already seen done with it: a page
 * that was not used yet is not attached, and one that was not written yet is attached
 * without writing. The first use or write then comes to the kernel as a fault, which is how
 * it learns of them with no processor to mark its tables.
 *
 * This tells of all of it again, for whoever changed what is behind an entry and not the entry.
 */
void hosted_space_sync(struct mm_struct *mm, unsigned long start, unsigned long end);

/* Whether the tables hold a page at `address` that this process has not used yet. */
bool hosted_page_unused(struct mm_struct *mm, unsigned long address);
unsigned long hosted_page_number(struct mm_struct *mm, unsigned long address);
/* Whether they say nothing at all of it, with the lock of the address space. */
bool hosted_page_none(struct mm_struct *mm, unsigned long address);
/* The same without the lock of the address space, with the interrupts off. It may be another a moment later. */
bool hosted_page_none_now(struct mm_struct *mm, unsigned long address);

/* Whether the tables hold a page at `address` attached for `access` (HOSTED_ACCESS_*). */
bool hosted_page_attached(struct mm_struct *mm, unsigned long address, unsigned int access);

/*
 * The process used the page at `address`, which the tables hold now: attach it, and with it the
 * pages around it that they hold and the process has not. With `told`, the host was told of the page
 * itself already, and hears of it again only with others.
 */
void hosted_space_around(struct vm_area_struct *vma, unsigned long address, bool told);
/* The process wrote to the page at `address`, and may write to those around it that are its alone. */
void hosted_space_alone(struct vm_area_struct *vma, unsigned long address);

/*
 * The task entered pages in the tables of `mm` that the host was not told of yet
 * (thread.mapped): it is told now, in one call for pages that lie together. The caller holds the lock
 * of the address space.
 */
void hosted_space_mapped(struct mm_struct *mm, const struct hosted_mapped *mapped);
/*
 * The host is told of the pages of a run that came so far, by a caller that holds the lock of the address
 * space.
 */
void hosted_run_tell(struct mm_struct *mm, struct hosted_run *run);
/* The last page of a run is there: the host is told of them all, and what is left of its pages is free. */
void hosted_run_end(struct mm_struct *mm, struct hosted_run *run);

/*
 * Whether the program has a small page of its own process's at `address` already, and with `write` one that is its
 * alone: the fault asks nothing of the host, and copies nothing. It is what is likely, and decides nothing but the
 * way.
 */
bool hosted_space_has(struct vm_area_struct *vma, unsigned long address, bool write);
/*
 * The same for a fault in memory a driver gave the program whole when it was mapped: with the
 * page, attaches every page of its table that the driver put there. With `told` the fault told the host of
 * the page already. False for other memory.
 */
bool hosted_space_given(struct vm_area_struct *vma, unsigned long address, bool told);
/*
 * The same for a page of a file that is the host's own page and never changes: with the page, maps
 * and attaches the pages of the file around it. False for other memory.
 */
bool hosted_space_shown(struct vm_area_struct *vma, unsigned long address);
/*
 * After a fault that read a page of any other file: where the program goes through the file, maps and attaches
 * more of its pages that are in the kernel's cache than the memory manager did.
 */
void hosted_space_further(struct vm_area_struct *vma, unsigned long address);

/*
 * Whether the tables hold nothing from `start` to `end`. It is what they say at a moment, with nothing
 * held: for whoever only chooses the better of two ways by it.
 */
bool hosted_space_empty(struct mm_struct *mm, unsigned long start, unsigned long end);

/* The kernel's code may change a program's tables in the program's compartment (asm/tlb.h). */
#if defined(CONFIG_HOSTED_DOOR) && defined(CONFIG_HOSTED_LOCK_WAIT)
#define HOSTED_CHANGES_INSIDE
#endif

/*
 * The task changed the tables of `mm` from `start` to `end` so that the process has less there, and the
 * host is to hear of it with what else the task changes (struct mmu_gather). Called with the lock of the
 * table, before it is free again: whoever finds the change can find then that the host does not know yet.
 */
void hosted_gather_add(struct mm_struct *mm, unsigned long start, unsigned long end);
/* The host was told of all the task changed from `start` to `end`. */
void hosted_gather_told(struct mm_struct *mm, unsigned long start, unsigned long end);
/* Whether the task took an entry out of the tables of `mm` and has not told of it yet. */
bool hosted_gathers(const struct mm_struct *mm);
/* Tells it, and waits until the process has none of what was taken from it there. */
struct mmu_gather;
void hosted_gather_flush(struct mmu_gather *tlb, unsigned long start, unsigned long end);
/* The same for what the task changed and for what others did who have not told the host yet. */
void hosted_gather_flush_all(struct mmu_gather *tlb);
/* The pages of a flush are let go of next. */
void hosted_pages_go(void);

void flush_tlb_all(void);
void flush_tlb_mm(struct mm_struct *mm);
void flush_tlb_page(struct vm_area_struct *vma, unsigned long address);
void flush_tlb_range(struct vm_area_struct *vma, unsigned long start, unsigned long end);
void flush_tlb_kernel_range(unsigned long start, unsigned long end);

#endif
