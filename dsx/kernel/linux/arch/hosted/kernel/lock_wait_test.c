// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * xfr33_a_lock_keeps_all_but_one_out_and_nobody_waits_for_ever
 *
 * Four tasks for each processor want one lock, and hold it long enough at times that the others sleep.
 * Meanwhile a task on each of some processors takes and lets go of it without a pause, until all the
 * others had it as often as they are to: had one of those to wait for ever, the test would not end.
 * It says how often a waiter was passed by at most, from before it asked for the lock. The limit that
 * asm/change_queue.h names begins later, when the waiter has a place: what came while it still waited awake, and
 * while an interrupt or the host kept it from asking, is counted here too. A waiter that the host stops then is
 * passed by for as long as that lasts, which says little by itself. So it also says how long the longest wait was
 * and how often that one was passed by, how many waits took more than a millisecond, and for how long a processor
 * stood still at most that waited for nothing: a wait can last that long whatever a lock does.
 *
 * Then what a lock costs that nobody else wants, beside the generic one, in the same loop and without what a test
 * kernel looks at beside a lock (hosted_test_one(), hosted_test_lists()).
 *
 * xfr33_a_lock_that_is_free_can_be_had_by_who_only_tries
 *
 * Whatever a lock's word says of others that wait, who tries it has it where nobody else does, and a count beside it
 * is changed without it. That says nothing more once nobody waits.
 *
 * xfr33_who_sleeps_for_a_lock_of_tasks_finds_who_has_it
 *
 * A task on another processor has a mutex, or a semaphore as its writer or as a reader, until somebody
 * sleeps for it: who does looked for the holder and found that task. Before it lets go it sleeps for a lock of
 * another task itself, as others do all the time: that is not taken for what the first one found.
 */

#include <linux/completion.h>
#include <linux/delay.h>
#include <linux/init.h>
#include <linux/kthread.h>
#include <linux/ktime.h>
#include <linux/mutex.h>
#include <linux/rwsem.h>
#include <linux/sched/task.h>
#include <linux/spinlock.h>

#define __no_arch_spinlock_redefine
#include <asm-generic/ticket_spinlock.h>

#define TASKS	4
#define ROUNDS	2000
#define PAIRS	1000000

static DEFINE_SPINLOCK(one);
static DEFINE_RWLOCK(many);
static unsigned long turns, first, second;
static int inside;
/* Of the waits for the first lock, changed by who has it. */
static u64 longest;
static unsigned long longest_passed, slow;
/* The longest time between two looks at the clock of a processor that did nothing else. */
static atomic64_t stood = ATOMIC64_INIT(0);
static atomic_t wrongs = ATOMIC_INIT(0), left = ATOMIC_INIT(0), most = ATOMIC_INIT(0);
static DECLARE_COMPLETION(done);

static void take_turn(bool waits)
{
	unsigned long before, passed;
	u64 began, took;
	int seen;

	/* Another task of the processor may run for long otherwise before this one asks. */
	preempt_disable();
	began = ktime_get_ns();
	before = READ_ONCE(turns);
	spin_lock(&one);
	took = ktime_get_ns() - began;
	preempt_enable();
	if (inside++)
		atomic_inc(&wrongs);
	passed = turns++ - before;
	if (waits) {
		seen = atomic_read(&most);
		while (passed > seen && !atomic_try_cmpxchg(&most, &seen, passed))
			;
		if (took > NSEC_PER_MSEC)
			slow++;
		if (took > longest) {
			longest = took;
			longest_passed = passed;
		}
		if (!(turns % 64))
			udelay(200);
	}
	/* A lock the processor has is not taken again, whatever a redone one is given. */
	if (spin_trylock(&one))
		atomic_inc(&wrongs);
	inside--;
	spin_unlock(&one);
}

/* Looks at the clock for a while, and at nothing else. */
static void stands(void)
{
	u64 began, last, now, gap = 0;
	s64 seen;

	preempt_disable();
	began = last = ktime_get_ns();
	do {
		now = ktime_get_ns();
		gap = max(gap, now - last);
		last = now;
	} while (now - began < 50 * NSEC_PER_USEC);
	preempt_enable();
	seen = atomic64_read(&stood);
	while ((s64)gap > seen && !atomic64_try_cmpxchg(&stood, &seen, gap))
		;
}

static int waits(void *unused)
{
	int i;

	for (i = 0; i < ROUNDS; i++) {
		take_turn(true);
		if (i % 16 == 0) {
			write_lock(&many);
			first++;
			if (i % 256 == 0)
				udelay(100);
			second++;
			write_unlock(&many);
			stands();
		} else {
			read_lock(&many);
			if (READ_ONCE(first) != READ_ONCE(second))
				atomic_inc(&wrongs);
			read_unlock(&many);
		}
		cond_resched();
	}
	if (atomic_dec_and_test(&left))
		complete(&done);
	return 0;
}

static int hogs(void *unused)
{
	while (!kthread_should_stop()) {
		take_turn(false);
		cond_resched();
	}
	return 0;
}

static void __init cost(void)
{
	arch_spinlock_t own = __ARCH_SPIN_LOCK_UNLOCKED, generic = __ARCH_SPIN_LOCK_UNLOCKED;
	u64 began, ours, theirs;
	int i;

	preempt_disable();
	began = ktime_get_ns();
	for (i = 0; i < PAIRS; i++) {
		hosted_lock_take(hosted_lock_word(&own), hosted_lock_me);
		hosted_lock_let_go(hosted_lock_word(&own), hosted_lock_me);
	}
	ours = ktime_get_ns() - began;
	began = ktime_get_ns();
	for (i = 0; i < PAIRS; i++) {
		ticket_spin_lock(&generic);
		ticket_spin_unlock(&generic);
	}
	theirs = ktime_get_ns() - began;
	preempt_enable();
	pr_info("hosted_locks: a lock nobody else wants takes %llu ps, the generic one %llu ps\n",
		ours / (PAIRS / 1000), theirs / (PAIRS / 1000));
}

static const char *__init tries(void)
{
	static const u32 marks[] = {
		0, HOSTED_LOCK_SLEEPS, HOSTED_LOCK_SLEEPS | HOSTED_LOCK_AWAKE,
		HOSTED_LOCK_SLEEPS | HOSTED_LOCK_COUNTS | 3 << HOSTED_LOCK_NEXT,
		HOSTED_LOCK_SLEEPS | HOSTED_LOCK_AWAKE | HOSTED_LOCK_COUNTS |
			(HOSTED_LOCK_PASSES - 1) << HOSTED_LOCK_NEXT,
	};
	const char *wrong = NULL;
	unsigned int at, turn;

	preempt_disable();
	for (at = 0; at < ARRAY_SIZE(marks) && !wrong; at++) {
		arch_spinlock_t lock = __ARCH_SPIN_LOCK_UNLOCKED;

		atomic_set(&lock.val, marks[at]);
		if (!arch_spin_value_unlocked(lock))
			wrong = "a lock that nobody has is taken for one that somebody has";
		for (turn = 0; turn <= HOSTED_LOCK_PASSES && !wrong; turn++) {
			if (!arch_spin_trylock(&lock))
				wrong = "who only tries does not get a lock that nobody has";
			else if (arch_spin_trylock(&lock) || arch_spin_value_unlocked(lock))
				wrong = "a lock was had twice";
			else
				arch_spin_unlock(&lock);
		}
		if (!wrong && atomic_read(&lock.val))
			wrong = "a lock says that others wait, and nobody does";
	}
	preempt_enable();
	return wrong;
}

static DEFINE_MUTEX(only);
static DECLARE_RWSEM(shared);
static DECLARE_COMPLETION(has);
static DEFINE_MUTEX(other);
static DECLARE_COMPLETION(has_other);
/* Where the one that waits was, and nobody of the test is while it is asleep. */
static unsigned int free_cpu;

static void until_asleep(struct task_struct *waiter)
{
	while (!READ_ONCE(waiter->thread.sleeps_for) || READ_ONCE(waiter->on_cpu))
		cpu_relax();
}

/* Has the other lock until the task `waiter` is asleep for it. */
static int holds_other(void *waiter)
{
	mutex_lock(&other);
	preempt_disable();
	complete(&has_other);
	until_asleep(waiter);
	preempt_enable();
	mutex_unlock(&other);
	return 0;
}

/* The running task sleeps for a lock that another one has. */
static void sleeps_for_other(void)
{
	struct task_struct *task;

	reinit_completion(&has_other);
	task = kthread_create_on_cpu(holds_other, current, free_cpu, "hosted_other/%u");
	if (IS_ERR(task))
		panic("hosted_locks: no task for the test\n");
	wake_up_process(task);
	wait_for_completion(&has_other);
	mutex_lock(&other);
	mutex_unlock(&other);
}

/* Has the lock of the kind `which` until the one that waits for it is asleep. */
static int holds(void *which)
{
	struct task_struct *waiter = READ_ONCE(hosted_test_sleeper);

	switch ((long)which) {
	case 0:
		mutex_lock(&only);
		break;
	case 1:
		down_write(&shared);
		break;
	default:
		down_read(&shared);
	}
	/* On its processor until then, which the waiter is not on. */
	preempt_disable();
	complete(&has);
	/* Asleep for the lock, and not for the word above any more. */
	until_asleep(waiter);
	preempt_enable();
	sleeps_for_other();
	switch ((long)which) {
	case 0:
		mutex_unlock(&only);
		break;
	case 1:
		up_write(&shared);
		break;
	default:
		up_read(&shared);
	}
	return 0;
}

static bool __init finds_the_holder(void)
{
	unsigned int here = get_cpu(), there = cpumask_any_but(cpu_online_mask, here);
	bool found = true;
	long which;

	put_cpu();
	if (there >= nr_cpu_ids)
		return true;
	if (set_cpus_allowed_ptr(current, cpumask_of(here)))
		return false;
	free_cpu = here;
	WRITE_ONCE(hosted_test_sleeper, current);
	for (which = 0; which < 3; which++) {
		struct task_struct *holder;

		reinit_completion(&has);
		holder = kthread_create_on_cpu(holds, (void *)which, there, "hosted_holds/%u");
		if (IS_ERR(holder)) {
			found = false;
			break;
		}
		get_task_struct(holder);
		wake_up_process(holder);
		wait_for_completion(&has);
		/* To make the task may have taken a sleep for another lock. */
		WRITE_ONCE(hosted_slept_for, NULL);
		if (which == 0) {
			mutex_lock(&only);
			mutex_unlock(&only);
		} else {
			down_write(&shared);
			up_write(&shared);
		}
		/* A semaphore that is read names nobody for sure: all that run are looked at, the last one last. */
		if (which < 2 ? READ_ONCE(hosted_slept_for) != holder : !READ_ONCE(hosted_slept_for))
			found = false;
		put_task_struct(holder);
	}
	WRITE_ONCE(hosted_test_sleeper, NULL);
	set_cpus_allowed_ptr(current, cpu_possible_mask);
	return found && !current->thread.sleeps_for;
}

#ifdef HOSTED_OWNER_LOOKS
/*
 * nfr4_who_waits_awake_for_a_holder_gives_up_after_a_while
 *
 * Whoever only looks at a processor finds it running each time, and who does nothing but wait for it does
 * so until it has looked long enough, and then again from the start.
 *
 * The processor looked at is the test's own: what another one does meanwhile would count for it.
 */
static bool __init gives_up(void)
{
	unsigned int looks, times;
	bool only_looks = true, waits = true;
	unsigned long flags;
	int cpu;

	/* An interrupt may look for itself. */
	local_irq_save(flags);
	cpu = raw_smp_processor_id();
	cpu_relax();
	cpu_relax();
	for (looks = 0; looks < 2 * HOSTED_OWNER_LOOKS; looks++)
		only_looks &= !vcpu_is_preempted(cpu);
	cpu_relax();
	cpu_relax();
	for (times = 0; times < 2; times++) {
		for (looks = 1; !vcpu_is_preempted(cpu) && looks < 4 * HOSTED_OWNER_LOOKS; looks++)
			cpu_relax();
		waits &= looks == HOSTED_OWNER_LOOKS;
		cpu_relax();
	}
	local_irq_restore(flags);
	return only_looks && waits;
}

/*
 * nfr4_who_stands_in_a_row_waits_awake_while_the_one_before_does
 *
 * Another processor waits awake itself. Who waits behind it does so for as long as that one does, and no longer.
 *
 * The host may keep the other one from running at any time, and the kernel may have it run another task: to give up is
 * right then. So nothing here goes by how long anything takes. The other one counts how often it looked, and this one
 * reads that around each wait: it may not give up where the other one looked in between, and has to where it did not.
 */
static int looks_on(void *unused)
{
	while (!kthread_should_stop()) {
		/* It never waits for this one: nobody but this task looks at it. */
		(void)vcpu_is_preempted(raw_smp_processor_id());
		cpu_relax();
		cond_resched();
	}
	return 0;
}

static const char *__init waits_in_a_row(void)
{
	unsigned int cpu, looks, before, after_first, before_last, after, stayed = 0;
	const char *wrong = NULL;
	struct task_struct *other;
	unsigned long flags;
	bool gives_up;

	/* The test may have only one processor: there is no row then. */
	cpu = cpumask_any_but(cpu_online_mask, raw_smp_processor_id());
	if (cpu >= nr_cpu_ids)
		return NULL;
	other = kthread_create_on_cpu(looks_on, NULL, cpu, "hosted_looks/%u");
	if (IS_ERR(other))
		return "no task to wait behind";
	wake_up_process(other);
	/* Until it was seen to look in the middle of a wait, however long it takes to run. */
	while (!wrong && stayed < 16) {
		cond_resched();
		local_irq_save(flags);
		/* This task may have come to that processor itself. */
		if (raw_smp_processor_id() == cpu) {
			local_irq_restore(flags);
			schedule_timeout_uninterruptible(1);
			continue;
		}
		/* More than one pause: a wait begins. */
		cpu_relax();
		cpu_relax();
		before = hosted_test_looks(cpu);
		gives_up = vcpu_is_preempted(cpu);
		after_first = hosted_test_looks(cpu);
		for (looks = 1; looks < HOSTED_OWNER_LOOKS - 1 && !gives_up; looks++) {
			cpu_relax();
			gives_up = vcpu_is_preempted(cpu);
		}
		if (gives_up) {
			local_irq_restore(flags);
			wrong = "who waits behind another gives up before it looked long enough";
			break;
		}
		before_last = hosted_test_looks(cpu);
		cpu_relax();
		gives_up = vcpu_is_preempted(cpu);
		after = hosted_test_looks(cpu);
		local_irq_restore(flags);
		if (gives_up && after_first != before_last)
			wrong = "who waits behind one that waits awake goes to sleep all the same";
		else if (!gives_up && before == after)
			wrong = "who waits behind one that does nothing does not go to sleep";
		else if (!gives_up)
			stayed++;
	}
	kthread_stop(other);
	return wrong;
}
#else
static bool __init gives_up(void)
{
	return true;
}

static const char *__init waits_in_a_row(void)
{
	return NULL;
}
#endif

static int __init lock_wait_test(void)
{
	bool found = finds_the_holder();
	struct task_struct *hog[4] = {};
	unsigned int cpu, count = 0;
	const char *wrong = NULL;
	unsigned long wanted = ROUNDS * TASKS * num_online_cpus();

	atomic_set(&left, TASKS * num_online_cpus());
	/* On half of the processors at most: the others are to get there. */
	for_each_online_cpu(cpu) {
		if (count >= min_t(unsigned int, ARRAY_SIZE(hog), num_online_cpus() / 2))
			break;
		hog[count] = kthread_create_on_cpu(hogs, NULL, cpu, "hosted_hog/%u");
		if (!IS_ERR(hog[count]))
			wake_up_process(hog[count++]);
	}
	for_each_online_cpu(cpu) {
		int i;

		for (i = 0; i < TASKS; i++) {
			struct task_struct *task;

			task = kthread_create_on_cpu(waits, NULL, cpu, "hosted_waits/%u");
			if (IS_ERR(task))
				panic("hosted_locks: no task for the test\n");
			wake_up_process(task);
		}
	}
	wait_for_completion(&done);
	while (count)
		kthread_stop(hog[--count]);
	if (atomic_read(&wrongs))
		wrong = "two had a lock at once, or one took what it had";
	else if (turns < wanted)
		wrong = "a turn was lost";
	else if (atomic_read(&one.rlock.raw_lock.val) || atomic_read(&many.raw_lock.cnts))
		wrong = "a lock that nobody has or waits for is not free";
	else if (!found)
		wrong = "who slept for a lock of tasks did not find who has it";
	else if (tries())
		wrong = tries();
	else if (!gives_up())
		wrong = "who waits awake for a holder gives up at once, or never";
	else
		wrong = waits_in_a_row();
	cost();
	pr_info("hosted_locks: the longest wait took %llu ns and was passed by %lu times, and %lu waits took more than 1 ms; a processor that waited for nothing stood still for %llu ns at most\n",
		longest, longest_passed, slow, (u64)atomic64_read(&stood));
	pr_info("hosted_locks: %s: %s; %lu turns, and a waiter was passed by %d times at most\n",
		wrong ? "FAILED" : "PASSED", wrong ?: "each had its turns", turns,
		atomic_read(&most));
	return 0;
}
late_initcall_sync(lock_wait_test);
