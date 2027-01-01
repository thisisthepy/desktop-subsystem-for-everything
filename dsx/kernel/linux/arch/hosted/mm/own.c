// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The pages that live in the memory of the guest process that uses them.
 *
 * The host puts a page that one process alone uses into that process's own memory, so the host
 * computer counts it as that process's and has it back as soon as it is free. The kernel hands
 * out, maps and frees such a page as any other, and the bytes stay where they are when it can:
 * its copies from and to a process (uaccess.c) are done by the host in that process's memory,
 * and a copy that a process gets of a page it writes to (hosted_page_copied()) is put there.
 * Where the kernel itself touches the bytes it has them brought into its memory first, and
 * they stay there: a page it takes hold of to read or write later (flush_anon_page). A copy of
 * a whole page that the kernel moves stays in the process's memory, and so does a copy for
 * another process than the one that runs, which the host keeps for the process until it starts
 * when it has none yet. An atomic operation on a word of a process
 * (futexes) is done by the process's waiting thread, where the word is (uaccess.c), and so is
 * reading or writing another process's memory (uaccess.c, process_vm.c). A page the kernel pinned
 * to use for longer (a disk's transfer straight to a program, io_uring's buffers) goes back into
 * the process's memory once the last pin goes (see unpinned()), and so does one a plain
 * get_user_pages() took (see after_get()). A new page the kernel filled where it could not be
 * reached (a copy of a page of a host file) goes there as it is mapped
 * (folio_add_new_anon_rmap), and what userfaultfd copies from another page of the process's stays
 * there throughout (hosted_page_filled()). A page that a process lends the kernel that way again
 * and again stays in a piece of the kernel's memory that holds pages of that process alone (see
 * lent_again()). vmsplice copies what it is given rather than taking the program's pages into a
 * pipe.
 */

#include <linux/cacheflush.h>
#include <linux/compiler.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/fsnotify.h>
#include <linux/gfp.h>
#include <linux/highmem.h>
#include <linux/llist.h>
#include <linux/log2.h>
#include <linux/mempool.h>
#include <linux/migrate.h>
#include <linux/mm.h>
#include <linux/mmap_lock.h>
#include <linux/pagewalk.h>
#include <linux/pipe_fs_i.h>
#include <linux/preempt.h>
#include <linux/proc_fs.h>
#include <linux/rcupdate.h>
#include <linux/rmap.h>
#include <linux/scatterlist.h>
#include <linux/sched.h>
#include <linux/sched/mm.h>
#include <linux/sched/signal.h>
#include <linux/shmem_fs.h>
#include <linux/slab.h>
#include <linux/spinlock.h>
#include <linux/splice.h>
#include <linux/swap.h>
#include <linux/syscalls.h>
#include <linux/task_work.h>
#include <linux/uio.h>
#include <linux/userfaultfd_k.h>
#include <linux/workqueue.h>
#include <linux/xarray.h>

#include <asm/aside.h>
#include <asm/host.h>
#include <asm/inside.h>
#include <asm/own.h>
#include <asm/queue.h>
#include <asm/records.h>
#include <asm/refused.h>
#include <asm/spent.h>
#include <asm/tlb.h>
#include <asm/tlbflush.h>
#include <asm/wraps_call.h>

/* The entries of who has a page, and what makes a new one a process's. */
#define HOSTED_OWNERS_CODE
#include <asm/change_queue.h>

/*
 * These read a process's pages in ways of their own: swap when it writes one out, and KSM when
 * it compares two.
 */
#if defined(CONFIG_SWAP) || defined(CONFIG_KSM)
#error "this does not ask for the bytes of a process's page yet"
#endif

/* Whether a driver may hold any page of that part, which the host had no memory for. */
static bool owners_held(unsigned long at)
{
	return hosted_owners_say(at) == HOSTED_OWNERS_HELD;
}

/*
 * Whoever calls hosted_owner_of() either has the page to itself, as who allocates or frees it does, or is
 * in an RCU read section from before the call until it is done with the entry: hosted_owners_give_back()
 * waits for those. Who only asks where a page's bytes are takes space_of(), which needs neither. Its
 * answer about a page that the caller does not hold may be old when it comes, but the question never
 * faults.
 */

/* What the entry of the page at `at` says of where its bytes are: 0 is the kernel's memory. */
static unsigned long space_of(unsigned long at)
{
	struct hosted_owner *owner;
	unsigned long space;

	rcu_read_lock();
	owner = hosted_owner_of(at);
	space = owner ? READ_ONCE(owner->space) : 0;
	rcu_read_unlock();
	return space;
}

/* Whether a part of the entries that speaks of the `length` bytes from `at` alone is there. */
static bool owners_of(unsigned long at, unsigned long length)
{
	unsigned long part = 1UL << hosted_host->page_owners_shift;
	unsigned long end = round_down(at + length, part);

	for (at = round_up(at, part); at < end; at += part)
		if (hosted_owners_part(at))
			return true;
	return false;
}

/*
 * Gives back the parts of the entries that speak of the `count` free blocks in `list` alone.
 * Whoever calls this has the blocks to itself, as for their records (records.c), and may sleep.
 * It waits once for all of them, and only when a part goes.
 */
void hosted_owners_give_back(struct scatterlist *list, unsigned int count)
{
	struct scatterlist *one;
	unsigned long leave = 0;
	unsigned int at;

	if (!hosted_host->page_owners)
		return;
	for_each_sg(list, one, count, at)
		if (owners_of(sg_phys(one), one->length))
			leave += hosted_host->page_owners_leave(sg_phys(one), one->length);
	if (!leave)
		return;
	/* Who saw a part there may be at an entry of it still. */
	synchronize_rcu();
	for_each_sg(list, one, count, at)
		hosted_aside_one(HOSTED_ASIDE_OWNERS_FREE, sg_phys(one), one->length);
}

/* A new page for a process. It reads as zeros, and takes no memory before it is used. */
static void clear_for_one(void *page)
{
	unsigned long at = __pa(page);
	struct hosted_owner *owner = hosted_owner_of(at);

	/* Without one it is the kernel's after all, as arch_alloc_page() found before this. */
	if (!owner && hosted_host->page_owners && at < hosted_host->memory_size &&
	    hosted_host->page_owners_ready(at))
		owner = hosted_owner_of(at);
	if (owner)
		WRITE_ONCE(owner->space, HOSTED_PAGE_NEW);
	else
		clear_page(page);
}

#ifdef CONFIG_HOSTED_TEST_MEMORY
void hosted_own_test_new(void *page)
{
	clear_for_one(page);
}
#endif

#ifdef CONFIG_HOSTED_DOOR
/*
 * New pages that went to a program's process on this processor, where the kernel's memory may hold what was
 * there before: the page was the kernel's until it was free. No process sees that. It would only be held
 * for as long as the process has its own page, so the host has it back as soon as the thread is out of its
 * compartment, which it is before the processor runs another task or none. A program that goes on in its
 * own code until then has no more than these held.
 *
 * Written with interrupts off, and in the lock of a queue, so only as a whole: a page that is here twice,
 * or did not go after all, costs the host a look.
 */
#define BEHIND	16

struct behind {
	unsigned long count;
	unsigned long pages[BEHIND];
};

static DEFINE_PER_CPU(struct behind, behind);

/* The page is in a program's tables, so the entry is there for as long as those are held. */
bool hosted_page_may_go(unsigned long at, unsigned long space, unsigned long guest)
{
	const struct behind *here = raw_cpu_ptr(&behind);
	struct hosted_owner *owner = hosted_owner_of(at);

	/* Both ends of it: it may lie in two pieces of the kernel's memory. */
	(void)READ_ONCE(here->count);
	(void)READ_ONCE(here->pages[BEHIND - 1]);
	return owner && (hosted_owner_new(owner, READ_ONCE(owner->guest)) ||
			 hosted_owner_stays(owner, space, guest));
}

/* As above. */
bool hosted_page_goes(unsigned long at, unsigned long space, unsigned long guest)
{
	struct behind *here = this_cpu_ptr(&behind);
	struct hosted_owner *owner = hosted_owner_of(at);
	unsigned long said, count;

	if (!owner)
		return false;
	said = READ_ONCE(owner->guest);
	if (!hosted_owner_new(owner, said))
		return false;
	if (!hosted_owner_holds_nothing(at, said)) {
		count = READ_ONCE(here->count);
		if (count >= BEHIND)
			return false;
		/* First: one that went and is not here would be held for as long as the process has it. */
		WRITE_ONCE(here->pages[count], at);
		WRITE_ONCE(here->count, count + 1);
	}
	hosted_spent_page_goes(!hosted_owner_holds_nothing(at, said));
	return hosted_owner_goes(at, space, guest);
}

bool hosted_page_stays(unsigned long at, unsigned long space, unsigned long guest)
{
	struct hosted_owner *owner = hosted_owner_of(at);

	return owner && hosted_owner_stays(owner, space, guest);
}

#ifdef CONFIG_HOSTED_TEST_SPENT
enum hosted_spent_queue hosted_spent_owner(unsigned long at, unsigned long space, unsigned long guest)
{
	struct hosted_owner *owner = hosted_owner_of(at);
	unsigned long has = owner ? READ_ONCE(owner->space) : 0;

	if (!has)
		return HOSTED_SPENT_QUEUE_KERNELS;
	if (has == HOSTED_PAGE_NEW)
		return raw_cpu_ptr(&behind)->count >= BEHIND ? HOSTED_SPENT_QUEUE_BEHIND_FULL :
							       HOSTED_SPENT_QUEUE_REST;
	return has == space ? HOSTED_SPENT_QUEUE_MOVED : HOSTED_SPENT_QUEUE_OTHERS;
}
#endif

void hosted_pages_behind(void)
{
	struct behind *here;
	unsigned long flags;

	local_irq_save(flags);
	here = this_cpu_ptr(&behind);
	/*
	 * The host waits for who moves one of them just now, and that one may wait for the lock of the
	 * queue, which this thread has then. It is done with that before it runs its program again.
	 */
	if (here->count && !READ_ONCE(current->thread.door.turn)) {
		hosted_host->page_behind(here->pages, here->count);
		here->count = 0;
	}
	local_irq_restore(flags);
}
#endif

unsigned long hosted_owners_there(void)
{
	unsigned long at, there = 0;

	if (hosted_host->page_owners)
		for (at = 0; at < hosted_host->memory_size;
		     at += 1UL << hosted_host->page_owners_shift)
			there += hosted_owners_part(at);
	return there;
}

/* What the entries take when nothing of the guest has run yet: it is not to grow with the memory. */
static int __init say_owners(void)
{
	pr_info("hosted_own: %lu of %lu parts of the entries of who has a page are there\n",
		hosted_owners_there(),
		DIV_ROUND_UP(hosted_host->memory_size, 1UL << hosted_host->page_owners_shift));
	return 0;
}
late_initcall(say_owners);

bool hosted_page_elsewhere(const void *page)
{
	return space_of(__pa(page));
}

bool hosted_page_elsewhere_for(const void *page, struct mm_struct *mm)
{
	unsigned long space = space_of(__pa(page));

	/* The host counts from 0, and the kernel's numbers for the same spaces are one higher. */
	return space && (!mm->context.space || space != mm->context.space - 1);
}

bool hosted_page_lost(const void *page)
{
	return space_of(__pa(page)) == HOSTED_PAGE_LOST;
}

void hosted_page_found(const void *page)
{
	struct hosted_owner *owner;

	rcu_read_lock();
	owner = hosted_owner_of(__pa(page));
	/* Whoever sees it finds the bytes in the page. */
	if (owner)
		cmpxchg_release(&owner->space, HOSTED_PAGE_LOST, 0);
	rcu_read_unlock();
}

int hosted_page_again(const void *page)
{
	if (!hosted_page_lost(page))
		return 0;
	/* What a program had for itself is nowhere else. */
	return PageAnon(virt_to_page(page)) ? -EIO : hosted_data_again(page);
}

/*
 * A part of the kernel's memory reads as zeros when the host puts memory behind it, so a page of
 * one that has none is clear already. Such a page is one the host just refused, which goes back to
 * the allocator (mm/refused.c), or one whose allocation has it for a process alone.
 */
void hosted_clear_page(void *page)
{
	unsigned long at = __pa(page);

	if (at >= hosted_host->memory_size || hosted_part_ready(at))
		memset(page, 0, PAGE_SIZE);
}
EXPORT_SYMBOL(hosted_clear_page);

static atomic_long_t again = ATOMIC_LONG_INIT(0);

unsigned long hosted_pieces_again(void)
{
	return atomic_long_read(&again);
}

/* Has the bytes of the page at `page` be in the kernel's memory, for good. */
bool hosted_page_bring(const void *page)
{
	unsigned long at = __pa(page) & PAGE_MASK;
	u64 since;

	if (!space_of(at))
		return true;
	if (!hosted_part_ready(at)) {
		if (!hosted_commit(at, PAGE_SIZE))
			return false;
		atomic_long_inc(&again);
	}
	since = hosted_spent_now();
	hosted_host->page_bring(at, current->thread.guest);
	hosted_spent_did(HOSTED_SPENT_BROUGHT, since);
	/* The piece may have been closed just before (away.c), and the host had no memory for it. */
	return !hosted_page_elsewhere(page) || hosted_page_lost(page);
}

/* The same, and it waits for the host to have memory for them. */
void hosted_page_here(const void *page)
{
	struct hosted_refusal refusal = {};

	while (!hosted_page_bring(page)) {
		if (!preemptible() || rcu_preempt_depth())
			panic("hosted: the host refuses memory for a page that is used with a lock held\n");
		/* The caller may hold what writing files out needs. */
		hosted_refusal_step(GFP_NOIO | __GFP_NOFAIL, 0, &refusal);
	}
}

void hosted_page_rest(const void *page)
{
	if (hosted_host->page_owners && !hosted_page_elsewhere(page))
		hosted_host->page_rest(__pa(page) & PAGE_MASK, PAGE_SIZE);
}

/* The kernel takes hold of a page of a program's, to read or write it by its own address. */
void flush_anon_page(struct vm_area_struct *vma, struct page *page, unsigned long address)
{
	hosted_page_here(page_to_virt(page));
	/* Nobody asks here whether this worked: who takes such a page is refused it (pages_there()). */
	hosted_page_again(page_to_virt(page));
}

/*
 * Of `count` pages from `pages`, which the caller took hold of as they are a process's, how many it
 * may have: those before the first whose bytes are lost, and -EFAULT when that is the first. The
 * others are let go of. Without it a transfer to a disk, another process that reads this one's
 * memory, or a driver would have zeros for what was there.
 */
static long pages_there(struct page **pages, long count, bool pinned)
{
	long there, at;

	if (!pages)
		return count;
	for (there = 0; there < count; there++)
		if (hosted_page_lost(page_to_virt(pages[there])))
			break;
	if (there >= count)
		return count;
	for (at = there; at < count; at++) {
		if (pinned)
			unpin_user_page(pages[at]);
		else
			put_page(pages[at]);
	}
	return there ?: -EFAULT;
}

/* Every way to take hold of a process's pages, as the linker sends the callers here (--wrap). */
long __real_get_user_pages(unsigned long start, unsigned long count, unsigned int flags,
		struct page **pages);
long __wrap_get_user_pages(unsigned long start, unsigned long count, unsigned int flags,
		struct page **pages);
long __wrap_get_user_pages(unsigned long start, unsigned long count, unsigned int flags,
		struct page **pages)
{
	return pages_there(pages, __real_get_user_pages(start, count, flags, pages), false);
}

long __real_get_user_pages_remote(struct mm_struct *mm, unsigned long start, unsigned long count,
		unsigned int flags, struct page **pages, int *locked);
long __wrap_get_user_pages_remote(struct mm_struct *mm, unsigned long start, unsigned long count,
		unsigned int flags, struct page **pages, int *locked);
long __wrap_get_user_pages_remote(struct mm_struct *mm, unsigned long start, unsigned long count,
		unsigned int flags, struct page **pages, int *locked)
{
	return pages_there(pages, __real_get_user_pages_remote(mm, start, count, flags, pages, locked), false);
}

long __real_get_user_pages_unlocked(unsigned long start, unsigned long count, struct page **pages,
		unsigned int flags);
long __wrap_get_user_pages_unlocked(unsigned long start, unsigned long count, struct page **pages,
		unsigned int flags);
long __wrap_get_user_pages_unlocked(unsigned long start, unsigned long count, struct page **pages,
		unsigned int flags)
{
	return pages_there(pages, __real_get_user_pages_unlocked(start, count, pages, flags), false);
}

int __real_get_user_pages_fast(unsigned long start, int count, unsigned int flags, struct page **pages);
int __wrap_get_user_pages_fast(unsigned long start, int count, unsigned int flags, struct page **pages);
int __wrap_get_user_pages_fast(unsigned long start, int count, unsigned int flags, struct page **pages)
{
	return pages_there(pages, __real_get_user_pages_fast(start, count, flags, pages), false);
}

long __real_pin_user_pages(unsigned long start, unsigned long count, unsigned int flags,
		struct page **pages);
long __wrap_pin_user_pages(unsigned long start, unsigned long count, unsigned int flags,
		struct page **pages);
long __wrap_pin_user_pages(unsigned long start, unsigned long count, unsigned int flags,
		struct page **pages)
{
	return pages_there(pages, __real_pin_user_pages(start, count, flags, pages), true);
}

long __real_pin_user_pages_remote(struct mm_struct *mm, unsigned long start, unsigned long count,
		unsigned int flags, struct page **pages, int *locked);
long __wrap_pin_user_pages_remote(struct mm_struct *mm, unsigned long start, unsigned long count,
		unsigned int flags, struct page **pages, int *locked);
long __wrap_pin_user_pages_remote(struct mm_struct *mm, unsigned long start, unsigned long count,
		unsigned int flags, struct page **pages, int *locked)
{
	return pages_there(pages, __real_pin_user_pages_remote(mm, start, count, flags, pages, locked), true);
}

long __real_pin_user_pages_unlocked(unsigned long start, unsigned long count, struct page **pages,
		unsigned int flags);
long __wrap_pin_user_pages_unlocked(unsigned long start, unsigned long count, struct page **pages,
		unsigned int flags);
long __wrap_pin_user_pages_unlocked(unsigned long start, unsigned long count, struct page **pages,
		unsigned int flags)
{
	return pages_there(pages, __real_pin_user_pages_unlocked(start, count, pages, flags), true);
}

int __real_pin_user_pages_fast(unsigned long start, int count, unsigned int flags, struct page **pages);
int __wrap_pin_user_pages_fast(unsigned long start, int count, unsigned int flags, struct page **pages);
int __wrap_pin_user_pages_fast(unsigned long start, int count, unsigned int flags, struct page **pages)
{
	return pages_there(pages, __real_pin_user_pages_fast(start, count, flags, pages), true);
}

/*
 * Whether the host has entries for who has the `length` bytes of new pages from `at`, so that they
 * can be a process's own and the kernel never touches them.
 */
static bool entries_ready(unsigned long at, unsigned long length)
{
	unsigned long part = 1UL << hosted_host->page_owners_shift;
	unsigned long end = at + length;

	if (!hosted_host->page_owners || end > hosted_host->memory_size)
		return false;
	for (at = round_down(at, part); at < end; at += part)
		if (!hosted_owners_part(at) && !hosted_host->page_owners_ready(at))
			return false;
	return true;
}

/*
 * The pages from `at` are taken from the allocator. Those that hold nothing in the kernel's memory do so
 * still when a process alone is to have them (`left`), and the host does not let go of them once more
 * as it puts them there. Any other may be written by its address from here on, and says only that it
 * held nothing until now. A kernel that writes to each page as it is taken or freed knows of none.
 */
static void taken(unsigned long at, unsigned long length, bool left)
{
	bool written = want_init_on_alloc(0) || want_init_on_free() || page_poisoning_enabled_static();
	unsigned long part = 1UL << hosted_host->page_owners_shift;
	unsigned long end = at + length;

	if (!hosted_host->page_owners || end > hosted_host->memory_size)
		return;
	while (at < end) {
		unsigned long next = min(end, round_down(at, part) + part);
		struct hosted_owner *owner = hosted_owner_of(at);

		for (; owner && at < next; at += PAGE_SIZE, owner++) {
			unsigned long said = READ_ONCE(owner->guest);
			unsigned long says;

			/* Most have neither mark, and nothing is written then. */
			if (!(said & (HOSTED_PAGE_EMPTY | HOSTED_PAGE_UNWRITTEN)) || (left && !written))
				continue;
			do {
				says = said & ~(HOSTED_PAGE_EMPTY | HOSTED_PAGE_UNWRITTEN);
				if ((said & HOSTED_PAGE_EMPTY) && !written)
					says |= HOSTED_PAGE_UNWRITTEN;
			} while (!try_cmpxchg(&owner->guest, &said, says));
		}
		at = next;
	}
}

/*
 * Whether the new pages from `at` are for a process alone, so that the kernel is not to touch them.
 */
static bool left_alone(struct page *page, int order, unsigned long at, unsigned long length)
{
	/* What the allocation itself allocates, as it finds memory to free, is the kernel's. */
	if (!in_task() || (current->flags & PF_MEMALLOC))
		return false;
	/*
	 * Or a large folio for an anonymous mapping, which clear_user_highpage() leaves to the
	 * process. What else a fault allocates (tables, the records of slab) is not movable, and
	 * the kernel's.
	 */
	if (!current->thread.leaves_page &&
	    !(order && current->thread.leaves_large &&
	      is_migrate_movable(get_pageblock_migratetype(page))))
		return false;
	return entries_ready(at, length);
}

/*
 * Has the records of the pages say they are newly allocated, as their pages may have been given
 * back to the host while they were free (records.c), and has the host make the pages ready before
 * the kernel touches them. The host would do it on the touch as well, but it reports that on the
 * stack the kernel is on, which has no room for it: what it writes there is larger than 10 KiB on
 * a processor with large registers.
 *
 * Pages the host has no memory for are marked here, and go no further than mm/refused.c.
 */
void arch_alloc_page(struct page *page, int order)
{
	const unsigned long *ready = hosted_host->memory_ready;
	unsigned long at = page_to_pfn(page) << PAGE_SHIFT;
	unsigned long length = PAGE_SIZE << order;
	unsigned long part;
	bool left;

	hosted_used(page, order, true);
	hosted_records_ready(page, order);
	left = left_alone(page, order, at, length);
	taken(at, length, left);
	if (!ready || left)
		return;
	for (part = at >> HOSTED_READY_SHIFT; part <= (at + length - 1) >> HOSTED_READY_SHIFT;
	     part++) {
		if (!test_bit(part, ready) || hosted_test_refuses()) {
			if (!hosted_commit(at, length))
				set_page_private(page, HOSTED_REFUSED);
			return;
		}
	}
}

/* As hosted_run_takes(), of pages that a process has in its own memory if `leaves`. */
static bool takes(struct hosted_run *run, unsigned long most, gfp_t gfp, bool leaves)
{
	/* As the host's calls are the same: of 2 MiB, 256 KiB, 64 KiB, or whatever there is less of. */
	static const unsigned int orders[] = { 9, 6, 4 };
	unsigned int order = most > 1 ? min(ilog2(most), orders[0]) : 0, next = 0;
	bool left = current->thread.leaves_page;

	current->thread.leaves_page = leaves;
	run->pages = NULL;
	while (order && !run->pages) {
		run->pages = alloc_pages(gfp & ~__GFP_COMP, order);
		if (run->pages)
			break;
		while (next < ARRAY_SIZE(orders) && orders[next] >= order)
			next++;
		order = next < ARRAY_SIZE(orders) ? orders[next] : 0;
	}
	current->thread.leaves_page = left;
	if (!run->pages)
		return false;
	split_page(run->pages, order);
	run->left = 1UL << order;
	return true;
}

bool hosted_run_takes(struct hosted_run *run, unsigned long most)
{
	return takes(run, most, GFP_TRANSHUGE_LIGHT | __GFP_CMA, hosted_host->page_owners);
}

bool hosted_run_takes_shared(struct hosted_run *run, unsigned long most)
{
	unsigned long at;

	if (!takes(run, most, GFP_TRANSHUGE_LIGHT, false))
		return false;
	if (hosted_host->empties_for_all &&
	    hosted_host->memory_empty(__pa(page_address(run->pages)), run->left << PAGE_SHIFT))
		return true;
	for (at = 0; at < run->left; at++)
		clear_page(page_address(run->pages + at));
	return true;
}

/*
 * A new page for the run of pages that the task is bringing, one that lies beside the one before, or
 * NULL when there is none. The host shows pages that lie side by side to the process with one call, and
 * the kernel reaches them with one. The allocator gives them one by one in any order, and mostly the
 * last one that came free first, so the run takes a block and splits it. It holds no more pages than
 * the run still wants and `vma` has from `address` on, nobody waits for one, and what it does not use is
 * free as the run ends.
 */
static struct page *page_of_run(struct hosted_run *run, const struct vm_area_struct *vma,
				unsigned long address)
{
	unsigned long most = min3(run->wanted, HOSTED_RUN_MOST >> PAGE_SHIFT,
				  (vma->vm_end - address) >> PAGE_SHIFT);

	if (run->wanted)
		run->wanted--;
	if (!run->left && !hosted_run_takes(run, most))
		return NULL;
	run->left--;
	return run->pages++;
}

/*
 * New pages of a process come from a piece of the kernel's memory that is its alone, as large as the least that
 * its host gives memory for at once. Once the process has the first of them it has room for them all, and the
 * kernel's code in its compartment has it get the others by itself: nobody leaves the compartment for them
 * (hosted_queue_at_once()). Room is no memory: a page takes that when it is touched. Only for a process that used
 * up a whole piece before, the host has memory for what is left of the next one at once: to have it for 15 pages
 * together takes less than for one as it is touched, and the next pages that the process touches are these,
 * wherever they are. That is 60 KiB at most, of one process, until it gives the piece back.
 *
 * Each page of the piece is given once. One that comes free goes back to the allocator, as any page does, and is
 * a page like others when it comes here again. A process has one piece at a time, and what is left of that is all
 * it holds without having asked for it. It gives that back when it is not in front any more, when the host's
 * memory is short, and when it ends.
 */
#if defined(CONFIG_HOSTED_DOOR) && defined(CONFIG_HOSTED_LOCK_WAIT) && defined(CONFIG_HOSTED_X86_64)
#define ROOM_ORDER	(HOSTED_WHOLE_SHIFT - PAGE_SHIFT)
#define ROOM_PAGES	(1UL << ROOM_ORDER)

static void free_each(unsigned long pfn, unsigned long pages)
{
	while (pages--)
		__free_page(pfn_to_page(pfn++));
}

/* Whether the kernel's code gives the process of `mm` its new pages by itself. */
static bool has_rooms(const struct mm_struct *mm)
{
	const struct hosted_queue *queue = (const struct hosted_queue *)mm->context.queue;

	return hosted_inside_window && hosted_host->page_owners && mm->context.space && queue &&
	       READ_ONCE(queue->open) == 1;
}

/*
 * A process that gave back every page of the piece it used last may have the same one again next. What it gave
 * back goes with the next thing that it applies (hosted_queue_gone()), and the memory of a page that went into
 * its tables before that would go as well, with what the program wrote there. So its first page goes by the queue,
 * behind all of that.
 */
void hosted_room_anew(struct mm_struct *mm, unsigned long pfn)
{
	spin_lock(&mm->context.lock);
	if (mm->context.room_at >> HOSTED_WHOLE_SHIFT == pfn >> ROOM_ORDER) {
		WRITE_ONCE(mm->context.room_at, 0);
		WRITE_ONCE(mm->context.room_entry, 0);
	}
	spin_unlock(&mm->context.lock);
}

/* The next new page of the piece of the running process, or NULL: then it comes from anywhere. */
static struct page *room_page(void)
{
	struct mm_struct *mm = current->mm;
	struct page *page = NULL, *made;
	unsigned long spare = 0, left = 0;

	if (!has_rooms(mm))
		return NULL;
	if (!READ_ONCE(mm->context.room_left)) {
		made = alloc_pages(GFP_HIGHUSER_MOVABLE | __GFP_NORETRY | __GFP_NOWARN, ROOM_ORDER);
		if (!made)
			return NULL;
		split_page(made, ROOM_ORDER);
		spare = page_to_pfn(made);
		/* All of it is this task's yet, so nobody says anew that there is room. */
		hosted_room_anew(mm, spare);
	}
	spin_lock(&mm->context.room_lock);
	if (spare && !mm->context.room_left) {
		mm->context.room = spare;
		mm->context.room_left = ROOM_PAGES;
		spare = 0;
	}
	left = mm->context.room_left;
	if (left) {
		page = pfn_to_page(mm->context.room + ROOM_PAGES - left);
		WRITE_ONCE(mm->context.room_left, left - 1);
		if (left == 1)
			WRITE_ONCE(mm->context.room_used, true);
	}
	spin_unlock(&mm->context.room_lock);
	/* Another thread of the process had one first. */
	if (spare)
		free_each(spare, ROOM_PAGES);
	return page;
}

/* As the task is given `page` of its process's piece, or, with NULL, one from elsewhere. */
static void room_given(const struct page *page)
{
	struct thread_struct *thread = &current->thread;
	unsigned long at = page ? page_to_pfn(page) << PAGE_SHIFT : 0;

	if (!page || thread->room_to != at)
		thread->room_from = at;
	thread->room_to = page ? at + PAGE_SIZE : 0;
}

void hosted_room_ends(struct mm_struct *mm, bool ending)
{
	unsigned long pfn, left, one;
	bool told;

	spin_lock(&mm->context.room_lock);
	left = mm->context.room_left;
	pfn = mm->context.room + ROOM_PAGES - left;
	WRITE_ONCE(mm->context.room_left, 0);
	WRITE_ONCE(mm->context.room_used, false);
	spin_unlock(&mm->context.room_lock);
	/* The piece may be this process's again before long, and it has to have room for it anew then. */
	spin_lock(&mm->context.lock);
	told = !ending && mm->context.room_at >> HOSTED_WHOLE_SHIFT == pfn >> ROOM_ORDER;
	WRITE_ONCE(mm->context.room_at, 0);
	WRITE_ONCE(mm->context.room_entry, 0);
	spin_unlock(&mm->context.lock);
	for (one = pfn; told && one < pfn + left; one++) {
		/*
		 * The process has room for the page and nothing in it. A page that is the process's when it comes
		 * free has the host take back what the process has of it (arch_free_page()).
		 */
		clear_for_one(page_to_virt(pfn_to_page(one)));
		hosted_owner_goes(one << PAGE_SHIFT, mm->context.space - 1, 0);
	}
	free_each(pfn, left);
}
#else
static struct page *room_page(void)
{
	return NULL;
}
static void room_given(const struct page *page) { }
void hosted_room_ends(struct mm_struct *mm, bool ending) { }
void hosted_room_anew(struct mm_struct *mm, unsigned long pfn) { }
#endif

/*
 * A page for a process alone, which reads as zeros. The kernel does not touch it, so nothing is
 * made ready for it: its bytes will be in the process's own memory, and the host would count
 * them twice.
 */
struct folio *vma_alloc_zeroed_movable_folio(struct vm_area_struct *vma, unsigned long address)
{
	struct hosted_run *run = vma->vm_mm == current->mm ? current->thread.run : NULL;
	bool leaves = hosted_host->page_owners;
	struct page *page = NULL;
	struct folio *folio;

	current->thread.leaves_page = leaves;
	/* A step of a walk that is larger than the piece is one call of the host's as it is (mm/walks.c). */
	if (vma->vm_mm == current->mm &&
	    (!run || (!run->left && run->wanted < 1UL << (HOSTED_WHOLE_SHIFT - PAGE_SHIFT)))) {
		page = room_page();
		if (page && run && run->wanted)
			run->wanted--;
	}
	room_given(page);
	if (!page && run)
		page = page_of_run(run, vma, address);
	folio = page ? page_folio(page) :
		       vma_alloc_folio(GFP_HIGHUSER_MOVABLE | __GFP_CMA, 0, vma, address);
	current->thread.leaves_page = false;
	if (folio)
		clear_for_one(folio_address(folio));
	if (folio && run)
		run->came++;
	return folio;
}

/*
 * A page of a folio that is cleared for a process. One of a large folio that nothing maps yet
 * and no file holds is a process's private memory (a multi-size THP, a huge page, or one that
 * khugepaged makes): it reads as zeros and is the process's own as its small pages are, so the
 * kernel does not touch it. A small one comes here only for shared memory, which has to be in
 * the kernel's, as do the pages of hugetlbfs, which processes may share.
 */
void clear_user_highpage(struct page *page, unsigned long address)
{
	struct folio *folio = page_folio(page);

	/* It is no page of the piece, whatever else was at its place. */
	room_given(NULL);
	if (hosted_host->page_owners && folio_test_large(folio) && !folio_test_hugetlb(folio) &&
	    !folio->mapping)
		clear_for_one(page_address(page));
	else
		clear_page(page_address(page));
}

#ifdef HOSTED_CHANGES_INSIDE
/* Pages of a process's own that lie side by side, each held by nobody: folio_ref_freeze(). */
struct leaving {
	struct mm_struct *mm;
	unsigned long first, pages;
	bool drained;
};

/*
 * The pages go to the kernel's memory by the entries only once the process is to give them back. Nobody takes hold
 * of one between: a page that is moved, closed away or looked at by its number is held by who does so.
 */
static void leaving_end(struct leaving *run)
{
	unsigned long pfn, end = run->first + run->pages;
	bool queued;

	if (!run->pages)
		return;
	queued = hosted_queue_drop(run->mm, run->first << PAGE_SHIFT, run->pages);
	for (pfn = run->first; pfn < end; pfn++) {
		/* What the entry says of the kernel's memory there stays, as the host leaves it. */
		if (queued)
			smp_store_release(&hosted_owner_of(pfn << PAGE_SHIFT)->space, 0);
		folio_ref_unfreeze(page_folio(pfn_to_page(pfn)), 1);
	}
	run->pages = 0;
}

static bool leaves(struct leaving *run, struct folio *folio)
{
	unsigned long at = folio_pfn(folio) << PAGE_SHIFT, space = run->mm->context.space - 1;
	const struct hosted_owner *owner;

	if (folio_test_large(folio) || at >= hosted_host->memory_size)
		return false;
	/* The caller holds the page. */
	owner = hosted_owner_of(at);
	if (!owner || !hosted_owner_leaves(owner, space))
		return false;
	if (!folio_ref_freeze(folio, 1)) {
		/* One that came a moment ago is held by the list of new pages of this processor. */
		if (run->drained || folio_test_lru(folio))
			return false;
		run->drained = true;
		lru_add_drain();
		if (!folio_ref_freeze(folio, 1))
			return false;
	}
	/* What was seen before may have changed until nobody else could hold it. */
	if (hosted_owner_leaves(owner, space))
		return true;
	folio_ref_unfreeze(folio, 1);
	return false;
}

void hosted_pages_leave(struct mmu_gather *tlb)
{
	struct leaving run = { .mm = tlb->mm };
	struct mmu_gather_batch *batch;
	unsigned int at;

	if (!hosted_is_inside() || tlb->mm != current->mm || !current->thread.door.takes_to)
		return;
	for (batch = &tlb->local; batch && batch->nr; batch = batch->next) {
		for (at = 0; at < batch->nr; at++) {
			struct encoded_page *one = batch->encoded_pages[at];
			struct page *page = encoded_page_ptr(one);

			/* Several of a large folio, and how many are in the next word. */
			if (encoded_page_flags(one) & ENCODED_PAGE_BIT_NR_PAGES_NEXT) {
				at++;
				continue;
			}
			if (run.pages && page_to_pfn(page) != run.first + run.pages)
				leaving_end(&run);
			if (!leaves(&run, page_folio(page)))
				continue;
			if (!run.pages)
				run.first = page_to_pfn(page);
			run.pages++;
		}
	}
	leaving_end(&run);
}
#endif

static void own_page_freed(unsigned long pfn);

void arch_free_page(struct page *page, int order)
{
	unsigned long at = page_to_pfn(page) << PAGE_SHIFT;
	unsigned long end = at + (PAGE_SIZE << order);
	unsigned long part = 1UL << hosted_host->page_owners_shift;
	unsigned long page_at;

	hosted_used(page, order, false);
	/* A page given from a piece of a process's is freed alone, as it was given. */
	if (!order)
		own_page_freed(page_to_pfn(page));
#if defined(CONFIG_HOSTED_DOOR) && defined(CONFIG_HOSTED_LOCK_WAIT)
	/* It was filled and did not go to the program after all: the process gives back what it has there. */
	if (!order && at && current->thread.filled == at && current->mm)
		hosted_owner_goes(at, current->mm->context.space - 1, 0);
#endif
	if (!hosted_host->page_owners || at >= hosted_host->memory_size)
		return;
	/* At its start the kernel frees all of its memory here once, which is no process's. */
	for (page_at = at; page_at < end; page_at = round_down(page_at, part) + part) {
		unsigned long next = min(end, round_down(page_at, part) + part);
		/* Asked first: when the part comes now, each of its pages has its own mark by then. */
		bool held = owners_held(page_at);
		struct hosted_owner *owner = hosted_owner_of(page_at);
		unsigned long number;

		if (held) {
			hosted_host->page_drop(at, 1UL << order);
			return;
		}
		for (number = 0; owner && number < (next - page_at) >> PAGE_SHIFT; number++) {
			if (READ_ONCE(owner[number].space) ||
			    READ_ONCE(owner[number].guest) & HOSTED_PAGE_HELD) {
				hosted_host->page_drop(at, 1UL << order);
				return;
			}
		}
	}
}

/*
 * A process has a driver of the host's use its memory. The driver reads the addresses in the
 * process's own memory after this kernel has looked at them, so another of the process's threads
 * may have it take pages this kernel knows nothing of, and it may hold them for as long as the
 * process, or one it gave its file to, wants. Every page the process has is therefore taken for
 * one that is held, until it is free: the host then takes what is held out of the kernel's memory
 * (page_drop, from arch_free_page()) before the page can be anybody's, and what the driver holds is
 * no memory of the guest's any more. That is by page and not by process, so it does not matter who
 * frees the page last: a child, another process with the same shared memory, or the page cache. A
 * page of a file or of shared memory that is not free stays what it is, and the driver may go on
 * using it, as it may on any Linux.
 *
 * A page that this process shares with the one it was forked from is given up first: written to
 * by the other once this process has let go of it, it would stay the same page and never be free
 * in between.
 */
struct holding {
	unsigned long space;
	/* A page that the process shares with another until one of them writes to it, or 0. */
	unsigned long shared;
};

/* The `pages` pages at `pfn` that the process has at `address`. Nonzero ends the walk. */
static int hold_pages(struct holding *it, unsigned long pfn, unsigned long pages,
		      unsigned long address)
{
	struct page *page = pfn_to_page(pfn);

	if (PageAnon(page) && !PageAnonExclusive(page)) {
		/* The process does not have it either, and cannot get a copy. */
		if (hosted_page_lost(page_to_virt(page)))
			return 0;
		it->shared = address;
		return 1;
	}
	hosted_host->device_holds(it->space, pfn << PAGE_SHIFT, pages);
	return 0;
}

static int hold_pte(pte_t *pte, unsigned long address, unsigned long next, struct mm_walk *walk)
{
	pte_t entry = ptep_get(pte);

	if (!pte_present(entry) || pte_special(entry) || !pfn_valid(pte_pfn(entry)))
		return 0;
	return hold_pages(walk->private, pte_pfn(entry), 1, address);
}

static int hold_pmd(pmd_t *pmd, unsigned long address, unsigned long next, struct mm_walk *walk)
{
	spinlock_t *lock = pmd_trans_huge_lock(pmd, walk->vma);
	int result = 0;

	if (!lock)
		return 0;
	if (pmd_present(*pmd) && !is_huge_zero_pmd(*pmd))
		result = hold_pages(walk->private,
				    pmd_pfn(*pmd) + ((address & ~PMD_MASK) >> PAGE_SHIFT),
				    (next - address) >> PAGE_SHIFT, address);
	spin_unlock(lock);
	/* The walk does not split it to look at its pages one by one. */
	walk->action = ACTION_CONTINUE;
	return result;
}

static const struct mm_walk_ops hold_walk = {
	.pmd_entry = hold_pmd,
	.pte_entry = hold_pte,
	.walk_lock = PGWALK_RDLOCK,
};

static int hold_all(struct mm_struct *mm)
{
	struct holding it = { .space = mm->context.space };
	unsigned long from = 0;
	int error = mmap_read_lock_killable(mm);

	if (error)
		return error;
	/* What the process is given from here on counts without being told of. */
	hosted_host->device_holds(it.space, 0, 0);
	while (walk_page_range(mm, from, TASK_SIZE, &hold_walk, &it) > 0) {
		struct vm_area_struct *vma = vma_lookup(mm, it.shared);
		vm_fault_t fault;

		from = it.shared;
		/* The process gets a copy, or the page itself when nobody else has it any more. */
		fault = vma ? handle_mm_fault(vma, from, FAULT_FLAG_UNSHARE, NULL) : VM_FAULT_SIGSEGV;
		/* Its bytes went with the process that had them: it is passed over from here on. */
		if (fault & VM_FAULT_HWPOISON) {
			from += PAGE_SIZE;
		} else if (fault & VM_FAULT_ERROR) {
			error = vm_fault_to_errno(fault, 0);
			break;
		}
		if (fatal_signal_pending(current)) {
			error = -EINTR;
			break;
		}
		cond_resched();
	}
	mmap_read_unlock(mm);
	return error;
}

int hosted_space_held(void)
{
	static DEFINE_MUTEX(holding);
	struct mm_struct *mm = current->mm;
	int error;

	if (smp_load_acquire(&mm->context.device_holds))
		return 0;
	/* A thread that comes meanwhile waits: the driver is asked nothing before it is done. */
	error = mutex_lock_killable(&holding);
	if (error)
		return error;
	if (!mm->context.device_holds) {
		error = hold_all(mm);
		if (!error)
			smp_store_release(&mm->context.device_holds, true);
	}
	mutex_unlock(&holding);
	return error;
}

/*
 * Who a page is copied for is known here and not where it is copied: the kernel copies with
 * copy_mc_to_kernel() (hosted_copy_mc()), which is told of two addresses and nothing else. The
 * linker sends every caller here (--wrap in the Makefile).
 */
vm_fault_t __real_handle_mm_fault(struct vm_area_struct *vma, unsigned long address,
				  unsigned int flags, struct pt_regs *regs);
vm_fault_t __wrap_handle_mm_fault(struct vm_area_struct *vma, unsigned long address,
				  unsigned int flags, struct pt_regs *regs);

vm_fault_t __wrap_handle_mm_fault(struct vm_area_struct *vma, unsigned long address,
				  unsigned int flags, struct pt_regs *regs)
{
	struct vm_area_struct *before = current->thread.faulted;
	vm_fault_t fault;

	current->thread.faulted = vma;
	fault = __real_handle_mm_fault(vma, address, flags, regs);
	current->thread.faulted = before;
	return fault;
}

/*
 * Has the host make the copy at `to` of the whole page at `from` in the memory of the process it is
 * for, and leave what is copied where it is. False when it does not, and the kernel is to copy.
 *
 * A process that wrote to a page it shares, or to one it may only read, gets a copy of its own. The
 * host puts it into that process's memory, where the process's own pages are, so the kernel does
 * not touch it: it would count twice and stay in the kernel's memory after the process is gone. The
 * page that is copied may be in a process's memory too, and is not brought from there for this. A
 * page that the kernel moves is locked: a process's own stays in that process's memory, and the
 * kernel only maps it. The copy of a large folio's page may be one that processes share, and is the
 * kernel's to make, as is one that no fault is for (as when a process forks).
 */
bool hosted_page_copied(void *to, const void *from)
{
	struct vm_area_struct *vma = current->thread.faulted;
	unsigned long thread = current->thread.guest;
	unsigned long at = __pa(to);
	struct folio *folio;

	/* The host has no way to read a page of its files where it shows one. */
	if (!hosted_host->page_owners || max(at, __pa(from)) >= hosted_host->memory_size)
		return false;
	folio = virt_to_folio(to);
	if (folio_test_locked(folio))
		return hosted_page_elsewhere(from) && hosted_host->page_copy(at, __pa(from), 0);
	if (!vma || folio_test_large(folio))
		return false;
	if (vma->vm_mm == current->mm)
		return thread && hosted_host->page_copy(at, __pa(from), thread);
	return vma->vm_mm->context.space &&
	       hosted_host->page_copy_for(at, __pa(from), vma->vm_mm->context.space);
}

bool hosted_page_lost_too(void *to)
{
	unsigned long at = __pa(to);

	/* The page a page is moved to is locked, as that one is, and nobody else's yet. */
	if (!folio_test_locked(virt_to_folio(to)) || !entries_ready(at, PAGE_SIZE))
		return false;
	clear_page(to);
	WRITE_ONCE(hosted_owner_of(at)->space, HOSTED_PAGE_LOST);
	return true;
}

/*
 * What splits a large folio of a process's looks for pages of it that are zeros, to have the
 * process map the one page of zeros instead. The bytes of a page that is not in the kernel's memory
 * are not looked at for that, and are taken for others: those of one that is lost most of all.
 */
int memcmp_pages(struct page *one, struct page *other)
{
	if (hosted_page_elsewhere(page_to_virt(one)) || hosted_page_elsewhere(page_to_virt(other)))
		return 1;
	return memcmp(page_to_virt(one), page_to_virt(other), PAGE_SIZE);
}

/*
 * The page at `from` was copied for a process that writes to it. Whoever made the copy, the host or
 * the kernel, read it here when it was not in a process's memory, and has no more use for it.
 */
void hosted_page_copied_from(const void *from)
{
	if (!current->thread.faulted)
		return;
	/* A page of a host file, shown behind the memory: the host's cache has it without us. */
	if (__pa(from) >= hosted_host->memory_size)
		hosted_host->file_rest(__pa(from), PAGE_SIZE);
	else if (hosted_data_page(from))
		hosted_page_rest(from);
}

/*
 * A new page is about to be mapped for the first time, in one process. What fills such a page
 * leaves it in the kernel's memory where the host cannot read what it is copied from (a page of a
 * host file) or where nothing says that it is for a process (the copies fs/dax.c and fs/pages.c
 * make for a program that writes to a file's page of its own, and what UFFDIO_COPY brings of
 * parts of two pages or of one that is in the kernel's memory itself). All of them are complete
 * here and nobody else has them yet, so the host has the running process copy its own into its
 * memory, and the kernel's is free again. A page that is there already, or that nobody wrote
 * yet, stays as it is.
 */
void __real_folio_add_new_anon_rmap(struct folio *folio, struct vm_area_struct *vma,
				    unsigned long address, rmap_t flags);
void __wrap_folio_add_new_anon_rmap(struct folio *folio, struct vm_area_struct *vma,
				    unsigned long address, rmap_t flags);

void __wrap_folio_add_new_anon_rmap(struct folio *folio, struct vm_area_struct *vma,
				    unsigned long address, rmap_t flags)
{
	unsigned long at = folio_pfn(folio) << PAGE_SHIFT;
	unsigned long thread = current->thread.guest;
	u64 since = hosted_spent_now();

	/* Where the host does not, the page stays the kernel's, which is as right. */
	if (hosted_host->page_owners && thread && vma->vm_mm == current->mm &&
	    !folio_test_large(folio) && !hosted_page_elsewhere(folio_address(folio)) &&
	    hosted_host->page_copy(at, at, thread))
		hosted_spent_did(HOSTED_SPENT_HOMED, since);
	__real_folio_add_new_anon_rmap(folio, vma, address, flags);
}

#ifdef CONFIG_USERFAULTFD
/*
 * UFFDIO_COPY fills new pages of a process with others of it: a collector of garbage moves what it
 * keeps with it, page after page. Upstream copies each into the new page here, and only then says
 * that the page is a process's (__wrap_folio_add_new_anon_rmap()), so the bytes came out of the
 * process's memory and went back there, and the kernel's page had to be made and given back for
 * them. The host copies such a page from the one to the other while the task is in here, and the
 * kernel has no memory put behind the new one (hosted_page_to_fill()).
 */
ssize_t __real_mfill_atomic_copy(struct userfaultfd_ctx *ctx, unsigned long dst_start,
				 unsigned long src_start, unsigned long len, uffd_flags_t flags);
ssize_t __wrap_mfill_atomic_copy(struct userfaultfd_ctx *ctx, unsigned long dst_start,
				 unsigned long src_start, unsigned long len, uffd_flags_t flags);

ssize_t __wrap_mfill_atomic_copy(struct userfaultfd_ctx *ctx, unsigned long dst_start,
				 unsigned long src_start, unsigned long len, uffd_flags_t flags)
{
	ssize_t copied;

	/* Another process may bring the pages: they are not in the memory of the one that runs. */
	current->thread.fills_pages = hosted_host->page_owners && current->thread.guest &&
				      ctx->mm == current->mm;
	copied = __real_mfill_atomic_copy(ctx, dst_start, src_start, len, flags);
	current->thread.fills_pages = false;
	current->thread.filled = 0;
	return copied;
}

#ifdef CONFIG_SHMEM
/* A page of shared memory is no process's own. */
int __real_shmem_mfill_atomic_pte(pmd_t *dst_pmd, struct vm_area_struct *dst_vma,
				  unsigned long dst_addr, unsigned long src_addr,
				  uffd_flags_t flags, struct folio **foliop);
int __wrap_shmem_mfill_atomic_pte(pmd_t *dst_pmd, struct vm_area_struct *dst_vma,
				  unsigned long dst_addr, unsigned long src_addr,
				  uffd_flags_t flags, struct folio **foliop);

int __wrap_shmem_mfill_atomic_pte(pmd_t *dst_pmd, struct vm_area_struct *dst_vma,
				  unsigned long dst_addr, unsigned long src_addr,
				  uffd_flags_t flags, struct folio **foliop)
{
	bool fills = current->thread.fills_pages;
	int error;

	current->thread.fills_pages = false;
	error = __real_shmem_mfill_atomic_pte(dst_pmd, dst_vma, dst_addr, src_addr, flags,
					      foliop);
	/*
	 * One whose bytes could not be read here is read by the caller with the locks let go, and
	 * is shared memory's still: the rest of the call copies as upstream does.
	 */
	current->thread.fills_pages = fills && error != -ENOENT;
	return error;
}
#endif
#endif

bool hosted_page_fills(const void *to, unsigned long count)
{
	/* An interrupt that reads the process's memory meanwhile reads it for itself. */
	return current->thread.fills_pages && in_task() && count == PAGE_SIZE && PAGE_ALIGNED(to) &&
	       virt_addr_valid(to) && !folio_test_large(virt_to_folio(to));
}

void hosted_page_to_fill(void *page)
{
	clear_for_one(page);
}

struct page *hosted_page_of_room(void)
{
	struct page *page = hosted_is_inside() ? room_page() : NULL;

	room_given(page);
	return page;
}

bool hosted_page_filled_here(void *to, unsigned long from, const void *page)
{
#if defined(CONFIG_HOSTED_DOOR) && defined(CONFIG_HOSTED_LOCK_WAIT)
	struct mm_struct *mm = current->mm;
	unsigned long at = __pa(to), space;
	const struct hosted_owner *owner;
	bool begun, whole;

	if (!hosted_is_inside() || !hosted_page_fills(to, PAGE_SIZE) || at < current->thread.room_from ||
	    at + PAGE_SIZE > current->thread.room_to)
		return false;
	space = mm->context.space - 1;
	if (hosted_queue_fill(mm, at, from, &begun)) {
		current->thread.filled = at;
		return true;
	}
	if (begun) {
		/*
		 * What the process has there now is not zeros. It takes that back, and the page is as new as before
		 * for whoever fills it next.
		 */
		hosted_owner_goes(at, space, 0);
		hosted_host->page_drop(at, 1);
		clear_for_one(to);
		return false;
	}
	/* The first page of a piece, which the process has yet to hear of. The caller holds the one at `page`. */
	owner = page ? hosted_owner_of(__pa(page)) : NULL;
	whole = owner && hosted_owner_leaves(owner, space);
	if (!whole || !hosted_queue_copy(mm, at, __pa(page)))
		return false;
	current->thread.filled = at;
	return true;
#else
	return false;
#endif
}

bool hosted_page_filled(void *to, const void *from)
{
	if (!hosted_page_fills(to, PAGE_SIZE))
		return false;
	return hosted_host->page_copy(__pa(to), __pa(from), current->thread.guest);
}

/*
 * The kernel moves a page (to put free memory together, or pages into a larger one). A page that
 * is a process's own is copied in that process's memory, where the copy is the process's own
 * as well; the kernel only maps it.
 */
void hosted_copy_page(void *to, const void *from)
{
	if (hosted_host->page_owners && hosted_page_elsewhere(from) &&
	    hosted_host->page_copy(__pa(to), __pa(from), 0))
		return;
	hosted_page_here(from);
	if (hosted_page_lost(from))
		hosted_copy_user_page(to, from);
	else
		memcpy(to, from, PAGE_SIZE);
}

/*
 * Pages that go back into the memory of the one process that maps them, once the kernel is done
 * with them. A pin ends where nothing may wait (as a disk's transfer ends), so the page waits on
 * this list for a work item, which finds where the process maps it.
 */
struct going_home {
	struct llist_node node;
	struct folio *folio;
	/* The CPUs' lists of new pages let go of it once already. */
	bool drained;
};

static LLIST_HEAD(going_home);
static void send_home(struct work_struct *work);
static DECLARE_WORK(going_home_work, send_home);
/*
 * Entries of the list kept in reserve: an unpin cannot wait for memory, and a page whose entry
 * it could not have would stay in the kernel's memory.
 */
#define GOING_HOME_KEPT	256
static mempool_t *going_home_entries;

static int __init going_home_start(void)
{
	going_home_entries = mempool_create_kmalloc_pool(GOING_HOME_KEPT,
							 sizeof(struct going_home));
	return going_home_entries ? 0 : -ENOMEM;
}
core_initcall(going_home_start);

/*
 * Whether one process alone maps `folio`, and its bytes are in the kernel's memory. Of a large
 * folio, some of them: it goes home page by page (go_home()).
 */
static bool one_process_here(struct folio *folio)
{
	long page;

	if (!hosted_host->page_owners || !folio_test_anon(folio))
		return false;
	if (!folio_test_large(folio))
		return folio_mapcount(folio) == 1 && !hosted_page_elsewhere(folio_address(folio));
	if (!folio_mapped(folio) || folio_maybe_mapped_shared(folio))
		return false;
	for (page = 0; page < folio_nr_pages(folio); page++)
		if (!hosted_page_elsewhere(folio_address(folio) + page * PAGE_SIZE))
			return true;
	return false;
}

struct mapped_at {
	struct mm_struct *mm;
	unsigned long address;
};

static bool found_mapping(struct folio *folio, struct vm_area_struct *vma, unsigned long address,
			  void *arg)
{
	struct mapped_at *at = arg;

	/* The address space is held from here: the walk's lock keeps it until then. */
	if (mmget_not_zero(vma->vm_mm)) {
		at->mm = vma->vm_mm;
		at->address = address;
	}
	return false;
}

/*
 * Where the one process that maps `folio` has it, with its address space held (mmput() lets
 * go). The folio is locked.
 */
static struct mapped_at mapping_of(struct folio *folio)
{
	struct mapped_at at = {};
	struct rmap_walk_control walk = {
		.arg = &at,
		.rmap_one = found_mapping,
	};

	if (one_process_here(folio) && !folio_maybe_dma_pinned(folio))
		rmap_walk(folio, &walk);
	return at;
}

/*
 * Whether somebody besides what maps `folio` and the caller holds it: they are not done with it
 * yet. A compare of two counts, which takes no lock, maps nothing and copies nothing, so a page
 * that is still held costs next to nothing each time it is looked at again.
 */
static bool held_elsewhere(struct folio *folio)
{
	return folio_ref_count(folio) != folio_expected_ref_count(folio) + 1;
}

/* What became of a page that was to go home. */
enum home {
	/* It went, or it is no page of one process's own any more. */
	HOME_DONE,
	/* Somebody else still holds it. */
	HOME_HELD,
};

/*
 * Has the host move `folio` into the memory of the process that maps it, as the kernel moves a
 * page elsewhere: the folio is locked, its mapping becomes a migration entry, and its count is
 * frozen. A fault, a pin or a read of the process's memory (uaccess.c) that comes meanwhile
 * meets the entry and waits for the folio's lock, then finds the page in the process's memory.
 * No table's lock is held while the host waits for the process to copy the page, and the
 * process has the page again when the entry is put back. The caller holds the folio.
 */
static enum home go_home(struct folio *folio);

/*
 * A large folio goes home page by page: it is split into its pages first, which moves no byte
 * (split_folio()), and each page that is the process's then goes as a small one does. The bytes
 * stay in one place throughout, the kernel's memory until each page goes, so there is one copy.
 * The caller holds `folio`, which is the first page's afterwards.
 */
static enum home go_home_large(struct folio *folio)
{
	unsigned long pfn = folio_pfn(folio);
	long pages = folio_nr_pages(folio);
	enum home result = HOME_DONE;
	long page;
	int split;

	folio_lock(folio);
	split = folio_test_large(folio) && one_process_here(folio) ? split_folio(folio) : -EAGAIN;
	folio_unlock(folio);
	if (split)
		return one_process_here(folio) ? HOME_HELD : HOME_DONE;
	for (page = 0; page < pages; page++) {
		struct folio *one = pfn_folio(pfn + page);

		/* The others are held by their mappings alone: take hold while each goes. */
		if (page && !folio_try_get(one))
			continue;
		if (go_home(one) == HOME_HELD)
			result = HOME_HELD;
		if (page)
			folio_put(one);
	}
	return result;
}

static enum home go_home(struct folio *folio)
{
	enum home result = HOME_DONE;
	struct anon_vma *anon_vma;
	struct mapped_at at;
	int expected;

	if (folio_test_large(folio))
		return go_home_large(folio);
	if (held_elsewhere(folio))
		return HOME_HELD;
	folio_lock(folio);
	at = mapping_of(folio);
	if (!at.mm)
		goto unlock;
	/* Once more with the folio locked, as the move needs it. */
	if (held_elsewhere(folio)) {
		result = HOME_HELD;
		goto put;
	}
	/* Kept until the mapping is back, as migration keeps it. */
	anon_vma = at.mm->context.space ? folio_get_anon_vma(folio) : NULL;
	if (!anon_vma)
		goto put;
	try_to_migrate(folio, 0);
	expected = folio_expected_ref_count(folio) + 1;
	if (!folio_mapped(folio) && folio_ref_freeze(folio, expected)) {
		hosted_host->page_home(folio_pfn(folio) << PAGE_SHIFT, at.mm->context.space,
				       at.address);
		folio_ref_unfreeze(folio, expected);
	} else {
		result = HOME_HELD;
	}
	remove_migration_ptes(folio, folio, 0);
	put_anon_vma(anon_vma);
put:
	mmput_async(at.mm);
unlock:
	folio_unlock(folio);
	return result;
}

/*
 * As go_home(), and once more after the CPUs' lists of new pages let go of the page, the first
 * time one of them may hold it.
 */
static enum home go_home_entry(struct going_home *one)
{
	enum home result = go_home(one->folio);

	if (result == HOME_DONE || one->drained)
		return result;
	one->drained = true;
	lru_add_drain_all();
	return go_home(one->folio);
}

static void send_home(struct work_struct *work)
{
	struct llist_node *list = llist_del_all(&going_home);
	struct going_home *one, *next;

	llist_for_each_entry_safe(one, next, list, node) {
		go_home_entry(one);
		folio_put(one->folio);
		mempool_free(one, going_home_entries);
	}
}

static bool in_own_piece(struct folio *folio, struct mm_struct *mm);

/* Holds `folio` to send it home after a pin of it ends, when it may go. */
static bool may_go_home(struct folio *folio)
{
	/* A page in a piece of its process's is in that process's memory already. */
	if (!one_process_here(folio) || in_own_piece(folio, NULL))
		return false;
	folio_get(folio);
	return true;
}

/* The pin of `folio`, held since may_go_home(), ended. */
static void unpinned(struct folio *folio)
{
	struct going_home *one;

	/*
	 * The caller may hold locks of its own, which finding the mapping must not wait behind, so
	 * the work item does it in every case.
	 */
	one = NULL;
	if (going_home_entries && !folio_maybe_dma_pinned(folio))
		one = mempool_alloc(going_home_entries, GFP_ATOMIC);
	if (!one) {
		folio_put(folio);
		return;
	}
	one->folio = folio;
	one->drained = false;
	llist_add(&one->node, &going_home);
	schedule_work(&going_home_work);
}

/*
 * Every way a pin ends, as the linker sends the callers here (--wrap in the Makefile): the
 * kernel's own function ends the pin, and the page then goes home when it may.
 */
void __real_unpin_user_page(struct page *page);
void __real_unpin_user_pages(struct page **pages, unsigned long npages);
void __real_unpin_user_pages_dirty_lock(struct page **pages, unsigned long npages,
					bool make_dirty);
void __real_unpin_user_page_range_dirty_lock(struct page *page, unsigned long npages,
					     bool make_dirty);
void __real_unpin_user_folio(struct folio *folio, unsigned long npages);
void __real_unpin_folio(struct folio *folio);
void __real_unpin_folios(struct folio **folios, unsigned long nfolios);
void __wrap_unpin_user_page(struct page *page);
void __wrap_unpin_user_pages(struct page **pages, unsigned long npages);
void __wrap_unpin_user_pages_dirty_lock(struct page **pages, unsigned long npages,
					bool make_dirty);
void __wrap_unpin_user_page_range_dirty_lock(struct page *page, unsigned long npages,
					     bool make_dirty);
void __wrap_unpin_user_folio(struct folio *folio, unsigned long npages);
void __wrap_unpin_folio(struct folio *folio);
void __wrap_unpin_folios(struct folio **folios, unsigned long nfolios);

void __wrap_unpin_user_page(struct page *page)
{
	struct folio *folio = page_folio(page);
	bool home = may_go_home(folio);

	__real_unpin_user_page(page);
	if (home)
		unpinned(folio);
}

void __wrap_unpin_user_pages(struct page **pages, unsigned long npages)
{
	unsigned long at;

	for (at = 0; at < npages; at++)
		__wrap_unpin_user_page(pages[at]);
}

void __wrap_unpin_user_pages_dirty_lock(struct page **pages, unsigned long npages,
					bool make_dirty)
{
	unsigned long at;

	for (at = 0; at < npages; at++) {
		struct folio *folio = page_folio(pages[at]);
		bool home = may_go_home(folio);

		__real_unpin_user_pages_dirty_lock(&pages[at], 1, make_dirty);
		if (home)
			unpinned(folio);
	}
}

void __wrap_unpin_user_page_range_dirty_lock(struct page *page, unsigned long npages,
					     bool make_dirty)
{
	unsigned long at;

	for (at = 0; at < npages; at++) {
		/* By its frame number, which holds however the memmap is laid out. */
		struct page *one = pfn_to_page(page_to_pfn(page) + at);
		struct folio *folio = page_folio(one);
		bool home = may_go_home(folio);

		__real_unpin_user_page_range_dirty_lock(one, 1, make_dirty);
		if (home)
			unpinned(folio);
	}
}

void __wrap_unpin_user_folio(struct folio *folio, unsigned long npages)
{
	bool home = may_go_home(folio);

	__real_unpin_user_folio(folio, npages);
	if (home)
		unpinned(folio);
}

void __wrap_unpin_folio(struct folio *folio)
{
	bool home = may_go_home(folio);

	__real_unpin_folio(folio);
	if (home)
		unpinned(folio);
}

void __wrap_unpin_folios(struct folio **folios, unsigned long nfolios)
{
	unsigned long at;

	for (at = 0; at < nfolios; at++)
		__wrap_unpin_folio(folios[at]);
}

/*
 * Pieces of the kernel's memory that hold pages of one process alone. A page that a process
 * lends the kernel again and again (a FUSE server's buffer, which every request is read into)
 * would go home after each time and be brought back for the next: two copies of the page, and
 * two waits for the process, each time. So a page that went home after it was lent, and is lent
 * once more, moves into such a piece instead and stays there. Only that process and the kernel
 * map the piece, so it is still that process's memory: the host counts it as the process's own
 * (piece_own), and lending the page again moves nothing.
 *
 * A piece is a block of the kernel's allocator, of the size the host gives a process at once
 * (HOSTED_PIECE_SHIFT). Its pages go to the process one at a time, and those not given yet stay
 * the piece's. A page the process frees goes back to the allocator, which may hand it to anybody,
 * so the piece is let go then: the pages not given go back too, and the process's other pages
 * there move into another piece the next time it lends them. One that a page leaves when the
 * kernel moves it is let go the same way, and all of a process's go when it ends.
 */
#define PIECE_ORDER	(HOSTED_PIECE_SHIFT - PAGE_SHIFT)
#define PIECE_PAGES	(1UL << PIECE_ORDER)

struct own_piece {
	/* On its address space's list (mm->context.pieces), under own_pieces_lock. */
	struct list_head node;
	struct llist_node leaving;
	struct rcu_head rcu;
	/* The address space whose pages it holds; NULL once it is let go. Under own_pieces_lock. */
	struct mm_struct *mm;
	/* Its first page. */
	unsigned long pfn;
	/* A bit for each page not given yet. Under own_pieces_lock. */
	unsigned long kept;
	/* A bit for each page given to the process. */
	unsigned long given;
	/* Bit 0 once it is to be let go. */
	unsigned long gone;
};

/* Every piece, by its first page's frame number over PIECE_PAGES. */
static DEFINE_XARRAY_FLAGS(own_pieces, XA_FLAGS_LOCK_IRQ);
static DEFINE_SPINLOCK(own_pieces_lock);
/* Pieces that a page of left, for a work item to let go: a page may be freed anywhere. */
static LLIST_HEAD(pieces_to_let_go);
static void let_go_left(struct work_struct *work);
static DECLARE_WORK(pieces_to_let_go_work, let_go_left);

static_assert(PIECE_PAGES <= BITS_PER_LONG);

/* Whether `folio` is in a piece of `mm`'s, or of any address space's with `mm` NULL. */
static bool in_own_piece(struct folio *folio, struct mm_struct *mm)
{
	struct own_piece *piece;
	bool in;

	if (xa_empty(&own_pieces))
		return false;
	rcu_read_lock();
	piece = xa_load(&own_pieces, folio_pfn(folio) >> PIECE_ORDER);
	in = piece && !test_bit(0, &piece->gone) && (!mm || READ_ONCE(piece->mm) == mm);
	rcu_read_unlock();
	return in;
}

/* `piece`, which is off its address space's list, goes: the host is told, its pages go back. */
static void let_go(struct own_piece *piece)
{
	unsigned long flags;
	unsigned long index;

	xa_lock_irqsave(&own_pieces, flags);
	__xa_erase(&own_pieces, piece->pfn >> PIECE_ORDER);
	xa_unlock_irqrestore(&own_pieces, flags);
	hosted_host->piece_own(piece->pfn << PAGE_SHIFT, 0);
	for_each_set_bit(index, &piece->kept, PIECE_PAGES)
		__free_page(pfn_to_page(piece->pfn + index));
	kfree_rcu(piece, rcu);
}

/* Takes `piece` off its address space's list, when it is still on it. */
static void take_off(struct own_piece *piece)
{
	unsigned long flags;

	spin_lock_irqsave(&own_pieces_lock, flags);
	if (piece->mm) {
		list_del(&piece->node);
		piece->mm = NULL;
	}
	spin_unlock_irqrestore(&own_pieces_lock, flags);
}

static void let_go_left(struct work_struct *work)
{
	struct llist_node *list = llist_del_all(&pieces_to_let_go);
	struct own_piece *piece, *next;

	/*
	 * Each was marked gone here first, so it is this work's to let go, also when
	 * hosted_own_pieces_end() took it off already.
	 */
	llist_for_each_entry_safe(piece, next, list, leaving) {
		take_off(piece);
		let_go(piece);
	}
}

/* The page `pfn` was freed. A piece it was given from is not one process's alone any more. */
static void own_page_freed(unsigned long pfn)
{
	struct own_piece *piece;

	if (xa_empty(&own_pieces))
		return;
	rcu_read_lock();
	piece = xa_load(&own_pieces, pfn >> PIECE_ORDER);
	if (piece && test_bit(pfn - piece->pfn, &piece->given) &&
	    !test_and_set_bit(0, &piece->gone)) {
		llist_add(&piece->leaving, &pieces_to_let_go);
		schedule_work(&pieces_to_let_go_work);
	}
	rcu_read_unlock();
}

void hosted_own_pieces_end(struct mm_struct *mm)
{
	struct own_piece *piece, *next;
	unsigned long flags;
	LIST_HEAD(ending);

	spin_lock_irqsave(&own_pieces_lock, flags);
	list_for_each_entry_safe(piece, next, &mm->context.pieces, node) {
		list_del(&piece->node);
		piece->mm = NULL;
		/* One that a page left already waits for the work item, which lets it go. */
		if (!test_and_set_bit(0, &piece->gone))
			list_add(&piece->node, &ending);
	}
	spin_unlock_irqrestore(&own_pieces_lock, flags);
	list_for_each_entry_safe(piece, next, &ending, node)
		let_go(piece);
}

#define PIECE_GFP	(GFP_HIGHUSER | __GFP_NORETRY | __GFP_NOWARN)

/*
 * The pages of a piece that are not given yet are committed, but nothing touches them: nothing
 * zeroes them when the block is split, and a page is written only when it is given, by the move
 * that copies a whole page into it. So the host backs them with no memory, and the piece's
 * commitment is a charge only. Where something did touch them (an allocator that fills or checks
 * new pages, init_on_alloc or page poisoning, or a move that copied and then failed), the host
 * forgets what is in them, and they read as zeros and take no memory again.
 */
static void untouched(unsigned long pfn, unsigned long pages)
{
	hosted_host->memory_free(pfn << PAGE_SHIFT, pages << PAGE_SHIFT);
}

/*
 * Has the part of the kernel's memory that the page `pfn` is in be ready before a move writes
 * the page, as arch_alloc_page() does: a piece whose pages were all not given may not be. False
 * when the host has no memory for it.
 */
static bool ready_to_give(unsigned long pfn)
{
	unsigned long at = pfn << PAGE_SHIFT;

	return hosted_part_ready(at) || hosted_commit(at, PAGE_SIZE);
}

static void own_piece_page_back(struct folio *folio);

/* A page of a piece of `mm`'s, for a page of `mm`'s to move to. NULL when there is none. */
static struct folio *own_piece_page(struct mm_struct *mm)
{
	struct own_piece *piece = NULL, *one;
	unsigned long flags;
	unsigned long index;
	struct folio *folio;
	struct page *pages;

	if (!mm->context.space)
		return NULL;
	spin_lock_irqsave(&own_pieces_lock, flags);
	list_for_each_entry(one, &mm->context.pieces, node) {
		if (one->kept && !test_bit(0, &one->gone)) {
			piece = one;
			break;
		}
	}
	if (piece)
		goto give;
	spin_unlock_irqrestore(&own_pieces_lock, flags);

	piece = kmalloc(sizeof(*piece), GFP_KERNEL);
	if (!piece)
		return NULL;
	/* A block of the allocator starts where a piece does, as its size is a power of two. */
	pages = alloc_pages(PIECE_GFP, PIECE_ORDER);
	if (!pages) {
		kfree(piece);
		return NULL;
	}
	split_page(pages, PIECE_ORDER);
	/* The first is given now, and the move writes all of it. */
	if (want_init_on_alloc(PIECE_GFP) || page_poisoning_enabled_static())
		untouched(page_to_pfn(pages) + 1, PIECE_PAGES - 1);
	piece->mm = mm;
	piece->pfn = page_to_pfn(pages);
	piece->kept = PIECE_PAGES == BITS_PER_LONG ? ~0UL : BIT(PIECE_PAGES) - 1;
	piece->given = 0;
	piece->gone = 0;
	if (xa_insert_irq(&own_pieces, piece->pfn >> PIECE_ORDER, piece, GFP_KERNEL)) {
		for (index = 0; index < PIECE_PAGES; index++)
			__free_page(pages + index);
		kfree(piece);
		return NULL;
	}
	hosted_host->piece_own(piece->pfn << PAGE_SHIFT, mm->context.space);
	spin_lock_irqsave(&own_pieces_lock, flags);
	list_add(&piece->node, &mm->context.pieces);
give:
	index = __ffs(piece->kept);
	piece->kept &= ~BIT(index);
	set_bit(index, &piece->given);
	spin_unlock_irqrestore(&own_pieces_lock, flags);
	folio = pfn_folio(piece->pfn + index);
	/* A page that moves here was lent again; it is still one when the piece is let go. */
	set_bit(PG_arch_1, &folio->flags.f);
	if (!ready_to_give(folio_pfn(folio))) {
		/* The page that was to move stays where it is. */
		own_piece_page_back(folio);
		return NULL;
	}
	return folio;
}

/* `folio`, from own_piece_page(), was not used. */
static void own_piece_page_back(struct folio *folio)
{
	unsigned long pfn = folio_pfn(folio);
	struct own_piece *piece;
	unsigned long flags;
	bool kept = false;

	clear_bit(PG_arch_1, &folio->flags.f);
	/* A move may have copied into it before it failed; nobody else has it yet. */
	untouched(pfn, 1);
	taken(pfn << PAGE_SHIFT, PAGE_SIZE, false);
	rcu_read_lock();
	spin_lock_irqsave(&own_pieces_lock, flags);
	piece = xa_load(&own_pieces, pfn >> PIECE_ORDER);
	/* A piece that is let go has its pages not given go back; this one goes with them. */
	if (piece && piece->mm) {
		clear_bit(pfn - piece->pfn, &piece->given);
		piece->kept |= BIT(pfn - piece->pfn);
		kept = true;
	}
	spin_unlock_irqrestore(&own_pieces_lock, flags);
	rcu_read_unlock();
	if (!kept)
		folio_put(folio);
}

/* The page a page moves to (migrate_pages()), and what to do with it when it does not. */
struct own_piece_target {
	struct folio *folio;
};

static struct folio *own_piece_target_take(struct folio *from, unsigned long target)
{
	struct own_piece_target *to = (struct own_piece_target *)target;
	struct folio *folio = to->folio;

	to->folio = NULL;
	return folio;
}

static void own_piece_target_back(struct folio *folio, unsigned long target)
{
	((struct own_piece_target *)target)->folio = folio;
}

/*
 * Moves a page of one process that went home once after it was lent, and is lent again, into a
 * piece of that process's, where it stays. The kernel moves it as it moves any page
 * (migrate_pages()), from the kernel's memory, where the lending brought it, to the piece, which
 * is the kernel's memory too: the copy is the kernel's own, and the process waits for nothing.
 * Without a piece it goes home as a page lent once does. The entry's hold of the page goes with
 * HOME_DONE, and stays with HOME_HELD.
 */
static enum home lent_again(struct going_home *one)
{
	struct folio *folio = one->folio;
	struct own_piece_target to;
	struct mapped_at at;
	LIST_HEAD(moving);
	enum home result;

	/* A large folio goes home page by page first; a piece takes pages one at a time. */
	if (folio_test_large(folio)) {
		result = go_home_entry(one);
		if (result == HOME_DONE)
			folio_put(folio);
		return result;
	}
	if (held_elsewhere(folio)) {
		if (one->drained)
			return HOME_HELD;
		/* The CPUs' lists of new pages may hold it, the first time. */
		one->drained = true;
		lru_add_drain_all();
		if (held_elsewhere(folio))
			return HOME_HELD;
	}
	folio_lock(folio);
	at = mapping_of(folio);
	folio_unlock(folio);
	if (!at.mm) {
		folio_put(folio);
		return HOME_DONE;
	}
	to.folio = own_piece_page(at.mm);
	if (!to.folio) {
		mmput_async(at.mm);
		result = go_home_entry(one);
		if (result == HOME_DONE)
			folio_put(folio);
		return result;
	}
	if (!isolate_folio_to_list(folio, &moving)) {
		own_piece_page_back(to.folio);
		mmput_async(at.mm);
		return HOME_HELD;
	}
	/* The isolation holds it now. A move wants no hold but that and the mappings'. */
	folio_put(folio);
	migrate_pages(&moving, own_piece_target_take, own_piece_target_back, (unsigned long)&to,
		      MIGRATE_SYNC, MR_LONGTERM_PIN, NULL);
	/* One that did not move, as somebody took hold of it meanwhile, waits for its next lend. */
	putback_movable_pages(&moving);
	if (to.folio)
		own_piece_page_back(to.folio);
	mmput_async(at.mm);
	return HOME_DONE;
}

/*
 * Pages that a plain get_user_pages() brought into the kernel's memory for a while (a FUSE
 * server's buffer as it reads a request, a MSG_ZEROCOPY send, a socket map's message). Their
 * holders let go with put_page(), which no code of this architecture sees, so the task that took
 * them sends them home when it returns to its program: by then most holders are done. A page
 * lent before goes to a piece of its process's instead (lent_again()), and one there already is
 * left where it is (got()).
 *
 * A page still held at a return is looked at again when the task has run its program and returns
 * once more (hosted_look_home()), not before: the holder may wait for what the program does next.
 * That look is held_elsewhere(), a compare of the page's count with what its mappings hold: no
 * page's lock, no mapping taken away, no copy. So a holder that keeps a page for long costs its
 * task a few loads a return, and the page moves once, when it is let go. A task that ends, and an
 * I/O worker, which does not return to a program, leave the look to another thread of the process.
 * A thread of the kernel that works for a process has none: its pages wait for the next task of
 * the process that takes one.
 *
 * The pages are listed with their address space (mm->context.held), by the frame number of their
 * folio and each once, however often it was taken: a program that gives a call two parts of one
 * page (a FUSE server its answer's header and the rest) has it taken twice, and with two holds of
 * the list's own each would keep the other from ending.
 */

/* The CPUs' lists of new pages let go of it once already. */
#define HELD_DRAINED	XA_MARK_0

static void after_get(struct callback_head *work);

/* Another thread of the calling task's process looks at the pages at its next return. */
static void pass_look_on(void)
{
	struct task_struct *other;

	rcu_read_lock();
	for_each_thread(current, other) {
		if (other == current || (other->flags & PF_IO_WORKER))
			continue;
		WRITE_ONCE(other->thread.home_left, true);
		/* One that ends meanwhile finds it as it ends, or is seen to end here. */
		smp_mb();
		if (!(READ_ONCE(other->flags) & PF_EXITING))
			break;
	}
	rcu_read_unlock();
}

static void arm_after_get(void)
{
	struct thread_struct *thread = &current->thread;

	if (current->flags & PF_IO_WORKER) {
		pass_look_on();
		return;
	}
	if ((current->flags & PF_KTHREAD) || thread->home_armed)
		return;
	init_task_work(&thread->home_work, after_get);
	if (!task_work_add(current, &thread->home_work, TWA_RESUME))
		thread->home_armed = true;
}

/* The task ran its program since after_get() left a page that was still held. */
void hosted_look_home(void)
{
	WRITE_ONCE(current->thread.home_left, false);
	arm_after_get();
}

/* The calling task ends: what it was to look at again is for another thread of its process. */
void hosted_look_home_end(void)
{
	if (!READ_ONCE(current->thread.home_left))
		return;
	WRITE_ONCE(current->thread.home_left, false);
	pass_look_on();
}

/* Whether the page at `index` of `held` was looked at before and is held still. */
static bool still_held(struct xarray *held, unsigned long index)
{
	struct folio *folio;
	bool still;

	/* While it is listed, the list holds it. */
	xa_lock(held);
	folio = xa_load(held, index);
	still = folio && xa_get_mark(held, index, HELD_DRAINED) && held_elsewhere(folio);
	xa_unlock(held);
	return still;
}

/* Lists `one`, which is held still, once more. False when it is listed again already. */
static bool hold_on(struct xarray *held, struct going_home *one)
{
	unsigned long index = folio_pfn(one->folio);

	/* Without the memory for it, or when it was taken again meanwhile, this hold ends. */
	if (xa_insert(held, index, one->folio, GFP_KERNEL)) {
		folio_put(one->folio);
		return false;
	}
	/* On a page that another thread listed since, it saves only a look at the CPUs' lists. */
	if (one->drained)
		xa_set_mark(held, index, HELD_DRAINED);
	return true;
}

static void after_get(struct callback_head *work)
{
	struct mm_struct *mm = current->mm;
	struct xarray *held;
	struct folio *folio;
	unsigned long index;
	bool left = false;

	current->thread.home_armed = false;
	/* A task that ends runs this without its address space. */
	if (!mm) {
		WRITE_ONCE(current->thread.home_left, true);
		return;
	}
	held = READ_ONCE(mm->context.held);
	if (!held)
		return;
	xa_for_each(held, index, folio) {
		struct going_home one = {};

		if (still_held(held, index)) {
			left = true;
			continue;
		}
		/* Another thread may be at it. */
		one.folio = xa_erase(held, index);
		if (!one.folio)
			continue;
		if (test_bit(PG_arch_1, &one.folio->flags.f)) {
			if (lent_again(&one) == HOME_HELD)
				left |= hold_on(held, &one);
			continue;
		}
		if (go_home_entry(&one) == HOME_HELD) {
			left |= hold_on(held, &one);
			continue;
		}
		/* The next time it is lent, it is lent again. */
		set_bit(PG_arch_1, &one.folio->flags.f);
		folio_put(one.folio);
	}
	/*
	 * It is not armed here: the kernel runs what is armed before a task returns until there is
	 * nothing left, so the task would look for as long as a page is held and not run its
	 * program, which the holder may wait for.
	 */
	if (left)
		WRITE_ONCE(current->thread.home_left, true);
}

/* The calling task's address space's list, made the first time a page is held for it. */
static struct xarray *held_list(void)
{
	struct mm_struct *mm = current->mm;
	struct xarray *held, *first;

	if (!mm)
		return NULL;
	held = READ_ONCE(mm->context.held);
	if (held)
		return held;
	held = kmalloc(sizeof(*held), GFP_ATOMIC);
	if (!held)
		return NULL;
	xa_init(held);
	first = cmpxchg(&mm->context.held, NULL, held);
	if (!first)
		return held;
	kfree(held);
	return first;
}

void hosted_held_end(struct mm_struct *mm)
{
	struct xarray *held = mm->context.held;
	struct folio *folio;
	unsigned long index;

	if (!held)
		return;
	xa_for_each(held, index, folio)
		folio_put(folio);
	xa_destroy(held);
	kfree(held);
	mm->context.held = NULL;
}

/*
 * Holds the pages that `count` pages from `pages` are, of a process alone and in the kernel's
 * memory, to send them home or to a piece of their process's. A page in a piece of the lending
 * process's stays where it is.
 */
static void got(struct page **pages, unsigned long count)
{
	struct xarray *held = NULL;
	unsigned long at;

	for (at = 0; at < count; at++) {
		struct folio *folio = page_folio(pages[at]);

		if (!one_process_here(folio) || in_own_piece(folio, current->mm))
			continue;
		if (!held)
			held = held_list();
		if (!held)
			return;
		folio_get(folio);
		/* One that is listed already is looked at at this task's return as well. */
		if (xa_insert(held, folio_pfn(folio), folio, GFP_ATOMIC))
			folio_put(folio);
	}
	if (held)
		arm_after_get();
}

ssize_t __real_iov_iter_get_pages2(struct iov_iter *i, struct page **pages, size_t maxsize,
				   unsigned int maxpages, size_t *start);
ssize_t __real_iov_iter_get_pages_alloc2(struct iov_iter *i, struct page ***pages,
					 size_t maxsize, size_t *start);
ssize_t __wrap_iov_iter_get_pages2(struct iov_iter *i, struct page **pages, size_t maxsize,
				   unsigned int maxpages, size_t *start);
ssize_t __wrap_iov_iter_get_pages_alloc2(struct iov_iter *i, struct page ***pages,
					 size_t maxsize, size_t *start);

ssize_t __wrap_iov_iter_get_pages2(struct iov_iter *i, struct page **pages, size_t maxsize,
				   unsigned int maxpages, size_t *start)
{
	bool user = user_backed_iter(i);
	ssize_t length = __real_iov_iter_get_pages2(i, pages, maxsize, maxpages, start);

	if (user && length > 0 && going_home_entries)
		got(pages, DIV_ROUND_UP(length + *start, PAGE_SIZE));
	return length;
}

ssize_t __wrap_iov_iter_get_pages_alloc2(struct iov_iter *i, struct page ***pages,
					 size_t maxsize, size_t *start)
{
	bool user = user_backed_iter(i);
	ssize_t length = __real_iov_iter_get_pages_alloc2(i, pages, maxsize, start);

	if (user && length > 0 && going_home_entries)
		got(*pages, DIV_ROUND_UP(length + *start, PAGE_SIZE));
	return length;
}

/*
 * vmsplice into a pipe would put a program's own pages into the pipe, held for as long as the
 * pipe keeps them, where the kernel reads them. Each page is copied into a page of the pipe's
 * own instead. The rest is vmsplice's own way, so a program sees what it would: a buffer for each
 * part of a page it gave, as many as the pipe takes now, the count of what went, and the same
 * waiting, EAGAIN, EPIPE and SIGPIPE. Reading from a pipe into a program is the kernel's own
 * call.
 */

static void copied_page_release(struct pipe_inode_info *pipe, struct pipe_buffer *buf)
{
	put_page(buf->page);
}

/* A page given as a gift may be taken as it is: it is the pipe's own copy. */
static bool copied_page_try_steal(struct pipe_inode_info *pipe, struct pipe_buffer *buf)
{
	return (buf->flags & PIPE_BUF_FLAG_GIFT) && generic_pipe_buf_try_steal(pipe, buf);
}

static const struct pipe_buf_operations copied_page_ops = {
	.release	= copied_page_release,
	.try_steal	= copied_page_try_steal,
	.get		= generic_pipe_buf_get,
};

/* As splice.c's: a pipe with no space waits, or says why it does not. */
static int wait_for_space(struct pipe_inode_info *pipe, unsigned int flags)
{
	for (;;) {
		if (unlikely(!pipe->readers)) {
			send_sig(SIGPIPE, current, 0);
			return -EPIPE;
		}
		if (!pipe_is_full(pipe))
			return 0;
		if (flags & SPLICE_F_NONBLOCK)
			return -EAGAIN;
		if (signal_pending(current))
			return -ERESTARTSYS;
		pipe_wait_writable(pipe);
	}
}

/* Where the next bytes the program gives are, and how many of them lie in one page. */
static unsigned long next_part(const struct iov_iter *from, size_t *length)
{
	const struct iovec *part = iter_iov(from);
	size_t skip = from->iov_offset;
	unsigned long nr = from->nr_segs;
	unsigned long at;

	if (!iter_is_ubuf(from)) {
		while (nr > 1 && part->iov_len == skip) {
			part++;
			nr--;
			skip = 0;
		}
	}
	at = (unsigned long)part->iov_base + skip;
	*length = min_t(size_t, iter_is_ubuf(from) ? iov_iter_count(from) : part->iov_len - skip,
			PAGE_SIZE - offset_in_page(at));
	return at;
}

/* As splice.c's iter_to_pipe(), with a copy of each part of a page in place of the page. */
static ssize_t copy_to_pipe(struct iov_iter *from, struct pipe_inode_info *pipe,
			    unsigned int buf_flag)
{
	struct pipe_buffer buf = {
		.ops = &copied_page_ops,
		.flags = buf_flag,
	};
	ssize_t total = 0, ret = 0;

	while (iov_iter_count(from)) {
		size_t length, copied;
		unsigned long at = next_part(from, &length);

		buf.page = alloc_page(GFP_HIGHUSER);
		if (!buf.page) {
			ret = -ENOMEM;
			break;
		}
		buf.offset = offset_in_page(at);
		buf.len = length;
		copied = copy_page_from_iter(buf.page, buf.offset, length, from);
		if (copied != length) {
			/* A page the program cannot give, as getting its page fails. */
			iov_iter_revert(from, copied);
			put_page(buf.page);
			ret = -EFAULT;
			break;
		}
		ret = add_to_pipe(pipe, &buf);
		if (unlikely(ret < 0)) {
			/* add_to_pipe() let go of the page. */
			iov_iter_revert(from, length);
			break;
		}
		total += ret;
	}
	return total ? total : ret;
}

HOSTED_WRAPS_CALL4(vmsplice, int, fd, const struct iovec __user *, uiov, unsigned long, nr_segs,
		   unsigned int, flags)
{
	struct iovec iovstack[UIO_FASTIOV];
	struct iovec *iov = iovstack;
	struct pipe_inode_info *pipe;
	struct iov_iter iter;
	struct file *file;
	ssize_t done;

	if (!hosted_host->page_owners || (flags & ~SPLICE_F_ALL))
		return hosted_real_vmsplice(fd, uiov, nr_segs, flags);
	file = fget(fd);
	if (!file)
		return -EBADF;
	pipe = file->f_mode & FMODE_WRITE ? get_pipe_info(file, true) : NULL;
	if (!pipe) {
		fput(file);
		return hosted_real_vmsplice(fd, uiov, nr_segs, flags);
	}
	done = import_iovec(ITER_SOURCE, uiov, nr_segs, ARRAY_SIZE(iovstack), &iov, &iter);
	if (done < 0)
		goto out;
	done = 0;
	if (iov_iter_count(&iter)) {
		/* As splice.c's pipe_clear_nowait(): others' waiting on the pipe is as vmsplice leaves it. */
		fmode_t mode = READ_ONCE(file->f_mode);

		while ((mode & FMODE_NOWAIT) &&
		       !try_cmpxchg(&file->f_mode, &mode, mode & ~FMODE_NOWAIT))
			;
		pipe_lock(pipe);
		done = wait_for_space(pipe, flags);
		if (!done)
			done = copy_to_pipe(&iter, pipe, flags & SPLICE_F_GIFT ? PIPE_BUF_FLAG_GIFT : 0);
		pipe_unlock(pipe);
		if (done > 0) {
			smp_mb();
			if (waitqueue_active(&pipe->rd_wait))
				wake_up_interruptible(&pipe->rd_wait);
			kill_fasync(&pipe->fasync_readers, SIGIO, POLL_IN);
			fsnotify_modify(file);
		}
	}
	kfree(iov);
out:
	fput(file);
	return done;
}

/*
 * /proc/hosted_anon: where the bytes of the reading process's private pages are, for its own
 * checks and measurements. It reads as five numbers of 64 bits. The first four count pages that
 * the process maps: those in its own memory, those that are zeros nobody wrote yet (which become
 * its own when it does), those in the kernel's memory, and those of them all that are part of a
 * large folio. The fifth is 1 where processes have memory of their own, and 0 on a host that
 * keeps all of it in the kernel's.
 */
struct whose {
	unsigned long own;
	unsigned long fresh;
	unsigned long kernel;
	unsigned long large;
};

static void whose_page(struct whose *whose, unsigned long pfn)
{
	struct folio *folio = pfn_folio(pfn);
	unsigned long space = space_of(pfn << PAGE_SHIFT);

	if (!folio_test_anon(folio))
		return;
	if (space == HOSTED_PAGE_NEW)
		whose->fresh++;
	else if (space && space != HOSTED_PAGE_LOST)
		whose->own++;
	else
		whose->kernel++;
	if (folio_test_large(folio))
		whose->large++;
}

static int whose_pte(pte_t *pte, unsigned long address, unsigned long next, struct mm_walk *walk)
{
	pte_t entry = ptep_get(pte);

	if (pte_present(entry) && !pte_special(entry) && pfn_valid(pte_pfn(entry)))
		whose_page(walk->private, pte_pfn(entry));
	return 0;
}

static int whose_pmd(pmd_t *pmd, unsigned long address, unsigned long next, struct mm_walk *walk)
{
	spinlock_t *lock = pmd_trans_huge_lock(pmd, walk->vma);
	unsigned long pfn;

	if (!lock)
		return 0;
	if (pmd_present(*pmd))
		for (pfn = pmd_pfn(*pmd) + ((address & ~PMD_MASK) >> PAGE_SHIFT);
		     address < next; address += PAGE_SIZE, pfn++)
			whose_page(walk->private, pfn);
	spin_unlock(lock);
	/* Its pages are counted: the walk does not split it to look at them one by one. */
	walk->action = ACTION_CONTINUE;
	return 0;
}

static const struct mm_walk_ops whose_walk = {
	.pmd_entry = whose_pmd,
	.pte_entry = whose_pte,
	.walk_lock = PGWALK_RDLOCK,
};

static ssize_t whose_read(struct file *file, char __user *buffer, size_t length, loff_t *at)
{
	struct mm_struct *mm = get_task_mm(current);
	struct whose whose = {};
	unsigned long counts[5];
	int error;

	if (!mm)
		return -ESRCH;
	error = mmap_read_lock_killable(mm);
	if (!error) {
		walk_page_range(mm, 0, TASK_SIZE, &whose_walk, &whose);
		mmap_read_unlock(mm);
	}
	mmput(mm);
	if (error)
		return error;
	counts[0] = whose.own;
	counts[1] = whose.fresh;
	counts[2] = whose.kernel;
	counts[3] = whose.large;
	counts[4] = !!hosted_host->page_owners;
	return simple_read_from_buffer(buffer, length, at, counts, sizeof(counts));
}

static const struct proc_ops whose_ops = {
	.proc_read = whose_read,
	.proc_lseek = default_llseek,
};

static int __init whose_start(void)
{
	return proc_create("hosted_anon", 0444, NULL, &whose_ops) ? 0 : -ENOMEM;
}
late_initcall(whose_start);
