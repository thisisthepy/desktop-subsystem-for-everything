// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Access to a guest process's memory, through the pages the kernel's tables record for it.
 */

#include <linux/export.h>
#include <linux/fault-inject-usercopy.h>
#include <linux/futex.h>
#include <linux/irqflags.h>
#include <linux/mm.h>
#include <linux/page_ref.h>
#include <linux/pgtable.h>
#include <linux/printk.h>
#include <linux/sched/mm.h>
#include <linux/sched/signal.h>
#include <linux/secretmem.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <linux/uaccess.h>

#include <asm/answers.h>
#include <asm/cacheflush.h>
#include <asm/direct.h>
#include <asm/futex.h>
#include <asm/host.h>
#include <asm/inside.h>
#include <asm/own.h>
#include <asm/pass.h>
#include <asm/refused.h>
#include <asm/spent.h>
#include <asm/syscall.h>
#include <asm/tlbflush.h>
#include <asm/walks.h>
#include <asm/unistd.h>

#include <uapi/linux/android/binder.h>

/* A page of the current process, held for the kernel to use: see hold_page(). */
struct held {
	void *at;
	/* The page's bytes are in the process's own memory, not at `at`. */
	bool elsewhere;
	/* It is to be in the kernel's, and the host has no memory for it: see no_room(). */
	bool refused;
	/* It went with the process that had it: see hosted_page_lost(). */
	bool lost;
	spinlock_t *lock;
	unsigned long interrupts;
};

/*
 * Find where in the kernel's own memory the page at `address` of the current process is, and
 * hold it there. With `bring`, its bytes are brought there too; otherwise they may be in the
 * process's own memory (`elsewhere`), which the host reads and writes for the kernel. False
 * when the tables do not hold it for what is about to be done with it: used already to read
 * it, written already to write it, as a guest process finds it attached. That sends the caller
 * to hosted_user_fault(), so the kernel's own use of a page is recorded as a process's is.
 *
 * The process's other threads run on other processors meanwhile, and may unmap the page. The
 * lock of the table that names it keeps it: whoever takes a page out of a table, or takes the
 * right to write it, has that lock. The tables on the way there are freed only after every
 * processor has had its interrupts on, so they are off here.
 *
 * A caller that may not wait for a fault may have the lock already, so it only tries for it. One that
 * reads does without the lock then (read_unlocked()).
 * A special page (the zero page, or memory that is not the kernel's to count) is left to its
 * owner and needs no lock: the kernel copies such a page for a process with the lock held.
 */
static bool hold_page_of(struct mm_struct *mm, struct held *held, unsigned long address,
			 bool write, bool bring, bool used)
{
	pmd_t *pmd, table;
	pte_t *entry;
	pte_t pte;

	held->lock = NULL;
	held->refused = false;
	held->lost = false;
	if (!mm)
		return false;
	local_irq_save(held->interrupts);
	pmd = hosted_pmd_of(mm, address, 0, NULL);
	if (!pmd)
		goto absent;
	/*
	 * Read once: the table goes when it is empty while this looks. It can be read, and its lock
	 * taken, for as long as the interrupts are off, and says that the page is absent then.
	 */
	table = pmdp_get_lockless(pmd);
	if (pmd_none(table))
		goto absent;
	if (pmd_leaf(table)) {
		/* A huge page: its table's entry is the page's, kept by the lock of that entry. */
		spinlock_t *lock = pmd_lockptr(mm, pmd);

		if (!faulthandler_disabled())
			spin_lock(lock);
		else if (!spin_trylock(lock))
			goto absent;
		held->lock = lock;
		/* Split meanwhile: the fault the caller takes finds it as it is now. */
		table = pmdp_get(pmd);
		if (!pmd_leaf(table))
			goto absent;
		pte = hosted_huge_pte(table, address);
		goto found;
	}
	entry = pte_offset_kernel(&table, address);
	pte = ptep_get(entry);
	if (!(pte_val(pte) & _PAGE_PRESENT))
		goto absent;
	if (!pte_special(pte)) {
		spinlock_t *lock = pte_lockptr(mm, &table);

		if (!faulthandler_disabled())
			spin_lock(lock);
		else if (!spin_trylock(lock))
			goto absent;
		held->lock = lock;
		pte = ptep_get(entry);
	}
found:
	if (!(pte_val(pte) & _PAGE_PRESENT) || (used && !pte_young(pte)))
		goto absent;
	if (write && !(pte_write(pte) && pte_dirty(pte)))
		goto absent;
	if (!pfn_valid(pte_pfn(pte)))
		goto absent;
	held->at = pfn_to_virt(pte_pfn(pte));
	if (bring && !hosted_page_bring(held->at)) {
		held->refused = true;
		goto absent;
	}
	held->elsewhere = !bring && hosted_page_elsewhere(held->at);
	return true;
absent:
	if (held->lock)
		spin_unlock(held->lock);
	local_irq_restore(held->interrupts);
	return false;
}

static bool hold_page(struct held *held, unsigned long address, bool write, bool bring)
{
	return hold_page_of(current->mm, held, address, write, bring, true);
}

static void let_go(struct held *held)
{
	if (held->lock)
		spin_unlock(held->lock);
	local_irq_restore(held->interrupts);
}

/*
 * A page that was let go of had to come into the kernel's memory, and the host had none for it.
 * True when it may have now, and the caller is to look again. Who may not wait hears of a fault,
 * as of a page that is not there, and comes back once a work item has made room.
 */
static bool no_room(struct hosted_refusal *refusal)
{
	if (faulthandler_disabled() || !preemptible() || rcu_preempt_depth()) {
		hosted_refused_ask(true);
		return false;
	}
	/* The caller may hold what writing files out needs. */
	return hosted_refusal_step(GFP_NOIO, 0, refusal);
}

/*
 * The kernel reads an address it is not sure of only in the memory it has: anything else in
 * the host process is the host's.
 */
bool copy_from_kernel_nofault_allowed(const void *from, size_t size)
{
	unsigned long start = (unsigned long)from;
	unsigned long memory = hosted_host->memory_base;

	return (start >= memory && start - memory < hosted_host->memory_size &&
		size <= hosted_host->memory_size - (start - memory)) ||
	       (start >= hosted_host->vmalloc_start && start < hosted_host->vmalloc_end &&
		size <= hosted_host->vmalloc_end - start);
}

/* Whether `at` is in a page of a host file. Those are behind the kernel's memory. */
static bool of_file(const void *at)
{
	return (unsigned long)at - hosted_host->memory_base - hosted_host->memory_size <
	       hosted_host->file_room;
}

/*
 * Copies between the kernel and a process's page. Either may be in a page of a host file, the
 * kernel's too when it copies from one process to another or out of a pipe. The host reads
 * such a page from the disk when it is touched, and cannot when the disk is gone.
 */
static bool copied(void *to, const void *from, unsigned long count)
{
	if (of_file(to) || of_file(from))
		return !hosted_try_copy(to, from, count);
	memcpy(to, from, count);
	return true;
}

bool hosted_page_readable(unsigned long address)
{
	struct held page;
	bool readable;
	char byte;

	address = untagged_addr(address);
	/* Taken away meanwhile: the process touches it again. */
	if (!hold_page(&page, address, false, false))
		return true;
	/* A page in the process's own memory is not one of a file. */
	readable = page.elsewhere || copied(&byte, page.at, 1);
	let_go(&page);
	return readable;
}

int hosted_user_page_again(unsigned long address)
{
	struct held page;
	struct folio *folio;
	int error;

	if (!hold_page(&page, address, false, false))
		return 0;
	if (!page.elsewhere || !hosted_page_lost(page.at)) {
		let_go(&page);
		return 0;
	}
	/* It is read with the table unlocked, and stays this page for as long. */
	folio = virt_to_folio(page.at);
	folio_get(folio);
	let_go(&page);
	hosted_page_here(page.at);
	error = hosted_page_again(page.at);
	folio_put(folio);
	return error ?: 1;
}

void hosted_copy_for_other(void *to, const void *from, unsigned long count, bool read)
{
	if (copied(to, from, count))
		return;
	pr_warn_ratelimited("hosted: the host cannot read a page of a file it showed\n");
	if (read)
		memset(to, 0, count);
}

/* Copies in the kernel's memory, and says how many of the bytes could not be read. */
static unsigned long copied_here(void *to, const void *from, size_t count)
{
	hosted_page_here(from);
	if (hosted_page_lost(from)) {
		/* A page is copied whole. */
		if (count != PAGE_SIZE)
			return count;
		if (PageAnon(virt_to_page(from)))
			return hosted_page_lost_too(to) ? 0 : count;
		/* The caller may hold its lock, so it is not filled again here. */
		return hosted_data_copy(to, from) ? count : 0;
	}
	return hosted_try_copy(to, from, count) ? count : 0;
}

/* What copy_mc_to_kernel() says: how many of the bytes, which are of one page, could not be read. */
unsigned long hosted_copy_mc(void *to, const void *from, size_t count)
{
	bool whole = count == PAGE_SIZE;
	u64 since = hosted_spent_now();
	unsigned long left = 0;

	if (whole && hosted_page_copied(to, from))
		hosted_spent_did(HOSTED_SPENT_COPIED, since);
	else
		left = copied_here(to, from, count);
	if (whole)
		hosted_page_copied_from(from);
	return left;
}

/*
 * A page of its own for the calling process, which writes to one it shares. When the host
 * cannot read that one, nobody asks whether this worked: the process is told, as it is when it
 * reads such a page.
 */
void hosted_copy_user_page(void *to, const void *from)
{
	if (!hosted_copy_mc(to, from, PAGE_SIZE))
		return;
	clear_page(to);
	force_sig(SIGBUS);
}

/*
 * Copies between the kernel and a page of the process's own memory, where the host reads and
 * writes it. When the host cannot, the page comes into the kernel's memory and is copied there.
 */
static bool reached(struct held *page, unsigned long offset, void *kernel, unsigned long count,
		    int what)
{
	unsigned long at = __pa(page->at) + offset;
	void *bytes = what == CLEAR_USER ? page_address(ZERO_PAGE(0)) : kernel;
	u64 since = hosted_spent_now();

	if (what == FROM_USER && count == PAGE_SIZE && hosted_page_filled(kernel, page->at)) {
		hosted_spent_did(HOSTED_SPENT_COPIED, since);
		return true;
	}
	if (hosted_host->page_reach(at, bytes, count, what != FROM_USER)) {
		hosted_spent_reached(count, what != FROM_USER, since);
		return true;
	}
	if (!hosted_page_bring(page->at)) {
		page->refused = true;
		return false;
	}
	if (hosted_page_lost(page->at)) {
		page->lost = true;
		return false;
	}
	if (what == FROM_USER)
		return copied(kernel, page->at + offset, count);
	return copied(page->at + offset, bytes, count);
}

/*
 * Reads `count` bytes of one page at `address` for a caller that may not wait, while somebody else has the
 * lock that hold_page() wants: the page is held by its count instead, as get_user_pages_fast() holds one.
 * That lock is kept while the host reads for others, so many who read one page would each find it taken:
 * a futex is read again and again then, by each of its waiters in turn, and nobody comes to sleep. False
 * when the page is not there, and for a caller with interrupts off, which may have a lock that giving the
 * page back takes.
 */
static bool read_unlocked(unsigned long address, void *kernel, unsigned long count)
{
	struct mm_struct *mm = current->mm;
	bool done = false, rest = false;
	struct folio *folio;
	void *page;
	pmd_t *pmd, table;
	pte_t *entry, pte;

	if (!mm || irqs_disabled())
		return false;
	/* The tables on the way there stay as long as the interrupts are off. */
	local_irq_disable();
	pmd = hosted_pmd_of(mm, address, 0, NULL);
	if (!pmd)
		goto out;
	table = pmdp_get_lockless(pmd);
	if (pmd_none(table))
		goto out;
	entry = pmd_leaf(table) ? NULL : pte_offset_kernel(&table, address);
	pte = entry ? ptep_get(entry) : hosted_huge_pte(table, address);
	if (!(pte_val(pte) & _PAGE_PRESENT) || pte_special(pte) || !pte_young(pte) ||
	    !pfn_valid(pte_pfn(pte)))
		goto out;
	page = pfn_to_virt(pte_pfn(pte));
	folio = virt_to_folio(page);
	if (!folio_try_get(folio))
		goto out;
	/* It is the page that the table names still, and nobody else gets it from here on. */
	if (virt_to_folio(page) == folio && pmd_same(pmdp_get_lockless(pmd), table) &&
	    (!entry || pte_same(ptep_get(entry), pte))) {
		if (hosted_page_elsewhere(page)) {
			u64 since = hosted_spent_now();

			done = hosted_host->page_reach(__pa(page) + offset_in_page(address), kernel,
						       count, false);
			hosted_spent_reached(count, false, since);
		} else {
			/* Its bytes may go to the process meanwhile, and be written there. */
			done = copied(kernel, page + offset_in_page(address), count) &&
			       !hosted_page_elsewhere(page);
			rest = hosted_data_page(page);
		}
	}
	local_irq_enable();
	/* As user_bytes() does for a page of a file that programs share. */
	if (rest)
		hosted_page_rest(page);
	folio_put(folio);
	return done;
out:
	local_irq_enable();
	return false;
}

/* What the host says of a read of what a thread left (guest_input). */
#define INPUT_READ	1UL
#define INPUT_NOTHING	2UL

/*
 * The calling thread left for the call in `regs`. Of a few calls it is known what they read first, and
 * where the host can have it, the thread leaves those bytes with the call, as it saw them when it made it
 * (dsx/process/inputs.rs). They stand for a read of the page while nothing can have told the program that
 * the call goes on, so that it could rely on the call to see what it writes then:
 *
 * - The task was not switched away from since. Until then no debugger and no other task that this one waits
 *   for ran in between, and any write of another thread is one that the call may as well have come before.
 * - The call wrote nothing to the process yet, which it would read again.
 * - The host asked the thread for nothing (it says so itself).
 *
 * The page is looked up as for any read, so what may not be read is not.
 */
void hosted_inputs_begin(struct pt_regs *regs)
{
	struct thread_struct *thread = &current->thread;
	unsigned long arguments[6];

	switch (syscall_get_nr(current, regs)) {
	case __NR_ioctl:
		syscall_get_arguments(current, regs, arguments);
		thread->inputs = (unsigned int)arguments[1] == BINDER_WRITE_READ;
		break;
	case __NR_readv:
	case __NR_writev:
	case __NR_preadv:
	case __NR_pwritev:
	case __NR_preadv2:
	case __NR_pwritev2:
		thread->inputs = true;
		break;
	default:
		thread->inputs = false;
	}
	thread->inputs_since = current->nvcsw + current->nivcsw;
}

/* Whether the `count` bytes at `address`, of a page that may be read, were left with the call. */
static bool read_input(unsigned long address, void *bytes, unsigned long count)
{
	struct thread_struct *thread = &current->thread;
	unsigned long said;

	if (likely(!thread->inputs) || count > PAGE_SIZE)
		return false;
	if (thread->inputs_since != current->nvcsw + current->nivcsw) {
		thread->inputs = false;
		return false;
	}
	said = hosted_host->guest_input(thread->guest, address, bytes, count);
	if (said == INPUT_NOTHING)
		thread->inputs = false;
	return said == INPUT_READ;
}

/* As many bytes as one call of the host's copies. */
#define RUN	HOSTED_RUN_BYTES

/*
 * Holds the pages of the process's own memory from the one `page` holds, on which the kernel is to
 * reach in one call of the host's for the `count` bytes from `address`, as hold_page() would hold each:
 * they lie side by side in the kernel's memory as they do for the process. The caller has the lock of
 * their table, and may let go of it then: the host's call takes longer for many pages than for one, and
 * nobody has to wait for that who wants another page of the table. Returns how many there are, and
 * holds none when it is that one alone.
 *
 * While it is held, a page that is read stays this page: nobody else gets it meanwhile. One that is
 * written is held as for a device: a fork meanwhile gives the child a copy at once, and the bytes go to
 * this process's page and to no other's. One that is unmapped meanwhile is free after the call.
 */
static unsigned long hold_run(const struct held *page, unsigned long address, unsigned long count,
			      bool write)
{
	struct mm_struct *mm = current->mm;
	unsigned long first = address & PAGE_MASK;
	unsigned long end = min(first + RUN, PAGE_ALIGN(address + count));
	unsigned long pages = 0, at;
	struct folio *folio;
	pmd_t table;
	pte_t *pte;

	table = pmdp_get(hosted_pmd_of(mm, first, 0, NULL));
	/* The pages of one large page are few, and each is found alone. */
	if (pmd_none(table) || pmd_leaf(table))
		return 1;
	end = pmd_addr_end(first, end);
	pte = pte_offset_kernel(&table, first);
	for (at = first; at < end; at += PAGE_SIZE, pte++, pages++) {
		pte_t entry = ptep_get(pte);

		if (!(pte_val(entry) & _PAGE_PRESENT) || pte_special(entry) || !pte_young(entry) ||
		    (write && !(pte_write(entry) && pte_dirty(entry))) ||
		    pte_pfn(entry) != virt_to_pfn(page->at) + pages ||
		    !hosted_page_elsewhere(page->at + (at - first)))
			break;
	}
	if (pages < 2)
		return 1;
	if (write && !mm_flags_test(MMF_HAS_PINNED, mm))
		mm_flags_set(MMF_HAS_PINNED, mm);
	for (at = 0; at < pages; at++) {
		folio = virt_to_folio(page->at + at * PAGE_SIZE);
		if (!write) {
			folio_get(folio);
		} else if (folio_has_pincount(folio)) {
			folio_ref_inc(folio);
			atomic_inc(&folio->_pincount);
		} else {
			folio_ref_add(folio, GUP_PIN_COUNTING_BIAS);
		}
	}
	return pages;
}

static void let_run_go(void *first, unsigned long pages, bool write)
{
	unsigned long at;

	for (at = 0; at < pages; at++) {
		struct folio *folio = virt_to_folio(first + at * PAGE_SIZE);

		if (!write) {
			folio_put(folio);
		} else if (folio_has_pincount(folio)) {
			atomic_dec(&folio->_pincount);
			folio_put(folio);
		} else {
			folio_put_refs(folio, GUP_PIN_COUNTING_BIAS);
		}
	}
}

/*
 * The page at `address` is not there, and the kernel writes `count` bytes from there: has it be there
 * as hosted_user_fault() does, and the pages after it too, so that the host hears of all of them at once
 * and the bytes go to them at once. Each would be asked for next. One that cannot be there is asked for
 * again as the bytes come to it.
 */
static int fault_run(unsigned long address, unsigned long count)
{
	unsigned long first = address & PAGE_MASK;
	unsigned long end = min(first + RUN, PAGE_ALIGN(address + count));
	struct hosted_run run = { .mapped.start = ULONG_MAX, .to = ULONG_MAX };
	/* The call that writes may be one that asked for a range itself. */
	struct hosted_run *outer = current->thread.run;
	struct mm_struct *mm = current->mm;
	unsigned long at;
	int error;

	if (!mm)
		return -EFAULT;
	current->thread.run = &run;
	run.wanted = (end - first) >> PAGE_SHIFT;
	error = hosted_user_fault(address, HOSTED_ACCESS_WRITE, false);
	for (at = first + PAGE_SIZE; !error && at < end; at += PAGE_SIZE) {
		struct held page;

		if (hold_page(&page, at, true, false)) {
			let_go(&page);
			continue;
		}
		run.wanted = (end - at) >> PAGE_SHIFT;
		if (hosted_user_fault(at, HOSTED_ACCESS_WRITE, false))
			break;
	}
	current->thread.run = outer;
	hosted_run_end(mm, &run);
	/* All of them new: a program that has much read into its memory walks through it. */
	if (!error && run.came == (end - first) >> PAGE_SHIFT)
		hosted_walk_wrote(mm, first, end);
	return error;
}

/*
 * In the program's compartment: does the bytes from `address` on, and says how many. What is left is done as
 * from outside.
 *
 * A touch of a page that is not there would have the thread leave with the whole call. New pages of the
 * program's own are brought here before that, as many as the bytes are for and no more. They are in the queue
 * of what its process is to change, which it does as the first of them is touched, and the thread goes on in
 * the middle of its copy.
 */
static unsigned long inside_bytes(unsigned long address, void *kernel, unsigned long count, int what)
{
	bool brings = what != FROM_USER && !faulthandler_disabled();
	unsigned long done = 0;

	while (done < count && hosted_is_inside()) {
		unsigned long from = address + done;
		unsigned long now = min(count - done, RUN - from % RUN), did, new;

		new = brings ? hosted_user_new_page(from, now) : 0;
		/* One that cannot be had is asked for again, and the way outside says what became of it. */
		if (new)
			fault_run(new, from + now - new);
		did = hosted_direct_bytes(from, kernel + done, now, what);
		done += did;
		if (did < now)
			break;
	}
	return done;
}

/*
 * Does the bytes from `address` on, `count` at most, where the process has a device's memory
 * (kernel/device.c), which is no page of the kernel's. How many are done, 0 where it has none.
 */
static unsigned long device_bytes(unsigned long address, void *kernel, unsigned long count,
				  int what)
{
	bool write = what != FROM_USER;
	struct mm_struct *mm = current->mm;
	struct vm_area_struct *vma;
	unsigned long now = 0;

	if (!mm || !hosted_host->passes)
		return 0;
	if (!faulthandler_disabled())
		mmap_read_lock(mm);
	else if (irqs_disabled() || !mmap_read_trylock(mm))
		return 0;
	vma = vma_lookup(mm, address);
	if (vma && (vma->vm_flags & (write ? VM_WRITE : VM_READ))) {
		now = min(count, vma->vm_end - address);
		if (what == CLEAR_USER) {
			kernel = page_address(ZERO_PAGE(0));
			now = min(now, PAGE_SIZE);
		}
		if (!hosted_device_bytes(vma, address, kernel, now, write))
			now = 0;
	}
	mmap_read_unlock(mm);
	return now;
}

/*
 * Fills the new page at `kernel` with the program's own one at `address` (hosted_page_filled()). False, with
 * nothing done, where that is not in the program's own memory, or not there.
 */
static bool fills_at_once(unsigned long address, void *kernel)
{
	struct held page;
	bool done;

	if (offset_in_page(address) || !hold_page(&page, address, false, false))
		return false;
	done = page.elsewhere && (hosted_page_filled_here(kernel, address, page.at) ||
				  hosted_page_filled(kernel, page.at));
	let_go(&page);
	return done;
}

/* Returns how many bytes were not done. */
static unsigned long user_bytes(unsigned long address, void *kernel, unsigned long count,
				int what)
{
	bool waits = !faulthandler_disabled();
	/*
	 * A call of the host's for one page takes longer than its bytes. Who only may not wait for a page
	 * (pagefault_disable(), as a write to a file does) asks for a run of those that are there as well,
	 * and who may not be interrupted for a page at a time.
	 */
	bool runs = what != CLEAR_USER && hosted_host->page_owners && (waits || preemptible());
	bool write = what != FROM_USER;
	struct hosted_refusal refusal = {};
	/* The host did not reach this page with others. */
	bool alone = false;
	struct hosted_copy_way way = { .inside = hosted_is_inside() };
	unsigned long direct, asked = count;

	/* A tag in the address (ARM64's top byte) is no part of where the memory is. */
	address = untagged_addr(address);
	if (write)
		current->thread.inputs = false;
	/*
	 * Inside the program's compartment its memory is there. What is not is done as from outside. So is a
	 * whole page that fills a new one of the program's: its process copies that in its own memory
	 * (hosted_page_filled()), and what the kernel copied would have to be moved there afterwards.
	 */
	if (what == FROM_USER && hosted_page_fills(kernel, count)) {
		if (fills_at_once(address, kernel))
			return 0;
		/* The kernel is to write to it after all, if only zeros. */
		hosted_page_here(kernel);
		direct = 0;
	} else {
		direct = inside_bytes(address, kernel, count, what);
	}
	way.direct = direct;
	address += direct;
	kernel += direct;
	count -= direct;
	while (count) {
		unsigned long offset = offset_in_page(address);
		unsigned long now = min(count, PAGE_SIZE - offset);
		struct held page;
		bool done, rest;

		if (!hold_page(&page, address, write, false)) {
			if (!waits && !write && read_unlocked(address, kernel, now)) {
				address += now;
				kernel += now;
				count -= now;
				continue;
			}
			way.error = runs && waits && write && now < count ?
					    fault_run(address, count) :
					    hosted_user_fault(address, write ? HOSTED_ACCESS_WRITE :
									       HOSTED_ACCESS_READ, false);
			if (!way.error)
				continue;
			now = device_bytes(address, kernel, count, what);
			if (!now)
				break;
			address += now;
			kernel += now;
			count -= now;
			continue;
		}
		if (!write && page.elsewhere && read_input(address, kernel, now)) {
			let_go(&page);
			address += now;
			kernel += now;
			count -= now;
			continue;
		}
		if (runs && !alone && page.elsewhere && page.lock && now < count) {
			unsigned long pages = hold_run(&page, address, count, write);

			if (pages > 1) {
				unsigned long wanted = min(count, pages * PAGE_SIZE - offset);
				u64 since = hosted_spent_now();

				let_go(&page);
				now = hosted_host->page_reach(__pa(page.at) + offset, kernel, wanted,
							      write);
				hosted_spent_reached(now, write, since);
				let_run_go(page.at, pages, write);
				/* What it left begins with a page to be looked at by itself. */
				alone = now < wanted;
				address += now;
				kernel += now;
				count -= now;
				continue;
			}
		}
		alone = false;
		if (page.elsewhere)
			done = reached(&page, offset, kernel, now, what);
		else if (what == FROM_USER)
			done = copied(kernel, page.at + offset, now);
		else if (what == TO_USER)
			done = copied(page.at + offset, kernel, now);
		else
			done = copied(page.at + offset, page_address(ZERO_PAGE(0)), now);
		/* A page of a file that programs share is in their memory, and not the kernel's. */
		rest = !page.elsewhere && hosted_data_page(page.at);
		let_go(&page);
		way.elsewhere = page.elsewhere;
		way.refused = page.refused;
		way.lost = page.lost;
		if (rest)
			hosted_page_rest(page.at);
		if (page.refused && no_room(&refusal))
			continue;
		/* It is read from its file again where that may wait, as a page that is not there. */
		if (page.lost && !hosted_user_fault(address, write ? HOSTED_ACCESS_WRITE :
								     HOSTED_ACCESS_READ, false))
			continue;
		if (!done)
			break;
		address += now;
		kernel += now;
		count -= now;
	}
	if (unlikely(count))
		hosted_say_short(address, count, asked, write, &way);
	return count;
}

unsigned long raw_copy_from_user(void *to, const void __user *from, unsigned long count)
{
	return user_bytes((unsigned long)from, to, count, FROM_USER);
}

unsigned long raw_copy_to_user(void __user *to, const void *from, unsigned long count)
{
	return user_bytes((unsigned long)to, (void *)from, count, TO_USER);
}

unsigned long __clear_user(void __user *to, unsigned long count)
{
	return user_bytes((unsigned long)to, NULL, count, CLEAR_USER);
}

/*
 * How many of the `count` bytes from `address` can be a string's of the process: those before its
 * addresses end. 0 when it has none there.
 */
static unsigned long string_room(const char __user *at, unsigned long count)
{
	unsigned long address = untagged_addr((unsigned long)at);

	if (address >= TASK_SIZE_MAX)
		return 0;
	count = min(count, TASK_SIZE_MAX - address);
	return access_ok(at, count) ? count : 0;
}

/*
 * The process's string at `from`, as lib/strncpy_from_user.c copies it. That reads it a word at a time,
 * and each read of a page in the process's own memory is a call of the host's. Here the rest of the page
 * is read at once, and the next page only when the string did not end before it: there may be none.
 * `to` has room for `count` bytes, and what comes after the string in those that were read is not the
 * caller's: it becomes zeros.
 */
long strncpy_from_user(char *to, const char __user *from, long count)
{
	unsigned long room, done = 0;

	might_fault();
	if (should_fail_usercopy())
		return -EFAULT;
	if (unlikely(count <= 0))
		return 0;
	check_object_size(to, count, false);
	room = string_room(from, count);
	while (done < room) {
		unsigned long address = (unsigned long)from + done;
		unsigned long now = min(room - done, PAGE_SIZE - offset_in_page(address));
		unsigned long got = now - user_bytes(address, to + done, now, FROM_USER);
		unsigned long length = strnlen(to + done, got);

		if (length < got) {
			memset(to + done + length, 0, got - length);
			return done + length;
		}
		if (!got)
			return -EFAULT;
		done += got;
	}
	/* As many as were asked for, or all there are before the addresses end. */
	return done == count ? count : -EFAULT;
}
EXPORT_SYMBOL(strncpy_from_user);

/* The length of the process's string at `at` with its end, as lib/strnlen_user.c says it. */
long strnlen_user(const char __user *at, long count)
{
	unsigned long room, done = 0;
	/* Most strings that are measured are a program's arguments, which are short. */
	char bytes[256];

	if (unlikely(count <= 0))
		return 0;
	room = string_room(at, count);
	while (done < room) {
		unsigned long address = (unsigned long)at + done;
		unsigned long now = min3(room - done, PAGE_SIZE - offset_in_page(address),
					 sizeof(bytes));
		unsigned long got = now - user_bytes(address, bytes, now, FROM_USER);
		unsigned long length = strnlen(bytes, got);

		if (length < got)
			return done + length + 1;
		if (!got)
			return 0;
		done += got;
	}
	return done == count ? count + 1 : 0;
}
EXPORT_SYMBOL(strnlen_user);

/*
 * Atomic against the process's own threads too: the kernel and the process reach the same
 * memory, each through its own address for it, and a locked instruction holds for both. A page
 * the host cannot read is -EIO: at -EFAULT the kernel would bring the page and ask again, for
 * ever.
 */
/*
 * Has the waiting guest thread do the operation on a word of its process's own page, in its
 * process's memory: the page stays where it is, the process's alone. False when the page is the
 * kernel's, or the thread did not; the page is then brought, and the kernel does it, unless the
 * host has no memory for that (`refused`) or the bytes went with the process (`lost`). The caller
 * hears of either as of a page that is not there, and has it brought (fixup_user_fault()).
 */
static bool word_there(struct held *page, unsigned long address, unsigned long op, u32 operand,
		       u32 expected, u32 *old)
{
	unsigned long thread = current->thread.guest;
	unsigned long done;

	if (!page->elsewhere)
		return false;
	done = thread ? hosted_host->user_word(thread, address, op, operand, expected) : 0;
	if (!(done >> 32)) {
		if (!hosted_page_bring(page->at))
			page->refused = true;
		else if (hosted_page_lost(page->at))
			page->lost = true;
		else
			page->elsewhere = false;
		return false;
	}
	*old = (u32)done;
	return true;
}

int futex_atomic_cmpxchg_inatomic(u32 *uval, u32 __user *uaddr, u32 oldval, u32 newval)
{
	unsigned long address = untagged_addr((unsigned long)uaddr);
	struct held page;
	int error = 0;
	u32 old = oldval;

	if (!access_ok(uaddr, sizeof(u32)))
		return -EFAULT;
	if (hosted_direct_cmpxchg(address, &old, newval)) {
		*uval = old;
		return 0;
	}
	if (!hold_page(&page, address, true, false))
		return -EFAULT;
	if (word_there(&page, address, HOSTED_WORD_CMPXCHG, newval, oldval, &old)) {
		let_go(&page);
		*uval = old;
		return 0;
	}
	if (page.refused)
		goto refused;
	if (page.lost)
		goto lost;
	if (hosted_try_cmpxchg(page.at + offset_in_page(address), &oldval, newval))
		error = -EIO;
	let_go(&page);
	*uval = oldval;
	return error;
lost:
	let_go(&page);
	return -EFAULT;
refused:
	let_go(&page);
	/* The caller has the page brought in and tries again. */
	no_room(&(struct hosted_refusal){});
	return -EFAULT;
}

/*
 * The kernel could not reach a word of the calling process's where it may not wait, and has its page
 * brought to try again, until it is told that this did not work. The page may be there and its bytes
 * lost, which the kernel's own way does not see. The caller has the lock of the address space. The
 * linker sends every caller here (--wrap in the Makefile).
 */
int __real_fixup_user_fault(struct mm_struct *mm, unsigned long address, unsigned int flags,
			    bool *unlocked);
int __wrap_fixup_user_fault(struct mm_struct *mm, unsigned long address, unsigned int flags,
			    bool *unlocked);

int __wrap_fixup_user_fault(struct mm_struct *mm, unsigned long address, unsigned int flags,
			    bool *unlocked)
{
	int error = __real_fixup_user_fault(mm, address, flags, unlocked);

	if (error || mm != current->mm)
		return error;
	error = hosted_user_page_again(untagged_addr(address));
	if (error >= 0)
		return 0;
	return error == -ENOMEM ? error : -EFAULT;
}

static int futex_result(int op, u32 old, u32 oparg, u32 *new)
{
	switch (op) {
	case FUTEX_OP_SET:
		*new = oparg;
		return 0;
	case FUTEX_OP_ADD:
		*new = old + oparg;
		return 0;
	case FUTEX_OP_OR:
		*new = old | oparg;
		return 0;
	case FUTEX_OP_ANDN:
		*new = old & ~oparg;
		return 0;
	case FUTEX_OP_XOR:
		*new = old ^ oparg;
		return 0;
	}
	return -ENOSYS;
}

/* The operation on a word of the program's, in the program's compartment. False when it was not done. */
static bool word_inside(unsigned long address, int op, u32 oparg, int *oval)
{
	u32 held = 0, expected, new;

	/* The first try is right only for a word of 0, and says what the word holds. */
	do {
		expected = held;
		if (futex_result(op, expected, oparg, &new) ||
		    !hosted_direct_cmpxchg(address, &held, new))
			return false;
	} while (held != expected);
	*oval = held;
	return true;
}

int arch_futex_atomic_op_inuser(int op, u32 oparg, int *oval, u32 __user *uaddr)
{
	unsigned long address = untagged_addr((unsigned long)uaddr);
	u32 held = 0, expected, new;
	struct held page;
	int error;

	if (!access_ok(uaddr, sizeof(u32)))
		return -EFAULT;
	if (word_inside(address, op, oparg, oval))
		return 0;
	if (!hold_page(&page, address, true, false))
		return -EFAULT;
	if (futex_result(op, 0, oparg, &new))
		goto unknown;
	if (word_there(&page, address, op, oparg, 0, &held)) {
		let_go(&page);
		*oval = held;
		return 0;
	}
	if (page.refused)
		goto refused;
	if (page.lost)
		goto lost;
	/* The first try is right only for a word of 0, and says what the word holds. */
	do {
		expected = held;
		error = futex_result(op, expected, oparg, &new);
		if (!error && hosted_try_cmpxchg(page.at + offset_in_page(address), &held, new))
			error = -EIO;
	} while (!error && held != expected);
	let_go(&page);
	*oval = held;
	return error;
lost:
	let_go(&page);
	return -EFAULT;
refused:
	let_go(&page);
	no_room(&(struct hosted_refusal){});
	return -EFAULT;
unknown:
	let_go(&page);
	return -ENOSYS;
}

/*
 * Another process's memory, as a debugger, /proc/<pid>/cmdline and environ, and BPF read and
 * write it. Where a page is that process's own, the host reads or writes the bytes there, and
 * the page stays the process's: the kernel's own way (get_user_pages) would bring it into the
 * kernel's memory for good. Where the page is in the kernel's memory already (a file's, or one that
 * processes share), the kernel copies there, with the page held by the lock of its table as for
 * the process itself: to take hold of it and let go again would cost many times the copy. A
 * device's memory has no page the kernel's way could take, so it is copied as for the process
 * itself. Anything else, such as a page that is not there yet, goes the kernel's way, a page at a
 * time. The linker sends every caller here (--wrap in the Makefile).
 */
int __real_access_remote_vm(struct mm_struct *mm, unsigned long addr, void *buf, int len,
			    unsigned int gup_flags);
int __wrap_access_remote_vm(struct mm_struct *mm, unsigned long addr, void *buf, int len,
			    unsigned int gup_flags);
int __wrap_access_process_vm(struct task_struct *tsk, unsigned long addr, void *buf, int len,
			     unsigned int gup_flags);

/*
 * Whether the process has memory at `address` that it may be read or written in, as the kernel's
 * own way asks: the page tables alone do not say. An address no program can have leads to an entry
 * of them as well, that of another address, and a page that is only to be written can be read. What
 * a debugger may write all the same (FOLL_FORCE) is left to the kernel's way, and so is code, which
 * a processor may have to be told of (hosted_code_copied()).
 */
static bool may_reach(struct mm_struct *mm, unsigned long address, unsigned int gup_flags)
{
	struct vm_area_struct *vma = vma_lookup(mm, address);

	if (!vma || (vma->vm_flags & (VM_IO | VM_PFNMAP)) || vma_is_secretmem(vma) ||
	    ((gup_flags & FOLL_ANON) && !vma_is_anonymous(vma)))
		return false;
	if (gup_flags & FOLL_WRITE)
		return (vma->vm_flags & (VM_WRITE | VM_EXEC)) == VM_WRITE;
	return vma->vm_flags & (gup_flags & FOLL_FORCE ? VM_READ | VM_MAYREAD : VM_READ);
}

/* The bytes done in place in the page at `address`, or 0 when the kernel's way is to do them. */
static int remote_bytes(struct mm_struct *mm, unsigned long address, void *buf, int len,
			unsigned int gup_flags)
{
	int now = min_t(int, len, PAGE_SIZE - offset_in_page(address));
	bool write = gup_flags & FOLL_WRITE;
	struct held page;
	bool done, rest;
	void *at;

	/* A tag in the address (ARM64's top byte) is no part of where the memory is. */
	address = untagged_addr_remote(mm, address);
	if (!may_reach(mm, address, gup_flags))
		return 0;
	if (!hold_page_of(mm, &page, address, write, false, false))
		return 0;
	at = page.at + offset_in_page(address);
	if (page.elsewhere) {
		done = hosted_host->page_reach(__pa(at), buf, now, write);
	} else if (write) {
		done = copied(at, buf, now);
		/* Another program may have the page as code. */
		flush_dcache_page(virt_to_page(at));
	} else {
		done = copied(buf, at, now);
	}
	/* As in user_bytes(). */
	rest = !page.elsewhere && hosted_data_page(page.at);
	let_go(&page);
	if (rest)
		hosted_page_rest(page.at);
	return done ? now : 0;
}

int hosted_remote_bytes(struct mm_struct *mm, unsigned long address, void *buf, int len,
			unsigned int gup_flags)
{
	int done;

	mmap_read_lock(mm);
	done = remote_bytes(mm, address, buf, len, gup_flags);
	mmap_read_unlock(mm);
	return done;
}

/* The same where the process has a device's memory, as a driver's own access to it does. */
static int remote_device_bytes(struct mm_struct *mm, unsigned long address, void *buf, int len,
			       unsigned int gup_flags)
{
	bool write = gup_flags & FOLL_WRITE;
	struct vm_area_struct *vma = vma_lookup(mm, address);
	int now;

	if (!vma || !((vma->vm_flags & (write ? VM_WRITE : VM_READ)) || (gup_flags & FOLL_FORCE)))
		return 0;
	now = min_t(unsigned long, len, vma->vm_end - address);
	return hosted_device_bytes(vma, address, buf, now, write) ? now : 0;
}

int __wrap_access_remote_vm(struct mm_struct *mm, unsigned long addr, void *buf, int len,
			    unsigned int gup_flags)
{
	int done = 0;

	if (!hosted_host->page_owners && !hosted_host->passes)
		return __real_access_remote_vm(mm, addr, buf, len, gup_flags);
	while (done < len) {
		int now = 0;

		if (!mmap_read_lock_killable(mm)) {
			now = remote_bytes(mm, addr + done, buf + done, len - done, gup_flags);
			if (!now)
				now = remote_device_bytes(mm, addr + done, buf + done, len - done,
							  gup_flags);
			mmap_read_unlock(mm);
		}
		if (!now) {
			int page = min_t(int, len - done, PAGE_SIZE - offset_in_page(addr + done));

			now = __real_access_remote_vm(mm, addr + done, buf + done, page, gup_flags);
			if (now <= 0)
				break;
		}
		done += now;
	}
	return done;
}

int __wrap_access_process_vm(struct task_struct *tsk, unsigned long addr, void *buf, int len,
			     unsigned int gup_flags)
{
	struct mm_struct *mm = get_task_mm(tsk);
	int done;

	if (!mm)
		return 0;
	done = __wrap_access_remote_vm(mm, addr, buf, len, gup_flags);
	mmput(mm);
	return done;
}
