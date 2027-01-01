// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Limits on processor time (RLIMIT_CPU, ITIMER_PROF, ITIMER_VIRTUAL and the timers on a clock of
 * processor time) where the host lets guest threads go (HOSTED_LEFT_AWAY).
 *
 * Linux looks at these limits as it ticks, on the task that runs. A thread that was let go has no
 * task that runs: its time is counted once it asks for something (hosted_ran_away), and one that
 * only computes never does. So the host is asked to ring once the process ran for long enough
 * (guest_alarm), on the clock it has of the process. The threads are taken back then, their time is
 * counted, and Linux's own code finds what is due. Nothing is asked of the host for a process
 * without a limit, and nothing here looks on a timer. The share of the processors that a cgroup may
 * use (kernel/quota.c) has the host ring the same way.
 *
 * When to ring, for a process: everything it ran until `from`, on the host's clock of it, is
 * counted. What is left to its limit then, less what the kernel ran for it since, is the soonest
 * that the limit can be reached. `from` is a moment at which no thread was away, or at which all
 * that were have been taken back since (a sweep). The host's clock also counts what its own process
 * does for the guest, so a ring may come too soon: what is left is asked for then.
 */

#include <linux/atomic.h>
#include <linux/hrtimer.h>
#include <linux/init_task.h>
#include <linux/kernel_stat.h>
#include <linux/moduleparam.h>
#include <linux/overflow.h>
#include <linux/pid.h>
#include <linux/posix-timers.h>
#include <linux/rcupdate.h>
#include <linux/sched/cputime.h>
#include <linux/sched/signal.h>
#include <linux/sched/task.h>
#include <linux/slab.h>
#include <linux/syscalls.h>
#include <linux/thread_info.h>
#include <linux/wait.h>

#include <asm/host.h>
#include <asm/pass.h>
#include <asm/processor.h>
#include <asm/wraps_call.h>

#define NONE	U64_MAX

/* What the kernel keeps for a process that has, or had, a limit, with its first thread. */
struct hosted_limits {
	/* What its threads ran away from here, counted since this was made. */
	atomic64_t ran;
	/*
	 * Under the process's siglock from here on. All it ran until `from` on the host's clock is
	 * counted, and `ran` was `before` then or less later: only if `known`.
	 */
	u64 from;
	u64 before;
	bool known;
	/* The sweep that goes on began at `sweep`, and so many threads were not counted since. */
	unsigned int owed;
	u64 sweep;
	/* When the host rings, NONE for never. */
	u64 rings;
};

/* Who waits for a sweep to end. */
static DECLARE_WAIT_QUEUE_HEAD(swept_wait);

/* How often the host was asked to ring, for the tests and whoever looks for a cause. */
static unsigned long armed;
module_param(armed, ulong, 0400);

static bool none_left(const struct posix_cputimers *timers)
{
	return READ_ONCE(timers->bases[CPUCLOCK_PROF].nextevt) == NONE &&
	       READ_ONCE(timers->bases[CPUCLOCK_VIRT].nextevt) == NONE &&
	       READ_ONCE(timers->bases[CPUCLOCK_SCHED].nextevt) == NONE;
}

bool hosted_limited(void)
{
	return READ_ONCE(current->signal->posix_cputimers.timers_active) ||
	       !none_left(&current->posix_cputimers);
}

/* What is left to the first of `timers`, of who ran for `own`, `host` and `both`. */
static u64 left_of(const struct posix_cputimers *timers, u64 own, u64 host, u64 both)
{
	const u64 ran[] = {
		[CPUCLOCK_PROF]		= own + host,
		[CPUCLOCK_VIRT]		= own,
		[CPUCLOCK_SCHED]	= both,
	};
	u64 left = NONE;
	int clock;

	for (clock = 0; clock < ARRAY_SIZE(ran); clock++) {
		u64 next = READ_ONCE(timers->bases[clock].nextevt);

		if (next != NONE)
			left = min(left, next > ran[clock] ? next - ran[clock] : 0);
	}
	return left;
}

/* Has the host ring at `at` for the process of `task`, unless it does so by then anyway. */
static void ring_at(struct task_struct *task, struct hosted_limits *limits, u64 at)
{
	/* The kernel's own look at a limit comes with its tick, so a tick makes no difference. */
	if (at >= limits->rings || limits->rings - at < TICK_NSEC)
		return;
	if (hosted_host->guest_alarm(current->thread.guest, task_tgid_nr(task), max(at, 1ULL))) {
		pr_err_once("hosted: the host does not tell when a process ran for its time: limits on processor time come late\n");
		return;
	}
	limits->rings = at;
	atomic_long_inc((atomic_long_t *)&armed);
}

/* Has the host ring for the limit of the current process, if it is known when. Under siglock. */
static void look(struct hosted_limits *limits)
{
	struct signal_struct *signal = current->signal;
	struct task_cputime_atomic *ran = &signal->cputimer.cputime_atomic;
	u64 left, since, at;

	if (!limits->known || !READ_ONCE(signal->posix_cputimers.timers_active) ||
	    !current->thread.guest)
		return;
	/*
	 * Read before what is counted of the process: a thread's time is counted there first and
	 * then here. Less here has the host ring too soon, and never too late.
	 */
	since = atomic64_read(&limits->ran) - limits->before;
	smp_rmb();
	left = left_of(&signal->posix_cputimers, atomic64_read(&ran->utime),
		       atomic64_read(&ran->stime), atomic64_read(&ran->sum_exec_runtime));
	if (left == NONE || check_add_overflow(limits->from + since, left, &at))
		return;
	ring_at(current, limits, at);
}

/* Has the host take `task` back from where its thread runs, to pass by hosted_limits_enter(). */
static void take_back(struct task_struct *task)
{
	/* The task sees the one or this the other (guest_away): both have a barrier in between. */
	set_tsk_thread_flag(task, TIF_NOTIFY_RESUME);
	smp_mb__after_atomic();
	if (READ_ONCE(task->thread.away)) {
		wake_up_state(task, TASK_INTERRUPTIBLE);
		/* Its processor may still be near the thread. */
		kick_process(task);
	}
}

/* Every thread of the process of `task` that is away comes back. Under its siglock. */
static void take_all_back(struct task_struct *task)
{
	struct task_struct *thread;

	for_each_thread(task, thread)
		if (READ_ONCE(thread->thread.away))
			take_back(thread);
}

/* Every thread that was away when the sweep began was counted since. Under siglock. */
static void swept(struct hosted_limits *limits)
{
	if (limits->sweep) {
		limits->from = limits->sweep;
		limits->before = atomic64_read(&limits->ran);
		limits->known = true;
		limits->sweep = 0;
	}
	if (wq_has_sleeper(&swept_wait))
		wake_up_all(&swept_wait);
}

/*
 * Has what the threads of the process of `task` ran until now counted, but for the current one,
 * whose time is. Under its siglock.
 *
 * What a thread ran by the time the host's clock is read here, it ran after its task said that it
 * goes away, which is therefore seen.
 */
static void sweep(struct task_struct *task, struct hosted_limits *limits)
{
	struct task_struct *thread;

	/* Only a thread of the process can ask for its clock. A sweep that goes on is part of this. */
	if (same_thread_group(task, current) && current->thread.guest)
		limits->sweep = hosted_host->guest_clock(current->thread.guest);
	else if (!limits->owed)
		limits->sweep = 0;
	for_each_thread(task, thread) {
		if (thread == current ||
		    cmpxchg(&thread->thread.away, HOSTED_AWAY, HOSTED_AWAY_OWED) != HOSTED_AWAY)
			continue;
		limits->owed++;
		take_back(thread);
	}
	if (!limits->owed)
		swept(limits);
}

/* The record of the process of `task`, made when there is none yet. */
static struct hosted_limits *limits_of(struct task_struct *task)
{
	struct hosted_limits **place = &task->group_leader->thread.limits;
	struct hosted_limits *limits = smp_load_acquire(place), *made;

	if (limits)
		return limits;
	made = kzalloc(sizeof(*made), GFP_KERNEL | __GFP_NOFAIL);
	made->rings = NONE;
	limits = cmpxchg(place, NULL, made);
	if (!limits)
		return made;
	kfree(made);
	return limits;
}

void hosted_limits_prepare(void)
{
	if (hosted_host->passes && unlikely(hosted_limited()))
		limits_of(current);
}

bool hosted_limits_enter(void)
{
	struct hosted_limits *limits;

	if (!hosted_host->passes || likely(!hosted_limited()))
		return false;
	/* One that came as the record was not there yet: hosted_limits_prepare() makes it. */
	limits = smp_load_acquire(&current->group_leader->thread.limits);
	if (!limits)
		return true;
	run_posix_cpu_timers();
	if (read_thread_flags() & (_TIF_SIGPENDING | _TIF_NOTIFY_SIGNAL | _TIF_NOTIFY_RESUME))
		return true;
	spin_lock(&current->sighand->siglock);
	if (READ_ONCE(current->signal->posix_cputimers.timers_active)) {
		if (!limits->known && !limits->owed)
			sweep(current, limits);
		look(limits);
	}
	/* A limit of this thread alone: the clock of the process runs no slower than its own. */
	if (!none_left(&current->posix_cputimers)) {
		u64 own, host, left, at;

		task_cputime(current, &own, &host);
		left = left_of(&current->posix_cputimers, own, host, current->se.sum_exec_runtime);
		if (!check_add_overflow((u64)hosted_host->guest_clock(current->thread.guest), left,
					&at))
			ring_at(current, limits, at);
	}
	spin_unlock(&current->sighand->siglock);
	return false;
}

void hosted_limits_call_back(struct task_struct *task)
{
	if (!(task->flags & PF_KTHREAD))
		take_back(task);
}

void hosted_quota_prepare(void)
{
	limits_of(current);
}

bool hosted_quota_enter(void)
{
	struct hosted_limits *limits;

	if (likely(!hosted_quota()))
		return true;
	limits = smp_load_acquire(&current->group_leader->thread.limits);
	if (!limits)
		return false;
	spin_lock(&current->sighand->siglock);
	ring_at(current, limits, hosted_host->guest_clock(current->thread.guest) + TICK_NSEC);
	spin_unlock(&current->sighand->siglock);
	return true;
}

void hosted_limits_ran(struct task_struct *task, u64 ran)
{
	struct hosted_limits *limits = smp_load_acquire(&task->group_leader->thread.limits);

	/*
	 * What a thread ran in a call the kernel had it make is not told apart from the kernel's own
	 * time: that call may have begun before the last sweep, which does not break it off.
	 */
	if (limits && READ_ONCE(task->thread.away)) {
		smp_mb__before_atomic();
		atomic64_add(ran, &limits->ran);
	}
}

void hosted_limits_due(void)
{
	if (likely(!hosted_limited()))
		return;
	/* As from a tick. */
	local_irq_disable();
	run_posix_cpu_timers();
	local_irq_enable();
}

void hosted_limits_back(void)
{
	struct hosted_limits *limits;
	unsigned long flags;

	if (xchg(&current->thread.away, HOSTED_HERE) != HOSTED_AWAY_OWED)
		return;
	limits = current->group_leader->thread.limits;
	spin_lock_irqsave(&current->sighand->siglock, flags);
	if (limits && limits->owed && !--limits->owed) {
		swept(limits);
		/* This thread may wait in the kernel from here on, and the others run. */
		look(limits);
	}
	spin_unlock_irqrestore(&current->sighand->siglock, flags);
}

void hosted_limits_tick(void)
{
	struct hosted_limits *limits;
	unsigned long flags;

	/* What the kernel runs for one thread brings the limit nearer for one that is away. */
	if (!hosted_host->passes || !current->mm || thread_group_empty(current) ||
	    !READ_ONCE(current->signal->posix_cputimers.timers_active))
		return;
	limits = smp_load_acquire(&current->group_leader->thread.limits);
	if (!limits || !lock_task_sighand(current, &flags))
		return;
	look(limits);
	unlock_task_sighand(current, &flags);
}

void hosted_limits_rung(void)
{
	unsigned long owners[16];
	unsigned long count, at;

	do {
		count = hosted_host->guests_rung(owners, ARRAY_SIZE(owners));
		for (at = 0; at < count && at < ARRAY_SIZE(owners); at++) {
			struct hosted_limits *limits;
			struct task_struct *task;
			unsigned long flags;

			rcu_read_lock();
			task = find_task_by_pid_ns(owners[at], &init_pid_ns);
			if (task && lock_task_sighand(task, &flags)) {
				limits = smp_load_acquire(&task->group_leader->thread.limits);
				if (limits) {
					limits->rings = NONE;
					limits->known = false;
					take_all_back(task);
				}
				unlock_task_sighand(task, &flags);
			}
			rcu_read_unlock();
		}
	} while (count == ARRAY_SIZE(owners));
}

void hosted_limits_end(void)
{
	struct hosted_limits *limits = current->group_leader->thread.limits;
	unsigned long flags;

	if (!limits)
		return;
	spin_lock_irqsave(&current->sighand->siglock, flags);
	limits->known = false;
	limits->owed = 0;
	limits->sweep = 0;
	limits->rings = NONE;
	spin_unlock_irqrestore(&current->sighand->siglock, flags);
	wake_up_all(&swept_wait);
	if (current->thread.guest)
		hosted_host->guest_alarm(current->thread.guest, task_tgid_nr(current), 0);
}

/* What a task has beside its own record goes with it, and a new one has none of its maker's, nor of its time. */
void arch_release_task_struct(struct task_struct *task)
{
	kfree(task->thread.limits);
	hosted_debug_release(&task->thread);
}

int arch_dup_task_struct(struct task_struct *to, struct task_struct *from)
{
	/*
	 * A guest at rest has some 800 threads. A record that is longer than a page takes two, so what few threads
	 * need is not in it. Kernels that are made to be tested or measured keep more there.
	 */
	BUILD_BUG_ON(IS_ENABLED(CONFIG_ANDROID_BINDER_IPC) && !IS_ENABLED(CONFIG_LOCKDEP) &&
		     !IS_ENABLED(CONFIG_HOSTED_TEST_SPENT) && !IS_ENABLED(CONFIG_HOSTED_TOUCHED) &&
		     !IS_ENABLED(CONFIG_MEM_ALLOC_PROFILING) && sizeof(struct task_struct) > PAGE_SIZE);
	*to = *from;
	to->thread.limits = NULL;
	hosted_debug_dup(&to->thread);
	to->thread.away = HOSTED_HERE;
	to->thread.absence = 0;
	to->thread.counted[0] = 0;
	to->thread.counted[1] = 0;
	to->thread.looked = 0;
	return 0;
}

/*
 * A limit was set for `task`, a thread or its process, maybe by another process or by a thread
 * that waits from here on. Those of its threads that are away know nothing of it: they come back,
 * and have the host ring as they go again.
 */
static void limit_set(struct task_struct *task)
{
	unsigned long flags;

	if (!hosted_host->passes || !lock_task_sighand(task, &flags))
		return;
	take_all_back(task);
	unlock_task_sighand(task, &flags);
}

/*
 * A limit that is so much more than `task`'s process ran until now is about to be set: what its
 * threads ran is counted first. Otherwise the limit would be reached by what they ran before it.
 *
 * Those of the current process are taken back for that, and the caller waits for them. Nobody waits
 * for another process's, whose threads may never leave their code: the host says what they ran.
 */
static void count_first(struct task_struct *task)
{
	struct task_struct *leader;
	struct hosted_limits *limits;
	unsigned long flags;

	if (!hosted_host->passes ||
	    (same_thread_group(task, current) && thread_group_empty(current)))
		return;
	rcu_read_lock();
	leader = READ_ONCE(task->group_leader);
	get_task_struct(leader);
	rcu_read_unlock();
	limits = limits_of(leader);
	if (!same_thread_group(leader, current)) {
		hosted_look_process(leader);
	} else if (lock_task_sighand(leader, &flags)) {
		sweep(leader, limits);
		unlock_task_sighand(leader, &flags);
		wait_event_killable(swept_wait, !READ_ONCE(limits->owed));
	}
	put_task_struct(leader);
}

bool hosted_is_cpu_clock(clockid_t clock)
{
	return clock < 0 && (clock & CLOCKFD_MASK) != CLOCKFD;
}

/*
 * The thread, or the first one of the process, whose time `timer` is on: held, or NULL when it
 * is gone or the timer is. Called with interrupts on or off, and without the timer's lock.
 */
static struct task_struct *timed_by(struct k_itimer *timer)
{
	struct task_struct *task = NULL;
	unsigned long flags;

	spin_lock_irqsave(&timer->it_lock, flags);
	/* A timer that was deleted has the first bit there, and holds the pid no more. */
	if (hosted_is_cpu_clock(timer->it_clock) && !((unsigned long)timer->it_signal & 1))
		task = get_pid_task(timer->it.cpu.pid, CPUCLOCK_PERTHREAD(timer->it_clock) ?
				    PIDTYPE_PID : PIDTYPE_TGID);
	spin_unlock_irqrestore(&timer->it_lock, flags);
	return task;
}

/* From here on the kernel's functions that set such limits (--wrap in the Makefile). */

int __real_update_rlimit_cpu(struct task_struct *task, unsigned long limit);
int __wrap_update_rlimit_cpu(struct task_struct *task, unsigned long limit);
int __wrap_update_rlimit_cpu(struct task_struct *task, unsigned long limit)
{
	int ret = __real_update_rlimit_cpu(task, limit);

	limit_set(task);
	return ret;
}

HOSTED_WRAPS_CALL3(setitimer, int, which, struct __kernel_old_itimerval __user *, value,
		   struct __kernel_old_itimerval __user *, before)
{
	bool limits = which == ITIMER_PROF || which == ITIMER_VIRTUAL;
	long ret;

	if (limits)
		count_first(current);
	ret = hosted_real_setitimer(which, value, before);
	if (limits)
		limit_set(current);
	return ret;
}

/* Linux calls it from another file for a timer on processor time alone, which it set just now. */
void __real_posix_timer_set_common(struct k_itimer *timer, struct itimerspec64 *setting);
void __wrap_posix_timer_set_common(struct k_itimer *timer, struct itimerspec64 *setting);
void __wrap_posix_timer_set_common(struct k_itimer *timer, struct itimerspec64 *setting)
{
	struct task_struct *task;

	__real_posix_timer_set_common(timer, setting);
	/* The caller holds the timer's lock, and with it the pid. */
	if (!hosted_is_cpu_clock(timer->it_clock))
		return;
	rcu_read_lock();
	task = pid_task(timer->it.cpu.pid, CPUCLOCK_PERTHREAD(timer->it_clock) ?
			PIDTYPE_PID : PIDTYPE_TGID);
	if (task)
		limit_set(task);
	rcu_read_unlock();
}

/* A timer that repeats is set again as its signal is taken. Called with siglock held. */
bool __real_posixtimer_deliver_signal(struct kernel_siginfo *info, struct sigqueue *queued);
bool __wrap_posixtimer_deliver_signal(struct kernel_siginfo *info, struct sigqueue *queued);
bool __wrap_posixtimer_deliver_signal(struct kernel_siginfo *info, struct sigqueue *queued)
{
	struct k_itimer *timer = container_of(queued, struct k_itimer, sigq);
	struct task_struct *task = NULL;
	bool ret;

	/* The queued signal holds the timer until the call. */
	if (hosted_host->passes && hosted_is_cpu_clock(timer->it_clock) && timer->it_interval) {
		/* As the call itself does: the timer's lock is taken before this one. */
		spin_unlock(&current->sighand->siglock);
		task = timed_by(timer);
		spin_lock(&current->sighand->siglock);
	}
	ret = __real_posixtimer_deliver_signal(info, queued);
	if (task) {
		spin_unlock(&current->sighand->siglock);
		limit_set(task);
		put_task_struct(task);
		spin_lock(&current->sighand->siglock);
	}
	return ret;
}

/* The same for the timer `id` of the current process. */
static struct task_struct *timed_by_number(timer_t id)
{
	struct task_struct *task = NULL;
	struct k_itimer *timer;

	rcu_read_lock();
	hlist_for_each_entry_rcu(timer, &current->signal->posix_timers, list) {
		if (timer->it_id != id)
			continue;
		task = timed_by(timer);
		break;
	}
	rcu_read_unlock();
	return task;
}

HOSTED_WRAPS_CALL4(timer_settime, timer_t, id, int, flags,
		   const struct __kernel_itimerspec __user *, setting,
		   struct __kernel_itimerspec __user *, before)
{
	struct task_struct *task = NULL;

	if (hosted_host->passes && (!(flags & TIMER_ABSTIME) || before))
		task = timed_by_number(id);
	if (task) {
		/* A moment on the clock stays where it is: only what is left until the old one is told. */
		if (flags & TIMER_ABSTIME)
			hosted_look_process(task);
		else
			count_first(task);
		put_task_struct(task);
	}
	return hosted_real_timer_settime(id, flags, setting, before);
}

HOSTED_WRAPS_CALL2(timer_gettime, timer_t, id, struct __kernel_itimerspec __user *, setting)
{
	struct task_struct *task = hosted_host->passes ? timed_by_number(id) : NULL;

	if (task) {
		hosted_look_process(task);
		put_task_struct(task);
	}
	return hosted_real_timer_gettime(id, setting);
}

HOSTED_WRAPS_CALL4(clock_nanosleep, clockid_t, clock, int, flags,
		   const struct __kernel_timespec __user *, time,
		   struct __kernel_timespec __user *, left)
{
	struct task_struct *task;

	if (hosted_host->passes && !(flags & TIMER_ABSTIME) &&
	    (clock == CLOCK_PROCESS_CPUTIME_ID || hosted_is_cpu_clock(clock))) {
		pid_t of = clock < 0 ? CPUCLOCK_PID(clock) : 0;

		rcu_read_lock();
		task = of ? find_task_by_vpid(of) : current;
		if (task)
			get_task_struct(task);
		rcu_read_unlock();
		if (task) {
			count_first(task);
			put_task_struct(task);
		}
	}
	return hosted_real_clock_nanosleep(clock, flags, time, left);
}
