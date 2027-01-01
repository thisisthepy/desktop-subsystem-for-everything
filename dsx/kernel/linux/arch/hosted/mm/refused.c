// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What the kernel does when the host has no more memory to give.
 *
 * The kernel's memory is a range of addresses that the host puts memory behind as the kernel
 * allocates it (arch_alloc_page()). Windows promises that memory before it is used, and refuses
 * once its paging file can hold no more: the allocator then has free pages with nothing behind
 * them. A touch of one would end the kernel. So a page that was refused is marked as it is
 * allocated, and never leaves the allocator.
 *
 * Every page leaves it through one of the functions below, each of which the linker sends here
 * (--wrap in the Makefile). It does so only for a call from another file, and functions of
 * page_alloc.c call each other, so each that another file can call is here:
 *
 *   __alloc_frozen_pages, __alloc_pages, __folio_alloc, __get_free_pages, get_zeroed_page,
 *   alloc_pages_exact and alloc_pages_exact_nid, alloc_pages_bulk, alloc_frozen_pages_nolock and
 *   alloc_pages_nolock, alloc_contig_range and alloc_contig_pages.
 *
 * Compaction takes free blocks for itself and makes pages of them (compaction_alloc()), which
 * nobody sees but migrate_pages(), so what it gets a page from is asked there. The rest of what
 * allocates calls these. What the allocator itself does to a page after it was marked does not
 * touch it: clear_page() knows that a page without memory reads as zeros once it has some, and
 * the checks that write to new pages are not in this kernel, or are off (below).
 *
 * An allocation that was refused goes on as one that found no free memory does, in the order
 * Linux has: the kernel frees some of its own, gives the host what is free, and then ends the
 * program that oom_score_adj says is needed least, so the app in front is the last to go. What may
 * fail then fails. What may not (__GFP_NOFAIL, and small allocations, as in Linux) waits for the
 * host to have memory, and tries again. When there is no program left to end, the kernel stops and
 * says so, and the host knows that it was refused memory.
 *
 * Nothing here looks again on a timer, and nothing waits for another program of the host to let go
 * of memory: when this kernel has nothing on its way to the host, it ends a program at once. So a
 * wait is always for something of the kernel's own, and that says when it is done: a round of
 * reports (mm/report.c), the host process of a program (HOSTED_IRQ_ROOM), or the kernel's own reaper,
 * which takes the memory of a program that does not end. Each wait has a deadline all the same, as
 * who waits may hold the lock that the other needs. A deadline that passes is not a look at the same
 * thing again: who waited goes on to the next step (hosted_refusal_step()).
 *
 * Windows says nothing that would fit a wait for its other programs. Its memory resource
 * notifications are about physical memory, of which there may be plenty as it refuses to promise
 * more. Its events for what it promised (\KernelObjects\LowCommitCondition, HighCommitCondition,
 * MaximumCommitCondition) tell of levels: none is set as a full paging file gets some room, only
 * once little of it is in use. The other hosts refuse nothing, so no wait for a program happens
 * there.
 */

#include <linux/bug.h>
#include <linux/gfp.h>
#include <linux/init.h>
#include <linux/irq_work.h>
#include <linux/jiffies.h>
#include <linux/migrate.h>
#include <linux/mm.h>
#include <linux/oom.h>
#include <linux/psi.h>
#include <linux/rcupdate.h>
#include <linux/sched.h>
#include <linux/sched/mm.h>
#include <linux/sched/signal.h>
#include <linux/sizes.h>
#include <linux/swap.h>
/* It includes nothing of what it needs. */
#include <linux/compaction.h>
#include <linux/wait.h>
#include <linux/workqueue.h>
#include <trace/events/oom.h>

#include <asm/host.h>
#include <asm/own.h>
#include <asm/records.h>
#include <asm/refused.h>
#include <asm/report.h>

#include "../../../mm/internal.h"

/* These write to a page as it is allocated, whether it has memory or not. */
#if defined(CONFIG_KASAN) || defined(CONFIG_KMSAN)
#error "these touch a page that the host refused as it is allocated"
#endif

/*
 * CONFIG_DEBUG_PAGEALLOC brings page poisoning, which reads a page as it is allocated. It is off
 * unless the command line turns it on, for somebody who looks for a fault in the kernel.
 */
static int __init hosted_refused_init(void)
{
	if (page_poisoning_enabled())
		pr_warn("hosted: pages are poisoned, so the kernel stops when the host refuses it memory\n");
	return 0;
}
early_initcall(hosted_refused_init);

/* As often as Linux lets reclaim say that it got somewhere before it ends a program. */
#define MOST_TRIES	16

/*
 * How long a round of reports, and a program that was told to end, may take at most. The kernel's
 * reaper waits two seconds for a program, tries for one more to take its memory, and gives up on it
 * then (oom_reap_task()): after that end_one() ends another one.
 */
#define ROUND_ENDS	HZ
#define PROGRAM_ENDS	(4 * HZ)

/* How often the host may have had memory again, which wakes who waits for it. */
static atomic_t came = ATOMIC_INIT(0);
static DECLARE_WAIT_QUEUE_HEAD(room_wait);

#ifdef CONFIG_HOSTED_TEST_MEMORY
static enum hosted_test_refuse test_refuse;
static atomic_t test_killed = ATOMIC_INIT(0);
static atomic_t test_overdue = ATOMIC_INIT(0);
static struct task_struct *test_task;
static pid_t test_last;

void hosted_test_refuse(enum hosted_test_refuse how)
{
	if (how != HOSTED_TEST_GIVES)
		test_task = current;
	WRITE_ONCE(test_refuse, how);
	if (how == HOSTED_TEST_GIVES)
		hosted_room_came();
}

int hosted_test_killed(pid_t *last)
{
	*last = READ_ONCE(test_last);
	return atomic_read(&test_killed);
}

int hosted_test_overdue(void)
{
	return atomic_read(&test_overdue);
}

bool hosted_test_refuses(void)
{
	return READ_ONCE(test_refuse) != HOSTED_TEST_GIVES && in_task() && current == test_task;
}

static void test_kill(pid_t pid)
{
	WRITE_ONCE(test_last, pid);
	atomic_inc(&test_killed);
	if (READ_ONCE(test_refuse) == HOSTED_TEST_UNTIL_KILLED)
		hosted_test_refuse(HOSTED_TEST_GIVES);
	else if (READ_ONCE(test_refuse) == HOSTED_TEST_UNTIL_SECOND)
		WRITE_ONCE(test_refuse, HOSTED_TEST_UNTIL_KILLED);
}

static void test_late(void)
{
	atomic_inc(&test_overdue);
}
#else
static inline void test_kill(pid_t pid)
{
}

static inline void test_late(void)
{
}
#endif

bool hosted_commit(unsigned long at, unsigned long length)
{
	return !hosted_test_refuses() && hosted_host->memory_commit(at, length);
}

bool hosted_commit_records(unsigned long address, unsigned long length)
{
	return !hosted_test_refuses() && hosted_host->kernel_commit(address, length);
}

unsigned long hosted_room(unsigned long length)
{
	bool ending = hosted_spaces_ending();
	unsigned long room;

	if (hosted_test_refuses())
		return HOSTED_ROOM_NONE;
	room = hosted_host->memory_room(length);
	/* The host cannot know of a process that it was not asked to end yet. */
	return room == HOSTED_ROOM_NONE && ending ? HOSTED_ROOM_COMING : room;
}

void hosted_room_came(void)
{
	atomic_inc(&came);
	/* Who waits is on the queue before it looks at `came` again. */
	smp_mb__after_atomic();
	if (waitqueue_active(&room_wait))
		wake_up_all(&room_wait);
}

/* The reaper took the memory of a program that did not end by itself: the allocator has it. */
static void reaped(void *data, int pid)
{
	hosted_room_came();
}

static int __init hosted_reaped_init(void)
{
	/* Without it, who waits for such a program has its deadline. */
	return register_trace_finish_task_reaping(reaped, NULL);
}
early_initcall(hosted_reaped_init);

/*
 * Waits until what is on its way is there, or came to nothing: something of either kind happened
 * since `seen`. False when that took longer than `most`.
 */
static bool wait_for_room(int seen, long most)
{
	if (wait_event_timeout(room_wait, atomic_read(&came) != seen, most))
		return true;
	test_late();
	return false;
}

/* Has the kernel free some of what it can do without, as an allocation that finds no memory does. */
static bool reclaim(gfp_t gfp, unsigned int order)
{
	unsigned long stalled, freed;
	unsigned int noreclaim;

	psi_memstall_enter(&stalled);
	noreclaim = memalloc_noreclaim_save();
	freed = try_to_free_pages(node_zonelist(numa_node_id(), gfp), order, gfp, NULL);
	memalloc_noreclaim_restore(noreclaim);
	psi_memstall_leave(&stalled);
	return freed;
}

/*
 * Tells the host which program was ended, as it ends: `chosen` is only compared, as the task may
 * be gone by now.
 */
static void say_ended(const struct task_struct *chosen)
{
	char name[TASK_COMM_LEN] = "";
	struct task_struct *task;
	pid_t pid = 0;
	int adj = 0;

	rcu_read_lock();
	for_each_process(task) {
		if (task == chosen) {
			get_task_comm(name, task);
			pid = task_tgid_nr(task);
			adj = task->signal->oom_score_adj;
			break;
		}
	}
	rcu_read_unlock();
	hosted_host->memory_ended(pid, adj, name, strlen(name));
	test_kill(pid);
}

/*
 * Ends the program that is needed least, unless one is ending already. When there is none, this
 * stops the kernel: "System is deadlocked on memory". False when no program is ending now, as there
 * was free memory after all, or as the caller itself is what ends: there is nothing to wait for.
 */
static bool end_one(bool nofail)
{
	/*
	 * What the caller holds (__GFP_FS) does not matter: it was refused memory that reclaim can
	 * not give, and the program that ends needs no more than it has (oom_reap_task()).
	 */
	struct oom_control oc = {
		.zonelist = node_zonelist(first_memory_node, GFP_KERNEL),
		.gfp_mask = GFP_KERNEL,
	};
	bool ending;

	/* Somebody else does it, whom this waits for with the program. */
	if (!mutex_trylock(&oom_lock))
		return true;
	if (out_of_memory(&oc) && oc.chosen && oc.chosen != (void *)-1UL)
		say_ended(oc.chosen);
	/*
	 * A caller that ends may not fail with __GFP_NOFAIL. The reaper takes its memory, and another
	 * program ends after that.
	 */
	ending = oc.chosen || (nofail && tsk_is_oom_victim(current));
	mutex_unlock(&oom_lock);
	/* Who found the lock taken waits for a program. */
	if (!ending)
		hosted_room_came();
	return ending;
}

bool hosted_refusal_step(gfp_t gfp, unsigned int order, struct hosted_refusal *refusal)
{
	unsigned long length = max_t(unsigned long, PAGE_SIZE << order, SZ_64K);
	bool nofail = gfp & __GFP_NOFAIL;
	int seen = atomic_read(&came);
	unsigned long room;
	bool once;

	gfp = current_gfp_context(gfp & gfp_allowed_mask);
	if (!gfpflags_allow_blocking(gfp)) {
		hosted_refused_ask(false);
		return false;
	}
	/* The program that ends for this, and what frees memory for it, do without. */
	if (!nofail && (tsk_is_oom_victim(current) || current->flags & PF_MEMALLOC))
		return false;
	once = !nofail && (gfp & (__GFP_NORETRY | __GFP_RETRY_MAYFAIL) ||
			   order > PAGE_ALLOC_COSTLY_ORDER);
	if (refusal->steps++ && once)
		return false;

	/* Memory that nobody used is the allocator's again if the host has what its records need. */
	if (hosted_records_again())
		return true;
	if (!(current->flags & PF_MEMALLOC) && refusal->reclaimed < MOST_TRIES) {
		refusal->reclaimed++;
		if (reclaim(gfp, order))
			return true;
	}
	/* What is free goes to the host now, not once enough has gathered. */
	if (refusal->reported < MOST_TRIES && hosted_report_now()) {
		refusal->reported++;
		if (wait_for_room(seen, ROUND_ENDS))
			return true;
		/* It may need what the caller holds. */
		refusal->reported = MOST_TRIES;
	}
	if (once)
		return true;
	hosted_spaces_end();
	room = hosted_room(length);
	if (room != HOSTED_ROOM_NONE && refusal->waited < MOST_TRIES) {
		refusal->waited++;
		if (room == HOSTED_ROOM_COMING && !wait_for_room(seen, PROGRAM_ENDS))
			refusal->waited = MOST_TRIES;
		return true;
	}
	refusal->waited = 0;
	if (end_one(nofail))
		wait_for_room(seen, PROGRAM_ENDS);
	return true;
}

static bool must_make_room;

static void make_room(struct work_struct *work)
{
	gfp_t gfp = xchg(&must_make_room, false) ? GFP_KERNEL : GFP_KERNEL | __GFP_NORETRY;
	struct hosted_refusal refusal = {};

	while (hosted_room(SZ_64K) != HOSTED_ROOM_THERE)
		if (!hosted_refusal_step(gfp, 0, &refusal))
			return;
	hosted_records_again();
}

static DECLARE_WORK(room_work, make_room);

static void ask_for_room(struct irq_work *work)
{
	queue_work(system_unbound_wq, &room_work);
}

/* A work item cannot be queued from everywhere a page is allocated: with a lock of its own. */
static DEFINE_IRQ_WORK(room_ask, ask_for_room);

void hosted_refused_ask(bool must)
{
	if (system_state != SYSTEM_RUNNING)
		return;
	if (must)
		WRITE_ONCE(must_make_room, true);
	irq_work_queue(&room_ask);
}

/* -------- the ways out of the allocator -------- */

static bool refused(const struct page *page)
{
	return unlikely(page_private(page) == HOSTED_REFUSED);
}

static void page_back(struct page *page, unsigned int order)
{
	set_page_private(page, 0);
	free_frozen_pages(page, order);
}

struct page *__real___alloc_frozen_pages_noprof(gfp_t gfp, unsigned int order, int nid,
						nodemask_t *nodemask);
struct page *__wrap___alloc_frozen_pages_noprof(gfp_t gfp, unsigned int order, int nid,
						nodemask_t *nodemask);

/* Another page for `page`, which was refused, or NULL when the allocation is to fail. */
static noinline struct page *another(struct page *page, gfp_t gfp, unsigned int order, int nid,
				     nodemask_t *nodemask)
{
	struct hosted_refusal refusal = {};
	struct page *next;

	while (hosted_refusal_step(gfp, order, &refusal)) {
		/* Kept until then, so that a page with memory comes first if there is one. */
		next = __real___alloc_frozen_pages_noprof(gfp, order, nid, nodemask);
		page_back(page, order);
		if (!next || !refused(next))
			return next;
		page = next;
	}
	page_back(page, order);
	if (!(gfp & __GFP_NOWARN))
		pr_warn_ratelimited("hosted: the host has no memory for 2^%u pages for %s (%pGg)\n",
				    order, current->comm, &gfp);
	return NULL;
}

struct page *__wrap___alloc_frozen_pages_noprof(gfp_t gfp, unsigned int order, int nid,
						nodemask_t *nodemask)
{
	struct page *page = __real___alloc_frozen_pages_noprof(gfp, order, nid, nodemask);

	if (page && refused(page))
		page = another(page, gfp, order, nid, nodemask);
	return page;
}

struct page *__wrap___alloc_pages_noprof(gfp_t gfp, unsigned int order, int nid,
					 nodemask_t *nodemask);
struct page *__wrap___alloc_pages_noprof(gfp_t gfp, unsigned int order, int nid,
					 nodemask_t *nodemask)
{
	struct page *page = __wrap___alloc_frozen_pages_noprof(gfp, order, nid, nodemask);

	if (page)
		set_page_refcounted(page);
	return page;
}

struct folio *__wrap___folio_alloc_noprof(gfp_t gfp, unsigned int order, int nid,
					  nodemask_t *nodemask);
struct folio *__wrap___folio_alloc_noprof(gfp_t gfp, unsigned int order, int nid,
					  nodemask_t *nodemask)
{
	bool fills = !order && (gfp & __GFP_MOVABLE) && current->thread.fills_pages && in_task();
	struct page *page;

	if (!fills)
		return page_rmappable_folio(__wrap___alloc_pages_noprof(gfp | __GFP_COMP, order, nid,
									nodemask));
	/* It is filled in the process's memory (UFFDIO_COPY), so the kernel's is not made ready for it. */
	current->thread.leaves_page = true;
	page = hosted_page_of_room();
	if (!page)
		page = __wrap___alloc_pages_noprof(gfp | __GFP_COMP, order, nid, nodemask);
	current->thread.leaves_page = false;
	if (page)
		hosted_page_to_fill(page_address(page));
	return page_rmappable_folio(page);
}

unsigned long __wrap_get_free_pages_noprof(gfp_t gfp, unsigned int order);
unsigned long __wrap_get_free_pages_noprof(gfp_t gfp, unsigned int order)
{
	struct page *page = __wrap___alloc_pages_noprof(gfp & ~__GFP_HIGHMEM, order,
							numa_node_id(), NULL);

	return page ? (unsigned long)page_address(page) : 0;
}

unsigned long __wrap_get_zeroed_page_noprof(gfp_t gfp);
unsigned long __wrap_get_zeroed_page_noprof(gfp_t gfp)
{
	return __wrap_get_free_pages_noprof(gfp | __GFP_ZERO, 0);
}

void *__real_alloc_pages_exact_noprof(size_t size, gfp_t gfp);
void *__wrap_alloc_pages_exact_noprof(size_t size, gfp_t gfp);
void *__wrap_alloc_pages_exact_noprof(size_t size, gfp_t gfp)
{
	struct hosted_refusal refusal = {};
	void *pages;
	bool more;

	do {
		pages = __real_alloc_pages_exact_noprof(size, gfp);
		if (!pages || !refused(virt_to_page(pages)))
			return pages;
		more = hosted_refusal_step(gfp, get_order(size), &refusal);
		set_page_private(virt_to_page(pages), 0);
		free_pages_exact(pages, size);
	} while (more);
	return NULL;
}

/* The kernel has one node. */
void *__wrap_alloc_pages_exact_nid_noprof(int nid, size_t size, gfp_t gfp);
void *__wrap_alloc_pages_exact_nid_noprof(int nid, size_t size, gfp_t gfp)
{
	return __wrap_alloc_pages_exact_noprof(size, gfp);
}

/*
 * The caller hears how many entries from the first on have a page, and may write over those after.
 * So where a refused page has no other, the pages after it go back as well, but for an array that
 * had pages past its first empty entry: its caller looks at every entry.
 */
unsigned long __real_alloc_pages_bulk_noprof(gfp_t gfp, int nid, nodemask_t *nodemask, int count,
					     struct page **pages);
unsigned long __wrap_alloc_pages_bulk_noprof(gfp_t gfp, int nid, nodemask_t *nodemask, int count,
					     struct page **pages);
unsigned long __wrap_alloc_pages_bulk_noprof(gfp_t gfp, int nid, nodemask_t *nodemask, int count,
					     struct page **pages)
{
	unsigned long had = 0, at, got;
	bool mixed = false;

	/* A host that has all memory there refuses none. */
	if (!hosted_host->memory_ready || count <= 0)
		return __real_alloc_pages_bulk_noprof(gfp, nid, nodemask, count, pages);
	while (had < count && pages[had])
		had++;
	for (at = had; at < count && !mixed; at++)
		mixed = pages[at];
	got = __real_alloc_pages_bulk_noprof(gfp, nid, nodemask, count, pages);
	for (at = had; at < got; at++) {
		struct page *page = pages[at];

		if (!refused(page))
			continue;
		/* As one page that nobody has a hold of. */
		set_page_count(page, 0);
		page = another(page, gfp, 0, nid, nodemask);
		pages[at] = page;
		if (page) {
			set_page_refcounted(page);
			continue;
		}
		if (mixed)
			break;
		for (count = at + 1; count < got; count++) {
			set_page_private(pages[count], 0);
			__free_page(pages[count]);
			pages[count] = NULL;
		}
		return at;
	}
	if (at == got)
		return got;
	/* The rest of the refused go, and what the caller had stays where it is. */
	for (count = at + 1; count < got; count++) {
		if (pages[count] && refused(pages[count])) {
			set_page_private(pages[count], 0);
			__free_page(pages[count]);
			pages[count] = NULL;
		}
	}
	return at;
}

/* These may be called from anywhere, and fail at once. */
struct page *__real_alloc_frozen_pages_nolock_noprof(gfp_t gfp, int nid, unsigned int order);
struct page *__wrap_alloc_frozen_pages_nolock_noprof(gfp_t gfp, int nid, unsigned int order);
struct page *__wrap_alloc_frozen_pages_nolock_noprof(gfp_t gfp, int nid, unsigned int order)
{
	struct page *page = __real_alloc_frozen_pages_nolock_noprof(gfp, nid, order);

	if (!page || !refused(page))
		return page;
	set_page_private(page, 0);
	set_page_refcounted(page);
	free_pages_nolock(page, order);
	return NULL;
}

struct page *__wrap_alloc_pages_nolock_noprof(gfp_t gfp, int nid, unsigned int order);
struct page *__wrap_alloc_pages_nolock_noprof(gfp_t gfp, int nid, unsigned int order)
{
	struct page *page = __wrap_alloc_frozen_pages_nolock_noprof(gfp, nid, order);

	if (page)
		set_page_refcounted(page);
	return page;
}

#ifdef CONFIG_CONTIG_ALLOC
/* A range that the caller names, so there is no other: it is there, or this fails. */
static bool range_refused(unsigned long pfn, unsigned long count)
{
	unsigned long at;
	bool any = false;

	for (at = 0; at < count; at++) {
		if (refused(pfn_to_page(pfn + at))) {
			set_page_private(pfn_to_page(pfn + at), 0);
			any = true;
		}
	}
	return any;
}

int __real_alloc_contig_range_noprof(unsigned long start, unsigned long end, acr_flags_t flags,
				     gfp_t gfp);
int __wrap_alloc_contig_range_noprof(unsigned long start, unsigned long end, acr_flags_t flags,
				     gfp_t gfp);
int __wrap_alloc_contig_range_noprof(unsigned long start, unsigned long end, acr_flags_t flags,
				     gfp_t gfp)
{
	int error = __real_alloc_contig_range_noprof(start, end, flags, gfp);

	if (error || !range_refused(start, end - start))
		return error;
	free_contig_range(start, end - start);
	return -ENOMEM;
}

struct page *__real_alloc_contig_pages_noprof(unsigned long count, gfp_t gfp, int nid,
					      nodemask_t *nodemask);
struct page *__wrap_alloc_contig_pages_noprof(unsigned long count, gfp_t gfp, int nid,
					      nodemask_t *nodemask);
struct page *__wrap_alloc_contig_pages_noprof(unsigned long count, gfp_t gfp, int nid,
					      nodemask_t *nodemask)
{
	struct page *pages = __real_alloc_contig_pages_noprof(count, gfp, nid, nodemask);

	if (!pages || !range_refused(page_to_pfn(pages), count))
		return pages;
	free_contig_range(page_to_pfn(pages), count);
	return NULL;
}
#endif

#ifdef CONFIG_MIGRATION
/* Where migrate_pages() has pages from and puts back those it did not use. */
struct moving {
	new_folio_t *get;
	free_folio_t *put;
	unsigned long private;
};

static struct folio *get_with_memory(struct folio *from, unsigned long private)
{
	struct moving *moving = (struct moving *)private;
	struct folio *folio = moving->get(from, moving->private);

	if (!folio || !refused(&folio->page))
		return folio;
	set_page_private(&folio->page, 0);
	if (moving->put)
		moving->put(folio, moving->private);
	else
		folio_put(folio);
	return NULL;
}

static void put_back(struct folio *folio, unsigned long private)
{
	struct moving *moving = (struct moving *)private;

	moving->put(folio, moving->private);
}

int __real_migrate_pages(struct list_head *from, new_folio_t get, free_folio_t put,
			 unsigned long private, enum migrate_mode mode, int reason,
			 unsigned int *moved);
int __wrap_migrate_pages(struct list_head *from, new_folio_t get, free_folio_t put,
			 unsigned long private, enum migrate_mode mode, int reason,
			 unsigned int *moved);
int __wrap_migrate_pages(struct list_head *from, new_folio_t get, free_folio_t put,
			 unsigned long private, enum migrate_mode mode, int reason,
			 unsigned int *moved)
{
	struct moving moving = { .get = get, .put = put, .private = private };

	/* Everybody else has pages from the functions above. */
	if (reason != MR_COMPACTION)
		return __real_migrate_pages(from, get, put, private, mode, reason, moved);
	return __real_migrate_pages(from, get_with_memory, put ? put_back : NULL,
				    (unsigned long)&moving, mode, reason, moved);
}
#endif
