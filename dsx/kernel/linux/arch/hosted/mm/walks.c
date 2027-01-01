// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * New memory that a program writes from one end to the other, as one does that reads a large file into
 * memory or fills a large array.
 *
 * Each touch of a new page is a way to the kernel and a call of the host's that has the page be there. The
 * host takes little longer for many pages in one call than for one. So once a program has written new pages
 * one after the other for a while, the kernel brings those behind the one it touches as well, in one run
 * (struct hosted_run): two pages after eight, then more by and by, up to 2 MiB (hosted_walk_step()). A program
 * that touches here and there never gets more than the page it touched, since no touch follows on another.
 *
 * They are pages like all others, each by itself, and no large folio. So a fork, a change of what may be
 * done with some of them, a part that is given back and a transfer that holds some of them all go as they
 * do for any page, and nothing has to be split first. The block they are taken from lies together in the
 * kernel's memory, which is what makes them one call.
 *
 * What the program does not use then is memory that Linux alone would not have given it. It is held down in
 * two ways:
 *
 * - A walk brings at most a quarter of what the program wrote of it without a gap, and at most 2 MiB.
 *   It counts as used once the program touches the page behind it. A process has a few walks at a time, and
 *   one that goes on keeps its place before those that only began: its threads each write memory of their own,
 *   and touch other pages in between.
 * - What a walk brought last goes back when the walk makes room for another, when the process is not in
 *   front any more, when the host's memory is short, and when nobody looks at the guest. A page that holds
 *   something is the program's and stays. One that holds zeros reads the same when it comes anew, so
 *   nobody has to know whether the program wrote those.
 *
 * Memory that a program maps to share with its children (MAP_SHARED and MAP_ANONYMOUS) goes the same way. Its
 * pages are the kernel's and not one process's, so they are put into the memory's own cache of pages, where
 * each process that maps it finds the same page. One that holds zeros goes back whoever has it mapped, since
 * another touch brings it anew. It goes also when the process that brought it unmaps the memory or ends, as
 * nobody else knows then which pages came unasked.
 * What was made to be shared by a descriptor (memfd_create()) comes page by page: others can ask which pages
 * such a file has, and have it when this process and its walks are gone.
 *
 * The control groups' limits hold: a walk brings nothing where that would come near one.
 */

#include <linux/atomic.h>
#include <linux/gfp.h>
#include <linux/memcontrol.h>
#include <linux/mm.h>
#include <linux/mm_inline.h>
#include <linux/mmap_lock.h>
#include <linux/pagemap.h>
#include <linux/pid.h>
#include <linux/pid_namespace.h>
#include <linux/printk.h>
#include <linux/rmap.h>
#include <linux/sched/mm.h>
#include <linux/sched/signal.h>
#include <linux/shmem_fs.h>
#include <linux/slab.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <linux/swap.h>
#include <linux/userfaultfd_k.h>
#include <linux/workqueue.h>

#include <asm/host.h>
#include <asm/own.h>
#include <asm/processor.h>
#include <asm/report.h>
#include <asm/state.h>
#include <asm/tlb.h>
#include <asm/tlbflush.h>
#include <asm/walks.h>

#include "../../../mm/internal.h"

struct hosted_walks {
	spinlock_t lock;
	/* Which of the young ones and which of the grown ones makes room next. */
	unsigned int young_next, grown_next;
	/* The young ones first. */
	struct hosted_walk walks[HOSTED_WALKS_YOUNG + HOSTED_WALKS_GROWN];
};

/* Pages that walks brought beside those that were touched, and those of them that went back unused. */
static atomic_long_t brought = ATOMIC_LONG_INIT(0);
static atomic_long_t given_back = ATOMIC_LONG_INIT(0);
/* Those that came in steps of less than 64 KiB, and in how many of them. */
static atomic_long_t brought_few = ATOMIC_LONG_INIT(0), few = ATOMIC_LONG_INIT(0);

/* The pages of a walk that nobody touched yet, as far as is known. */
struct tail {
	unsigned long from, to;
};

static struct hosted_walks *walks_of(struct mm_struct *mm)
{
	struct hosted_walks *walks = READ_ONCE(mm->context.walks), *made;

	if (walks)
		return walks;
	made = kzalloc(sizeof(*made), GFP_KERNEL | __GFP_NOWARN);
	if (!made)
		return NULL;
	spin_lock_init(&made->lock);
	walks = cmpxchg(&mm->context.walks, NULL, made);
	if (!walks)
		return made;
	kfree(made);
	return walks;
}

void hosted_walks_end(struct mm_struct *mm)
{
	kfree(mm->context.walks);
	mm->context.walks = NULL;
}

static struct hosted_walk *walk_to(struct hosted_walks *walks, unsigned long address)
{
	unsigned int at;

	for (at = 0; at < ARRAY_SIZE(walks->walks); at++)
		if (walks->walks[at].next == address)
			return &walks->walks[at];
	return NULL;
}

/*
 * A walk is what the program wrote and still has: one whose end went is none any more, and one that lost a
 * part before that is as long as what is left behind it.
 */
void hosted_walks_gone(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	struct hosted_walks *walks = READ_ONCE(mm->context.walks);
	unsigned int at;

	if (!walks)
		return;
	spin_lock(&walks->lock);
	for (at = 0; at < ARRAY_SIZE(walks->walks); at++) {
		struct hosted_walk *walk = &walks->walks[at];

		if (start >= walk->next || end <= walk->next - walk->walked)
			continue;
		if (end >= walk->next)
			*walk = (struct hosted_walk){};
		else
			walk->walked = walk->next - end;
	}
	spin_unlock(&walks->lock);
}

/*
 * The walk that goes on with the new pages from `address` to `end`. `behind` says whether the page before them is
 * there. With the lock.
 */
static struct hosted_walk *walk_of(struct hosted_walks *walks, unsigned long address, unsigned long end,
				   bool behind)
{
	struct hosted_walk *walk = walk_to(walks, address);
	unsigned int at;

	if (walk)
		return walk;
	/* These very pages were about to come, and the fault is tried again. */
	walk = walk_to(walks, end);
	if (walk && walk->walked >= end - address) {
		walk->walked -= end - address;
		walk->next = address;
		return walk;
	}
	/* The first page that is missing of those that went back: the program came to it past the others. */
	for (at = 0; behind && at < ARRAY_SIZE(walks->walks); at++) {
		walk = &walks->walks[at];
		if (address > walk->next && address <= walk->went) {
			walk->walked += address - walk->next;
			walk->next = address;
			return walk;
		}
	}
	return NULL;
}

/* A place among the young ones: that of one that did not go on since the last look, in turn. With the lock. */
static struct hosted_walk *young_place(struct hosted_walks *walks)
{
	for (;;) {
		struct hosted_walk *walk = &walks->walks[walks->young_next++ % HOSTED_WALKS_YOUNG];

		if (!walk->lately)
			return walk;
		walk->lately = false;
	}
}

/*
 * The new pages from `address` to `end` are the program's as it wrote there, or was about to: the walk that
 * they go on with, or one that begins. `tails` is what is to go back of those that made room. With the lock.
 */
static struct hosted_walk *walk_on(struct hosted_walks *walks, unsigned long address,
				   unsigned long end, bool behind, struct tail tails[2])
{
	struct hosted_walk *walk = walk_of(walks, address, end, behind);

	if (!walk) {
		walk = young_place(walks);
		tails[0] = (struct tail){ .from = walk->unused, .to = walk->next };
		*walk = (struct hosted_walk){};
	} else {
		walk->lately = true;
	}
	walk->walked += end - address;
	walk->next = end;
	/* Whatever came before is used: the program came past it. */
	walk->unused = end;
	walk->went = 0;
	/* It is about to bring many pages: those that only began make no room of its. */
	if (walk < walks->walks + HOSTED_WALKS_YOUNG && hosted_walk_step(walk->walked) >= SZ_64K) {
		struct hosted_walk *grown = &walks->walks[HOSTED_WALKS_YOUNG +
							  walks->grown_next++ % HOSTED_WALKS_GROWN];

		tails[1] = (struct tail){ .from = grown->unused, .to = grown->next };
		*grown = *walk;
		*walk = (struct hosted_walk){};
		walk = grown;
	}
	return walk;
}

/* How many of the `pages` pages the control groups of `mm` have room for, and as many again. */
static unsigned long group_allows(struct mm_struct *mm, unsigned long pages)
{
#ifdef CONFIG_MEMCG
	struct mem_cgroup *group = get_mem_cgroup_from_mm(mm), *one;

	for (one = group; one && !mem_cgroup_is_root(one); one = parent_mem_cgroup(one)) {
		unsigned long most = min(READ_ONCE(one->memory.max), READ_ONCE(one->memory.high));
		unsigned long used = page_counter_read(&one->memory);

		pages = min(pages, used < most ? (most - used) / 2 : 0);
	}
	mem_cgroup_put(group);
#endif
	return pages;
}

/* Whether it is memory without a name that processes share. */
static bool is_shared(struct vm_area_struct *vma)
{
	return (vma->vm_flags & VM_SHARED) && vma_is_anon_shmem(vma);
}

/* Memory of a program's own that it writes as it likes, and of whose touches nobody else hears. */
static bool can_be_walked(struct vm_area_struct *vma)
{
	if (is_shared(vma) ? !IS_ENABLED(CONFIG_USERFAULTFD) :
			     !vma_is_anonymous(vma) || (vma->vm_flags & VM_SHARED))
		return false;
	return hosted_host->page_owners && !userfaultfd_armed(vma) &&
	       !(vma->vm_flags & (VM_EXEC | VM_GROWSDOWN | VM_LOCKED | VM_LOCKONFAULT |
				  VM_RAND_READ | VM_PFNMAP | VM_MIXEDMAP));
}

/*
 * Gives back the pages from `start` to `end`, which one table holds, that hold only zeros and that nobody
 * but the program has. They are out of the program's reach while they are looked at: a thread that touches
 * one meanwhile waits for the lock of the table, and finds it as it was or gets a new one. Whoever took hold
 * of one before is counted in it, and it stays.
 */
static unsigned long give_back_in(struct vm_area_struct *vma, unsigned long start, unsigned long end,
				  void *bytes)
{
	struct mm_struct *mm = vma->vm_mm;
	struct folio *gone[HOSTED_RUN_BYTES >> PAGE_SHIFT];
	pte_t was[HOSTED_RUN_BYTES >> PAGE_SHIFT];
	unsigned long at, count = 0;
	unsigned int index;
	bool some = false;
	pmd_t *pmd = mm_find_pmd(mm, start);
	pte_t *first, *pte;
	spinlock_t *lock;

	first = pmd ? pte_offset_map_lock(mm, pmd, start, &lock) : NULL;
	if (!first)
		return 0;
	for (at = start, pte = first, index = 0; at < end; at += PAGE_SIZE, pte++, index++) {
		pte_t entry = ptep_get(pte);
		struct page *page;
		struct folio *folio;

		was[index] = __pte(0);
		page = pte_present(entry) ? vm_normal_page(vma, at, entry) : NULL;
		if (!page)
			continue;
		folio = page_folio(page);
		if (!folio_test_anon(folio) || folio_test_ksm(folio) || folio_test_large(folio) ||
		    !PageAnonExclusive(page) || folio_ref_count(folio) != 1)
			continue;
		was[index] = ptep_get_and_clear(mm, at, pte);
		some = true;
	}
	/* The process has none of them once this returns. */
	if (some)
		flush_tlb_range(vma, start, end);
	/* Who takes hold of a page looks at its entry again after that. */
	smp_mb();
	for (at = start, pte = first, index = 0; at < end; at += PAGE_SIZE, pte++, index++) {
		struct folio *folio;
		void *here;

		if (pte_none(was[index]))
			continue;
		folio = page_folio(pte_page(was[index]));
		here = folio_address(folio);
		if (hosted_page_elsewhere(here))
			here = hosted_host->page_reach(__pa(here), bytes, PAGE_SIZE, 0) ? bytes : NULL;
		if (!here || folio_ref_count(folio) != 1 || memchr_inv(here, 0, PAGE_SIZE)) {
			set_pte_at(mm, at, pte, was[index]);
			continue;
		}
		folio_remove_rmap_pte(folio, folio_page(folio, 0), vma);
		dec_mm_counter(mm, MM_ANONPAGES);
		gone[count++] = folio;
	}
	pte_unmap_unlock(first, lock);
	for (index = 0; index < count; index++)
		folio_put(gone[index]);
	/* Those that stay are the program's again, before it has to ask for each. */
	if (some)
		hosted_space_sync(mm, start, end);
	return count;
}

/*
 * The same for memory that processes share, of the pages that no other one has mapped. Their locks keep the
 * others from mapping them meanwhile. Who finds one in the memory's cache of pages waits for its lock too, and
 * sees then that the page is not the memory's any more.
 */
static unsigned long give_back_shared(struct vm_area_struct *vma, unsigned long start, unsigned long end)
{
	struct address_space *mapping = vma->vm_file->f_mapping;
	struct mm_struct *mm = vma->vm_mm;
	struct folio *gone[HOSTED_RUN_BYTES >> PAGE_SHIFT];
	pte_t was[HOSTED_RUN_BYTES >> PAGE_SHIFT];
	unsigned long at, count = 0;
	unsigned int index;
	bool some = false;
	pmd_t *pmd = mm_find_pmd(mm, start);
	pte_t *first, *pte;
	spinlock_t *lock;

	first = pmd ? pte_offset_map_lock(mm, pmd, start, &lock) : NULL;
	if (!first)
		return 0;
	for (at = start, pte = first, index = 0; at < end; at += PAGE_SIZE, pte++, index++) {
		pte_t entry = ptep_get(pte);
		struct page *page;
		struct folio *folio;

		was[index] = __pte(0);
		page = pte_present(entry) ? vm_normal_page(vma, at, entry) : NULL;
		if (!page)
			continue;
		folio = page_folio(page);
		/* One count is the memory's own, and one this process's. */
		if (folio_test_large(folio) || folio_ref_count(folio) != 2 || !folio_trylock(folio))
			continue;
		if (folio->mapping != mapping || folio_mapcount(folio) != 1 ||
		    hosted_page_elsewhere(folio_address(folio))) {
			folio_unlock(folio);
			continue;
		}
		was[index] = ptep_get_and_clear(mm, at, pte);
		some = true;
	}
	if (some)
		flush_tlb_range(vma, start, end);
	/* As in give_back_in(). */
	smp_mb();
	for (at = start, pte = first, index = 0; at < end; at += PAGE_SIZE, pte++, index++) {
		struct folio *folio;

		if (pte_none(was[index]))
			continue;
		folio = page_folio(pte_page(was[index]));
		if (folio_ref_count(folio) != 2 || memchr_inv(folio_address(folio), 0, PAGE_SIZE)) {
			set_pte_at(mm, at, pte, was[index]);
			folio_unlock(folio);
			continue;
		}
		folio_remove_rmap_pte(folio, folio_page(folio, 0), vma);
		dec_mm_counter(mm, mm_counter(folio));
		gone[count++] = folio;
	}
	pte_unmap_unlock(first, lock);
	for (index = 0; index < count; index++) {
		truncate_inode_folio(mapping, gone[index]);
		folio_unlock(gone[index]);
		folio_put(gone[index]);
	}
	if (count)
		shmem_uncharge(mapping->host, count);
	if (some)
		hosted_space_sync(mm, start, end);
	return count;
}

/* Whether a driver of the host's may write to one of those pages where this kernel does not know of it. */
static bool device_may_write(struct address_space *mapping, pgoff_t from, unsigned long pages)
{
	struct vm_area_struct *vma;
	bool may = false;

	i_mmap_lock_read(mapping);
	vma_interval_tree_foreach(vma, &mapping->i_mmap, from, from + pages - 1)
		may |= READ_ONCE(vma->vm_mm->context.device_holds);
	i_mmap_unlock_read(mapping);
	return may;
}

/*
 * Gives back those of the `pages` pages of shared memory from number `from` on that hold only zeros, whoever
 * has them mapped: the others bring a new one when they touch it again. A page that the program of another
 * process has locked in memory stays. With `drain` those count too that the lists of another processor hold.
 */
static unsigned long give_back_left(struct address_space *mapping, pgoff_t from, unsigned long pages,
				    bool drain)
{
	unsigned long at = 0, count = 0;

	if (device_may_write(mapping, from, pages))
		return 0;
	while (at < pages) {
		struct folio *folio = filemap_lock_folio(mapping, from + at);

		if (IS_ERR(folio)) {
			at++;
			continue;
		}
		if (drain && !folio_test_lru(folio)) {
			folio_unlock(folio);
			folio_put(folio);
			lru_add_drain_all();
			drain = false;
			continue;
		}
		at++;
		if (!folio_test_large(folio) && !hosted_page_elsewhere(folio_address(folio)) &&
		    !memchr_inv(folio_address(folio), 0, PAGE_SIZE)) {
			if (folio_mapped(folio))
				try_to_unmap(folio, 0);
			/* Nobody can map it while it is locked, and nobody writes to it by its address now. */
			smp_mb();
			/* One count is the memory's own, and one this one's. */
			if (!folio_mapped(folio) && folio_ref_count(folio) == 2 &&
			    !memchr_inv(folio_address(folio), 0, PAGE_SIZE)) {
				truncate_inode_folio(mapping, folio);
				count++;
			}
		}
		folio_unlock(folio);
		folio_put(folio);
		cond_resched();
	}
	if (count)
		shmem_uncharge(mapping->host, count);
	return count;
}

/* Gives back what of `tail` was never used. With the lock of the address space, for reading. */
static void give_back(struct mm_struct *mm, struct tail tail)
{
	unsigned long at = tail.from, next, went = 0;
	void *bytes;

	/* A driver of the host's may write where this kernel does not know of it. */
	if (at >= tail.to || READ_ONCE(mm->context.device_holds))
		return;
	bytes = (void *)__get_free_page(GFP_KERNEL | __GFP_NOWARN);
	if (!bytes)
		return;
	/* New pages are held by the lists of the processor that brought them. */
	lru_add_drain();
	for (; at < tail.to; at = next) {
		struct vm_area_struct *vma = vma_lookup(mm, at);

		next = min(ALIGN_DOWN(at, HOSTED_RUN_BYTES) + HOSTED_RUN_BYTES, tail.to);
		if (!vma) {
			next = at + PAGE_SIZE;
			continue;
		}
		next = min(next, vma->vm_end);
		/* Something else may be there by now. */
		if (can_be_walked(vma) && is_shared(vma)) {
			went += give_back_shared(vma, at, next);
			went += give_back_left(vma->vm_file->f_mapping, linear_page_index(vma, at),
					       (next - at) >> PAGE_SHIFT, false);
		} else if (can_be_walked(vma) && vma->anon_vma)
			went += give_back_in(vma, at, next, bytes);
		cond_resched();
	}
	free_page((unsigned long)bytes);
	atomic_long_add(went, &given_back);
}

/* As give_back(), of all that made room. */
static void give_back_both(struct mm_struct *mm, const struct tail tails[2])
{
	give_back(mm, tails[0]);
	give_back(mm, tails[1]);
}

/* Whether a walk with this step brings pages after the one at `page`, and which: `run` says so then. */
static bool plans(struct vm_area_struct *vma, unsigned long page, unsigned long step,
		  struct hosted_run *run)
{
	unsigned long end;

	if (!step)
		return false;
	/* From one end of a step to the next, so that the host has as few parts as there can be. */
	end = min(ALIGN_DOWN(page, step) + step, vma->vm_end);
	*run = (struct hosted_run){ .mapped.start = ULONG_MAX, .from = page };
	run->wanted = (end - page) >> PAGE_SHIFT;
	if (run->wanted > 1)
		run->wanted = group_allows(vma->vm_mm, run->wanted);
	run->to = page + (run->wanted << PAGE_SHIFT);
	return run->wanted > 1;
}

bool hosted_walk_begins(struct vm_area_struct *vma, unsigned long address, struct hosted_run *run)
{
	struct mm_struct *mm = vma->vm_mm;
	unsigned long page = address & PAGE_MASK, step;
	bool behind = !hosted_page_none(mm, page - PAGE_SIZE);
	struct tail tails[2] = {};
	struct hosted_walks *walks;
	struct hosted_walk *walk;

	if (!can_be_walked(vma))
		return false;
	walks = walks_of(mm);
	if (!walks)
		return false;
	spin_lock(&walks->lock);
	walk = walk_on(walks, page, page + PAGE_SIZE, behind, tails);
	step = hosted_walk_step(walk->walked);
	spin_unlock(&walks->lock);
	give_back_both(mm, tails);
	return plans(vma, page, step, run);
}

/* What became of a page of shared memory that a walk wants. */
enum shared {
	SHARED_NEW,
	/* Another process brought it before, and this one has it now as well. */
	SHARED_THERE,
	SHARED_NONE,
};

#ifdef CONFIG_USERFAULTFD
/*
 * The table for the entry of `address`, which is made where there is none: a step of a walk goes over several. NULL
 * when there is no memory for it.
 */
static pmd_t *table_for(struct mm_struct *mm, unsigned long address)
{
	p4d_t *p4d = p4d_alloc(mm, pgd_offset(mm, address), address);
	pud_t *pud = p4d ? pud_alloc(mm, p4d, address) : NULL;
	pmd_t *pmd = pud ? pmd_alloc(mm, pud, address) : NULL;

	return pmd && !pte_alloc(mm, pmd) ? pmd : NULL;
}
#endif

/*
 * Has the process have the page at `at` of the shared memory of `vma`, a new one if it has none yet. After
 * one that was new only another new one comes: the walk may give back what it brought, and only that.
 */
static enum shared comes_shared(struct vm_area_struct *vma, unsigned long at, struct hosted_run *run,
				bool only_new)
{
#ifdef CONFIG_USERFAULTFD
	struct folio *folio = filemap_get_entry(vma->vm_file->f_mapping, linear_page_index(vma, at));
	pmd_t *pmd;

	if (folio) {
		/* Its bytes are on a disk, and nobody waits for more than the page that was touched. */
		if (xa_is_value(folio))
			return SHARED_NONE;
		folio_put(folio);
		if (only_new)
			return SHARED_NONE;
		return handle_mm_fault(vma, at, FAULT_FLAG_WRITE | FAULT_FLAG_USER, NULL) & VM_FAULT_ERROR ?
			       SHARED_NONE : SHARED_THERE;
	}
	if (!run->left && !hosted_run_takes_shared(run, (run->to - at) >> PAGE_SHIFT))
		return SHARED_NONE;
	pmd = table_for(vma->vm_mm, at);
	if (!pmd)
		return SHARED_NONE;
	/* It is the memory's, or is let go of when another process was there just before. */
	folio = page_folio(run->pages++);
	run->left--;
	return shmem_mfill_atomic_pte(pmd, vma, at, 0, uffd_flags_set_mode(0, MFILL_ATOMIC_COPY),
				      &folio) ? SHARED_NONE : SHARED_NEW;
#else
	return SHARED_NONE;
#endif
}

void hosted_walk_goes_on(struct vm_area_struct *vma, unsigned long address, struct hosted_run *run)
{
	unsigned long page = address & PAGE_MASK, unused = page + PAGE_SIZE, at, came = 0;
	struct mm_struct *mm = vma->vm_mm;
	struct hosted_walks *walks = READ_ONCE(mm->context.walks);
	struct hosted_walk *walk;

	/* Something else happened to the page than was expected. */
	if (hosted_page_none(mm, page))
		return;
	for (at = page + PAGE_SIZE; at < run->to; at += PAGE_SIZE) {
		/* Another thread was there before. */
		if (!hosted_page_none(mm, at))
			continue;
		if (is_shared(vma)) {
			enum shared how = comes_shared(vma, at, run, came);

			if (how == SHARED_NONE)
				break;
			if (how == SHARED_THERE)
				unused = at + PAGE_SIZE;
			else
				came++;
			if (fatal_signal_pending(current)) {
				at += PAGE_SIZE;
				break;
			}
			continue;
		}
		/* Only pages that nobody has to wait for, and that lie together. */
		if (!run->left && !hosted_run_takes(run, (run->to - at) >> PAGE_SHIFT))
			break;
		if (handle_mm_fault(vma, at, FAULT_FLAG_WRITE | FAULT_FLAG_USER, NULL) & VM_FAULT_ERROR)
			break;
		came++;
		if (fatal_signal_pending(current)) {
			at += PAGE_SIZE;
			break;
		}
	}
	atomic_long_add(came, &brought);
	if (came && run->to - page < SZ_64K) {
		atomic_long_add(came, &brought_few);
		atomic_long_inc(&few);
	}
	spin_lock(&walks->lock);
	walk = walk_to(walks, page + PAGE_SIZE);
	if (walk) {
		walk->next = at;
		walk->walked += at - page - PAGE_SIZE;
		walk->unused = min(unused, at);
	}
	spin_unlock(&walks->lock);
}

void hosted_walk_goes_on_again(struct mm_struct *mm, unsigned long address, struct hosted_run *run)
{
	struct vm_area_struct *vma = vma_lookup(mm, address);

	if (vma && run->to <= vma->vm_end && (vma->vm_flags & VM_WRITE) && can_be_walked(vma))
		hosted_walk_goes_on(vma, address, run);
}

void hosted_walk_over(struct mm_struct *mm, struct hosted_run *run, bool held)
{
	current->thread.run = NULL;
	if (held)
		hosted_run_tell(mm, run);
	hosted_run_end(mm, run);
}

void hosted_walk_wrote(struct mm_struct *mm, unsigned long from, unsigned long to)
{
	struct hosted_walks *walks;
	struct vm_area_struct *vma;
	struct tail tails[2] = {};
	struct hosted_run run;
	unsigned long step;

	mmap_read_lock(mm);
	vma = vma_lookup(mm, from);
	walks = vma && to <= vma->vm_end && can_be_walked(vma) ? walks_of(mm) : NULL;
	if (walks) {
		bool behind = !hosted_page_none(mm, from - PAGE_SIZE);

		spin_lock(&walks->lock);
		step = hosted_walk_step(walk_on(walks, from, to, behind, tails)->walked);
		spin_unlock(&walks->lock);
		give_back_both(mm, tails);
		/* A call that named a range itself brings what it named, and no more. */
		if (!current->thread.run && plans(vma, to - PAGE_SIZE, step, &run)) {
			current->thread.run = &run;
			hosted_walk_goes_on(vma, to - PAGE_SIZE, &run);
			hosted_walk_over(mm, &run, true);
		}
	}
	mmap_read_unlock(mm);
}

/*
 * A file that is read in order goes by the same steps. Its pages are the host's cache of the file, which has
 * them whether or not a program maps them, so none is memory of the guest's and none has to go back. A file of
 * code is run here and there, and a step comes only where all of it before was touched: such a file never
 * brings more than its own fault does.
 */
unsigned long hosted_walk_reads(struct vm_area_struct *vma, unsigned long from, unsigned long to)
{
	struct mm_struct *mm = vma->vm_mm;
	struct hosted_walks *walks;
	struct tail tails[2] = {};
	unsigned long step;

	if (mm != current->mm || (vma->vm_flags & (VM_EXEC | VM_RAND_READ)))
		return 0;
	walks = walks_of(mm);
	if (!walks)
		return 0;
	/* None of its pages goes back, so none is missing of a walk. */
	spin_lock(&walks->lock);
	step = hosted_walk_step(walk_on(walks, from, to, false, tails)->walked);
	spin_unlock(&walks->lock);
	give_back_both(mm, tails);
	return step > SZ_64K ? min(step, vma->vm_end - to) : 0;
}

void hosted_walk_read(struct mm_struct *mm, unsigned long to, unsigned long end)
{
	struct hosted_walks *walks = READ_ONCE(mm->context.walks);
	struct hosted_walk *walk;

	spin_lock(&walks->lock);
	walk = walk_to(walks, to);
	if (walk) {
		walk->next = end;
		walk->unused = end;
		walk->walked += end - to;
	}
	spin_unlock(&walks->lock);
}

/* Gives back what the process of `mm` never used of its walks, which go on as if it had. */
static void let_go(struct mm_struct *mm)
{
	struct hosted_walks *walks = READ_ONCE(mm->context.walks);
	unsigned int at;

	hosted_room_ends(mm, false);
	if (!walks || mmap_read_lock_killable(mm))
		return;
	for (at = 0; at < ARRAY_SIZE(walks->walks); at++) {
		struct hosted_walk *walk = &walks->walks[at];
		struct tail tail;

		spin_lock(&walks->lock);
		tail = (struct tail){ .from = walk->unused, .to = walk->next };
		/*
		 * It goes on with the first of these that is missing. Which one that is shows as the program comes to
		 * it (walk_of()): it may have used some, and goes on meanwhile.
		 */
		if (walk->next != walk->unused)
			walk->went = walk->next;
		walk->next = walk->unused;
		walk->walked -= min(walk->walked, tail.to - tail.from);
		spin_unlock(&walks->lock);
		give_back(mm, tail);
	}
	mmap_read_unlock(mm);
}

/* Pages of shared memory that a process brought and lets go of without having used them. */
struct left {
	struct address_space *mapping;
	pgoff_t from;
	unsigned long pages;
};

/*
 * The process of `vma` lets go of what is there from `start` to `end`: adds to the `count` parts in `left`
 * what its walks brought there and nobody touched yet, as far as is known. How many there are then.
 */
static unsigned int leaves(struct vm_area_struct *vma, unsigned long start, unsigned long end,
			   struct left *left, unsigned int count)
{
	struct hosted_walks *walks = READ_ONCE(vma->vm_mm->context.walks);
	unsigned int at;

	/* With nobody else who has it, the memory itself goes. */
	if (!walks || !is_shared(vma) || file_count(vma->vm_file) < 2)
		return count;
	start = max(start, vma->vm_start);
	end = min(end, vma->vm_end);
	spin_lock(&walks->lock);
	for (at = HOSTED_WALKS_YOUNG; at < ARRAY_SIZE(walks->walks) && count < HOSTED_WALKS_GROWN; at++) {
		struct hosted_walk *walk = &walks->walks[at];
		unsigned long from = max(walk->unused, start), to = min(walk->next, end);

		if (from >= to)
			continue;
		left[count++] = (struct left){
			.mapping = vma->vm_file->f_mapping,
			.from = linear_page_index(vma, from),
			.pages = (to - from) >> PAGE_SHIFT,
		};
	}
	spin_unlock(&walks->lock);
	return count;
}

/* They are out of the process's tables: once it has none of them, those that nobody used go. */
static void left_behind(struct mmu_gather *tlb, const struct left *left, unsigned int count)
{
	unsigned int at;

	if (!count)
		return;
	tlb_flush_mmu(tlb);
	for (at = 0; at < count; at++)
		atomic_long_add(give_back_left(left[at].mapping, left[at].from, left[at].pages, true),
				&given_back);
}

/*
 * A process unmaps memory or ends, and one gives back what is in a part of its memory (MADV_DONTNEED). The
 * files of the mappings are there until these return. The linker sends every caller here (--wrap in the
 * Makefile).
 */
void __real_unmap_vmas(struct mmu_gather *tlb, struct ma_state *mas, struct vm_area_struct *vma,
		       unsigned long start, unsigned long end, unsigned long tree_end, bool locked);
void __wrap_unmap_vmas(struct mmu_gather *tlb, struct ma_state *mas, struct vm_area_struct *vma,
		       unsigned long start, unsigned long end, unsigned long tree_end, bool locked);

void __wrap_unmap_vmas(struct mmu_gather *tlb, struct ma_state *mas, struct vm_area_struct *vma,
		       unsigned long start, unsigned long end, unsigned long tree_end, bool locked)
{
	struct left left[HOSTED_WALKS_GROWN];
	unsigned int count = 0;

	if (READ_ONCE(tlb->mm->context.walks)) {
		/* The same way as the kernel's own, which goes it after this. */
		struct ma_state look = *mas;
		struct vm_area_struct *one = vma;

		do {
			count = leaves(one, start, end, left, count);
			one = mas_find(&look, tree_end - 1);
		} while (one && !xa_is_zero(one));
	}
	__real_unmap_vmas(tlb, mas, vma, start, end, tree_end, locked);
	left_behind(tlb, left, count);
}

void __real_zap_page_range_single_batched(struct mmu_gather *tlb, struct vm_area_struct *vma,
					  unsigned long address, unsigned long size,
					  struct zap_details *details);
void __wrap_zap_page_range_single_batched(struct mmu_gather *tlb, struct vm_area_struct *vma,
					  unsigned long address, unsigned long size,
					  struct zap_details *details);

void __wrap_zap_page_range_single_batched(struct mmu_gather *tlb, struct vm_area_struct *vma,
					  unsigned long address, unsigned long size,
					  struct zap_details *details)
{
	struct left left[HOSTED_WALKS_GROWN];
	unsigned int count = leaves(vma, address, address + size, left, 0);

	__real_zap_page_range_single_batched(tlb, vma, address, size, details);
	left_behind(tlb, left, count);
}

/* How many pages of its walks the process of `mm` may not have used, at most. */
static unsigned long not_known(struct mm_struct *mm)
{
	struct hosted_walks *walks = READ_ONCE(mm->context.walks);
	unsigned long bytes = 0;
	unsigned int at;

	if (!walks)
		return 0;
	spin_lock(&walks->lock);
	for (at = 0; at < ARRAY_SIZE(walks->walks); at++)
		bytes += walks->walks[at].next - walks->walks[at].unused;
	spin_unlock(&walks->lock);
	return bytes >> PAGE_SHIFT;
}

/* Calls `act` for the address space of each process of the guest that has walks, and adds what it says. */
static unsigned long each_process(unsigned long (*act)(struct mm_struct *mm))
{
	unsigned long sum = 0;
	struct pid *pid;
	int number = 1;

	for (;; number++) {
		struct task_struct *task;
		struct mm_struct *mm = NULL;

		rcu_read_lock();
		pid = find_ge_pid(number, &init_pid_ns);
		if (!pid) {
			rcu_read_unlock();
			return sum;
		}
		number = pid_nr(pid);
		task = pid_task(pid, PIDTYPE_TGID);
		if (task)
			get_task_struct(task);
		rcu_read_unlock();
		if (task) {
			mm = get_task_mm(task);
			put_task_struct(task);
		}
		if (mm) {
			sum += act(mm);
			/* The last of a space may go here, which takes long. */
			mmput_async(mm);
		}
		cond_resched();
	}
}

/* Who is to let go: all processes, those that are not in front, and all if they have enough of it. */
static bool of_all, of_behind, of_enough;

static unsigned long rests(struct mm_struct *mm)
{
	if (!hosted_in_front(READ_ONCE(mm->context.state)))
		let_go(mm);
	return 0;
}

static unsigned long lets_go(struct mm_struct *mm)
{
	let_go(mm);
	return 0;
}

static void rest(struct work_struct *work)
{
	bool all = xchg(&of_all, false), behind = xchg(&of_behind, false);
	unsigned long unused = each_process(not_known);

	if (xchg(&of_enough, false) && unused >= hosted_shortage_worth())
		all = true;
	if (!all && !behind)
		return;
	/* New pages are held by the lists of the processors that brought them, and one that is held stays. */
	if (unused)
		lru_add_drain_all();
	each_process(all ? lets_go : rests);
}

static DECLARE_WORK(resting, rest);

void hosted_walks_rest(struct mm_struct *mm)
{
	struct hosted_walks *walks = READ_ONCE(mm->context.walks);
	unsigned int at;

	if (READ_ONCE(mm->context.room_left)) {
		WRITE_ONCE(of_behind, true);
		queue_work(system_unbound_wq, &resting);
		return;
	}
	/* Most have nothing to let go of. What is about to come is the next word's. */
	for (at = 0; walks && at < ARRAY_SIZE(walks->walks); at++) {
		if (READ_ONCE(walks->walks[at].next) != READ_ONCE(walks->walks[at].unused)) {
			WRITE_ONCE(of_behind, true);
			queue_work(system_unbound_wq, &resting);
			return;
		}
	}
}

void hosted_walks_let_go(void)
{
	WRITE_ONCE(of_all, true);
	queue_work(system_unbound_wq, &resting);
}

void hosted_walks_shortage(void)
{
	WRITE_ONCE(of_enough, true);
	queue_work(system_unbound_wq, &resting);
}

/*
 * Every page that a walk brought takes memory of the host's from then on, in its RAM and of what it can
 * promise alike. The last figure is the most of them that may be unused now: all that came last.
 */
void hosted_walks_say(void)
{
	unsigned long came = atomic_long_read(&brought);

	if (came)
		pr_info("hosted_walks: brought %lu KiB beside what was touched, %lu KiB of them in %lu steps of less than 64 KiB, and took %lu KiB of it back unused; at most %lu KiB may be unused now\n",
			came << (PAGE_SHIFT - 10), atomic_long_read(&brought_few) << (PAGE_SHIFT - 10),
			atomic_long_read(&few),
			atomic_long_read(&given_back) << (PAGE_SHIFT - 10),
			each_process(not_known) << (PAGE_SHIFT - 10));
}

#ifdef CONFIG_HOSTED_TEST_MEMORY
void hosted_walks_test_wait(void)
{
	flush_work(&resting);
}
#endif
