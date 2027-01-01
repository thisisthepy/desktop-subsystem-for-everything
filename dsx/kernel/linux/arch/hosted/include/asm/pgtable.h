/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_PGTABLE_H
#define _ASM_HOSTED_PGTABLE_H

#include <linux/const.h>
#include <asm/page.h>

/*
 * The page tables are the kernel's own record of an address space. No processor walks them:
 * a guest process's memory is what the host attached to its compartment, and the kernel
 * tells the host when the record changes. So the format of an entry and how many a table has are
 * the kernel's to choose.
 *
 * A processor's table is a page, of 512 entries. A program has a little here and a little there, and most
 * of such a table says nothing: at rest one of Android's had 86 entries on average, and all of them together took
 * 20 MiB. A table of pages has 64 entries here, which is 512 bytes for each 256 KiB in which a program has
 * something, and one of those tables has as many, for each 16 MiB. The levels above have 256 entries
 * each. Together the five cover 48 bits: the 47 of an x86-64 process, and the 48 of an ARM64 one. Several
 * tables of one address space lie in a page (mm/tables.c).
 */

#define PGDIR_SHIFT		40
#define PGDIR_SIZE		(_AC(1, UL) << PGDIR_SHIFT)
#define PGDIR_MASK		(~(PGDIR_SIZE - 1))
#define PTRS_PER_PGD		256

#define P4D_SHIFT		32
#define P4D_SIZE		(_AC(1, UL) << P4D_SHIFT)
#define P4D_MASK		(~(P4D_SIZE - 1))
#define PTRS_PER_P4D		256

#define PUD_SHIFT		24
#define PUD_SIZE		(_AC(1, UL) << PUD_SHIFT)
#define PUD_MASK		(~(PUD_SIZE - 1))
#define PTRS_PER_PUD		256

#define PMD_SHIFT		18
#define PMD_SIZE		(_AC(1, UL) << PMD_SHIFT)
#define PMD_MASK		(~(PMD_SIZE - 1))
#define PTRS_PER_PMD		64

/* A huge page is what one table's entry covers. Nobody gets one unless it is asked for. */
#define HPAGE_SHIFT		PMD_SHIFT
#define HPAGE_SIZE		(_AC(1, UL) << HPAGE_SHIFT)
#define HPAGE_MASK		(~(HPAGE_SIZE - 1))

#define PTRS_PER_PTE		64

/* The least that a table takes, and what each begins at a multiple of. An entry's bits are below that. */
#define HOSTED_TABLE_LEAST	_AC(512, UL)
#define HOSTED_TABLE_MOST	_AC(2048, UL)
#define HOSTED_TABLE_MASK	(~(HOSTED_TABLE_LEAST - 1))

#ifdef CONFIG_HOSTED_ARM64
#define USER_PTRS_PER_PGD	256
#else
#define USER_PTRS_PER_PGD	128
#endif
#define FIRST_USER_ADDRESS	0UL

/* x86-64 has flags of mmap that say where a mapping goes (mm/places_x86_64.c). */
#ifndef CONFIG_HOSTED_ARM64
#define HAVE_ARCH_UNMAPPED_AREA
#define HAVE_ARCH_UNMAPPED_AREA_TOPDOWN
#endif

/* A page's entry: the page frame number above the low twelve bits, which are these. */
#define _PAGE_PRESENT		(_AC(1, UL) << 0)
#define _PAGE_WRITE		(_AC(1, UL) << 1)
#define _PAGE_EXEC		(_AC(1, UL) << 2)
#define _PAGE_ACCESSED		(_AC(1, UL) << 3)
#define _PAGE_DIRTY		(_AC(1, UL) << 4)
#define _PAGE_SPECIAL		(_AC(1, UL) << 5)
/* A program asked to hear of the next write: until then the page is not to be written. */
#define _PAGE_UFFD_WP		(_AC(1, UL) << 6)
/* A page that is there and that the process may not touch at all. */
#define _PAGE_PROTNONE		(_AC(1, UL) << 7)
/*
 * In the entry of a page that is there: the host was told of just this entry last, so that nothing is
 * to be said of it again. Only who tells the host writes it (mm/space.c), beside whoever changes the
 * entry, and every entry that is written anew comes without it. It is no part of what the entry says.
 */
#define _PAGE_TOLD		(_AC(1, UL) << 9)
/* In an entry that is not present and not empty: the swap entry is held by one owner. */
#define _PAGE_SWP_EXCLUSIVE	(_AC(1, UL) << 1)
/* And what _PAGE_UFFD_WP says of a page that is there. */
#define _PAGE_SWP_UFFD_WP	(_AC(1, UL) << 8)

/* A table's entry: where the next table is, and this bit. */
#define _PAGE_TABLE		(_AC(1, UL) << 0)
/*
 * A table's entry that is a page itself, of PMD_SIZE (a transparent huge page): the bits of a
 * page's entry, and this one. It stays when the entry is made invalid for a moment
 * (pmdp_invalidate()), so the entry is still taken for a page and not for a place in swap.
 */
#define _PAGE_HUGE		(_AC(1, UL) << 8)

#define PFN_PTE_SHIFT		PAGE_SHIFT
#define _PAGE_CHG_MASK		\
	(PAGE_MASK | _PAGE_ACCESSED | _PAGE_DIRTY | _PAGE_SPECIAL | _PAGE_UFFD_WP)

#define PAGE_NONE		__pgprot(_PAGE_PROTNONE | _PAGE_ACCESSED)
#define PAGE_READONLY		__pgprot(_PAGE_PRESENT | _PAGE_ACCESSED)
#define PAGE_READONLY_EXEC	__pgprot(_PAGE_PRESENT | _PAGE_ACCESSED | _PAGE_EXEC)
#define PAGE_SHARED		__pgprot(_PAGE_PRESENT | _PAGE_ACCESSED | _PAGE_WRITE)
#define PAGE_SHARED_EXEC	\
	__pgprot(_PAGE_PRESENT | _PAGE_ACCESSED | _PAGE_WRITE | _PAGE_EXEC)
#define PAGE_KERNEL		\
	__pgprot(_PAGE_PRESENT | _PAGE_ACCESSED | _PAGE_DIRTY | _PAGE_WRITE)
#define PAGE_KERNEL_EXEC	\
	__pgprot(_PAGE_PRESENT | _PAGE_ACCESSED | _PAGE_DIRTY | _PAGE_WRITE | _PAGE_EXEC)

#ifndef __ASSEMBLER__

extern pgd_t swapper_pg_dir[PTRS_PER_PGD];
extern unsigned long empty_zero_page[PAGE_SIZE / sizeof(unsigned long)];

#define ZERO_PAGE(address)	virt_to_page(empty_zero_page)

/*
 * Where the kernel's records of its pages are: the record of page 0 first, and so on. They are
 * at the start of the range the host gave for the kernel's own mappings.
 */
extern unsigned long hosted_vmemmap_start;
extern unsigned long hosted_vmemmap_end;

#define vmemmap			((struct page *)hosted_vmemmap_start)

/*
 * Where the kernel maps memory that is not its physical memory in order: the rest of that
 * range. The host process chooses the range when it starts, as it chooses where physical
 * memory is.
 */
extern unsigned long hosted_vmalloc_start;
extern unsigned long hosted_vmalloc_end;

#define VMALLOC_START		hosted_vmalloc_start
#define VMALLOC_END		hosted_vmalloc_end

#define pte_ERROR(e)	pr_err("%s:%d: bad pte %016lx\n", __FILE__, __LINE__, pte_val(e))
#define pmd_ERROR(e)	pr_err("%s:%d: bad pmd %016lx\n", __FILE__, __LINE__, pmd_val(e))
#define pud_ERROR(e)	pr_err("%s:%d: bad pud %016lx\n", __FILE__, __LINE__, pud_val(e))
#define p4d_ERROR(e)	pr_err("%s:%d: bad p4d %016lx\n", __FILE__, __LINE__, p4d_val(e))
#define pgd_ERROR(e)	pr_err("%s:%d: bad pgd %016lx\n", __FILE__, __LINE__, pgd_val(e))

/* Pages. */

static inline int pte_none(pte_t pte)		{ return pte_val(pte) == 0; }
static inline int pte_present(pte_t pte)
{
	return (pte_val(pte) & (_PAGE_PRESENT | _PAGE_PROTNONE)) != 0;
}
static inline int pte_write(pte_t pte)		{ return pte_val(pte) & _PAGE_WRITE; }
static inline int pte_exec(pte_t pte)		{ return pte_val(pte) & _PAGE_EXEC; }
static inline int pte_dirty(pte_t pte)		{ return pte_val(pte) & _PAGE_DIRTY; }
static inline int pte_young(pte_t pte)		{ return pte_val(pte) & _PAGE_ACCESSED; }
static inline int pte_special(pte_t pte)	{ return pte_val(pte) & _PAGE_SPECIAL; }

static inline pte_t pte_wrprotect(pte_t pte)	{ return __pte(pte_val(pte) & ~_PAGE_WRITE); }
static inline pte_t pte_mkclean(pte_t pte)	{ return __pte(pte_val(pte) & ~_PAGE_DIRTY); }
static inline pte_t pte_mkold(pte_t pte)	{ return __pte(pte_val(pte) & ~_PAGE_ACCESSED); }
/*
 * A page that mremap moved is attached nowhere at its new address, whatever was done with it at the
 * old one. Its entry says so, and the first touch near it attaches it with the others
 * (hosted_space_around): each would be a fault of its own else. An entry of a page that is on the
 * swap or on its way elsewhere has other things in these bits.
 */
#define __HAVE_ARCH_MOVE_PTE
#define move_pte(pte, old_addr, new_addr)	(pte_present(pte) ? pte_mkold(pte) : (pte))
static inline pte_t pte_mkwrite_novma(pte_t pte) { return __pte(pte_val(pte) | _PAGE_WRITE); }
static inline pte_t pte_mkdirty(pte_t pte)	{ return __pte(pte_val(pte) | _PAGE_DIRTY); }
static inline pte_t pte_mkyoung(pte_t pte)	{ return __pte(pte_val(pte) | _PAGE_ACCESSED); }
static inline pte_t pte_mkspecial(pte_t pte)	{ return __pte(pte_val(pte) | _PAGE_SPECIAL); }

#ifdef CONFIG_HAVE_ARCH_USERFAULTFD_WP
static inline int pte_uffd_wp(pte_t pte)	{ return !!(pte_val(pte) & _PAGE_UFFD_WP); }
static inline pte_t pte_mkuffd_wp(pte_t pte)
{
	return pte_wrprotect(__pte(pte_val(pte) | _PAGE_UFFD_WP));
}
static inline pte_t pte_clear_uffd_wp(pte_t pte)
{
	return __pte(pte_val(pte) & ~_PAGE_UFFD_WP);
}
#ifdef CONFIG_TRANSPARENT_HUGEPAGE
/* A huge page's entry says it as a page's does. */
static inline int pmd_uffd_wp(pmd_t pmd)	{ return !!(pmd_val(pmd) & _PAGE_UFFD_WP); }
static inline pmd_t pmd_mkuffd_wp(pmd_t pmd)
{
	return __pmd((pmd_val(pmd) | _PAGE_UFFD_WP) & ~_PAGE_WRITE);
}
static inline pmd_t pmd_clear_uffd_wp(pmd_t pmd)
{
	return __pmd(pmd_val(pmd) & ~_PAGE_UFFD_WP);
}
static inline int pmd_swp_uffd_wp(pmd_t pmd)	{ return !!(pmd_val(pmd) & _PAGE_SWP_UFFD_WP); }
static inline pmd_t pmd_swp_mkuffd_wp(pmd_t pmd)
{
	return __pmd(pmd_val(pmd) | _PAGE_SWP_UFFD_WP);
}
static inline pmd_t pmd_swp_clear_uffd_wp(pmd_t pmd)
{
	return __pmd(pmd_val(pmd) & ~_PAGE_SWP_UFFD_WP);
}
#else
/* No table's entry is a page. */
static inline int pmd_uffd_wp(pmd_t pmd)	{ return 0; }
#endif
#endif

static inline unsigned long pte_pfn(pte_t pte)
{
	return pte_val(pte) >> PFN_PTE_SHIFT;
}

static inline pte_t pfn_pte(unsigned long pfn, pgprot_t prot)
{
	return __pte((pfn << PFN_PTE_SHIFT) | pgprot_val(prot));
}

#define pte_page(pte)	pfn_to_page(pte_pfn(pte))

static inline pte_t pte_modify(pte_t pte, pgprot_t prot)
{
	return __pte((pte_val(pte) & _PAGE_CHG_MASK) | pgprot_val(prot));
}

/* The bit is a part of the place of an entry that is in swap. */
static inline pte_t pte_untold(pte_t pte)
{
	return pte_val(pte) & _PAGE_PRESENT ? __pte(pte_val(pte) & ~_PAGE_TOLD) : pte;
}

static inline void set_pte(pte_t *ptep, pte_t pte)
{
	WRITE_ONCE(*ptep, pte_untold(pte));
}

#define __HAVE_ARCH_PTE_SAME
static inline int pte_same(pte_t one, pte_t other)
{
	return pte_val(pte_untold(one)) == pte_val(pte_untold(other));
}

static inline void pte_clear(struct mm_struct *mm, unsigned long address, pte_t *ptep)
{
	set_pte(ptep, __pte(0));
}

/* Tables. */

static inline void set_pmd(pmd_t *pmdp, pmd_t pmd)	{ *pmdp = pmd; }
static inline void set_pud(pud_t *pudp, pud_t pud)	{ *pudp = pud; }
static inline void set_p4d(p4d_t *p4dp, p4d_t p4d)	{ *p4dp = p4d; }
static inline void set_pgd(pgd_t *pgdp, pgd_t pgd)	{ *pgdp = pgd; }

static inline int pmd_none(pmd_t pmd)		{ return pmd_val(pmd) == 0; }
static inline int pmd_present(pmd_t pmd)
{
	return (pmd_val(pmd) & (_PAGE_TABLE | _PAGE_PROTNONE | _PAGE_HUGE)) != 0;
}
#define pmd_leaf pmd_leaf
static inline bool pmd_leaf(pmd_t pmd)		{ return pmd_val(pmd) & _PAGE_HUGE; }
static inline int pmd_bad(pmd_t pmd)
{
	return (pmd_val(pmd) & (_PAGE_TABLE | _PAGE_HUGE)) != _PAGE_TABLE;
}
static inline void pmd_clear(pmd_t *pmdp)	{ set_pmd(pmdp, __pmd(0)); }

static inline int pud_none(pud_t pud)		{ return pud_val(pud) == 0; }
static inline int pud_present(pud_t pud)	{ return pud_val(pud) & _PAGE_TABLE; }
static inline int pud_bad(pud_t pud)		{ return !pud_present(pud); }
static inline void pud_clear(pud_t *pudp)	{ set_pud(pudp, __pud(0)); }

static inline int p4d_none(p4d_t p4d)		{ return p4d_val(p4d) == 0; }
static inline int p4d_present(p4d_t p4d)	{ return p4d_val(p4d) & _PAGE_TABLE; }
static inline int p4d_bad(p4d_t p4d)		{ return !p4d_present(p4d); }
static inline void p4d_clear(p4d_t *p4dp)	{ set_p4d(p4dp, __p4d(0)); }

static inline int pgd_none(pgd_t pgd)		{ return pgd_val(pgd) == 0; }
static inline int pgd_present(pgd_t pgd)	{ return pgd_val(pgd) & _PAGE_TABLE; }
static inline int pgd_bad(pgd_t pgd)		{ return !pgd_present(pgd); }
static inline void pgd_clear(pgd_t *pgdp)	{ set_pgd(pgdp, __pgd(0)); }

static inline unsigned long pmd_page_vaddr(pmd_t pmd)
{
	return (unsigned long)__va(pmd_val(pmd) & HOSTED_TABLE_MASK);
}

/* The table that a table's entry names, for who frees it or moves it. */
#define pmd_pgtable(pmd)	((pgtable_t)pmd_page_vaddr(pmd))

static inline pmd_t *pud_pgtable(pud_t pud)
{
	return __va(pud_val(pud) & HOSTED_TABLE_MASK);
}

static inline pud_t *p4d_pgtable(p4d_t p4d)
{
	return __va(p4d_val(p4d) & HOSTED_TABLE_MASK);
}

static inline unsigned long pgd_page_vaddr(pgd_t pgd)
{
	return (unsigned long)__va(pgd_val(pgd) & HOSTED_TABLE_MASK);
}

#define pgd_page(pgd)		pfn_to_page(pgd_val(pgd) >> PAGE_SHIFT)

static inline unsigned long p4d_index(unsigned long address)
{
	return (address >> P4D_SHIFT) & (PTRS_PER_P4D - 1);
}

static inline p4d_t *p4d_offset(pgd_t *pgdp, unsigned long address)
{
	return (p4d_t *)pgd_page_vaddr(*pgdp) + p4d_index(address);
}

#define pmd_pfn(pmd)	(pmd_val(pmd) >> PAGE_SHIFT)
#define pmd_page(pmd)	pfn_to_page(pmd_pfn(pmd))

/*
 * The entry of the page at `address` in the huge page whose table's entry is `pmd` (pmd_leaf()):
 * the huge page's bits, and that page's frame.
 */
static inline pte_t hosted_huge_pte(pmd_t pmd, unsigned long address)
{
	return __pte((pmd_val(pmd) & ~_PAGE_HUGE) + (address & ~PMD_MASK & PAGE_MASK));
}

#ifdef CONFIG_TRANSPARENT_HUGEPAGE
/*
 * A transparent huge page: a table's entry that is a page's entry with _PAGE_HUGE. Its bits mean
 * what they mean in a page's entry, for all PTRS_PER_PTE pages it covers, and the host is told of
 * it as of that many pages in a row (mm/space.c).
 */
#define pmd_pte(pmd)		__pte(pmd_val(pmd) & ~_PAGE_HUGE)
#define pte_pmd(pte)		__pmd(pte_val(pte) | _PAGE_HUGE)
static inline int pmd_trans_huge(pmd_t pmd)	{ return pmd_leaf(pmd); }
static inline pmd_t pmd_mkhuge(pmd_t pmd)	{ return __pmd(pmd_val(pmd) | _PAGE_HUGE); }
static inline pmd_t pfn_pmd(unsigned long pfn, pgprot_t prot)
{
	return __pmd((pfn << PAGE_SHIFT) | pgprot_val(prot));
}
#define pmd_pgprot pmd_pgprot
static inline pgprot_t pmd_pgprot(pmd_t pmd)
{
	return __pgprot(pmd_val(pmd) & ~PAGE_MASK & ~_PAGE_HUGE);
}
static inline pmd_t pmd_modify(pmd_t pmd, pgprot_t prot)
{
	return __pmd((pmd_val(pmd) & (_PAGE_CHG_MASK | _PAGE_HUGE)) | pgprot_val(prot));
}
/* Not a page the process may touch for now, and still a huge page's entry. */
static inline pmd_t pmd_mkinvalid(pmd_t pmd)
{
	return __pmd(pmd_val(pmd) & ~(_PAGE_PRESENT | _PAGE_PROTNONE));
}
#define pmd_write pmd_write
static inline int pmd_write(pmd_t pmd)		{ return pte_write(pmd_pte(pmd)); }
#define pmd_dirty pmd_dirty
static inline int pmd_dirty(pmd_t pmd)		{ return pte_dirty(pmd_pte(pmd)); }
/*
 * A page the kernel holds for a device or for a call the host makes with its address
 * (pin_user_pages) is in use for as long: it does not grow old, so the process keeps it attached.
 */
#define __HAVE_ARCH_PTEP_TEST_AND_CLEAR_YOUNG
int ptep_test_and_clear_young(struct vm_area_struct *vma, unsigned long address, pte_t *ptep);
#ifdef CONFIG_TRANSPARENT_HUGEPAGE
#define __HAVE_ARCH_PMDP_TEST_AND_CLEAR_YOUNG
int pmdp_test_and_clear_young(struct vm_area_struct *vma, unsigned long address, pmd_t *pmdp);
#endif

#define pmd_young pmd_young
static inline int pmd_young(pmd_t pmd)		{ return pte_young(pmd_pte(pmd)); }
static inline pmd_t pmd_mkold(pmd_t pmd)	{ return pte_pmd(pte_mkold(pmd_pte(pmd))); }
static inline pmd_t pmd_mkyoung(pmd_t pmd)	{ return pte_pmd(pte_mkyoung(pmd_pte(pmd))); }
static inline pmd_t pmd_mkclean(pmd_t pmd)	{ return pte_pmd(pte_mkclean(pmd_pte(pmd))); }
static inline pmd_t pmd_mkdirty(pmd_t pmd)	{ return pte_pmd(pte_mkdirty(pmd_pte(pmd))); }
static inline pmd_t pmd_wrprotect(pmd_t pmd)	{ return pte_pmd(pte_wrprotect(pmd_pte(pmd))); }
static inline pmd_t pmd_mkwrite_novma(pmd_t pmd)
{
	return pte_pmd(pte_mkwrite_novma(pmd_pte(pmd)));
}
#endif /* CONFIG_TRANSPARENT_HUGEPAGE */
#define pud_pfn(pud)	(pud_val(pud) >> PAGE_SHIFT)
#define pud_page(pud)	pfn_to_page(pud_pfn(pud))
#define p4d_page(p4d)	pfn_to_page(p4d_val(p4d) >> PAGE_SHIFT)

/*
 * An entry that is not present and not empty names a place in swap: the type in bits 2 to 6,
 * the offset from bit 9. Bits 0 and 7 stay clear, so the entry is never taken for a page.
 */
#define __swp_type(entry)		(((entry).val >> 2) & 0x1f)
#define __swp_offset(entry)		((entry).val >> 9)
#define __swp_entry(type, offset)	((swp_entry_t) { ((type) << 2) | ((offset) << 9) })
#define __pte_to_swp_entry(pte)		\
	((swp_entry_t) { pte_val(pte) & ~(_PAGE_SWP_EXCLUSIVE | _PAGE_SWP_UFFD_WP) })
#define __swp_entry_to_pte(entry)	__pte((entry).val)
#define MAX_SWAPFILES_CHECK()		BUILD_BUG_ON(MAX_SWAPFILES_SHIFT > 5)

static inline bool pte_swp_exclusive(pte_t pte)
{
	return pte_val(pte) & _PAGE_SWP_EXCLUSIVE;
}

static inline pte_t pte_swp_mkexclusive(pte_t pte)
{
	return __pte(pte_val(pte) | _PAGE_SWP_EXCLUSIVE);
}

static inline pte_t pte_swp_clear_exclusive(pte_t pte)
{
	return __pte(pte_val(pte) & ~_PAGE_SWP_EXCLUSIVE);
}

#ifdef CONFIG_HAVE_ARCH_USERFAULTFD_WP
static inline int pte_swp_uffd_wp(pte_t pte)
{
	return !!(pte_val(pte) & _PAGE_SWP_UFFD_WP);
}

static inline pte_t pte_swp_mkuffd_wp(pte_t pte)
{
	return __pte(pte_val(pte) | _PAGE_SWP_UFFD_WP);
}

static inline pte_t pte_swp_clear_uffd_wp(pte_t pte)
{
	return __pte(pte_val(pte) & ~_PAGE_SWP_UFFD_WP);
}
#endif

struct mm_struct;
struct vm_area_struct;
struct vm_fault;

/*
 * The table of `mm` in whose entries the tables of pages around `address` are, at the entry for that address.
 * NULL where there is none: `next`, if it is not NULL, is then where another one may begin, or `end`.
 */
pmd_t *hosted_pmd_of(struct mm_struct *mm, unsigned long address, unsigned long end, unsigned long *next);

/* What a huge page keeps for the time it is split: a table of pages, as others in a list (mm/tables.c). */
#ifdef CONFIG_TRANSPARENT_HUGEPAGE
#define __HAVE_ARCH_PGTABLE_DEPOSIT
#define __HAVE_ARCH_PGTABLE_WITHDRAW
void pgtable_trans_huge_deposit(struct mm_struct *mm, pmd_t *pmdp, pgtable_t pgtable);
pgtable_t pgtable_trans_huge_withdraw(struct mm_struct *mm, pmd_t *pmdp);
#endif

/* The tables now say a page is there: attach it to the address space's compartments. */
void update_mmu_cache_range(struct vm_fault *fault, struct vm_area_struct *vma,
			    unsigned long address, pte_t *ptep, unsigned int count);

#define update_mmu_cache(vma, address, ptep) \
	update_mmu_cache_range(NULL, vma, address, ptep, 1)

/*
 * On ARM64 the pages a process runs as code are brought to the processors that fetch
 * instructions as they are mapped (mm/code_arm64.c).
 */
#ifdef CONFIG_HOSTED_ARM64
void hosted_code_mapped(struct vm_area_struct *vma, pte_t *ptep, unsigned int count);
void hosted_code_mapped_pmd(struct vm_area_struct *vma, pmd_t *pmdp);
#else
static inline void hosted_code_mapped(struct vm_area_struct *vma, pte_t *ptep,
				      unsigned int count)
{
}

static inline void hosted_code_mapped_pmd(struct vm_area_struct *vma, pmd_t *pmdp)
{
}
#endif

#ifdef CONFIG_TRANSPARENT_HUGEPAGE
struct mm_struct;
static inline void set_pmd_at(struct mm_struct *mm, unsigned long address, pmd_t *pmdp,
			      pmd_t pmd)
{
	set_pmd(pmdp, pmd);
}
/* The tables now say a huge page is there: as update_mmu_cache_range(), for all its pages. */
void update_mmu_cache_pmd(struct vm_area_struct *vma, unsigned long address, pmd_t *pmdp);
/*
 * Nothing but the kernel writes an entry, under the table's lock, so the generic way of putting
 * one in place of another is the whole of it.
 */
#define pmdp_establish generic_pmdp_establish

/*
 * A huge page is taken out of the table, which whoever looks without the lock may find at once: that
 * the host does not know yet is there to be found before it (hosted_gather_add()).
 */
#define __HAVE_ARCH_PMDP_HUGE_GET_AND_CLEAR_FULL
pmd_t pmdp_huge_get_and_clear_full(struct vm_area_struct *vma, unsigned long address, pmd_t *pmdp,
				   int full);
#endif

/* As the generic one, but others can find that the host is yet to hear of it (hosted_gather_add()). */
#define modify_prot_commit_ptes modify_prot_commit_ptes
void modify_prot_commit_ptes(struct vm_area_struct *vma, unsigned long address, pte_t *ptep,
			     pte_t was, pte_t is, unsigned int count);

/*
 * A fault on a page the tables already hold takes nothing away: whoever handles the fault
 * brings the host in step with the tables.
 */
#define flush_tlb_fix_spurious_fault(vma, address, ptep) do { } while (0)

#endif /* __ASSEMBLER__ */

#endif
