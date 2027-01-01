/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_PAGE_H
#define _ASM_HOSTED_PAGE_H

#include <linux/const.h>
#include <vdso/page.h>

#ifndef __ASSEMBLY__

/*
 * The kernel's physical memory is one range of the host process's address space, which the
 * host process chooses when it starts. Physical address 0 is the first byte of that range,
 * so a physical address and its kernel address differ by where the range begins.
 */
extern unsigned long hosted_memory_base;

#define PAGE_OFFSET		hosted_memory_base

#define __pa(address)		((unsigned long)(address) - PAGE_OFFSET)
/* The kernel's own data is in its memory too (kernel/vmlinux.lds.S). */
#define __pa_symbol(symbol)	__pa(symbol)
#define __va(physical)		((void *)((unsigned long)(physical) + PAGE_OFFSET))

/* A page the host has no memory behind yet reads as zeros once it has: see mm/own.c. */
void hosted_clear_page(void *page);
#define clear_page(page)	hosted_clear_page(page)
/* A page of a process may be in that process's own memory: see mm/own.c. May sleep. */
void hosted_page_here(const void *page);

/* A copy of a process's own page stays in that process's memory: see mm/own.c. */
void hosted_copy_page(void *to, const void *from);
#define copy_page(to, from)	hosted_copy_page((to), (from))

/*
 * Pages that are cleared for one process alone come from vma_alloc_zeroed_movable_folio(), and
 * the pages of a large folio for one process from clear_user_highpage(). The others are shared
 * memory, which has to be in the kernel's.
 */
#define clear_user_page(page, address, pg)	clear_page(page)
struct page;
void clear_user_highpage(struct page *page, unsigned long address);
#define clear_user_highpage clear_user_highpage
/* The page that is copied may be one of a host file: see mm/uaccess.c. */
void hosted_copy_user_page(void *to, const void *from);
#define copy_user_page(to, from, address, pg)	hosted_copy_user_page(to, from)

typedef struct { unsigned long pte; } pte_t;
typedef struct { unsigned long pmd; } pmd_t;
typedef struct { unsigned long pud; } pud_t;
typedef struct { unsigned long p4d; } p4d_t;
typedef struct { unsigned long pgd; } pgd_t;
typedef struct { unsigned long pgprot; } pgprot_t;
/* A table of pages is a part of a page (mm/tables.c), so it goes by where it is and not by its page. */
typedef pte_t *pgtable_t;

#define HAVE_ARCH_FREE_PAGE
void arch_free_page(struct page *page, int order);
#define HAVE_ARCH_ALLOC_PAGE
void arch_alloc_page(struct page *page, int order);

struct folio;
struct vm_area_struct;
struct folio *vma_alloc_zeroed_movable_folio(struct vm_area_struct *vma, unsigned long address);
#define vma_alloc_zeroed_movable_folio vma_alloc_zeroed_movable_folio

#define pte_val(x)	((x).pte)
#define pmd_val(x)	((x).pmd)
#define pud_val(x)	((x).pud)
#define p4d_val(x)	((x).p4d)
#define pgd_val(x)	((x).pgd)
#define pgprot_val(x)	((x).pgprot)

#define __pte(x)	((pte_t) { (x) })
#define __pmd(x)	((pmd_t) { (x) })
#define __pud(x)	((pud_t) { (x) })
#define __p4d(x)	((p4d_t) { (x) })
#define __pgd(x)	((pgd_t) { (x) })
#define __pgprot(x)	((pgprot_t) { (x) })

#define ARCH_PFN_OFFSET		0UL

#define virt_to_pfn(address)	(__pa(address) >> PAGE_SHIFT)
#define pfn_to_virt(pfn)	__va((unsigned long)(pfn) << PAGE_SHIFT)
#define virt_to_page(address)	pfn_to_page(virt_to_pfn(address))
#define page_to_virt(page)	pfn_to_virt(page_to_pfn(page))
#define virt_addr_valid(address)	pfn_valid(virt_to_pfn(address))

#endif /* __ASSEMBLY__ */

#define VM_DATA_DEFAULT_FLAGS	VM_DATA_FLAGS_NON_EXEC

#include <asm-generic/memory_model.h>
#include <asm-generic/getorder.h>

#endif
