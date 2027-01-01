/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_LOCK_WAIT_H
#define _ASM_HOSTED_LOCK_WAIT_H

/*
 * Locks whose waiters sleep on the host (CONFIG_HOSTED_LOCK_WAIT, kernel/lock_wait.c). The word of a
 * spinlock, and all that is done to it, is that of asm/change_queue.h, which the host and every other
 * kernel of the core have as well. Taking it and letting go of it are full barriers, so nothing is
 * needed for smp_mb__after_spinlock().
 */

#include <linux/atomic.h>
#include <linux/types.h>
#include <asm-generic/spinlock_types.h>
#include <asm/stack.h>
#include <asm/vdso/processor.h>

/* What asm/change_queue.h asks of the kernel for a lock. */
#define HOSTED_THIS_CPU	hosted_this_cpu
#define HOSTED_IRQS_ON	hosted_irqs_on
#define HOSTED_PAUSE()	hosted_pause()
#ifdef CONFIG_HOSTED_ARM64
/* The kernel puts a barrier on each side of raw_cmpxchg(). */
#define HOSTED_LOCK_EXCHANGE(word, old, new)	raw_cmpxchg(word, old, new)
#define HOSTED_LOCK_SET_SLEEPS(word)						\
do {										\
	smp_mb__before_atomic();						\
	arch_atomic_or(HOSTED_LOCK_SLEEPS, (atomic_t *)(word));			\
	smp_mb__after_atomic();							\
} while (0)
#endif

#include <asm/change_queue.h>

/* The word of a spinlock. */
#define hosted_lock_word(lock)	((u32 *)&(lock)->val.counter)

#ifdef CONFIG_HOSTED_TEST_ONE_PROCESSOR
/*
 * Ends the kernel where a processor's number is used by two at once, or where `word`, if there is one, is let
 * go of by who does not have it (kernel/one_processor.c).
 */
void hosted_test_one(const unsigned int *word);
#else
static __always_inline void hosted_test_one(const unsigned int *word)
{
}
#endif

#ifdef CONFIG_HOSTED_TEST_PAGES_USED
/* Ends the kernel where what was written to the lists of free pages under this lock is not there (mm/used.c). */
void hosted_test_lists(const u32 *word);
#else
static __always_inline void hosted_test_lists(const u32 *word)
{
}
#endif

static __always_inline int arch_spin_trylock(arch_spinlock_t *lock)
{
	hosted_test_one(NULL);
	return hosted_lock_try(hosted_lock_word(lock), hosted_lock_me);
}

static __always_inline void arch_spin_lock(arch_spinlock_t *lock)
{
	hosted_test_one(NULL);
	hosted_lock_take(hosted_lock_word(lock), hosted_lock_me);
}

static __always_inline void arch_spin_unlock(arch_spinlock_t *lock)
{
	hosted_test_one(hosted_lock_word(lock));
	hosted_test_lists(hosted_lock_word(lock));
	hosted_lock_let_go(hosted_lock_word(lock), hosted_lock_me);
}

static __always_inline int arch_spin_value_unlocked(arch_spinlock_t lock)
{
	/* Who changes what is beside a lock without it leaves what the word says of those that wait. */
	return !(lock.val.counter & HOSTED_LOCK_OWNER);
}

static __always_inline int arch_spin_is_locked(arch_spinlock_t *lock)
{
	return (hosted_lock_seen(hosted_lock_word(lock)) & HOSTED_LOCK_OWNER) != 0;
}

/* One that waits awake is not in the word yet. It is for a moment only. */
static __always_inline int arch_spin_is_contended(arch_spinlock_t *lock)
{
	return hosted_lock_seen(hosted_lock_word(lock)) > HOSTED_LOCK_OWNER;
}

#define arch_spin_trylock	arch_spin_trylock
#define arch_spin_lock		arch_spin_lock
#define arch_spin_unlock	arch_spin_unlock
#define arch_spin_is_locked	arch_spin_is_locked
#define arch_spin_is_contended	arch_spin_is_contended

/*
 * The lock of one writer or many readers, of the same type as the generic one:
 *
 *   bits 0 to 13   the processor that writes, plus 1
 *   bit 14         a writer waits: no reader comes in but in an interrupt
 *   bit 15         somebody sleeps, or may
 *   from bit 16    how many read
 *
 * All but one of those that wait are in the queue of `wait_lock`, so they come in its order. Which
 * processors read is in a word of each processor's own (kernel/lock_wait.c), where a writer that
 * waits finds whom to have run.
 */
void arch_read_lock(arch_rwlock_t *lock);
int arch_read_trylock(arch_rwlock_t *lock);
void arch_read_unlock(arch_rwlock_t *lock);
void arch_write_lock(arch_rwlock_t *lock);
int arch_write_trylock(arch_rwlock_t *lock);
void arch_write_unlock(arch_rwlock_t *lock);

#define arch_rwlock_is_contended(lock)	arch_spin_is_locked(&(lock)->wait_lock)

/*
 * `task` is switched away from, asleep for a lock of tasks (thread_struct's `sleeps_for`). Whoever has it
 * may be in the kernel's code in its compartment, and the host may keep it from running.
 */
struct task_struct;
void hosted_sleeps_for(struct task_struct *task);
extern struct task_struct *hosted_test_sleeper, *hosted_slept_for;

/*
 * Who wants a mutex or a semaphore waits awake while the task that has it is on a processor (owner_on_cpu()),
 * as that is mostly through with it before a sleep has even begun. But the processor is a thread of the
 * host's, which may keep it from running or have it wait for a disk, and says so to nobody. So it is taken
 * for one that does not run once it was looked at this often with nothing but a pause between: about
 * as long as sleeping and being woken takes. One that looks at another itself meanwhile runs, and waits for its
 * turn as this one does: those that wait for one semaphore stand in a row, each behind the one before.
 */
#define HOSTED_OWNER_LOOKS	(HOSTED_RELAXES / 2)
bool hosted_looked_long(int cpu);
/* How often `cpu` looked at another processor so, as it counts itself. For kernel/lock_wait_test.c. */
unsigned int hosted_test_looks(int cpu);
#define vcpu_is_preempted	hosted_looked_long

#endif
