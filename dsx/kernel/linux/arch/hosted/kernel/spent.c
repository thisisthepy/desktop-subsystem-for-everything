// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Where the time of the guest's requests goes inside the kernel, counted for each system call by its
 * number (asm/spent.h). For a kernel made to be measured: each request asks the scheduler twice how
 * long its task ran, and the sums take about 300 bytes for each number and processor.
 *
 * The lines come with the host's own (dsx/process/spent_since.rs), as it asks what the guest's memory
 * is, and say what was counted since the start:
 *
 *   hosted_spent: call 257: 68925 times, ran 1500000 us, waited 90000 us for a processor, slept 700000 us in 9000 of them
 *   hosted_spent: call 257 had the host: read up to 8 bytes 400000 in 900000 us, copied a page ...
 *   hosted_spent: told of a fault: 250000 times, 300000 calls, 900000 pages, 0 known
 *   hosted_spent: touched: new pages 50000, copied 9000, there but not used before 400 ...
 *   hosted_spent: queued in the compartments: new pages 40000, ...; and not, as the queue was closed 9, ...
 *   hosted_inside: call 257: 60000 times to its end in 90000 us, 8000 times left after 40000 us
 *   hosted_spent: ciphers: files read 9000 pages in 9000 us, files written 4000 pages in 4100 us, ...
 *   hosted_spent: the processor's vectors: 20000 times, interrupts off for 2100 ns at most, 12 calls left their compartment for them
 *   hosted_spent: memcpy: 5000000 times up to 64 bytes, 200000 less than a page, 90000 pages, 600 MiB
 */

#include <linux/delay.h>
#include <linux/hash.h>
#include <linux/init.h>
#include <linux/irqflags.h>
#include <linux/kernel.h>
#include <linux/math64.h>
#include <linux/mm.h>
#include <linux/percpu.h>
#include <linux/pgtable.h>
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/sched/clock.h>
#include <linux/sched/cputime.h>
#include <linux/slab.h>
#include <linux/smp.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <linux/thread_info.h>

#include <asm/host.h>
#include <asm/inside.h>
#include <asm/queue.h>
#include <asm/sections.h>
#include <asm/spent.h>
#include <asm/stack.h>
#include <asm/syscall.h>
#include <asm/vectors.h>

/* So that a check that compiles every file has nothing to compile in this one. */
#ifdef CONFIG_HOSTED_TEST_SPENT
/* The longest line of the kernel's log holds this many bytes, and every sum of a row fits. */
#define LINE	960

struct did {
	u64 times;
	u64 took;
};

/* The sums of one system call, or of one of the rows after them, on one processor. */
struct row {
	u64 times;
	u64 ran;
	u64 queued;
	u64 slept;
	/* How many of them slept. */
	u64 sleepers;
	struct did did[HOSTED_SPENT_WHATS];
	/* In a compartment, on the counter: those that ended there, and those that left it until they had. */
	struct did inside;
	struct did left;
};

struct told {
	u64 times;
	u64 runs;
	u64 pages;
	u64 known;
};

/* The rows after those of the calls: touches of memory, all else a thread leaves for, and no request. */
enum { ROW_MEMORY, ROW_REST, ROW_NONE, ROWS };

static DEFINE_PER_CPU(struct row *, rows);
static DEFINE_PER_CPU(struct told, told[HOSTED_SPENT_WHYS]);
static DEFINE_PER_CPU(u64, touched[HOSTED_SPENT_TOUCHES]);
static DEFINE_PER_CPU(struct did, ciphered[HOSTED_SPENT_CIPHERS]);

static const char *const cipher_names[HOSTED_SPENT_CIPHERS] = {
	[HOSTED_SPENT_FILE_READ]	= "files read",
	[HOSTED_SPENT_FILE_WRITTEN]	= "files written",
	[HOSTED_SPENT_DISK_READ]	= "disks read",
	[HOSTED_SPENT_DISK_WRITTEN]	= "disks written",
};

static const char *const touch_names[HOSTED_SPENT_TOUCHES] = {
	[HOSTED_SPENT_TOUCH_NEW]	= "new pages",
	[HOSTED_SPENT_TOUCH_ZERO]	= "new pages to read",
	[HOSTED_SPENT_TOUCH_COPIED]	= "copied",
	[HOSTED_SPENT_TOUCH_ALONE]	= "nobody else's any more",
	[HOSTED_SPENT_TOUCH_UNUSED]	= "there but not used before",
	[HOSTED_SPENT_TOUCH_FILE]	= "of a file in memory",
	[HOSTED_SPENT_TOUCH_FILE_READ]	= "of a file that was read",
	[HOSTED_SPENT_TOUCH_REST]	= "others",
};

static const char *const what_names[HOSTED_SPENT_WHATS] = {
	[HOSTED_SPENT_READ_WORD]	= "read up to 8 bytes",
	[HOSTED_SPENT_READ_SHORT]	= "read up to 256 bytes",
	[HOSTED_SPENT_READ_PART]	= "read less than a page",
	[HOSTED_SPENT_READ_PAGES]	= "read pages",
	[HOSTED_SPENT_WROTE_WORD]	= "wrote up to 8 bytes",
	[HOSTED_SPENT_WROTE_SHORT]	= "wrote up to 256 bytes",
	[HOSTED_SPENT_WROTE_PART]	= "wrote less than a page",
	[HOSTED_SPENT_WROTE_PAGES]	= "wrote pages",
	[HOSTED_SPENT_COPIED]		= "copied a page",
	[HOSTED_SPENT_HOMED]		= "moved a page in",
	[HOSTED_SPENT_BROUGHT]		= "brought a page out",
	[HOSTED_SPENT_SETTLED]		= "settled",
};

static const char *const why_names[HOSTED_SPENT_WHYS] = {
	[HOSTED_SPENT_FAULT]		= "a fault",
	[HOSTED_SPENT_FLUSH_ALL]	= "a flush of all",
	[HOSTED_SPENT_FLUSH_BESIDE]	= "a flush beside another",
	[HOSTED_SPENT_FLUSH_ENDED]	= "a flush at the end",
	[HOSTED_SPENT_FLUSH_RANGE]	= "a flush of a range",
	[HOSTED_SPENT_FLUSH_PAGE]	= "a flush of a page",
	[HOSTED_SPENT_OTHER]		= "something else",
};

static DEFINE_PER_CPU(u64, queued[HOSTED_SPENT_QUEUES]);
/* The programs' own code between two times in the kernel's, on the counter. */
static DEFINE_PER_CPU(struct did, programs);
/* What a look at the counter costs in a compartment, once for each processor. */
static DEFINE_PER_CPU(struct did, look);
/* How often the counter could not be used, so that nothing was added. */
static DEFINE_PER_CPU(u64, unknown);

static const char *const queue_names[HOSTED_SPENT_QUEUES] = {
	[HOSTED_SPENT_QUEUED_NEW]	 = "new pages",
	[HOSTED_SPENT_QUEUED_BEHIND]	 = "new ones that the kernel's memory held something of",
	[HOSTED_SPENT_QUEUED_AGAIN]	 = "its own once more",
	[HOSTED_SPENT_QUEUE_CLOSED]	 = "the queue was closed",
	[HOSTED_SPENT_QUEUE_FULL]	 = "it was full",
	[HOSTED_SPENT_QUEUE_BEHIND_FULL] = "too many held something",
	[HOSTED_SPENT_QUEUE_KERNELS]	 = "the page was the kernel's",
	[HOSTED_SPENT_QUEUE_MOVED]	 = "it was the process's at another place or on its way",
	[HOSTED_SPENT_QUEUE_OTHERS]	 = "it was another's",
	[HOSTED_SPENT_QUEUE_REST]	 = "none of these",
};

static enum hosted_spent_touch touch_of(pte_t before, pte_t after, bool anonymous, bool write,
					vm_fault_t fault)
{
	/* One that ended with the lock gone says nothing of its page. */
	if (fault & VM_FAULT_COMPLETED)
		return HOSTED_SPENT_TOUCH_REST;
	if (pte_none(before)) {
		if (!anonymous)
			return fault & VM_FAULT_MAJOR ? HOSTED_SPENT_TOUCH_FILE_READ :
							HOSTED_SPENT_TOUCH_FILE;
		return write ? HOSTED_SPENT_TOUCH_NEW : HOSTED_SPENT_TOUCH_ZERO;
	}
	if (!pte_present(before) || !pte_present(after))
		return HOSTED_SPENT_TOUCH_REST;
	if (write && !pte_write(before)) {
		if (is_zero_pfn(pte_pfn(before)))
			return HOSTED_SPENT_TOUCH_NEW;
		return pte_pfn(before) == pte_pfn(after) ? HOSTED_SPENT_TOUCH_ALONE :
							   HOSTED_SPENT_TOUCH_COPIED;
	}
	return pte_young(before) ? HOSTED_SPENT_TOUCH_REST : HOSTED_SPENT_TOUCH_UNUSED;
}

void hosted_spent_touched(pte_t before, pte_t after, bool anonymous, bool write, vm_fault_t fault)
{
	this_cpu_inc(touched[touch_of(before, after, anonymous, write, fault)]);
}

static void say_touched(char *line)
{
	unsigned int which, cpu;
	int length = 0;

	for (which = 0; which < HOSTED_SPENT_TOUCHES; which++) {
		u64 all = 0;

		for_each_possible_cpu(cpu)
			all += READ_ONCE(per_cpu(touched[which], cpu));
		length += scnprintf(line + length, LINE - length, "%s%s %llu", length ? ", " : "",
				    touch_names[which], all);
	}
	pr_info("hosted_spent: touched: %s\n", line);
}

/* Interrupts are off, and the queue's lock is held. */
void hosted_spent_page_goes(bool behind)
{
	this_cpu_inc(queued[behind ? HOSTED_SPENT_QUEUED_BEHIND : HOSTED_SPENT_QUEUED_NEW]);
}

void hosted_spent_queued(const struct hosted_queue *queue, unsigned long space, unsigned long guest,
			 unsigned long pages, unsigned long at, unsigned long done)
{
	enum hosted_spent_queue why;

	this_cpu_add(queued[HOSTED_SPENT_QUEUED_AGAIN], done);
	if (done == pages)
		return;
	if (!READ_ONCE(queue->open))
		why = HOSTED_SPENT_QUEUE_CLOSED;
	else if (READ_ONCE(queue->written) - READ_ONCE(queue->applied) >= READ_ONCE(queue->capacity))
		why = HOSTED_SPENT_QUEUE_FULL;
	else
		why = hosted_spent_owner(at + (done << PAGE_SHIFT), space, guest + (done << PAGE_SHIFT));
	this_cpu_inc(queued[why]);
}

static void say_queued(char *line)
{
	unsigned int which, cpu;
	u64 all[HOSTED_SPENT_QUEUES] = {};
	int length = 0;

	for (which = 0; which < HOSTED_SPENT_QUEUES; which++)
		for_each_possible_cpu(cpu)
			all[which] += READ_ONCE(per_cpu(queued[which], cpu));
	/* Those that went are counted with it: the new ones among them have a number of their own. */
	all[HOSTED_SPENT_QUEUED_AGAIN] -= min(all[HOSTED_SPENT_QUEUED_AGAIN],
					      all[HOSTED_SPENT_QUEUED_NEW] + all[HOSTED_SPENT_QUEUED_BEHIND]);
	for (which = 0; which < HOSTED_SPENT_QUEUES; which++)
		length += scnprintf(line + length, LINE - length, "%s%s %llu",
				    !which ? "" : which == HOSTED_SPENT_QUEUE_CLOSED ? "; and not, as " : ", ",
				    queue_names[which], all[which]);
	pr_info("hosted_spent: queued in the compartments: %s\n", line);
}

/*
 * Where the code of each call left its compartment: how often for each place and call that it was seen
 * for. A place is found by where its row begins, and what finds no room is counted together.
 */
#define LEFTS	8192

struct left_at {
	/*
	 * How far into the kernel's image the place is, plus 1, or 0 for code that is not in it, with the
	 * row of the call in the lowest bits and LEFT_USED. 0 for none yet.
	 */
	unsigned long key;
	atomic_long_t times;
};

#define LEFT_ROW	10
#define LEFT_USED	(1UL << 63)

static struct left_at lefts[LEFTS];
static atomic_long_t left_beside = ATOMIC_LONG_INIT(0);

static unsigned int row_of(long number)
{
	if (number == HOSTED_SPENT_MEMORY)
		return hosted_syscall_count + ROW_MEMORY;
	if (number < 0 || number >= hosted_syscall_count)
		return hosted_syscall_count + ROW_REST;
	return number;
}

/*
 * All that wait for a lock leave at the same few places. Who asked for it is on the stack: the first address
 * of the kernel's code above that is none of a lock's functions. An old one may lie in between, which a few
 * words are too few for to matter among thousands.
 */
unsigned long hosted_spent_place(unsigned long at, unsigned long sp)
{
	const unsigned long *word = (const unsigned long *)ALIGN(sp, sizeof(long));
	const unsigned long *end = min(word + 32, (const unsigned long *)hosted_stack_end());

	if (!in_lock_functions(at))
		return at;
	for (; word < end; word++) {
		unsigned long from = READ_ONCE(*word);

		if (core_kernel_text(from) && !in_lock_functions(from))
			return from;
	}
	return at;
}

void hosted_spent_left(long number, unsigned long at)
{
	bool ours = at >= (unsigned long)_text && at < (unsigned long)_end;
	unsigned long place = ours ? at - (unsigned long)_text + 1 : 0;
	unsigned long key = LEFT_USED | place << LEFT_ROW | row_of(number);
	unsigned int from = hash_64(key, ilog2(LEFTS)), tried;

	WARN_ON_ONCE(hosted_syscall_count + ROWS > 1 << LEFT_ROW);
	for (tried = 0; tried < 16; tried++) {
		struct left_at *left = &lefts[(from + tried) % LEFTS];
		unsigned long is = READ_ONCE(left->key);

		if (!is)
			is = cmpxchg(&left->key, 0, key) ?: key;
		if (is == key) {
			atomic_long_inc(&left->times);
			return;
		}
	}
	atomic_long_inc(&left_beside);
}

/* The places that were left most, the first ones first. */
static void say_left(void)
{
	unsigned long most = ULONG_MAX, said = 0;
	unsigned int at, lines = 0;

	while (lines < 60) {
		unsigned long next = 0;

		for (at = 0; at < LEFTS; at++) {
			unsigned long times = atomic_long_read(&lefts[at].times);

			if (times < most && times > next)
				next = times;
		}
		if (!next)
			break;
		most = next;
		for (at = 0; at < LEFTS && lines < 60; at++) {
			unsigned long key = READ_ONCE(lefts[at].key);
			unsigned long place = (key & ~LEFT_USED) >> LEFT_ROW;
			unsigned long row = key & ((1UL << LEFT_ROW) - 1);

			if (atomic_long_read(&lefts[at].times) != next)
				continue;
			if (place)
				pr_info("hosted_left: row %lu: %lu times at %pS (vmlinux+0x%lx)\n", row,
					next, _text + place - 1, place - 1);
			else
				pr_info("hosted_left: row %lu: %lu times in code that is not the image's\n",
					row, next);
			said += next;
			lines++;
		}
	}
	pr_info("hosted_left: %lu times in all of these, and %ld at places without room; row %lu is for touches\n",
		said, atomic_long_read(&left_beside), hosted_syscall_count + ROW_MEMORY);
}

/* The running processor's sums of what the current task does. NULL before there are any. */
static struct row *here(void)
{
	struct row *all = this_cpu_read(rows);
	unsigned int asks = current->thread.asks;

	if (!all)
		return NULL;
	/* An interrupt's work is nobody's. */
	return &all[in_task() && asks ? asks - 1 : hosted_syscall_count + ROW_NONE];
}

u64 hosted_spent_now(void)
{
	return local_clock();
}

void hosted_spent_begins(struct hosted_spent_began *began, long number)
{
	current->thread.asks = row_of(number) + 1;
	began->slept = current->nvcsw;
	began->ran = task_sched_runtime(current);
	began->queued = current->sched_info.run_delay;
	began->at = hosted_spent_now();
	hosted_waits_begins(began->at);
}

void hosted_spent_ends(const struct hosted_spent_began *began)
{
	u64 took = hosted_spent_now() - began->at;
	u64 ran = task_sched_runtime(current) - began->ran;
	u64 queued = current->sched_info.run_delay - began->queued;
	unsigned long flags;
	struct row *row;

	local_irq_save(flags);
	row = here();
	if (row) {
		row->times++;
		row->ran += ran;
		row->queued += queued;
		if (current->nvcsw != began->slept) {
			row->sleepers++;
			/* The clocks of two processors differ a little. */
			if (took > ran + queued)
				row->slept += took - ran - queued;
		}
	}
	local_irq_restore(flags);
	current->thread.asks = 0;
}

static void add_did(struct did *to, u64 from, u64 until)
{
	if (!from || !until) {
		this_cpu_inc(unknown);
		return;
	}
	to->times++;
	/* The counters of two processors differ a little. */
	if (until > from)
		to->took += until - from;
}

/*
 * A thread's program and the kernel's code in its compartment follow each other on one host thread, and
 * whatever keeps that from running counts for the one it hits. So these times are of the clock on the wall:
 * on a computer that is busy all are too long, and by the same part.
 *
 * Interrupts are off in all of these.
 */
#define LOOKS	64

void hosted_spent_enters(long number)
{
	struct hosted_inside_times *times = &current->thread.inside_times;
	struct did *cost = this_cpu_ptr(&look);
	u64 now = hosted_spent_counter();

	/* The program ran since, and nothing else, where the thread's way back is known. */
	if (times->returned)
		add_did(this_cpu_ptr(&programs), times->returned, now);
	times->returned = 0;
	if (unlikely(!cost->times) && now) {
		unsigned int at;

		for (at = 0; at < LOOKS; at++)
			hosted_spent_counter();
		cost->times = LOOKS;
		cost->took = hosted_spent_counter() - now;
		now = hosted_spent_counter();
	}
	times->row = row_of(number);
	times->entered = now;
}

static struct row *row_at(unsigned int number)
{
	struct row *all = this_cpu_read(rows);

	return all ? &all[number] : NULL;
}

void hosted_spent_returns(void)
{
	struct hosted_inside_times *times = &current->thread.inside_times;
	struct row *row = row_at(times->row);

	/* The end of one that left is in the kernel's process, which goes on with it from there. */
	if (!hosted_is_inside())
		return;
	times->returned = hosted_spent_counter();
	if (row)
		add_did(&row->inside, times->entered, times->returned);
	times->entered = 0;
	/* Its process changes its memory first, and that is not the program. */
	if (hosted_queue_waits(current->mm) || READ_ONCE(current->thread.door.owes))
		times->returned = 0;
}

void hosted_spent_leaves(void)
{
	struct hosted_inside_times *times = &current->thread.inside_times;
	struct row *row = row_at(times->row);

	if (row)
		add_did(&row->left, times->entered, hosted_spent_counter());
	times->entered = 0;
	/*
	 * What the kernel's process has the host do for it from here on is found in its row. The look at
	 * requests that take long is not begun for it: that sets a timer, whose lock the thread may have.
	 */
	current->thread.asks = times->row + 1;
	WRITE_ONCE(current->thread.asks_since, hosted_spent_now());
}

void hosted_spent_stopped(void)
{
	/* The program goes on some time after the kernel's process let it. */
	current->thread.inside_times.returned = 0;
	/* And one that left its compartment in the middle is over. */
	current->thread.asks = 0;
}

void hosted_spent_did(enum hosted_spent_what what, u64 since)
{
	u64 now = hosted_spent_now();
	unsigned long flags;
	struct row *row;

	local_irq_save(flags);
	row = here();
	if (row) {
		row->did[what].times++;
		if (now > since)
			row->did[what].took += now - since;
	}
	local_irq_restore(flags);
}

void hosted_spent_reached(unsigned long count, bool write, u64 since)
{
	enum hosted_spent_what what = write ? HOSTED_SPENT_WROTE_WORD : HOSTED_SPENT_READ_WORD;

	if (count >= PAGE_SIZE)
		what += HOSTED_SPENT_READ_PAGES - HOSTED_SPENT_READ_WORD;
	else if (count > 256)
		what += HOSTED_SPENT_READ_PART - HOSTED_SPENT_READ_WORD;
	else if (count > 8)
		what += HOSTED_SPENT_READ_SHORT - HOSTED_SPENT_READ_WORD;
	hosted_spent_did(what, since);
}

void hosted_spent_told(enum hosted_spent_why why, unsigned long runs, unsigned long pages,
		       unsigned long known)
{
	unsigned long flags;
	struct told *one;

	local_irq_save(flags);
	one = this_cpu_ptr(&told[why]);
	one->times++;
	one->runs += runs;
	one->pages += pages;
	one->known += known;
	local_irq_restore(flags);
}

static struct told told_of(enum hosted_spent_why why)
{
	struct told all = {};
	unsigned int cpu;

	for_each_possible_cpu(cpu) {
		const struct told *theirs = &per_cpu(told[why], cpu);

		all.times += READ_ONCE(theirs->times);
		all.runs += READ_ONCE(theirs->runs);
		all.pages += READ_ONCE(theirs->pages);
		all.known += READ_ONCE(theirs->known);
	}
	return all;
}

void hosted_spent_told_of(enum hosted_spent_why why, u64 *pages, u64 *known)
{
	struct told all = told_of(why);

	*pages = all.pages;
	*known = all.known;
}

u64 hosted_spent_told_times(enum hosted_spent_why why)
{
	return told_of(why).times;
}

/*
 * What memcpy(), memset() and memmove() were called for (--wrap in the Makefile). The kernel calls
 * them before it has a processor's own memory, and from everywhere, so the sums are in slots by where
 * the caller's stack is. Two callers in one slot may lose a count of each other, which is rare enough.
 */
#define SLOTS	64

enum { COPIED, SET, MOVED, BYTES };

static struct slot {
	u64 word, part, page, bytes;
} ____cacheline_aligned bytes_done[BYTES][SLOTS];

static const char *const byte_names[BYTES] = { "memcpy", "memset", "memmove" };

static __always_inline void count_bytes(int which, size_t count)
{
	unsigned long stack = (unsigned long)__builtin_frame_address(0);
	struct slot *slot = &bytes_done[which][(stack / THREAD_SIZE) % SLOTS];

	if (count <= 64)
		slot->word++;
	else if (count < PAGE_SIZE)
		slot->part++;
	else
		slot->page++;
	slot->bytes += count;
}

void *__real_memcpy(void *to, const void *from, size_t count);
void *__wrap_memcpy(void *to, const void *from, size_t count);
void *__real_memset(void *to, int byte, size_t count);
void *__wrap_memset(void *to, int byte, size_t count);
void *__real_memmove(void *to, const void *from, size_t count);
void *__wrap_memmove(void *to, const void *from, size_t count);

void *__wrap_memcpy(void *to, const void *from, size_t count)
{
	count_bytes(COPIED, count);
	return __real_memcpy(to, from, count);
}

void *__wrap_memset(void *to, int byte, size_t count)
{
	count_bytes(SET, count);
	return __real_memset(to, byte, count);
}

void *__wrap_memmove(void *to, const void *from, size_t count)
{
	count_bytes(MOVED, count);
	return __real_memmove(to, from, count);
}

static void say_bytes(void)
{
	unsigned int which, at;

	for (which = 0; which < BYTES; which++) {
		struct slot all = {};

		for (at = 0; at < SLOTS; at++) {
			all.word += READ_ONCE(bytes_done[which][at].word);
			all.part += READ_ONCE(bytes_done[which][at].part);
			all.page += READ_ONCE(bytes_done[which][at].page);
			all.bytes += READ_ONCE(bytes_done[which][at].bytes);
		}
		pr_info("hosted_spent: %s: %llu times up to 64 bytes, %llu less than a page, %llu pages, %llu MiB\n",
			byte_names[which], all.word, all.part, all.page, all.bytes >> 20);
	}
}

static unsigned long long us(u64 ns)
{
	return div_u64(ns, 1000);
}

static void sum_did(struct did *to, const struct did *of)
{
	to->times += READ_ONCE(of->times);
	to->took += READ_ONCE(of->took);
}

/* Counts of the processor's counter, in microseconds. */
static unsigned long long counted_us(u64 counts)
{
	unsigned long frequency = hosted_host->counter_frequency;

	return frequency ? mul_u64_u64_div_u64(counts, USEC_PER_SEC, frequency) : 0;
}

/* What all of the kernel's code in the compartments took, and what the programs' did. */
static void say_inside(void)
{
	struct did inside = {}, left = {}, own = {}, cost = {};
	unsigned long frequency = hosted_host->counter_frequency;
	unsigned int cpu, number;
	u64 not_known = 0, looks;

	for_each_possible_cpu(cpu) {
		const struct row *theirs = per_cpu(rows, cpu);

		for (number = 0; theirs && number < hosted_syscall_count + ROWS; number++) {
			sum_did(&inside, &theirs[number].inside);
			sum_did(&left, &theirs[number].left);
		}
		sum_did(&own, per_cpu_ptr(&programs, cpu));
		sum_did(&cost, per_cpu_ptr(&look, cpu));
		not_known += READ_ONCE(per_cpu(unknown, cpu));
	}
	if (!inside.times && !left.times)
		return;
	looks = 2 * inside.times + 2 * left.times;
	pr_info("hosted_inside: the kernel's code in the compartments: %llu times to its end in %llu us, and %llu times until the kernel's process went on after %llu us; the programs' own between two of the first: %llu times in %llu us; %llu times not known\n",
		inside.times, counted_us(inside.took), left.times, counted_us(left.took), own.times,
		counted_us(own.took), not_known);
	pr_info("hosted_inside: a look at the counter takes %llu ns there, so that %llu of them took %llu us of this\n",
		cost.times && frequency ?
			div64_u64(mul_u64_u64_div_u64(cost.took, NSEC_PER_SEC, frequency), cost.times) :
			0,
		looks, cost.times ? counted_us(mul_u64_u64_div_u64(cost.took, looks, cost.times)) : 0);
}

static void say_row(unsigned int number, char *line)
{
	struct row all = {};
	unsigned int cpu, what;
	int length = 0;
	char name[16];

	for_each_possible_cpu(cpu) {
		const struct row *theirs = per_cpu(rows, cpu);

		if (!theirs)
			continue;
		theirs += number;
		all.times += READ_ONCE(theirs->times);
		all.ran += READ_ONCE(theirs->ran);
		all.queued += READ_ONCE(theirs->queued);
		all.slept += READ_ONCE(theirs->slept);
		all.sleepers += READ_ONCE(theirs->sleepers);
		sum_did(&all.inside, &theirs->inside);
		sum_did(&all.left, &theirs->left);
		for (what = 0; what < HOSTED_SPENT_WHATS; what++) {
			all.did[what].times += READ_ONCE(theirs->did[what].times);
			all.did[what].took += READ_ONCE(theirs->did[what].took);
		}
	}
	for (what = 0; what < HOSTED_SPENT_WHATS; what++)
		if (all.did[what].times)
			length += scnprintf(line + length, LINE - length, "%s%s %llu in %llu us",
					    length ? ", " : "", what_names[what],
					    all.did[what].times, us(all.did[what].took));
	if (!all.times && !length && !all.inside.times && !all.left.times)
		return;
	if (number < hosted_syscall_count)
		snprintf(name, sizeof(name), "call %u", number);
	else
		strscpy(name, number == hosted_syscall_count + ROW_MEMORY ? "touches" :
			      number == hosted_syscall_count + ROW_REST ? "other" : "no request");
	pr_info("hosted_spent: %s: %llu times, ran %llu us, waited %llu us for a processor, slept %llu us in %llu of them\n",
		name, all.times, us(all.ran), us(all.queued), us(all.slept), all.sleepers);
	if (length)
		pr_info("hosted_spent: %s had the host: %s\n", name, line);
	if (all.inside.times || all.left.times)
		pr_info("hosted_inside: %s: %llu times to its end in %llu us, %llu times left after %llu us\n",
			name, all.inside.times, counted_us(all.inside.took), all.left.times,
			counted_us(all.left.took));
}

void hosted_spent_ciphered(enum hosted_spent_cipher what, u64 since)
{
	struct did *did = get_cpu_ptr(ciphered) + what;

	did->times++;
	did->took += hosted_spent_now() - since;
	put_cpu_ptr(ciphered);
}

static void say_ciphers(void)
{
	struct did all[HOSTED_SPENT_CIPHERS] = {};
	unsigned int cpu, what;

	for_each_possible_cpu(cpu) {
		for (what = 0; what < HOSTED_SPENT_CIPHERS; what++) {
			all[what].times += READ_ONCE(per_cpu(ciphered, cpu)[what].times);
			all[what].took += READ_ONCE(per_cpu(ciphered, cpu)[what].took);
		}
	}
	pr_info("hosted_spent: ciphers:");
	for (what = 0; what < HOSTED_SPENT_CIPHERS; what++)
		pr_cont("%s %s %llu pages in %llu us", what ? "," : "", cipher_names[what], all[what].times,
			div_u64(all[what].took, NSEC_PER_USEC));
	pr_cont("\n");
#ifdef CONFIG_HOSTED_VECTORS
	{
		struct hosted_vectors_use use;

		hosted_vectors_used(&use);
		pr_info("hosted_spent: the processor's vectors: %llu times, interrupts off for %llu ns at most, %llu calls left their compartment for them\n",
			use.times, use.longest, use.left);
	}
#endif
}

void hosted_spent_say(void)
{
	char *line = kmalloc(LINE, GFP_KERNEL);
	unsigned int number, why;

	if (!line)
		return;
	for (number = 0; number < hosted_syscall_count + ROWS; number++)
		say_row(number, line);
	say_touched(line);
	say_queued(line);
	kfree(line);
	say_inside();
	say_left();
	for (why = 0; why < HOSTED_SPENT_WHYS; why++) {
		struct told all = told_of(why);

		pr_info("hosted_spent: told of %s: %llu times, %llu calls, %llu pages, %llu known\n",
			why_names[why], all.times, all.runs, all.pages, all.known);
	}
	say_ciphers();
	say_bytes();
}

static int __init spent_start(void)
{
	unsigned int cpu;

	/* A processor without room for its sums counts nothing. */
	for_each_possible_cpu(cpu)
		WRITE_ONCE(per_cpu(rows, cpu),
			   kvcalloc(hosted_syscall_count + ROWS, sizeof(struct row), GFP_KERNEL));
	return 0;
}
early_initcall(spent_start);

/*
 * nfr4_the_kernel_counts_what_a_request_was_made_of
 *
 * A request that sleeps and has the host copy a page is found in its own row, with the time it slept,
 * and what is done with no request is not in it. The first call of a program has no row before.
 */
static int __init spent_test(void)
{
	struct hosted_spent_began began;
	struct row sum = {};
	unsigned int cpu;
	const char *wrong = NULL;

	hosted_spent_begins(&began, hosted_syscall_count - 1);
	msleep(20);
	hosted_spent_did(HOSTED_SPENT_COPIED, hosted_spent_now() - 1000);
	hosted_spent_reached(8, false, hosted_spent_now());
	hosted_spent_reached(PAGE_SIZE, true, hosted_spent_now());
	hosted_spent_ends(&began);
	hosted_spent_did(HOSTED_SPENT_COPIED, hosted_spent_now());
	for_each_possible_cpu(cpu) {
		const struct row *row = per_cpu(rows, cpu);

		if (!row)
			continue;
		row += hosted_syscall_count - 1;
		sum.times += row->times;
		sum.slept += row->slept;
		sum.sleepers += row->sleepers;
		sum.ran += row->ran;
		sum.did[HOSTED_SPENT_COPIED].times += row->did[HOSTED_SPENT_COPIED].times;
		sum.did[HOSTED_SPENT_COPIED].took += row->did[HOSTED_SPENT_COPIED].took;
		sum.did[HOSTED_SPENT_READ_WORD].times += row->did[HOSTED_SPENT_READ_WORD].times;
		sum.did[HOSTED_SPENT_WROTE_PAGES].times += row->did[HOSTED_SPENT_WROTE_PAGES].times;
	}
	if (sum.times != 1 || sum.sleepers != 1)
		wrong = "the request is not counted once";
	else if (sum.slept < 10 * NSEC_PER_MSEC || sum.ran > sum.slept)
		wrong = "its sleep is not told from its work";
	else if (sum.did[HOSTED_SPENT_COPIED].times != 1 || sum.did[HOSTED_SPENT_COPIED].took < 1000)
		wrong = "what it had copied is not its own";
	else if (sum.did[HOSTED_SPENT_READ_WORD].times != 1 ||
		 sum.did[HOSTED_SPENT_WROTE_PAGES].times != 1)
		wrong = "what it read and wrote is not told by its length";
	pr_info("hosted_spent: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "the kernel counts what a request was made of");
	hosted_spent_say();
	return 0;
}
late_initcall_sync(spent_test);

/*
 * nfr4_a_touch_is_told_by_what_became_of_its_page
 */
static int __init touch_test(void)
{
	pgprot_t to_read = PAGE_READONLY;
	pte_t none = __pte(0);
	pte_t zero = pte_mkspecial(pfn_pte(my_zero_pfn(0), to_read));
	/* Two pages that are there, whatever is in them. */
	unsigned long pfn = virt_to_pfn(current), other = page_to_pfn(ZERO_PAGE(0)) + 1;
	pte_t shared = pte_mkyoung(pfn_pte(pfn, to_read));
	pte_t alone = pte_mkyoung(pte_mkwrite_novma(pfn_pte(pfn, PAGE_SHARED)));
	pte_t copy = pte_mkyoung(pte_mkwrite_novma(pfn_pte(other, PAGE_SHARED)));
	const char *wrong = NULL;

	if (touch_of(none, alone, true, true, 0) != HOSTED_SPENT_TOUCH_NEW ||
	    touch_of(zero, alone, true, true, 0) != HOSTED_SPENT_TOUCH_NEW ||
	    touch_of(none, zero, true, false, 0) != HOSTED_SPENT_TOUCH_ZERO)
		wrong = "a new page is not told as one";
	else if (touch_of(shared, copy, true, true, 0) != HOSTED_SPENT_TOUCH_COPIED ||
		 touch_of(shared, alone, true, true, 0) != HOSTED_SPENT_TOUCH_ALONE)
		wrong = "a copy is not told from a page that nobody else has";
	else if (touch_of(pte_mkold(shared), shared, true, false, 0) != HOSTED_SPENT_TOUCH_UNUSED ||
		 touch_of(shared, shared, true, false, 0) != HOSTED_SPENT_TOUCH_REST)
		wrong = "a page not used before is not told from one that was";
	else if (touch_of(none, shared, false, false, 0) != HOSTED_SPENT_TOUCH_FILE ||
		 touch_of(none, shared, false, false, VM_FAULT_MAJOR) !=
			 HOSTED_SPENT_TOUCH_FILE_READ)
		wrong = "a file's page that was read is not told from one in memory";
	pr_info("hosted_spent: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "a touch is told by what became of its page");
	return 0;
}
late_initcall_sync(touch_test);
#endif
