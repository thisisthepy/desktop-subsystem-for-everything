// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * An address space of guest processes, as the host holds it: made, ended, and kept in step
 * with the kernel's page tables.
 */

#include <linux/dax.h>
#include <linux/fs.h>
#include <linux/mm.h>
#include <linux/pgsize_migration.h>
#include <linux/atomic.h>
#include <linux/cleanup.h>
#include <linux/cpumask.h>
#include <linux/errno.h>
#include <linux/fs.h>
#include <linux/kdev_t.h>
#include <linux/gfp.h>
#include <linux/minmax.h>
#include <linux/mm_types.h>
#include <linux/pagemap.h>
#include <linux/pgsize_migration.h>
#include <linux/pgtable.h>
#include <linux/rcupdate.h>
#include <linux/rmap.h>
#include <linux/sched.h>
#include <linux/sched/mm.h>
#include <linux/sched/signal.h>
#include <linux/ksm.h>
#include <linux/slab.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <linux/swap.h>
#include <linux/userfaultfd_k.h>
#include <linux/vmstat.h>
#include <linux/workqueue.h>

#include <asm/ending.h>
#include <asm/direct.h>
#include <asm/door.h>
#include <asm/host.h>
#include <asm/inside.h>
#include <asm/leave.h>
#include <asm/mmu_context.h>
#include <asm/own.h>
#include <asm/pass.h>
#include <asm/pgtable.h>
#include <asm/processor.h>
#include <asm/program.h>
#include <asm/queue.h>
#include <asm/refused.h>
#include <asm/spent.h>
#include <asm/state.h>
#include <asm/tlb.h>
#include <asm/tlbflush.h>
#include <asm/walks.h>
#include <asm/touched.h>

/*
 * Whether the host's process of `mm` can run no other program: when a process that was forked from
 * the old one may still use pages that are in the host process's memory, which go when it runs the
 * new one, or when the old program registered the process for barriers, which the host's kernel never
 * takes back from a process: the new program has none.
 */
bool hosted_space_stays(const struct mm_struct *mm)
{
	return mm->context.forked || mm->context.barriers;
}

/*
 * Tells the host of a process that is to have one of its own there: a copy of its maker's, a new
 * program of a child that shares its maker's memory, or one of a process that cannot take it along,
 * which nobody else makes. The host makes that process while the kernel does the rest. Any other new
 * program goes on in the process it has.
 */
static void space_begins(struct task_struct *task, struct mm_struct *mm)
{
	struct mm_struct *maker = current->mm;
	unsigned long length;
	const char *name;

	if (!maker || maker == mm || !maker->context.space)
		return;
	name = hosted_program_name(mm, &length);
	if (task == current && (!current->vfork_done || atomic_read(&maker->mm_users) == 1)) {
		if (hosted_space_stays(maker))
			hosted_host->space_begins(mm->context.space, 0, name, length);
		return;
	}
	hosted_leave_next(task, maker);
	WRITE_ONCE(maker->context.ahead,
		   hosted_host->space_begins(mm->context.space, maker->context.space, name, length));
}

/*
 * The processor goes on with another task than `from`, whose program the host has a process ready for
 * the next child of. When the task waits for something and has no child, that is not what a program does
 * that starts one after another. One that stops for less, such as a page of a file, cannot be woken
 * by a signal meanwhile, and one that shares its maker's memory is no maker itself. Called with
 * interrupts off.
 */
void hosted_space_waits(struct task_struct *from)
{
	struct mm_struct *mm = from->mm;

	if (!(READ_ONCE(from->__state) & TASK_INTERRUPTIBLE) || from->vfork_done)
		return;
	if (!list_empty(&from->children) || !thread_group_empty(from))
		return;
	WRITE_ONCE(mm->context.ahead, false);
	hosted_host->space_waits(mm->context.space);
}

int init_new_context(struct task_struct *task, struct mm_struct *mm)
{
	spin_lock_init(&mm->context.lock);
	INIT_LIST_HEAD(&mm->context.gathers);
	mm->context.gathered = 0;
	mm->context.emptied = false;
	atomic_set(&mm->context.needed, 1);
	mm->context.forked = false;
	mm->context.forking = NULL;
	mm->context.devices_due = false;
	mm->context.device_holds = false;
	INIT_LIST_HEAD(&mm->context.pieces);
	spin_lock_init(&mm->context.room_lock);
	mm->context.room = 0;
	mm->context.room_left = 0;
	mm->context.room_used = false;
	mm->context.room_entry = 0;
	mm->context.room_at = 0;
	mm->context.room_guest = 0;
	mm->context.held = NULL;
	mm->context.walks = NULL;
	mm->context.passes = NULL;
	mm->context.host_at = 0;
	atomic_set(&mm->context.leaving, 0);
	atomic_set(&mm->context.lives, 0);
	mm->context.stops = false;
	mm->context.vdso = 0;
#ifdef CONFIG_HOSTED_ARM64
	/* The host's process may have been another program's. */
	mm->context.forgot = -1;
#endif
	mm->context.state = HOSTED_STATE_FRONT;
	mm->context.own = HOSTED_STATE_FRONT;
	atomic_set(&mm->context.callers, 0);
	spin_lock_init(&mm->context.telling);
	mm->context.away = false;
#ifdef CONFIG_HOSTED_TOUCHED
	mm->context.touched = NULL;
#endif
	mm->context.ahead = false;
	hosted_leave_begin(task, mm);
	hosted_program_begin(task, mm);
	mm->context.queue = __get_free_pages(GFP_KERNEL | __GFP_ZERO, HOSTED_QUEUE_ORDER);
	if (!mm->context.queue) {
		hosted_program_end(mm);
		return -ENOMEM;
	}
	mm->context.space = hosted_host->space_open(__pa(mm->context.queue),
						    1UL << HOSTED_QUEUE_ORDER);
	if (mm->context.space) {
		/* A process begins as what made it. */
		hosted_state_tell(task, mm);
		/*
		 * A space made by fork is a copy of its maker's, and one for a new program is
		 * zero, so this is what the new process is registered with.
		 */
		if (mm->context.barriers)
			hosted_host->space_barriers(mm->context.space, mm->context.barriers);
		hosted_touched_begin(mm);
		space_begins(task, mm);
		return 0;
	}
	free_pages(mm->context.queue, HOSTED_QUEUE_ORDER);
	mm->context.queue = 0;
	hosted_program_end(mm);
	return -ENOMEM;
}

/* An address space whose last user is gone, until the host was asked to end its process. */
struct ending {
	struct work_struct work;
	/* In `endings`, until somebody asks. */
	struct list_head node;
	unsigned long space;
	unsigned long queue;
	bool shared;
};

static void space_end(unsigned long space, unsigned long queue, bool shared)
{
	/*
	 * The host's process has the pages of its queue until it ended, and may still be at the
	 * changes in them. Nobody waits for that here: the host names them then.
	 */
	if (hosted_host->space_close(space, shared))
		free_pages(queue, HOSTED_QUEUE_ORDER);
}

void hosted_queue_interrupt(void)
{
	unsigned long queues[16];
	unsigned long count, at;

	do {
		count = hosted_host->queues_free(queues, ARRAY_SIZE(queues));
		for (at = 0; at < count && at < ARRAY_SIZE(queues); at++)
			free_pages((unsigned long)__va(queues[at]), HOSTED_QUEUE_ORDER);
	} while (count == ARRAY_SIZE(queues));
}

/*
 * Says whose the host's process was that is gone, unless the program ends already. The host says the same of
 * its process, and counts spaces from 0.
 */
void hosted_say_gone(struct task_struct *task, unsigned long space)
{
	if (task->signal->flags & SIGNAL_GROUP_EXIT)
		return;
	pr_info("hosted: %s[%d]: its host process, of space %lu, is gone\n", task->group_leader->comm,
		task_tgid_nr(task), space - 1);
}

/*
 * Ends the programs of `space`, whose process is gone with their memory. One of their threads finds that out
 * as it is to run, and those that sleep would sleep on: whoever waits for the program would not hear of it.
 */
static void space_gone(unsigned long space)
{
	struct task_struct *process, *task;

	rcu_read_lock();
	for_each_process_thread(process, task) {
		bool its;

		/* A thread of the kernel's may use the memory of a program for a while. */
		if (task->flags & PF_KTHREAD)
			continue;
		task_lock(task);
		its = task->mm && task->mm->context.space == space;
		task_unlock(task);
		if (its) {
			hosted_say_gone(task, space);
			send_sig(SIGKILL, task, 1);
		}
	}
	rcu_read_unlock();
}

static void spaces_gone(struct work_struct *work)
{
	unsigned long gone[16];
	unsigned long count, at;

	do {
		count = hosted_host->spaces_gone(gone, ARRAY_SIZE(gone));
		for (at = 0; at < count && at < ARRAY_SIZE(gone); at++)
			space_gone(gone[at]);
	} while (count == ARRAY_SIZE(gone));
}
static DECLARE_WORK(gone_work, spaces_gone);

/* The list of all is long, and a program's lock may be held here: a kernel thread looks. */
void hosted_gone_interrupt(void)
{
	queue_work(system_unbound_wq, &gone_work);
}

static LIST_HEAD(endings);
static DEFINE_SPINLOCK(endings_lock);
/* How many the host was not asked for yet, or is being asked for. */
static atomic_t endings_left = ATOMIC_INIT(0);

/* `ending` is off the list, and nobody else's. */
static void ending_done(struct ending *ending)
{
	space_end(ending->space, ending->queue, ending->shared);
	kfree(ending);
	/* The host knows by now that the process leaves (memory_room()), or there was none. */
	atomic_dec(&endings_left);
	hosted_room_came();
}

static void space_ends(struct work_struct *work)
{
	struct ending *ending = container_of(work, struct ending, work);
	unsigned long flags;

	spin_lock_irqsave(&endings_lock, flags);
	list_del(&ending->node);
	spin_unlock_irqrestore(&endings_lock, flags);
	ending_done(ending);
}

/*
 * Whoever the host refuses memory asks for the ends that wait for a kernel thread itself: there may
 * be none to do it, and a new one needs memory too.
 */
void hosted_spaces_end(void)
{
	struct ending *ending, *next;
	unsigned long flags;
	LIST_HEAD(mine);

	spin_lock_irqsave(&endings_lock, flags);
	list_for_each_entry_safe(ending, next, &endings, node)
		/* One whose work has begun is that thread's. */
		if (cancel_work(&ending->work))
			list_move_tail(&ending->node, &mine);
	spin_unlock_irqrestore(&endings_lock, flags);
	list_for_each_entry_safe(ending, next, &mine, node)
		ending_done(ending);
}

bool hosted_spaces_ending(void)
{
	return atomic_read(&endings_left) > 0;
}

/*
 * Nobody uses the address space any more, and no task has a host thread in it: nothing is attached
 * there, and nobody asks the host of the space again. The host takes long to end a process, up to
 * many milliseconds, and nobody waits for it: a kernel thread asks for it, and the task that ends
 * goes on at once.
 *
 * Until then the host's process is there, and the pages of its own that others share stay readable
 * in it: whoever wants one before has it brought, as from any process that lives.
 */
static void space_over(struct mm_struct *mm)
{
	unsigned long space = mm->context.space;
	struct ending *ending;
	unsigned long flags;

	if (!space)
		return;
	hosted_held_end(mm);
	hosted_own_pieces_end(mm);
	hosted_room_ends(mm, true);
	hosted_pass_end(mm);
	/* A call to the process that ends only now holds the address space, and tells nothing (mm/state.c). */
	spin_lock(&mm->context.telling);
	mm->context.space = 0;
	spin_unlock(&mm->context.telling);
	/*
	 * A process that goes on for the next child does not end, and its maker may make that one as soon
	 * as it hears of this one's end.
	 */
	ending = mm->context.goes_on ? NULL :
				       kmalloc(sizeof(*ending), GFP_NOWAIT | __GFP_NOWARN);
	if (ending) {
		INIT_WORK(&ending->work, space_ends);
		ending->space = space;
		ending->queue = mm->context.queue;
		ending->shared = mm->context.forked;
		atomic_inc(&endings_left);
		/* Whoever finds it in the list finds its work queued, or begun. */
		spin_lock_irqsave(&endings_lock, flags);
		list_add_tail(&ending->node, &endings);
		queue_work(system_unbound_wq, &ending->work);
		spin_unlock_irqrestore(&endings_lock, flags);
	} else {
		/* Also short of memory: what the process has is wanted back now. */
		space_end(space, mm->context.queue, mm->context.forked);
	}
	mm->context.queue = 0;
	hosted_small_ended(mm);
}

void hosted_space_need(struct mm_struct *mm)
{
	mmgrab(mm);
	atomic_inc(&mm->context.needed);
}

void hosted_space_let_go(struct mm_struct *mm)
{
	if (atomic_dec_and_test(&mm->context.needed))
		space_over(mm);
	mmdrop(mm);
}

/*
 * Lets go of the memory of a program that is ended for want of it. The kernel passes over such a
 * program (MMF_OOM_SKIP) once its pages are out of its tables, and frees them only after that, all at
 * once. Telling the host's process lies in between here, so another program of the same control group
 * that asks for memory meanwhile finds none, and one more would be ended for it.
 */
static void free_first(struct mm_struct *mm)
{
	struct vm_area_struct *vma;
	VMA_ITERATOR(vmi, mm, 0);

	if (READ_ONCE(current->signal->oom_mm) != mm)
		return;
	mmap_read_lock(mm);
	for_each_vma(vmi, vma)
		if (vma_is_anonymous(vma) ||
		    !(vma->vm_flags & (VM_SHARED | VM_HUGETLB | VM_PFNMAP)))
			zap_page_range_single(vma, vma->vm_start, vma->vm_end - vma->vm_start,
					      NULL);
	mmap_read_unlock(mm);
}

/*
 * The last user of the address space is gone, and with this all that was mapped. A task that ends is
 * that user before its host thread is told (exit_thread()), and lets go of files between the two,
 * whose drivers may still ask the host of its process: so that thread needs the space for as long.
 *
 * The address space itself is held for longer, and by nobody who wants the host's process: the
 * processor that ran the program last has it until it runs another program, which on one with
 * nothing to do may be never.
 *
 * The linker sends every caller here (--wrap in the Makefile).
 */
void __real_exit_mmap(struct mm_struct *mm);
void __wrap_exit_mmap(struct mm_struct *mm);

void __wrap_exit_mmap(struct mm_struct *mm)
{
	hosted_leave_look(mm);
	hosted_pieces_exit(mm);
	free_first(mm);
	__real_exit_mmap(mm);
	if (atomic_dec_and_test(&mm->context.needed))
		space_over(mm);
}

/* What the kernel keeps goes. The space went before, but for one that never had a user. */
void destroy_context(struct mm_struct *mm)
{
	space_over(mm);
	hosted_walks_end(mm);
	hosted_leave_end(mm);
	hosted_touched_end(mm);
	hosted_program_end(mm);
}

/*
 * The host's process of the old program can run the new one, which saves making another, if
 * nobody else lives in the old address space: a process made by vfork shares its maker's. The
 * caller still holds the old space, so its count is 1 then. A kernel thread that becomes a
 * process has no thread on the host, and `prev` is not its own.
 *
 * Nor can it when that process stays (hosted_space_stays), or while a thread that the old program had
 * besides the caller may still be on its pages of the host's (mm/host.c), where the new one's map could
 * have something else: the caller's own are counted by now.
 */
void hosted_activate_mm(struct mm_struct *prev, struct mm_struct *next)
{
	hosted_lives(current, next);
	if (current->thread.guest && prev->context.space && !hosted_space_stays(prev) &&
	    atomic_read(&prev->context.leaving) <= 1 && atomic_read(&prev->mm_users) == 1) {
		hosted_host->space_pass(prev->context.space, next->context.space,
					current->thread.guest);
		/* The host process's own pages stay where they are (mm/host.c). */
		next->context.host_at = prev->context.host_at;
	}
	/* It may have changed since the new space was made. */
	hosted_state_tell(current, next);
}

/* Pages in a row that the host is told of in one call: attached alike, or all absent. */
struct run {
	struct mm_struct *mm;
	unsigned long space;
	unsigned long guest;
	unsigned long pages;
	unsigned long at;
	unsigned int access;
	/* How many at its end the host knows already: they are there for one that may follow. */
	unsigned long known;
	/* For hosted_spent_told(): how often the host was told, of how many pages, and of how many not. */
	unsigned long calls, told, passed;
};

/*
 * A page of a file's cache is the kernel's and every process's that maps it. The host has just mapped
 * these for one process: should the bytes of one still be in another's memory, this one maps other
 * bytes than the cache holds. Said here, where it shows, with what names the page.
 */
static void check_where(const struct run *run)
{
	unsigned long page;

	for (page = 0; page < run->pages; page++) {
		unsigned long at = run->at + (page << PAGE_SHIFT);
		struct folio *folio;

		/* One whose bytes are lost was not mapped (hosted_user_page_again()). */
		if (at >= hosted_host->memory_size ||
		    !hosted_page_elsewhere_for(__va(at), run->mm) || hosted_page_lost(__va(at)))
			continue;
		folio = page_folio(pfn_to_page(at >> PAGE_SHIFT));
		if (!folio_test_anon(folio) && folio->mapping && folio->mapping->host)
			pr_err_ratelimited("hosted: page %lu of file %lu of device %u:%u is mapped at %#lx, but its bytes are in another process's memory\n",
					   folio->index +
						   folio_page_idx(folio, pfn_to_page(at >> PAGE_SHIFT)),
					   folio->mapping->host->i_ino,
					   MAJOR(folio->mapping->host->i_sb->s_dev),
					   MINOR(folio->mapping->host->i_sb->s_dev),
					   run->guest + (page << PAGE_SHIFT));
	}
}

static void run_end(struct run *run)
{
	unsigned long queued;

	if (!run->pages)
		return;
	run->pages -= run->known;
	run->passed += run->known;
	run->known = 0;
	run->calls++;
	run->told += run->access ? run->pages : 0;
	if (run->access) {
		queued = hosted_queue_own(run->mm, run->guest, run->pages, run->at, run->access);
		if (queued < run->pages)
			hosted_host->space_map(run->space, run->guest + (queued << PAGE_SHIFT),
					       run->pages - queued,
					       run->at + (queued << PAGE_SHIFT), run->access);
	} else if (!hosted_queue_unmap(run->mm, run->guest, run->pages)) {
		hosted_host->space_unmap(run->space, run->guest, run->pages);
	}
	if (run->access)
		check_where(run);
	run->pages = 0;
}

static void run_absent(struct run *run, unsigned long address, unsigned long pages)
{
	if (run->pages && !run->access &&
	    run->guest + (run->pages << PAGE_SHIFT) == address) {
		run->pages += pages;
		return;
	}
	run_end(run);
	run->guest = address;
	run->pages = pages;
	run->access = 0;
}

/* What the process may do with a page now, by what the kernel has seen done with it. */
static unsigned int access_of(pte_t pte)
{
	unsigned int access = HOSTED_ACCESS_READ;

	if (!(pte_val(pte) & _PAGE_PRESENT) || !pte_young(pte))
		return 0;
	if (pte_write(pte) && pte_dirty(pte))
		access |= HOSTED_ACCESS_WRITE;
	if (pte_exec(pte))
		access |= HOSTED_ACCESS_EXECUTE;
	return access;
}

/* Whether the page is the one after those of the run, for the process and in the kernel's memory. */
static bool run_goes_on(const struct run *run, unsigned long address, unsigned long at,
			unsigned int access)
{
	return run->pages && run->access == access &&
	       run->guest + (run->pages << PAGE_SHIFT) == address &&
	       run->at + (run->pages << PAGE_SHIFT) == at;
}

/* A page that the host knows. It is told of again only where that saves a call: between two others. */
static void run_known(struct run *run, unsigned long address, pte_t pte)
{
	if (run_goes_on(run, address, pte_pfn(pte) << PAGE_SHIFT, access_of(pte))) {
		run->pages++;
		run->known++;
	} else {
		run->passed++;
	}
}

static void run_page(struct run *run, unsigned long address, pte_t pte)
{
	unsigned int access = access_of(pte);
	unsigned long at = pte_pfn(pte) << PAGE_SHIFT;

	if (!access) {
		run_absent(run, address, 1);
		return;
	}
	/*
	 * A file's page is mapped only once it holds the file's bytes: one mapped before shows
	 * the process other bytes (zeros) until it is filled.
	 */
	if (at < hosted_host->memory_size) {
		struct folio *folio = page_folio(pfn_to_page(pte_pfn(pte)));

		if (!folio_test_anon(folio) && folio->mapping && folio->mapping->host &&
		    !folio_test_uptodate(folio))
			pr_err_ratelimited("hosted: page %lu of file %lu of device %u:%u is mapped at %#lx for pid %d before it holds the file's bytes\n",
					   folio->index +
						   folio_page_idx(folio, pfn_to_page(pte_pfn(pte))),
					   folio->mapping->host->i_ino,
					   MAJOR(folio->mapping->host->i_sb->s_dev),
					   MINOR(folio->mapping->host->i_sb->s_dev), address,
					   task_tgid_nr(current));
	}
	if (run_goes_on(run, address, at, access)) {
		run->pages++;
		run->known = 0;
		return;
	}
	run_end(run);
	run->guest = address;
	run->pages = 1;
	run->at = at;
	run->access = access;
}

/*
 * The page of the entry at `pte`, of which the host is told unless it was told of just this entry last.
 *
 * Whoever changes an entry writes it with set_pte(), without the mark, and tells the host after. All who
 * tell do so with mm->context.lock held, from reading the entry to the host's call. So an entry with
 * the mark is what the host was told of last at this address: one that changed since has no mark, also
 * when it was changed while the host was told of it, as the mark is put only on the entry that was read.
 *
 * The host may have less than it was told: a page whose bytes were lost it leaves out, a fork takes the
 * right to write from all of a range (hosted_space_forked()), also where a page stays the process's,
 * and a table that is taken away for a huge page comes back as it was when there is to be none after all.
 * A process that finds a page missing for that comes with a fault, and what it touched is told of
 * whatever the mark says (hosted_space_around()). The host never has more.
 */
static void run_entry(struct run *run, unsigned long address, pte_t *pte, bool all)
{
	pte_t entry = ptep_get(pte);

	if (!all && (pte_val(entry) & _PAGE_PRESENT) && (pte_val(entry) & _PAGE_TOLD)) {
		run_known(run, address, entry);
		return;
	}
	run_page(run, address, entry);
	if (access_of(entry))
		cmpxchg_relaxed(&pte->pte, pte_val(entry), pte_val(entry) | _PAGE_TOLD);
}

/*
 * What the table at `pmd` holds from `address` to `end`, which is in it. The caller holds
 * mm->context.lock, and by the time it lets go of it the host was told of every page that is there.
 */
static void run_table(struct run *run, pmd_t *pmd, unsigned long address, unsigned long end,
		      bool all)
{
	pte_t *first = NULL;
	pmd_t table;

	/*
	 * Read once: the table goes when it is empty, or is there instead of a huge page, while this
	 * looks. One that went meanwhile can be read until pte_unmap(), and all its pages are absent.
	 */
	table = pmdp_get_lockless(pmd);
	if (pmd_leaf(table)) {
		/* A huge page: its pages in a row, as one entry says. */
		pte_t huge = hosted_huge_pte(table, address);

		for (; address < end; address += PAGE_SIZE) {
			run_page(run, address, huge);
			huge = __pte(pte_val(huge) + PAGE_SIZE);
		}
	} else if (!pmd_none(table) && (first = pte_offset_map(pmd, address))) {
		pte_t *pte = first;

		for (; address < end; address += PAGE_SIZE, pte++)
			run_entry(run, address, pte, all);
		pte_unmap(first);
	} else {
		run_absent(run, address, (end - address) >> PAGE_SHIFT);
	}
	/*
	 * Absent pages may be told of later: a page that came meanwhile is attached again at its next
	 * use.
	 */
	if (run->access)
		run_end(run);
}

/*
 * Tells the host what the tables hold from `start` to `end` now, for the reason `why`: with `all`, also
 * of what it knows.
 */
static void sync(struct mm_struct *mm, unsigned long start, unsigned long end,
		 enum hosted_spent_why why, bool all)
{
	struct run run = { .mm = mm, .space = mm->context.space };
	unsigned long address = max(start & PAGE_MASK, hosted_user_start);
	unsigned long next;

	if (!run.space)
		return;
	end = min(PAGE_ALIGN(end), TASK_SIZE);
	while (address < end) {
		pmd_t *pmd;

		/*
		 * From before the way down to the table: one above that a thread of the process empties meanwhile may
		 * be the table of another address as soon as nobody reads it (mm/tables.c).
		 */
		rcu_read_lock();
		pmd = hosted_pmd_of(mm, address, end, &next);
		if (pmd) {
			next = pmd_addr_end(address, end);
			spin_lock(&mm->context.lock);
			run_table(&run, pmd, address, next, all);
			spin_unlock(&mm->context.lock);
			rcu_read_unlock();
			address = next;
			continue;
		}
		rcu_read_unlock();
		run_absent(&run, address, (next - address) >> PAGE_SHIFT);
		address = next;
	}
	run_end(&run);
	hosted_spent_told(why, run.calls, run.told, run.passed);
}

/* Whoever changed the tables calls this, and holds what keeps them in place meanwhile. */
void hosted_space_sync(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	sync(mm, start, end, HOSTED_SPENT_OTHER, true);
}

/*
 * The table that holds the entry of `address`, or NULL when there is none. A huge page's entry
 * is its own table: see entry_of().
 */
static pmd_t *table_of(struct mm_struct *mm, unsigned long address)
{
	pmd_t *pmd = hosted_pmd_of(mm, address, 0, NULL);

	return !pmd || pmd_none(pmdp_get_lockless(pmd)) ? NULL : pmd;
}

/* The entry of the page at `address`, in its table or in the huge page it is part of. */
static pte_t entry_of(pmd_t *pmd, unsigned long address)
{
	pmd_t table = pmdp_get_lockless(pmd);
	pte_t *at, pte = __pte(0);

	if (pmd_leaf(table))
		return hosted_huge_pte(table, address);
	/* The table may have gone, as it was empty: nothing is there then. */
	at = pte_offset_map(pmd, address);
	if (at) {
		pte = ptep_get(at);
		pte_unmap(at);
	}
	return pte;
}

/* Whether the kernel holds the page of `pte` for a device or a call of the host's. */
static bool pinned(pte_t pte)
{
	return !pte_special(pte) && pfn_valid(pte_pfn(pte)) &&
	       folio_maybe_dma_pinned(page_folio(pte_page(pte)));
}

int ptep_test_and_clear_young(struct vm_area_struct *vma, unsigned long address, pte_t *ptep)
{
	pte_t pte = ptep_get(ptep);

	if (!pte_young(pte))
		return 0;
	if (!pinned(pte))
		set_pte_at(vma->vm_mm, address, ptep, pte_mkold(pte));
	return 1;
}

#ifdef CONFIG_TRANSPARENT_HUGEPAGE
int pmdp_test_and_clear_young(struct vm_area_struct *vma, unsigned long address, pmd_t *pmdp)
{
	pmd_t pmd = pmdp_get(pmdp);

	if (!pmd_young(pmd))
		return 0;
	/* A table's own entry has no page of the process's to hold. */
	if (!pmd_leaf(pmd) || !pinned(hosted_huge_pte(pmd, address & PMD_MASK)))
		set_pmd_at(vma->vm_mm, address, pmdp, pmd_mkold(pmd));
	return 1;
}
#endif

/*
 * The host is told of pages from `start` to `end` that the tables hold now, or once the run is whole
 * that the task is bringing. Until then a page of it is one that the host does not know of: it comes
 * to the kernel as another thread of the process touches it, and the host is told of it alone.
 */
static void tell(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	struct hosted_run *run = current->thread.run;

	if (!run || mm != current->mm || start < run->from || end > run->to) {
		sync(mm, start, end, HOSTED_SPENT_FAULT, false);
		return;
	}
	run->mapped.start = min(run->mapped.start, start);
	run->mapped.end = max(run->mapped.end, end);
}

static bool unused(pte_t pte)
{
	return (pte_val(pte) & _PAGE_PRESENT) && !pte_young(pte);
}

bool hosted_page_unused(struct mm_struct *mm, unsigned long address)
{
	/* No table is made another while this looks. */
	guard(rcu)();
	pmd_t *pmd = table_of(mm, address);

	return pmd && unused(entry_of(pmd, address));
}

bool hosted_page_none(struct mm_struct *mm, unsigned long address)
{
	/* No table is made another while this looks. */
	guard(rcu)();
	pmd_t *pmd = table_of(mm, address);

	return !pmd || pte_none(entry_of(pmd, address));
}

bool hosted_page_none_now(struct mm_struct *mm, unsigned long address)
{
	pmd_t *pmd = hosted_pmd_of(mm, address, 0, NULL);
	pmd_t table;

	if (!pmd)
		return true;
	/* Read once: the entry may go while this looks, and the table stays for as long as this does. */
	table = pmdp_get_lockless(pmd);
	if (pmd_none(table))
		return true;
	return !pmd_leaf(table) && pte_none(ptep_get(pte_offset_kernel(&table, address)));
}

/* Which page the process has at `address`, or 0 when it has none there. */
unsigned long hosted_page_number(struct mm_struct *mm, unsigned long address)
{
	/* No table is made another while this looks. */
	guard(rcu)();
	pmd_t *pmd = table_of(mm, address);
	pte_t entry = pmd ? entry_of(pmd, address) : __pte(0);

	return pte_present(entry) ? pte_pfn(entry) : 0;
}

#ifdef CONFIG_HOSTED_TEST_SPENT
pte_t hosted_page_entry(struct mm_struct *mm, unsigned long address)
{
	/* No table is made another while this looks. */
	guard(rcu)();
	pmd_t *pmd = table_of(mm, address);

	return pmd ? entry_of(pmd, address) : __pte(0);
}
#endif

bool hosted_space_has(struct vm_area_struct *vma, unsigned long address, bool write)
{
	struct mm_struct *mm = vma->vm_mm;
	unsigned long flags;
	bool has = false;
	pmd_t *pmd;

	if (!vma_is_anonymous(vma) || userfaultfd_armed(vma))
		return false;
	/* As whoever looks at a program's tables without a lock: none is freed meanwhile. */
	local_irq_save(flags);
	pmd = table_of(mm, address);
	if (pmd && !pmd_leaf(pmdp_get_lockless(pmd))) {
		pte_t entry = entry_of(pmd, address);
		struct page *page = pte_present(entry) && !pte_special(entry) && pfn_valid(pte_pfn(entry)) ?
					    pte_page(entry) : NULL;

		has = page && PageAnon(page) && !folio_test_large(page_folio(page)) &&
		      (!write || pte_write(entry) || PageAnonExclusive(page)) &&
		      !hosted_page_elsewhere_for(page_to_virt(page), mm) &&
		      hosted_page_elsewhere(page_to_virt(page));
	}
	local_irq_restore(flags);
	return has;
}

bool hosted_page_attached(struct mm_struct *mm, unsigned long address, unsigned int access)
{
	/* No table is made another while this looks. */
	guard(rcu)();
	pmd_t *pmd = table_of(mm, address);

	access |= HOSTED_ACCESS_READ;
	return pmd && !(access & ~access_of(entry_of(pmd, address)));
}

/* As many bytes as the kernel maps around a page of a file that a process touches. */
#define AROUND	(64UL << 10)

/*
 * The most that it maps further on, where the program goes through the file. Each block would be a fault of
 * its own else: a way out of the compartment, the kernel's work, a pass over the process's changes and a way
 * back.
 */
#define FURTHEST	(8 * AROUND)

/* What a fault may map more than the pages around it in, and hear of a driver's pages in: many tables of pages. */
#define TOGETHER	SZ_2M

/*
 * From where to where the pages of a file are to be mapped with those around `address`, which are mapped
 * already. When the ones right before them are there, the program comes from there, and as much is mapped behind
 * as it has without a gap before; and the other way round. So what is mapped and not used is never more than what
 * was mapped as the program came to it, and a program that touches here and there gets the pages around alone. It
 * all is in the same 2 MiB, and ends where the mapping has no more of the file.
 */
static void further(struct vm_area_struct *vma, unsigned long address, unsigned long *from, unsigned long *to)
{
	unsigned long whole = ALIGN_DOWN(address, TOGETHER), low, high, at;
	unsigned long block = ALIGN_DOWN(address, AROUND);
	unsigned long before = 0, after = 0;
	struct mm_struct *mm = vma->vm_mm;

	low = max(whole, vma->vm_start);
	high = min3(whole + TOGETHER, vma->vm_end, vma->vm_start + (vma_data_pages(vma) << PAGE_SHIFT));
	*from = max(block, low);
	*to = min(block + AROUND, high);
	for (at = *from; at > low && before < FURTHEST && !hosted_page_none(mm, at - PAGE_SIZE);
	     at -= min(at - low, AROUND))
		before += AROUND;
	for (at = *to; at < high && after < FURTHEST && !hosted_page_none(mm, at); at += AROUND)
		after += AROUND;
	/* With both there it only fills a gap. */
	if (before && !after && *to < high)
		*to = min(high, *to + before);
	else if (after && !before && *from > low)
		*from = max(low, *from - min(*from, after));
}

/*
 * A process made by fork has its maker's pages in its tables, each marked as not used by it, and
 * the kernel marks pages so too when it looks which of them are used. Each would come to the kernel
 * as a fault of its own. One fault costs far more than attaching a page with another, so the pages
 * around the one it used count as used too, as they do when a process touches a page of a file:
 * also when that one was not in the tables itself until now. When memory runs short, the kernel may
 * therefore take such a page for one in use once, until it looks again.
 *
 * Only pages that are in the tables are attached, so no page comes to be by it. The host hears of
 * those from the first to the last that was not attached, and of the page itself, unless it heard of
 * that one alone as the kernel entered it in the tables (update_mmu_cache_range()).
 */
void hosted_space_around(struct vm_area_struct *vma, unsigned long address, bool told)
{
	unsigned long start = max(ALIGN_DOWN(address, AROUND), vma->vm_start);
	unsigned long end = min(ALIGN_DOWN(address, AROUND) + AROUND, vma->vm_end);
	unsigned long from = address & PAGE_MASK, to = from + PAGE_SIZE;
	struct mm_struct *mm = vma->vm_mm;
	pmd_t *pmd = table_of(mm, address);
	pte_t *first, *pte;
	spinlock_t *lock;

	/* The bytes are in one table: they are aligned, and a table holds a multiple of them. */
	first = pmd ? pte_offset_map_lock(mm, pmd, start, &lock) : NULL;
	if (first) {
		unsigned long at = start;

		for (pte = first; at < end; at += PAGE_SIZE, pte++) {
			/* The process touched it, so it does not have what the host was told of it. */
			if (!told && at == (address & PAGE_MASK))
				set_pte(pte, ptep_get(pte));
			if (!unused(ptep_get(pte)))
				continue;
			set_pte(pte, pte_mkyoung(ptep_get(pte)));
			from = min(from, at);
			to = max(to, at + PAGE_SIZE);
		}
		pte_unmap_unlock(first, lock);
	} else {
		/* A huge page: its entry is the one of them all. */
		from = start;
		to = end;
	}
	if (told && to - from == PAGE_SIZE)
		return;
	tell(mm, from, to);
}

/*
 * A process that starts others writes to the pages it has when it forks once more after each child
 * has ended: they are its alone again, with nothing to copy, and each came to the kernel as a fault of its
 * own only to be told so. The process wrote to the page at `address` now, so those around it that are
 * its alone too may be written as well. That is what do_wp_page() finds of each at its own fault. No
 * page comes to be by it, and none that another process has, or that anybody else holds, is changed.
 */
void hosted_space_alone(struct vm_area_struct *vma, unsigned long address)
{
	unsigned long start = max(ALIGN_DOWN(address, AROUND), vma->vm_start);
	unsigned long end = min(ALIGN_DOWN(address, AROUND) + AROUND, vma->vm_end);
	unsigned long from = ULONG_MAX, to = 0, at;
	struct mm_struct *mm = vma->vm_mm;
	pmd_t *pmd = table_of(mm, address);
	pte_t *first, *pte;
	bool drained = false;
	spinlock_t *lock;

	/* Code goes the way that has the processor see what was written to it. */
	if ((vma->vm_flags & (VM_WRITE | VM_SHARED | VM_EXEC)) != VM_WRITE || !vma->anon_vma)
		return;
	/* Somebody asks which pages the process writes. */
	if (userfaultfd_wp(vma) ||
	    (IS_ENABLED(CONFIG_MEM_SOFT_DIRTY) && !(vma->vm_flags & VM_SOFTDIRTY)))
		return;
	first = pmd ? pte_offset_map_lock(mm, pmd, start, &lock) : NULL;
	if (!first)
		return;
	for (pte = first, at = start; at < end; at += PAGE_SIZE, pte++) {
		pte_t entry = ptep_get(pte);
		struct folio *folio;
		struct page *page;

		if (!(pte_val(entry) & _PAGE_PRESENT) || !pte_young(entry) || pte_write(entry))
			continue;
		page = vm_normal_page(vma, at, entry);
		if (!page)
			continue;
		folio = page_folio(page);
		if (!folio_test_anon(folio) || folio_test_ksm(folio) || folio_test_large(folio))
			continue;
		if (!PageAnonExclusive(page)) {
			/* A new page is held until its processor puts it into the lists with others. */
			if (!drained && folio_ref_count(folio) > 1 && !folio_test_lru(folio)) {
				lru_add_drain();
				drained = true;
			}
			if (folio_ref_count(folio) != 1 || !folio_trylock(folio))
				continue;
			/* As wp_can_reuse_anon_folio(): asked again with the lock. */
			if (folio_ref_count(folio) == 1) {
				folio_move_anon_rmap(folio, vma);
				SetPageAnonExclusive(page);
			}
			folio_unlock(folio);
			if (!PageAnonExclusive(page))
				continue;
		}
		set_pte(pte, pte_mkwrite(pte_mkdirty(entry), vma));
		from = min(from, at);
		to = at + PAGE_SIZE;
	}
	pte_unmap_unlock(first, lock);
	if (from < to)
		tell(mm, from, to);
}

/* The table in whose entries the table of pages of `address` is, which is made if it is not there. NULL without memory. */
static pmd_t *table_made(struct mm_struct *mm, unsigned long address)
{
	p4d_t *p4d = p4d_alloc(mm, pgd_offset(mm, address), address);
	pud_t *pud = p4d ? pud_alloc(mm, p4d, address) : NULL;
	pmd_t *pmd = pud ? pmd_alloc(mm, pud, address) : NULL;

	return pmd && !pte_alloc(mm, pmd) ? pmd : NULL;
}

/* Maps the pages of a file system's own (DAX) from `at` to `end` that are not mapped yet, up to one it cannot give. */
static void show(struct vm_area_struct *vma, unsigned long at, unsigned long end)
{
	pmd_t *pmd = NULL;

	for (; at < end; at += PAGE_SIZE) {
		if (!pmd || IS_ALIGNED(at, PMD_SIZE))
			pmd = table_made(vma->vm_mm, at);
		if (!pmd)
			break;

		struct vm_fault fault = {
			.vma		= vma,
			.gfp_mask	= mapping_gfp_mask(vma->vm_file->f_mapping),
			.pgoff		= linear_page_index(vma, at),
			.address	= at,
			.real_address	= at,
			.pmd		= pmd,
		};
		pte_t *pte = pte_offset_map(pmd, at);
		vm_fault_t answer;
		bool mapped;

		if (!pte)
			break;
		mapped = !pte_none(ptep_get(pte));
		pte_unmap(pte);
		if (mapped)
			continue;
		answer = vma->vm_ops->fault(&fault);
		/* The file ends before it, or cannot give it: its own fault says so, if one comes. */
		if ((answer & VM_FAULT_ERROR) || !(answer & VM_FAULT_NOPAGE))
			break;
	}
}

/*
 * The memory manager maps the pages around the one a program touches when a file's pages are in the
 * kernel's cache, and not when they are pages of a device (DAX): there each would be a fault of its
 * own, in every program that maps the file. A page of a file that is only read is the host's own,
 * and it is there whether or not a program maps it, so mapping the ones around it takes no memory.
 * The file system is asked for each that is not mapped yet, as a fault of that page would ask it,
 * without the program's thread leaving for the kernel and coming back.
 */
bool hosted_space_shown(struct vm_area_struct *vma, unsigned long address)
{
	unsigned long start = max(ALIGN_DOWN(address, AROUND), vma->vm_start);
	unsigned long end = min(ALIGN_DOWN(address, AROUND) + AROUND, vma->vm_end);
	struct mm_struct *mm = vma->vm_mm;
	unsigned long from, to;

	if (!vma_is_dax(vma) || !sb_rdonly(file_inode(vma->vm_file)->i_sb))
		return false;
	if (!table_of(mm, address))
		return false;
	further(vma, address, &from, &to);
	/* Those around it first: a page that the file system cannot give ends either. */
	show(vma, start, end);
	if (to > end)
		show(vma, end, to);
	if (from < start)
		show(vma, from, start);
	hosted_spent_further(start - min(from, start) + max(to, end) - end);
	sync(mm, min(from, start), max(to, end), HOSTED_SPENT_FAULT, false);
	return true;
}

/* Has the pages of the file mapped from `start` to `end` that are in the kernel's cache. */
static void map_cached(struct vm_area_struct *vma, unsigned long start, unsigned long end)
{
	unsigned long next;

	for (; start < end; start = next) {
		struct vm_fault fault = {
			.vma		= vma,
			.gfp_mask	= mapping_gfp_mask(vma->vm_file->f_mapping),
			.pgoff		= linear_page_index(vma, start),
			.address	= start,
			.real_address	= start,
			.pmd		= table_made(vma->vm_mm, start),
		};

		next = pmd_addr_end(start, end);
		if (!fault.pmd)
			return;
		rcu_read_lock();
		vma->vm_ops->map_pages(&fault, fault.pgoff, linear_page_index(vma, next - PAGE_SIZE));
		rcu_read_unlock();
	}
}

/*
 * The memory manager mapped the pages around the one at `address`, those of them that are in the cache. This maps
 * the ones further on (further()), of which it reads none. The caller holds the lock of the address space.
 */
void hosted_space_further(struct vm_area_struct *vma, unsigned long address)
{
	struct hosted_mapped mapped = { .start = ULONG_MAX };
	struct hosted_mapped *before = current->thread.mapped;
	unsigned long start = ALIGN_DOWN(address, AROUND), from, to;
	struct mm_struct *mm = vma->vm_mm;

	if (!table_of(mm, address) || !vma->vm_file || !vma->vm_ops->map_pages || uffd_disable_fault_around(vma))
		return;
	further(vma, address, &from, &to);
	if (to <= start + AROUND && from >= max(start, vma->vm_start))
		return;
	/* The host is told of them all at once, with the lock of the table free. */
	current->thread.mapped = &mapped;
	if (to > start + AROUND)
		map_cached(vma, start + AROUND, to);
	else
		map_cached(vma, from, start);
	current->thread.mapped = before;
	hosted_spent_further(to > start + AROUND ? to - start - AROUND : start - from);
	hosted_space_mapped(mm, &mapped);
}

/*
 * A driver that gives a program memory (graphics memory, a buffer of the DMA heap, a ring) puts
 * all its pages in the tables as it is mapped, and tells nobody: a real processor would find them
 * there. The host learns of them at the first fault, all that are in the same 2 MiB, so a buffer costs
 * a fault for each 2 MiB and not one for each page. No page comes to be by it: they are all there
 * already. Whether the program wrote one is asked of nobody, as the driver's memory has no file it
 * would be written back to, so a page it may write is counted as written at once and does not
 * come a second time.
 *
 * A driver may also enter one page after another, as binder does for each buffer, and the program comes
 * for each. Then the host is told of what it does not know yet. When it was told of the very page before this
 * fault, which with `told` told it of that one itself, and has it no more, as after a fork, it is told of them
 * all again.
 */
bool hosted_space_given(struct vm_area_struct *vma, unsigned long address, bool told)
{
	unsigned long start = max(ALIGN_DOWN(address, TOGETHER), vma->vm_start);
	unsigned long end = min(ALIGN_DOWN(address, TOGETHER) + TOGETHER, vma->vm_end);
	struct mm_struct *mm = vma->vm_mm;
	unsigned long at, next;
	pte_t *first, *pte;
	spinlock_t *lock;
	bool all = true;
	pmd_t *pmd;

	/* Code goes the way that has the processor see what was written to it. */
	if (!(vma->vm_flags & (VM_PFNMAP | VM_MIXEDMAP)) || (vma->vm_flags & VM_EXEC))
		return false;
	for (at = start; at < end; at = next) {
		next = pmd_addr_end(at, end);
		pmd = table_of(mm, at);
		first = pmd ? pte_offset_map_lock(mm, pmd, at, &lock) : NULL;
		if (!first)
			continue;
		for (pte = first; at < next; at += PAGE_SIZE, pte++) {
			pte_t before = ptep_get(pte), entry;

			if (!(pte_val(before) & _PAGE_PRESENT))
				continue;
			if (at == (address & PAGE_MASK))
				all = !told && (pte_val(before) & _PAGE_TOLD);
			entry = pte_mkyoung(before);
			if (pte_write(entry) && (vma->vm_flags & VM_SHARED))
				entry = pte_mkdirty(entry);
			/* Written again it would be one that the host does not know. */
			if (pte_val(entry) != pte_val(before))
				set_pte(pte, entry);
		}
		pte_unmap_unlock(first, lock);
	}
	sync(mm, start, end, HOSTED_SPENT_FAULT, all);
	return true;
}

static void check_file_pages(struct vm_area_struct *vma, unsigned long address, pte_t *ptep,
			     unsigned int count);
static void entering(struct mm_struct *mm, unsigned long start, unsigned long end);

#ifdef CONFIG_TRANSPARENT_HUGEPAGE
void update_mmu_cache_pmd(struct vm_area_struct *vma, unsigned long address, pmd_t *pmdp)
{
	pte_t first = hosted_huge_pte(pmdp_get(pmdp), address & PMD_MASK);

	check_file_pages(vma, address & PMD_MASK, &first, 1);
	hosted_code_mapped_pmd(vma, pmdp);
	entering(vma->vm_mm, address & PMD_MASK, (address & PMD_MASK) + PMD_SIZE);
}
#endif

/*
 * A page of a file mapped at `address` is the page of the file the mapping names there: one
 * that is not shows the process another part of the file. Said with both, where it happens.
 */
static void check_file_pages(struct vm_area_struct *vma, unsigned long address, pte_t *ptep,
			     unsigned int count)
{
	unsigned int i;

	if (!vma->vm_file)
		return;
	for (i = 0; i < count; i++, address += PAGE_SIZE) {
		pte_t pte = ptep_get(ptep + i);
		unsigned long wanted, holds;
		struct folio *folio;
		struct page *page;

		if (!(pte_val(pte) & _PAGE_PRESENT) ||
		    (pte_pfn(pte) << PAGE_SHIFT) >= hosted_host->memory_size)
			continue;
		page = pfn_to_page(pte_pfn(pte));
		folio = page_folio(page);
		if (folio_test_anon(folio) || folio->mapping != vma->vm_file->f_mapping)
			continue;
		wanted = vma->vm_pgoff + ((address - vma->vm_start) >> PAGE_SHIFT);
		holds = folio->index + folio_page_idx(folio, page);
		if (wanted != holds || !folio_test_uptodate(folio))
			pr_err_ratelimited("hosted: pid %d (%s) maps page %lu of file %lu at %#lx where the mapping names page %lu (folio of %ld pages at %lu, %s)\n",
					   task_tgid_nr(current), current->comm, holds,
					   folio->mapping->host->i_ino, address, wanted,
					   folio_nr_pages(folio), folio->index,
					   folio_test_uptodate(folio) ? "filled" : "not filled");
	}
}

/* The host is told of what the kernel entered in the tables from `start` to `end`. */
static void entered(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	struct thread_struct *thread = &current->thread;

	tell(mm, start, end);
	if (thread->touched && thread->touched >= start && thread->touched < end && mm == current->mm)
		thread->touched_told = true;
}

/* As entered(), for one who holds the lock of the table: a fault tells once it is free. */
static void entering(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	struct hosted_mapped *mapped = current->thread.mapped;

	if (mapped) {
		mapped->start = min(mapped->start, start);
		mapped->end = max(mapped->end, end);
		return;
	}
	entered(mm, start, end);
}

void update_mmu_cache_range(struct vm_fault *fault, struct vm_area_struct *vma,
			    unsigned long address, pte_t *ptep, unsigned int count)
{
	check_file_pages(vma, address, ptep, count);
	hosted_code_mapped(vma, ptep, count);
	entering(vma->vm_mm, address, address + ((unsigned long)count << PAGE_SHIFT));
}

/*
 * The kernel enters a page in the tables with their lock held, which every thread that touches a page
 * of the same 2 MiB needs, and it maps the pages around a fault one by one, as each is a folio of its
 * own. The host is told once they are all there and the lock is free.
 *
 * By then somebody may have taken one away again, or put another in its place. Who does tells of that
 * after changing the entry, and lets go of the page only after that. The entries are read here under the
 * lock that both hold as they tell (hosted_space_sync()). So if this tells first, the other one's word
 * comes after it, and if the other one does, this reads what the entry says since. Nobody else frees a
 * table meanwhile, as the lock of the address space is held.
 */
void hosted_space_mapped(struct mm_struct *mm, const struct hosted_mapped *mapped)
{
	if (mapped->start < mapped->end)
		entered(mm, mapped->start, mapped->end);
}

/*
 * The tables may have changed since a page of the run came, as by a fork or an unmapping of another
 * thread's: what they hold now is what the host is told, as in hosted_space_mapped().
 */
void hosted_run_tell(struct mm_struct *mm, struct hosted_run *run)
{
	if (run->mapped.start < run->mapped.end)
		sync(mm, run->mapped.start, run->mapped.end, HOSTED_SPENT_FAULT, false);
	run->mapped = (struct hosted_mapped){ .start = ULONG_MAX };
}

void hosted_run_end(struct mm_struct *mm, struct hosted_run *run)
{
	if (run->mapped.start < run->mapped.end) {
		mmap_read_lock(mm);
		hosted_run_tell(mm, run);
		mmap_read_unlock(mm);
	}
	while (run->left) {
		run->left--;
		__free_page(run->pages++);
	}
}

#ifdef HOSTED_CHANGES_INSIDE
/*
 * Whether all that anybody took from the process is gone already for each of its threads: it applied every change
 * that it has to, and what the kernel's code took by itself holds as it is done (hosted_queue_takes()).
 */
static bool settled_here(struct mm_struct *mm)
{
	const struct hosted_queue *queue = (const struct hosted_queue *)mm->context.queue;

	/* What the caller changed, or saw that others did, is queued by now. */
	smp_mb();
	return hosted_is_inside() && mm == current->mm && READ_ONCE(queue->open) && !hosted_queue_waits(mm);
}

/*
 * Whether what was queued for the process can wait until its thread, which is in the compartment for this
 * call, is about to run the program again. That is so when the call has no use for the program's memory
 * after it, and no processor runs another thread of the process.
 *
 * A thread that a processor begins to run after this looked at that one has everything done that is queued
 * before its program goes on, as every thread does that comes from the kernel. The queue was written
 * before this looks, and the processor says whom it runs before the thread looks at the queue, with a full
 * barrier in both: so this finds the thread, or the thread finds the change. Where calls go past the kernel
 * its processors do not say who runs.
 */
static bool settles_itself(struct mm_struct *mm)
{
	struct hosted_door *door = &current->thread.door;
	unsigned int cpu;

	if (!hosted_is_inside() || !door->changes_only || mm != current->mm || hosted_host->passes)
		return false;
	smp_mb();
	if (atomic_read(&mm->mm_users) != 1) {
		guard(rcu)();
		for_each_online_cpu(cpu) {
			struct task_struct *task = cpu_curr_snapshot(cpu);

			if (task != current && READ_ONCE(task->mm) == mm)
				return false;
		}
	}
	WRITE_ONCE(door->owes, 1);
	return true;
}

/*
 * The same where another thread of the process runs, or the call goes on to use what it changed: this thread
 * leaves the compartment here, has its process apply what is queued, which takes the threads that run out of
 * their code until each has forgotten, and goes on behind that. Nobody else has to be woken for it, as it is to
 * have the kernel's process ask.
 *
 * All that this address space is to lose is in the queue while that is open. False where it is not, or the
 * thread left the compartment before it asked: then the host is asked as ever.
 */
static bool settles_here(struct mm_struct *mm)
{
	const struct hosted_queue *queue = (const struct hosted_queue *)mm->context.queue;

	return hosted_is_inside() && mm == current->mm && READ_ONCE(queue->open) &&
	       hosted_ring(HOSTED_RINGS_CHANGES);
}
#else
static bool settled_here(struct mm_struct *mm)
{
	return false;
}

static bool settles_itself(struct mm_struct *mm)
{
	return false;
}

static bool settles_here(struct mm_struct *mm)
{
	return false;
}
#endif

/* Waits until no thread of the process has what the host was told is gone, wherever it runs. */
static void settle(struct mm_struct *mm)
{
	u64 since;

	if (!mm->context.space || settled_here(mm) || settles_itself(mm))
		return;
	since = hosted_spent_now();
	if (!settles_here(mm))
		hosted_host->space_settle(mm->context.space);
	hosted_spent_did(HOSTED_SPENT_SETTLED, since);
}

/*
 * The tables hold less than before. The caller uses the pages for something else next, so no
 * thread of the process may still have them.
 */
static void take_away(struct mm_struct *mm, unsigned long start, unsigned long end,
		      enum hosted_spent_why why)
{
	sync(mm, start, end, why, false);
	/* Also when nothing was left to say: another thread may have said it, and not waited yet. */
	settle(mm);
}

/*
 * What a task takes from a process while others may do the same.
 *
 * Several tasks may change one address space at the same time, as threads that let go of memory
 * (madvise()), and each tells the host only once it changed all it wants to. One that finds an entry gone
 * which another took away has nothing to change there. It may not go on all the same while the process has
 * the page: its caller counts on it, and the pages it frees may go to others. So before a task is done it
 * has the host told of what the others changed as well, without waiting for them to do it.
 *
 * Each says in mm->context.gathers from where to where it changed entries and the host was not told. That is
 * enough, as one of two things holds for an entry that a task found gone. The other task said where it is
 * under the lock of the table under which it changed the entry, and the first one looked at the entry under
 * that lock, so it finds what the other one said, and tells the host itself, by what the table says. Or it
 * does not find it any more: it went only after the host was told, and what is left is to wait until no
 * thread of the process has what the host was told is gone (settle()), which the first task does whatever it
 * found. To tell the host twice of one page is no harm: it hears each time what the table says then.
 *
 * The tables from where to where a task changed entries are there as long as it says so: they are of one
 * mapping, which that task holds in place, and it says that no more (tlb_end_vma()) before it frees one.
 */
void hosted_gather_add(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	struct hosted_gather *gather = &current->thread.gather;

	/* An entry of such a page is of many, and __tlb_remove_tlb_entry() is told of the first alone. */
	BUILD_BUG_ON(IS_ENABLED(CONFIG_HUGETLB_PAGE));

	if (gather->mm == mm) {
		/* It is only ever made wider: whoever reads it meanwhile looks for no later change. */
		if (start < gather->start)
			WRITE_ONCE(gather->start, start);
		if (end > gather->end)
			WRITE_ONCE(gather->end, end);
		return;
	}
	/* Nobody changes two address spaces at once. Of a second one the host would hear right away. */
	if (WARN_ON_ONCE(gather->mm)) {
		sync(mm, start, end, HOSTED_SPENT_FLUSH_RANGE, false);
		return;
	}
	gather->start = start;
	gather->end = end;
	gather->mm = mm;
	spin_lock(&mm->context.lock);
	gather->number = ++mm->context.gathered;
	list_add_tail(&gather->node, &mm->context.gathers);
	spin_unlock(&mm->context.lock);
}

bool hosted_gathers(const struct mm_struct *mm)
{
	return current->thread.gather.mm == mm;
}

void hosted_gather_told(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	struct hosted_gather *gather = &current->thread.gather;

	if (gather->mm != mm || gather->start < start || gather->end > end)
		return;
	spin_lock(&mm->context.lock);
	list_del(&gather->node);
	spin_unlock(&mm->context.lock);
	gather->mm = NULL;
}

/*
 * Whether nobody uses the address space any more, so that nobody can put a page into the host's process
 * again: that has nothing then, and hears so once, whatever the tables still hold. Each page the
 * kernel frees while it takes the address space down is free of the process from then on.
 */
static bool emptied(struct mm_struct *mm)
{
	if (atomic_read(&mm->mm_users))
		return false;
	if (smp_load_acquire(&mm->context.emptied)) {
		hosted_spent_told(HOSTED_SPENT_FLUSH_ENDED, 0, 0, 0);
		hosted_gather_told(mm, 0, ULONG_MAX);
		return true;
	}
	/* Whoever read an entry while it had users has told of it by then. */
	spin_lock(&mm->context.lock);
	if (mm->context.space)
		hosted_host->space_unmap(mm->context.space, hosted_user_start,
					 (TASK_SIZE - hosted_user_start) >> PAGE_SHIFT);
	spin_unlock(&mm->context.lock);
	hosted_spent_told(HOSTED_SPENT_FLUSH_ENDED, 1, 0, 0);
	hosted_gather_told(mm, 0, ULONG_MAX);
	settle(mm);
	/* Only now: whoever finds it does not wait. */
	smp_store_release(&mm->context.emptied, true);
	return true;
}

void hosted_gather_flush(struct mmu_gather *tlb, unsigned long start, unsigned long end)
{
	struct mm_struct *mm = tlb->mm;

	if (emptied(mm))
		return;
	sync(mm, start, end, HOSTED_SPENT_FLUSH_RANGE, false);
	hosted_gather_told(mm, start, end);
	hosted_pages_leave(tlb);
	settle(mm);
}

/*
 * A page that came a moment ago is held by the list of new pages of the processor it came on, until that
 * has enough of them. So it would not be free with the flush that takes it from its program, and a process
 * that has its own memory would first be told to keep the page out of the program's reach, then to put it
 * somewhere else as the next one comes there, and at last that it is free: a thread of it wakes for each.
 * Emptied here, the list lets the page go with the flush, and the process hears of both at once. The pages
 * of it go where they would have gone a little later, and nothing else changes. That takes the lock of the
 * lists of pages once for each flush that frees some, which is far less than a wake. A page that came on
 * another processor stays held.
 */
void hosted_pages_go(void)
{
	if (hosted_host->passes)
		lru_add_drain();
}

/* The first that has the number `from` or a later one. The caller holds mm->context.lock. */
static struct hosted_gather *gather_from(struct mm_struct *mm, unsigned long from)
{
	struct hosted_gather *gather;

	list_for_each_entry(gather, &mm->context.gathers, node)
		if (gather->number >= from)
			return gather;
	return NULL;
}

/* Tells the host of all that anybody changed until now and has not told of, a table at a time. */
static void tell_gathered(struct mm_struct *mm)
{
	struct run run = { .mm = mm, .space = mm->context.space };
	unsigned long from = 0, number = 0, address = 0, last, next, end;
	struct hosted_gather *gather;

	if (!run.space)
		return;
	/* An entry that was found gone without the lock of its table: pmdp_huge_get_and_clear_full(). */
	smp_rmb();
	spin_lock(&mm->context.lock);
	last = mm->context.gathered;
	while ((gather = gather_from(mm, from)) && gather->number <= last) {
		/* The one before is through, or was told of by its own task while the lock was free. */
		if (gather->number != number) {
			number = gather->number;
			from = number;
			address = max(READ_ONCE(gather->start) & PAGE_MASK, hosted_user_start);
		}
		end = min(PAGE_ALIGN(READ_ONCE(gather->end)), TASK_SIZE);
		if (address < end) {
			pmd_t *pmd = hosted_pmd_of(mm, address, end, NULL);

			next = pmd_addr_end(address, end);
			if (pmd)
				run_table(&run, pmd, address, next, false);
			else
				run_absent(&run, address, (next - address) >> PAGE_SHIFT);
			address = next;
		} else {
			from = number + 1;
		}
		/* Others tell of what they do in between. */
		cond_resched_lock(&mm->context.lock);
	}
	run_end(&run);
	spin_unlock(&mm->context.lock);
	hosted_spent_told(HOSTED_SPENT_FLUSH_BESIDE, run.calls, run.told, run.passed);
}

void hosted_gather_flush_all(struct mmu_gather *tlb)
{
	struct mm_struct *mm = tlb->mm;

	if (emptied(mm))
		return;
	tell_gathered(mm);
	hosted_gather_told(mm, 0, ULONG_MAX);
	hosted_pages_leave(tlb);
	/* Also when nothing was left to say, as in take_away(). */
	settle(mm);
}

/* As the kernel's own: the entries are as many pages in a row, changed alike. */
void modify_prot_commit_ptes(struct vm_area_struct *vma, unsigned long address, pte_t *ptep,
			     pte_t was, pte_t is, unsigned int count)
{
	pte_t first_was = was, first_is = is;
	unsigned int at;

	for (at = 0; at < count; at++) {
		ptep_modify_prot_commit(vma, address + at * PAGE_SIZE, ptep + at, was, is);
		was = pte_next_pfn(was);
		is = pte_next_pfn(is);
	}
	/* What the caller asks next: whether it is to have the host told. */
	if (pte_needs_flush(first_was, first_is))
		hosted_gather_add(vma->vm_mm, address, address + count * PAGE_SIZE);
}

#ifdef CONFIG_TRANSPARENT_HUGEPAGE
pmd_t pmdp_huge_get_and_clear_full(struct vm_area_struct *vma, unsigned long address, pmd_t *pmdp,
				   int full)
{
	hosted_gather_add(vma->vm_mm, address & PMD_MASK, (address & PMD_MASK) + PMD_SIZE);
	/* Before the entry is gone, for whoever finds it so without the lock: tell_gathered(). */
	smp_wmb();
	return pmdp_huge_get_and_clear(vma->vm_mm, address, pmdp);
}
#endif

void flush_tlb_all(void)
{
	hosted_not_yet("flush_tlb_all");
}

/* The host's process writes nothing from `start` to `end` any more. */
static void not_written(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	if (start == end)
		return;
	/* Whoever read an entry before it changed has told of it by then. */
	spin_lock(&mm->context.lock);
	hosted_host->space_read_only(mm->context.space, start, (end - start) >> PAGE_SHIFT);
	spin_unlock(&mm->context.lock);
}

#ifdef HOSTED_CHANGES_INSIDE
/* In `lost`: more than an access. */
#define ENTRY_OTHER	(1U << 31)

/*
 * The most that the host may have of the page of an entry. It has what it was told last, which the mark
 * says is this entry. Without the mark the entry changed since: the kernel tells of a right that it takes
 * away, but not always of a page that it only counts as not used or not written any more.
 */
static unsigned int had_most(pte_t pte)
{
	unsigned int access = HOSTED_ACCESS_READ;

	if (!(pte_val(pte) & _PAGE_PRESENT))
		return 0;
	if (pte_val(pte) & _PAGE_TOLD)
		return access_of(pte);
	if (pte_write(pte))
		access |= HOSTED_ACCESS_WRITE;
	if (pte_exec(pte))
		access |= HOSTED_ACCESS_EXECUTE;
	return access;
}

/*
 * What a call changed is only ever added to, until the next one begins: something else that the task does
 * in the middle of it, as to look for memory, makes it more and never less.
 */
bool hosted_entry_changed(pte_t was, pte_t is)
{
	struct hosted_door *door = &current->thread.door;
	unsigned int had, has;

	if (!hosted_host->inside)
		return true;
	had = had_most(was);
	has = access_of(is);
	/*
	 * One that counts as not used before and after: the host may have it from before that, and may go on
	 * with it to read it, and to run it where that is still right, as the page is the same. No use of
	 * it is missed that was not before.
	 */
	if (pte_pfn(was) == pte_pfn(is) && !pte_young(was) && !pte_young(is) &&
	    (pte_val(is) & _PAGE_PRESENT))
		has |= had & (HOSTED_ACCESS_READ | (pte_exec(is) ? HOSTED_ACCESS_EXECUTE : 0));
	door->lost |= had & ~has;
	door->gained |= has & ~had;
	if (pte_pfn(was) == pte_pfn(is))
		return had != has;
	door->lost |= ENTRY_OTHER;
	return true;
}

void hosted_entry_gone(void)
{
	current->thread.door.lost |= ENTRY_OTHER;
}

/*
 * Whether a page of a file of the host's is in the tables from `start` to `end`: its number is behind the kernel's
 * memory (fs/places.c). Nobody looks at more than is changed in the compartment at once.
 */
static bool has_files(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	unsigned long next;
	bool has = false;

	if (end - start > HOSTED_QUEUE_ENTRIES * PAGE_SIZE)
		return true;
	for (; start < end && !has; start = next) {
		pmd_t *pmd = table_of(mm, start);
		pte_t *first, *pte;

		next = pmd_addr_end(start, end);
		if (!pmd)
			continue;
		if (pmd_leaf(pmdp_get_lockless(pmd))) {
			has = pte_pfn(entry_of(pmd, start)) << PAGE_SHIFT >= hosted_host->memory_size;
			continue;
		}
		/* None: the table went, as it was empty. */
		first = pte_offset_map(pmd, start);
		if (!first)
			continue;
		for (pte = first; pte < first + ((next - start) >> PAGE_SHIFT) && !has; pte++) {
			pte_t entry = ptep_get(pte);

			has = (pte_val(entry) & _PAGE_PRESENT) &&
			      pte_pfn(entry) << PAGE_SHIFT >= hosted_host->memory_size;
		}
		pte_unmap(first);
	}
	return has;
}

bool hosted_space_not_written(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	const struct hosted_door *door = &current->thread.door;
	bool queued, holds = false;

	if (!hosted_is_inside() || mm != current->mm || !mm->context.space || door->gained ||
	    door->lost != HOSTED_ACCESS_WRITE)
		return false;
	start = max(start & PAGE_MASK, hosted_user_start);
	end = min(PAGE_ALIGN(end), TASK_SIZE);
	if (start >= end)
		return false;
	/* As not_written(). */
	spin_lock(&mm->context.lock);
	queued = hosted_queue_read_only(mm, start, (end - start) >> PAGE_SHIFT, has_files(mm, start, end),
					&holds);
	spin_unlock(&mm->context.lock);
	if (queued && !holds)
		settle(mm);
	return queued;
}
#endif

/* Whether no table has an entry from `address` to `end`, or to where `next` is set to. */
static bool empty(struct mm_struct *mm, unsigned long address, unsigned long end,
		  unsigned long *next)
{
	pmd_t *pmd = hosted_pmd_of(mm, address, end, next);
	pte_t *first, *pte;
	bool none = true;
	pmd_t table;

	if (!pmd)
		return true;
	*next = pmd_addr_end(address, end);
	table = pmdp_get_lockless(pmd);
	if (pmd_none(table))
		return true;
	if (pmd_leaf(table))
		return false;
	first = pte_offset_map(pmd, address);
	if (!first)
		return true;
	for (pte = first; none && address < *next; address += PAGE_SIZE, pte++)
		none = pte_none(ptep_get(pte));
	pte_unmap(first);
	return none;
}

bool hosted_space_empty(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	unsigned long address = max(start & PAGE_MASK, hosted_user_start);
	unsigned long flags, next;
	bool none = true;

	for (end = min(end, TASK_SIZE); none && address < end; address = next) {
		/* As whoever looks at a program's tables without a lock: none is freed meanwhile. */
		local_irq_save(flags);
		none = empty(mm, address, end, &next);
		local_irq_restore(flags);
	}
	return none;
}

/*
 * A fork has taken from the tables of `mm` the right to write every page that is its child's too
 * now. That is all it changed there, so that is all the host hears: a range at a time, however many
 * pages are in it and wherever each of them lies. To tell it of the tables would be a call for each
 * run of pages that lie together, also for all those that nobody could write before.
 *
 * Called with both address spaces locked, so that nobody else changes the entries meanwhile but for
 * those who take pages away and say so themselves. The fork flushes all of `mm` next.
 */
void hosted_space_forked(struct mm_struct *mm)
{
	unsigned long start = 0, end = 0;
	struct vm_area_struct *vma;
	VMA_ITERATOR(vmi, mm, 0);

	if (!mm->context.space)
		return;
	for_each_vma(vmi, vma) {
		/* What is written for all who map it stays so, and these the child does not have. */
		if (!is_cow_mapping(vma->vm_flags) ||
		    (vma->vm_flags & (VM_DONTCOPY | VM_WIPEONFORK)))
			continue;
		/* It has no page of its own to write. */
		if (!vma->anon_vma && !(vma->vm_flags & (VM_PFNMAP | VM_MIXEDMAP)))
			continue;
		if (vma->vm_start != end) {
			not_written(mm, start, end);
			start = vma->vm_start;
		}
		end = vma->vm_end;
	}
	not_written(mm, start, end);
	mm->context.forking = current;
}

/* All of a process's memory is gone through and told of again: /proc/vmstat counts how often. */
void flush_tlb_mm(struct mm_struct *mm)
{
	/* The host was told of what a fork changed: it only has to hold now. */
	if (mm->context.forking == current) {
		mm->context.forking = NULL;
		settle(mm);
		return;
	}
	count_vm_tlb_event(NR_TLB_LOCAL_FLUSH_ALL);
	take_away(mm, 0, TASK_SIZE, HOSTED_SPENT_FLUSH_ALL);
}

void flush_tlb_page(struct vm_area_struct *vma, unsigned long address)
{
	take_away(vma->vm_mm, address, address + PAGE_SIZE, HOSTED_SPENT_FLUSH_PAGE);
}

void flush_tlb_range(struct vm_area_struct *vma, unsigned long start, unsigned long end)
{
	/* As mremap() moved them. */
	hosted_walks_gone(vma->vm_mm, start, end);
	take_away(vma->vm_mm, start, end, HOSTED_SPENT_FLUSH_RANGE);
}

static int __init say_zeros(void)
{
	hosted_host->page_of_zeros(__pa(empty_zero_page));
	return 0;
}
core_initcall(say_zeros);
