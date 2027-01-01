// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Locks whose waiters sleep on the host (asm/lock_wait.h). How a spinlock waits and wakes is in
 * asm/change_queue.h, and what is here is the lock of one writer or many readers.
 *
 * A change here or in __switch_to() is merged only after the workflow "Core kernel test" passed for its branch
 * (`core_kernel` of "Checks"): locks.sh is what finds two processors that wait for each other.
 */

#include <linux/atomic.h>
#include <linux/cpumask.h>
#include <linux/export.h>
#include <linux/init.h>
#include <linux/mutex.h>
#include <linux/percpu.h>
#include <linux/preempt.h>
#include <linux/rwsem.h>
#include <linux/sched.h>
#include <linux/spinlock.h>
#include <trace/events/lock.h>

#include <asm/door.h>
#include <asm/host.h>
#include <asm/lock_wait.h>
#include <asm/switch_to.h>

#define HOSTED_LOCK_CODE __lockfunc
#include <asm/change_queue.h>
EXPORT_SYMBOL(hosted_spin_lock_slow);
EXPORT_SYMBOL(hosted_spin_try_slow);
EXPORT_SYMBOL(hosted_spin_unlock_slow);

#define RW_WAITS	0x4000
#define RW_READER	(1 << 16)

/* A processor's number, plus 1, is in the 14 bits of a lock's word. */
static_assert(NR_CPUS < HOSTED_LOCK_OWNER);

/*
 * The locks this processor reads, for a writer that waits: the word counts readers and names none. A
 * reader is not preempted, and an interrupt lets go of what it took before it returns, so the
 * processor alone writes this. More locks than there is room for only make a writer take the
 * processor for a reader of its own.
 */
struct reads {
	unsigned int count;
	arch_rwlock_t *of[4];
};

static DEFINE_PER_CPU(struct reads, hosted_reads);

static __always_inline void reads(arch_rwlock_t *lock)
{
	struct reads *mine = raw_cpu_ptr(&hosted_reads);
	unsigned int at = mine->count;

	if (at < ARRAY_SIZE(mine->of))
		WRITE_ONCE(mine->of[at], lock);
	barrier();
	WRITE_ONCE(mine->count, at + 1);
}

static __always_inline void reads_no_more(arch_rwlock_t *lock)
{
	struct reads *mine = raw_cpu_ptr(&hosted_reads);
	unsigned int last = mine->count - 1, at;

	/* The last one goes to the place of the one that is let go of. */
	for (at = 0; at < last && at < ARRAY_SIZE(mine->of); at++) {
		if (mine->of[at] != lock)
			continue;
		if (last < ARRAY_SIZE(mine->of))
			WRITE_ONCE(mine->of[at], mine->of[last]);
		else
			WRITE_ONCE(mine->of[at], NULL);
		break;
	}
	barrier();
	WRITE_ONCE(mine->count, last);
}

/* A processor that reads, plus 1, or 0 when none says so. */
static u32 __lockfunc reader_of(arch_rwlock_t *lock)
{
	unsigned int cpu, at;

	for_each_online_cpu(cpu) {
		struct reads *its = per_cpu_ptr(&hosted_reads, cpu);
		unsigned int count = READ_ONCE(its->count);

		if (count > ARRAY_SIZE(its->of))
			return cpu + 1;
		for (at = 0; at < count; at++) {
			if (READ_ONCE(its->of[at]) == lock)
				return cpu + 1;
		}
	}
	return 0;
}

/* Sleeps until the word has none of `bits`, and gives what it has. */
static u32 __lockfunc rw_wait(arch_rwlock_t *lock, u32 bits)
{
	u32 looks = 0;

	for (;;) {
		u32 seen = atomic_read(&lock->cnts), wants, owner;

		if (!(seen & bits))
			return seen;
		if (looks < HOSTED_LOCK_LOOKS) {
			looks++;
			hosted_pause();
			continue;
		}
		wants = seen | HOSTED_LOCK_SLEEPS;
		if (wants != seen && atomic_cmpxchg(&lock->cnts, seen, wants) != seen)
			continue;
		owner = (seen & HOSTED_LOCK_OWNER) ?: reader_of(lock);
		hosted_lock_sleep((u32 *)&lock->cnts.counter, wants, owner, 0);
	}
}

/* One reader less. A writer that sleeps hears of each, and finds the next one to wait for. */
static __always_inline void reader_leaves(arch_rwlock_t *lock)
{
	u32 now = atomic_sub_return_release(RW_READER, &lock->cnts);

	if (unlikely(now & HOSTED_LOCK_SLEEPS))
		hosted_lock_wake((u32 *)&lock->cnts.counter, HOSTED_KICK_ALL);
}

int __lockfunc arch_read_trylock(arch_rwlock_t *lock)
{
	u32 seen = atomic_read(&lock->cnts);

	if (seen & (HOSTED_LOCK_OWNER | RW_WAITS))
		return 0;
	seen = atomic_add_return_acquire(RW_READER, &lock->cnts);
	if (unlikely(seen & (HOSTED_LOCK_OWNER | RW_WAITS))) {
		reader_leaves(lock);
		return 0;
	}
	reads(lock);
	return 1;
}
EXPORT_SYMBOL(arch_read_trylock);

void __lockfunc arch_read_lock(arch_rwlock_t *lock)
{
	u32 seen = atomic_add_return_acquire(RW_READER, &lock->cnts);

	if (unlikely(seen & (HOSTED_LOCK_OWNER | RW_WAITS))) {
		if (in_interrupt()) {
			/*
			 * The code that was interrupted may read the lock, and a writer that waits would
			 * wait for that. So only one that writes keeps an interrupt out.
			 */
			rw_wait(lock, HOSTED_LOCK_OWNER);
		} else {
			reader_leaves(lock);
			arch_spin_lock(&lock->wait_lock);
			atomic_add(RW_READER, &lock->cnts);
			rw_wait(lock, HOSTED_LOCK_OWNER);
			arch_spin_unlock(&lock->wait_lock);
		}
		smp_acquire__after_ctrl_dep();
	}
	reads(lock);
}
EXPORT_SYMBOL(arch_read_lock);

void __lockfunc arch_read_unlock(arch_rwlock_t *lock)
{
	reads_no_more(lock);
	reader_leaves(lock);
}
EXPORT_SYMBOL(arch_read_unlock);

int __lockfunc arch_write_trylock(arch_rwlock_t *lock)
{
	return !atomic_read(&lock->cnts) &&
	       !atomic_cmpxchg_acquire(&lock->cnts, 0, hosted_lock_me);
}
EXPORT_SYMBOL(arch_write_trylock);

void __lockfunc arch_write_lock(arch_rwlock_t *lock)
{
	u32 me = hosted_lock_me, seen;

	if (likely(!atomic_cmpxchg_acquire(&lock->cnts, 0, me)))
		return;
	arch_spin_lock(&lock->wait_lock);
	atomic_or(RW_WAITS, &lock->cnts);
	/* Neither a writer nor a reader. Who sleeps still hears of it when this one is done. */
	do {
		seen = rw_wait(lock, ~(RW_WAITS | HOSTED_LOCK_SLEEPS));
	} while (atomic_cmpxchg_acquire(&lock->cnts, seen, me | (seen & HOSTED_LOCK_SLEEPS)) != seen);
	arch_spin_unlock(&lock->wait_lock);
}
EXPORT_SYMBOL(arch_write_lock);

void __lockfunc arch_write_unlock(arch_rwlock_t *lock)
{
	u32 had = atomic_fetch_andnot_release(HOSTED_LOCK_OWNER | HOSTED_LOCK_SLEEPS, &lock->cnts);

	if (unlikely(had & HOSTED_LOCK_SLEEPS))
		hosted_lock_wake((u32 *)&lock->cnts.counter, HOSTED_KICK_ALL);
}
EXPORT_SYMBOL(arch_write_unlock);

/* A loop waited awake for long (asm/vdso/processor.h). */
void notrace hosted_relaxed(void)
{
	hosted_host->lock_spun();
}
EXPORT_SYMBOL(hosted_relaxed);

/*
 * The processor that this one waits for awake, how often it looked at it, how often this one looked at any, and how
 * often that one had done so as this one began to wait for it.
 */
struct looks {
	int cpu;
	unsigned int count, all, its;
};

static DEFINE_PER_CPU(struct looks, hosted_looks);

/*
 * Whether this processor has waited long enough for `cpu`. The scheduler asks this too, of processors that it
 * looks for work for, and makes no pause between: each of those is a first look. An interrupt that asks
 * meanwhile has the count begin again, which only makes the wait longer.
 *
 * The pauses of such a wait are none that the host is told of (hosted_relax_counted()): it ends here.
 */
bool hosted_looked_long(int cpu)
{
	unsigned long *relaxes = &hosted_stack_end()[-HOSTED_STACK_RELAXES];
	struct looks *mine = raw_cpu_ptr(&hosted_looks);
	unsigned int all;

	WRITE_ONCE(mine->all, mine->all + 1);
	if (mine->cpu != cpu || *relaxes != 1 || !mine->count) {
		mine->cpu = cpu;
		mine->count = 0;
		mine->its = READ_ONCE(per_cpu(hosted_looks.all, cpu));
	}
	*relaxes = 0;
	if (++mine->count < HOSTED_OWNER_LOOKS)
		return false;
	mine->count = 0;
	/* The next one begins from the start, whoever that one is. */
	all = READ_ONCE(per_cpu(hosted_looks.all, cpu));
	return cpu == raw_smp_processor_id() || all == mine->its;
}
EXPORT_SYMBOL(hosted_looked_long);

#ifdef CONFIG_HOSTED_TEST_LOCK_WAIT
unsigned int hosted_test_looks(int cpu)
{
	return READ_ONCE(per_cpu(hosted_looks.all, cpu));
}
#endif

/*
 * Locks of tasks: a mutex, a semaphore. Who waits for one is switched away from, and its processor runs
 * something else, so nobody sleeps on the host for the holder. Before that it waits awake for as long as the
 * holder seems to run (hosted_looked_long()). But the holder may have it in the kernel's
 * code in its compartment, where it runs as the host has its process run.
 *
 * Such a holder took the lock in the call it is in: a task that sleeps leaves its compartment, and does the
 * rest of its call in the kernel's process. So whoever has a lock is in its compartment as the waiter goes
 * to sleep, or is not there at all until it let go of the lock. A lock that somebody else was faster to
 * take wakes the waiter first, which looks here again as it goes back to sleep.
 */

/* What kind of lock it is. All of them are at multiples of 8. */
#define SLEEPS_FOR_MUTEX	0UL
#define SLEEPS_FOR_RWSEM	1UL
#define SLEEPS_FOR_ANY		2UL	/* it does not say who has it */
#define SLEEPS_FOR_KIND		3UL

/* What the kernel has below the holder in a mutex (kernel/locking/mutex.h) and in a semaphore (rwsem.c). */
#define MUTEX_MARKS		7UL
#define RWSEM_MARKS		3UL
#define RWSEM_READS		1UL

static void sleep_begins(void *data, void *lock, unsigned int flags)
{
	unsigned long kind;

	/* Who spins looks by itself, and a lock of PI's is held by a program's own code. */
	if (flags & (LCB_F_SPIN | LCB_F_RT))
		return;
	if (flags & LCB_F_MUTEX)
		kind = SLEEPS_FOR_MUTEX;
	else if (flags && !(flags & LCB_F_PERCPU))
		kind = SLEEPS_FOR_RWSEM;
	else
		kind = SLEEPS_FOR_ANY;
	current->thread.sleeps_for = (unsigned long)lock | kind;
}

static void sleep_ends(void *data, void *lock, int error)
{
	/* A lock that spins may end its wait meanwhile, in an interrupt. */
	if ((current->thread.sleeps_for & ~SLEEPS_FOR_KIND) == (unsigned long)lock)
		current->thread.sleeps_for = 0;
}

#ifdef CONFIG_HOSTED_TEST_LOCK_WAIT
/* The task that the test has sleep, and whom that one went to sleep for last (kernel/lock_wait_test.c). */
struct task_struct *hosted_test_sleeper, *hosted_slept_for;

static void slept_for(const struct task_struct *sleeper, struct task_struct *holder)
{
	/* Others sleep for locks of their own meanwhile, on every processor. */
	if (sleeper == READ_ONCE(hosted_test_sleeper))
		WRITE_ONCE(hosted_slept_for, holder);
}
#else
static inline void slept_for(const struct task_struct *sleeper, struct task_struct *holder) { }
#endif

/* Has the host run `task`, which is `cpu`'s, if it is in the kernel's code in its compartment. */
static void have_run(struct task_struct *task, unsigned int cpu)
{
#ifdef CONFIG_HOSTED_DOOR
	if (READ_ONCE(task->thread.door.state) != HOSTED_DOOR_INSIDE)
		return;
	/* Said first, for a thread that is just about to be through with its call. */
	WRITE_ONCE(task->thread.wanted, true);
	if (!hosted_host->processor_run(cpu))
		WRITE_ONCE(task->thread.wanted, false);
#endif
}

/*
 * Called with interrupts off, which keeps every task there that has a lock now, and with the lock of this
 * processor's run queue: two processors that each waited for the other's here would do so for ever.
 */
void hosted_sleeps_for(struct task_struct *task)
{
	unsigned long said = task->thread.sleeps_for, owner = 0;
	unsigned long kind = said & SLEEPS_FOR_KIND;
	void *lock = (void *)(said & ~SLEEPS_FOR_KIND);
	struct task_struct *holder;
	unsigned int cpu;

	if (!hosted_host->inside && !IS_ENABLED(CONFIG_HOSTED_TEST_LOCK_WAIT))
		return;
	if (kind == SLEEPS_FOR_MUTEX) {
		owner = atomic_long_read(&((struct mutex *)lock)->owner) & ~MUTEX_MARKS;
	} else if (kind == SLEEPS_FOR_RWSEM) {
		owner = atomic_long_read(&((struct rw_semaphore *)lock)->owner);
		/* Of those that read, it names one. */
		owner = owner & RWSEM_READS ? 0 : owner & ~RWSEM_MARKS;
	}
	if (owner) {
		holder = (struct task_struct *)owner;
		if (READ_ONCE(holder->on_cpu)) {
			slept_for(task, holder);
			have_run(holder, task_cpu(holder));
		}
		return;
	}
	if (kind == SLEEPS_FOR_MUTEX)
		return;
	/* A holder that is in its compartment was switched to before it took the lock. */
	for_each_online_cpu(cpu) {
		holder = READ_ONCE(per_cpu(hosted_runs, cpu));
		if (holder && cpu != smp_processor_id()) {
			slept_for(task, holder);
			have_run(holder, cpu);
		}
	}
}

static int __init look_at_sleepers(void)
{
	int error = register_trace_contention_begin(sleep_begins, NULL);

	return error ?: register_trace_contention_end(sleep_ends, NULL);
}
early_initcall(look_at_sleepers);
