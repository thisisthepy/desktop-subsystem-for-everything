// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Which pages are used, kept apart from the allocator's own records (CONFIG_HOSTED_TEST_PAGES_USED).
 *
 * A bit for each page of the kernel's memory says that it was allocated and not freed since. The kernel panics
 * where a page is allocated that is used, and where the host is about to be given the memory of one: the records
 * said that it was free, and they were wrong. With the bit is who allocated or freed the page last, and from
 * where. Pages that the kernel took before there was an allocator have no bit, and none of them comes here but
 * as it is freed.
 *
 * Where a list is wrong whose entries are in the records of pages, all of that is said of the pages at the wrong
 * place, with where the kernel was, before it ends.
 *
 * The lists of free pages may be changed by who has the lock of their zone alone. Each change of them is noted, the
 * last CHANGES of all processors in their order, so that a wrong place can be told with what came to it. The kernel
 * ends where one is changed by who does not have the lock, and where what was written to a list is not there any more
 * as the lock is let go of.
 */

#include <linux/bitops.h>
#include <linux/init.h>
#include <linux/list.h>
#include <linux/memblock.h>
#include <linux/mm.h>
#include <linux/numa.h>
#include <linux/panic.h>
#include <linux/percpu.h>
#include <linux/sched.h>
#include <linux/sched/clock.h>
#include <linux/sched/debug.h>
#include <linux/stacktrace.h>

#include <asm/host.h>
#include <asm/inside.h>
#include <asm/records.h>
#include <asm/refused.h>
#include <asm/sections.h>

static unsigned long *used __ro_after_init;
/* Who allocated or freed each page last. Only what is touched takes memory. */
struct last {
	/* The task, or 0 for none. */
	int task;
	/* The places it was in, innermost first, from the beginning of the kernel. */
	u32 from[7];
};
static struct last *who __ro_after_init;

/* A change of a list of free pages, before it was made. */
struct change {
	u64 when;
	struct list_head *entry, *prev, *next;
	/* What the word of the zone's lock had, and from where the change was made. */
	u32 lock, from;
	int task;
	u16 cpu;
	/* Whether it is put there, and whether the code ran in a program's compartment. */
	bool adds, inside;
};
#define CHANGES	(1UL << 17)
static struct change *changes __ro_after_init;
static atomic_long_t changed;

/* What a processor wrote to such lists since it took the lock: where, and what is to be there. */
#define WRITES	64
struct writes {
	unsigned int count;
	struct { struct list_head **where, *what; } of[WRITES];
};
static DEFINE_PER_CPU(struct writes, writes);
/* Only the first is told, and to tell it takes locks itself. */
static bool ends;
static unsigned long pages __ro_after_init;

void __init hosted_used_start(unsigned long count)
{
	unsigned long bits = PAGE_ALIGN(BITS_TO_LONGS(count) * sizeof(long));
	unsigned long ones = PAGE_ALIGN(count * sizeof(*who));
	unsigned long all = bits + ones + PAGE_ALIGN(CHANGES * sizeof(*changes));

	/*
	 * Far from what the host made ready for the start. Nobody had this memory before, so it is zeros, and
	 * clearing it would only have it take memory now.
	 */
	used = memblock_alloc_try_nid_raw(all, PAGE_SIZE, hosted_host->memory_size / 2,
					  MEMBLOCK_ALLOC_ACCESSIBLE, NUMA_NO_NODE);
	if (!used || !hosted_commit(__pa(used), all))
		return;
	who = (void *)used + bits;
	changes = (void *)who + ones;
	pages = count;
}

/* What the first places are of: the walk, this file and the allocator's hook. */
#define OWN_PLACES	3

struct places {
	unsigned int seen;
	struct last last;
};

static bool keep_place(void *of, unsigned long address)
{
	struct places *it = of;
	unsigned int at = it->seen++;

	if (at < OWN_PLACES)
		return true;
	if (at - OWN_PLACES == ARRAY_SIZE(it->last.from))
		return false;
	it->last.from[at - OWN_PLACES] = address - (unsigned long)_text;
	return true;
}

/* All that is known of the page at `pfn`. */
static void tell(const char *which, unsigned long pfn)
{
	const struct page *page = pfn_to_page(pfn);
	unsigned int at;

	pr_emerg("hosted: %s is page %#lx, which is %s: type %#x, order or private %#lx, %d users, flags %#lx, between %px and %px\n",
		 which, pfn, test_bit(pfn, used) ? "allocated" : "free", READ_ONCE(page->page_type),
		 page_private(page), page_ref_count(page), page->flags.f, page->lru.prev, page->lru.next);
	pr_emerg("hosted:   task %d did that, from", who[pfn].task);
	for (at = 0; at < ARRAY_SIZE(who[pfn].from) && who[pfn].from[at]; at++)
		pr_cont(" vmlinux+%#x", who[pfn].from[at]);
	pr_cont("\n");
}

void hosted_used(struct page *page, unsigned int order, bool is)
{
	unsigned long pfn = page_to_pfn(page), end = min(pfn + (1UL << order), pages), at;
	struct places now = { .last.task = task_pid_nr(current) };

	if (pfn < end)
		arch_stack_walk(keep_place, &now, current, NULL);
	for (at = pfn; at < end; at++) {
		if (!is) {
			clear_bit(at, used);
		} else if (test_and_set_bit(at, used)) {
			tell("what is allocated once more", at);
			show_stack(NULL, NULL, KERN_EMERG);
			panic("hosted: page %#lx is allocated by %s[%d] with 2^%u from %#lx, and task %d has it since\n",
			      at, current->comm, task_pid_nr(current), order, pfn, who[at].task);
		}
		who[at] = now.last;
	}
}

void hosted_used_goes(unsigned long pfn, unsigned int order, const char *whose)
{
	unsigned long end = min(pfn + (1UL << order), pages), at;

	for (at = pfn; at < end; at++) {
		if (!test_bit(at, used))
			continue;
		tell("what goes back", at);
		show_stack(NULL, NULL, KERN_EMERG);
		panic("hosted: %s gives back page %#lx in 2^%u free ones from %#lx, and task %d uses it\n",
		      whose, at, order, pfn, who[at].task);
	}
}

/* Whether `entry` is in the record of a page, whose number is in `pfn` then. */
static bool in_record(const struct list_head *entry, unsigned long *pfn)
{
	unsigned long at = (unsigned long)entry - (unsigned long)vmemmap;

	*pfn = at / sizeof(struct page);
	return *pfn < pages && at % sizeof(struct page) == offsetof(struct page, lru);
}

static void tell_entry(const char *which, const struct list_head *entry)
{
	unsigned long pfn;

	if (in_record(entry, &pfn))
		tell(which, pfn);
	else
		pr_emerg("hosted: %s is at %px, in no record of a page\n", which, entry);
}

/* The order of the list of free pages whose head `entry` is, or -1. All pages are in one zone. */
static int free_list_of(const struct zone *zone, const struct list_head *entry)
{
	unsigned long at = (unsigned long)entry - (unsigned long)&zone->free_area[0].free_list[0];

	if (at >= NR_PAGE_ORDERS * sizeof(zone->free_area[0]) ||
	    at % sizeof(zone->free_area[0]) >= sizeof(zone->free_area[0].free_list))
		return -1;
	return at / sizeof(zone->free_area[0]);
}

/* The word of the zone's lock, and whether this processor has the lock. */
static u32 lock_word(struct zone *zone, bool *mine)
{
#ifdef CONFIG_HOSTED_LOCK_WAIT
	u32 word = hosted_lock_seen(hosted_lock_word(&zone->lock.rlock.raw_lock));

	*mine = (word & HOSTED_LOCK_OWNER) == hosted_lock_me;
	return word;
#else
	*mine = spin_is_locked(&zone->lock);
	return *mine;
#endif
}

/* Tells of the last changes that had to do with one of the `count` entries at `of`, the first one first. */
static void tell_changes(struct list_head *const *of, unsigned int count)
{
	static unsigned long found[48];
	unsigned long last = atomic_long_read(&changed), at;
	unsigned int n = 0, i;
	u64 now = local_clock();

	for (at = last; at && last - at < CHANGES && n < ARRAY_SIZE(found); at--) {
		const struct change *it = &changes[(at - 1) % CHANGES];

		for (i = 0; i < count; i++)
			if (of[i] && (it->entry == of[i] || it->prev == of[i] || it->next == of[i]))
				break;
		if (i < count)
			found[n++] = at - 1;
	}
	pr_emerg("hosted: %lu changes of the lists of free pages, the last of them to do with this place:\n", last);
	while (n--) {
		const struct change *it = &changes[found[n] % CHANGES];

		pr_emerg("hosted:   %lu, %llu ns ago: %s %px between %px and %px, task %d, processor %u%s, lock %#x, vmlinux+%#x\n",
			 found[n], now - it->when, it->adds ? "puts" : "takes", it->entry, it->prev, it->next,
			 it->task, it->cpu, it->inside ? " in its compartment" : "", it->lock, it->from);
	}
}

/* How long the list at `head` is each way, beside what the allocator counts. */
static void tell_length(struct zone *zone, struct list_head *head)
{
	int order = free_list_of(zone, head);
	unsigned long forward = 0, back = 0, most = 1UL << 20, pfn;
	struct list_head *at;

	if (order < 0)
		return;
	for (at = READ_ONCE(head->next); at != head && in_record(at, &pfn) && forward < most; at = READ_ONCE(at->next))
		forward++;
	if (at != head)
		pr_emerg("hosted: from the first on the list ends at %px\n", at);
	for (at = READ_ONCE(head->prev); at != head && in_record(at, &pfn) && back < most; at = READ_ONCE(at->prev))
		back++;
	if (at != head)
		pr_emerg("hosted: from the last on the list ends at %px\n", at);
	pr_emerg("hosted: the list at %px, between %px and %px, has %lu entries from the first on and %lu from the last on; its order has %lu in all\n",
		 head, head->prev, head->next, forward, back, zone->free_area[order].nr_free);
}

/* All memory is of this zone (setup_arch()). Locks are let go of before there is a record of a page that says so. */
static __always_inline struct zone *only_zone(void)
{
	return &NODE_DATA(0)->node_zones[ZONE_NORMAL];
}

/* Tells of a place of the lists of free pages: the entries at `of`, their lists, and what came to them. */
static void tell_changed_place(struct list_head *const *of, unsigned int count)
{
	struct zone *zone = only_zone();
	unsigned int i;
	bool mine;

	pr_emerg("hosted: this is processor %d, and the zone's lock has %#x\n", raw_smp_processor_id(),
		 lock_word(zone, &mine));
	for (i = 0; i < count; i++)
		if (of[i])
			tell_length(zone, of[i]);
	tell_changes(of, count);
}

/* This processor writes `what` to `where`, over what it wrote there before. */
static void writes_there(struct writes *mine, struct list_head **where, struct list_head *what)
{
	unsigned int i;

	for (i = 0; i < mine->count; i++)
		if (mine->of[i].where == where)
			break;
	if (i == mine->count) {
		if (i == WRITES) {
			/* What was written first is looked at no more. */
			memmove(mine->of, mine->of + 1, sizeof(mine->of) - sizeof(mine->of[0]));
			i--;
		} else {
			mine->count++;
		}
	}
	mine->of[i].where = where;
	mine->of[i].what = what;
}

/* What was written to `where` is another's to change from now on. */
static void writes_no_more(struct writes *mine, struct list_head **where)
{
	unsigned int i;

	for (i = 0; i < mine->count; i++) {
		if (mine->of[i].where == where) {
			mine->of[i] = mine->of[--mine->count];
			return;
		}
	}
}

/* `entry` is about to be put between `prev` and `next`, or taken from there. */
static void note(struct list_head *entry, struct list_head *prev, struct list_head *next, bool adds,
		 unsigned long from)
{
	struct zone *zone = only_zone();
	struct writes *mine;
	struct change *it;
	unsigned long pfn;
	bool has_it;
	u32 lock;

	if (free_list_of(zone, entry) < 0 && free_list_of(zone, prev) < 0 && free_list_of(zone, next) < 0 &&
	    !(in_record(entry, &pfn) && PageBuddy(pfn_to_page(pfn))))
		return;
	lock = lock_word(zone, &has_it);
	it = &changes[(atomic_long_inc_return(&changed) - 1) % CHANGES];
	*it = (struct change){
		.when = local_clock(), .entry = entry, .prev = prev, .next = next, .lock = lock,
		.from = from - (unsigned long)_text, .task = task_pid_nr(current),
		.cpu = raw_smp_processor_id(), .adds = adds, .inside = hosted_is_inside(),
	};
	if (!has_it) {
		if (xchg(&ends, true))
			return;
		tell_changed_place((struct list_head *[]){ entry, prev, next }, 3);
		show_stack(NULL, NULL, KERN_EMERG);
		panic("hosted: a list of free pages is changed by who does not have the zone's lock\n");
	}
	mine = this_cpu_ptr(&writes);
	if (adds) {
		writes_there(mine, &next->prev, entry);
		writes_there(mine, &entry->next, next);
		writes_there(mine, &entry->prev, prev);
		writes_there(mine, &prev->next, entry);
	} else {
		writes_no_more(mine, &entry->next);
		writes_no_more(mine, &entry->prev);
		writes_there(mine, &next->prev, prev);
		writes_there(mine, &prev->next, next);
	}
}

#ifdef CONFIG_HOSTED_LOCK_WAIT
/* The lock with `word` is about to be let go of. */
void notrace hosted_test_lists(const u32 *word)
{
	struct writes *mine;
	unsigned int i;

	if (!pages || word != hosted_lock_word(&only_zone()->lock.rlock.raw_lock) || READ_ONCE(ends))
		return;
	mine = this_cpu_ptr(&writes);
	for (i = 0; i < mine->count; i++) {
		struct list_head **where = mine->of[i].where, *what = mine->of[i].what, *has = READ_ONCE(*where);
		struct list_head *entry = (struct list_head *)where;
		unsigned long pfn;

		if (has == what || xchg(&ends, true))
			continue;
		/* An entry has its next first, and then its prev. */
		if (!in_record(entry, &pfn) && !IS_ALIGNED((unsigned long)where - (unsigned long)
							  &only_zone()->free_area[0].free_list[0], 16))
			entry = (struct list_head *)(where - 1);
		else if (!in_record(entry, &pfn) && free_list_of(only_zone(), entry) < 0)
			entry = (struct list_head *)(where - 1);
		pr_emerg("hosted: %px was written to %px under the zone's lock, and it has %px, and then %px\n", what,
			 where, has, READ_ONCE(*where));
		tell_entry("where it was written", entry);
		tell_entry("what was written", what);
		tell_entry("what is there", has);
		tell_changed_place((struct list_head *[]){ entry, what, has }, 3);
		show_stack(NULL, NULL, KERN_EMERG);
		panic("hosted: what was written to a list of free pages is not there\n");
	}
	mine->count = 0;
}
EXPORT_SYMBOL(hosted_test_lists);
#endif

/*
 * `entry` is on a list of pages, between `prev` and `next` as it says itself or as who puts it there says. The two
 * are read only where they are in records, which can be read wherever they are, or where they agree.
 */
static void look_around(struct list_head *entry, struct list_head *prev, struct list_head *next,
			bool is_there)
{
	struct list_head *after, *before;
	unsigned long pfn;

	/* The head of a list of free pages is moved as an entry is (list_rotate_to_front()). */
	if (!in_record(entry, &pfn) && free_list_of(only_zone(), entry) < 0)
		return;
	after = in_record(prev, &pfn) ? READ_ONCE(prev->next) : NULL;
	before = in_record(next, &pfn) ? READ_ONCE(next->prev) : NULL;
	if ((!after || after == (is_there ? entry : next)) && (!before || before == (is_there ? entry : prev)))
		return;
	tell_entry("the entry", entry);
	tell_entry("the one before it", prev);
	tell_entry("the one after it", next);
	if (after)
		tell_entry("what comes after the one before it", after);
	if (before)
		tell_entry("what comes before the one after it", before);
	tell_changed_place((struct list_head *[]){ entry, prev, next, after, before }, 5);
	show_stack(NULL, NULL, KERN_EMERG);
}

/* Every list asks these before it is changed (--wrap in the Makefile). */
bool __list_valid_slowpath __real___list_add_valid_or_report(struct list_head *new, struct list_head *prev,
							     struct list_head *next);
bool __list_valid_slowpath __wrap___list_add_valid_or_report(struct list_head *new, struct list_head *prev,
							     struct list_head *next);
bool __list_valid_slowpath __wrap___list_add_valid_or_report(struct list_head *new, struct list_head *prev,
							     struct list_head *next)
{
	bool valid;

	if (pages)
		look_around(new, prev, next, false);
	valid = __real___list_add_valid_or_report(new, prev, next);
	if (pages && valid)
		note(new, prev, next, true, _RET_IP_);
	return valid;
}

bool __list_valid_slowpath __real___list_del_entry_valid_or_report(struct list_head *entry);
bool __list_valid_slowpath __wrap___list_del_entry_valid_or_report(struct list_head *entry);
bool __list_valid_slowpath __wrap___list_del_entry_valid_or_report(struct list_head *entry)
{
	bool valid;

	if (pages)
		look_around(entry, entry->prev, entry->next, true);
	valid = __real___list_del_entry_valid_or_report(entry);
	if (pages && valid)
		note(entry, entry->prev, entry->next, false, _RET_IP_);
	return valid;
}
