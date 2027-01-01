// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What some threads of the guest waited for, and what those had waited for that woke them. For a kernel
 * made to be measured (CONFIG_HOSTED_TEST_SPENT): it looks at every switch between tasks and at every
 * wake, and its records take 16 MiB.
 *
 * The threads are process 1's first one and the first ones of the processes that a start is about, by the
 * names on the kernel's command line:
 *
 *   hosted_waits.of=app_process64,main,system_server
 *
 * Each sleep within a request is one record: in which call, who ended it and in which call that one was
 * then, how long it slept, and how long after that it ran. A call of the host for a file or the disk is a
 * record too, though its thread does not sleep: the processor waits with it. As the host asks what the
 * guest's memory is, the log has the records of those threads, those of who woke them from the time
 * they waited, and so on twice more:
 *
 *   hosted_waits: <step>|<end, us>|<slept, us>|<waited for a processor, us>|<thread>|<call>|<how>|<by>|<by's call>
 *
 * where a thread is <pid>|<pid of its process>|<name>|<name of its process>, the step is 0 for the
 * threads above, and a line without a call says "-". The end is on the clock of the log's own times.
 *
 * A record is there once its wait is over. So a request that is not over after LONG is told of while it
 * lasts, once: of any thread that has a processor or sleeps where no signal reaches it, and of every
 * thread when nobody in the guest began a request for as long.
 *
 *   hosted_waits: long: <thread>|<call>|<for, ms>|<state>|<functions it is in, or what its processor is at>
 *
 * For a guest that does not go on, the host asks what every task is at (HOSTED_IRQ_TASKS). The threads of
 * programs are all told of, and those of the kernel that run or sleep where no signal reaches them:
 *
 *   hosted_tasks: task: <thread>|<call>|<for, ms>|<state>|<times it was switched away from>|<carries a processor>|
 *                 <lock it sleeps for>|<the call's first four arguments>|<functions, or what its processor is at>
 *   hosted_tasks: process: <pid>|<name>|<mmap_lock's count>|<changes queued>|<applied>|<needed>|<dropped>|<lock>|
 *                 <open>|<entered>|<left>|<took>|<owed>|<the first changes that wait: guest+pages at flags>
 *   hosted_tasks: futex: <pid>|<address>|<the value it waits with>|<the value that is there>
 *
 * Asked twice, the times a task was switched away from tell one that sleeps from one that goes round. The
 * functions are numbers without the kernel's symbols, and the first line has where its code begins.
 */

#include <linux/atomic.h>
#include <linux/completion.h>
#include <linux/console.h>
#include <linux/delay.h>
#include <linux/init.h>
#include <linux/interrupt.h>
#include <linux/kernel.h>
#include <linux/kthread.h>
#include <linux/mm.h>
#include <linux/mutex.h>
#include <linux/percpu.h>
#include <linux/preempt.h>
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/sched/clock.h>
#include <linux/sched/debug.h>
#include <linux/sched/mm.h>
#include <linux/sched/signal.h>
#include <linux/sched/task_stack.h>
#include <linux/stacktrace.h>
#include <linux/string.h>
#include <linux/timer.h>
#include <linux/vmalloc.h>
#include <linux/workqueue.h>

#include <trace/events/sched.h>
#include <trace/events/timer.h>

#include <asm/change_queue.h>
#include <asm/host.h>
#include <asm/sections.h>
#include <asm/spent.h>
#include <asm/syscall.h>
#include <asm/unistd.h>

#define RECORDS		(1U << 17)
/* A shorter wait of a thread that nobody named is left out. */
#define LEAST		(200 * NSEC_PER_USEC)
/* Who ended a wait is looked into only when that was as long as this. */
#define LOOKED_INTO	NSEC_PER_MSEC
/* How many steps from a named thread the log goes. */
#define STEPS		3
/* How many records before its own are looked through for what somebody waited for meanwhile. */
#define BEHIND		(1U << 14)
#define NAMES		8
/* How long a request lasts that is told of while it does, in ms, and how many lines there are of them. */
#define LONG		5000
#define LONG_LINES	1024
#define LONG_AT_ONCE	64

struct record {
	/* 0 until all the rest is there. */
	u64 ended;
	u64 began;
	u64 woken;
	struct hosted_waiter who;
	struct hosted_waiter by;
	/* The host's call that this was, NULL for a sleep. */
	const char *host;
	enum hosted_woken how;
	/* One more than how many steps it is from a named thread; 0 for none. */
	unsigned int step;
};

static struct record *records;
static atomic_t made = ATOMIC_INIT(0);
/* Waits of a named thread that are too short to be a record, which are counted together. */
static atomic64_t short_times = ATOMIC64_INIT(0), short_took = ATOMIC64_INIT(0);
static DEFINE_PER_CPU(unsigned int, in_timer);
static char names[NAMES][TASK_COMM_LEN];
static unsigned int named;

static int __init names_ask(char *text)
{
	char *name;

	while (named < NAMES && (name = strsep(&text, ",")))
		if (*name)
			strscpy(names[named++], name);
	return 1;
}
__setup("hosted_waits.of=", names_ask);

static bool is_named(const struct hosted_waiter *who)
{
	unsigned int at;

	if (who->pid != who->process)
		return false;
	if (who->pid == 1)
		return true;
	for (at = 0; at < named; at++)
		if (!strcmp(names[at], who->name))
			return true;
	return false;
}

/* `task` is the current one, or the one that is about to be, whose process is there. */
static void tell(struct hosted_waiter *who, struct task_struct *task)
{
	who->pid = task->pid;
	who->process = task->tgid;
	who->asks = task->thread.asks;
	memcpy(who->name, task->comm, sizeof(who->name));
	memcpy(who->process_name, READ_ONCE(task->group_leader)->comm, sizeof(who->process_name));
	who->name[TASK_COMM_LEN - 1] = who->process_name[TASK_COMM_LEN - 1] = 0;
}

static struct record *next_record(void)
{
	unsigned int at;

	/* Once they are full it stays so: the count does not go round. */
	if (!records || atomic_read(&made) >= RECORDS)
		return NULL;
	at = atomic_inc_return(&made) - 1;
	return at < RECORDS ? &records[at] : NULL;
}

static void wait_over(struct task_struct *task, u64 now)
{
	struct hosted_waiting *waiting = &task->thread.waiting;
	struct hosted_waiter who;
	struct record *record;
	u64 took = now - waiting->began;

	tell(&who, task);
	who.asks = waiting->asks;
	if (took < LEAST) {
		if (is_named(&who)) {
			atomic64_inc(&short_times);
			atomic64_add(took, &short_took);
		}
		return;
	}
	record = next_record();
	if (!record)
		return;
	record->who = who;
	record->by = waiting->by;
	record->how = waiting->how;
	record->began = waiting->began;
	record->woken = clamp(waiting->woken, waiting->began, now);
	/* Whoever finds the end finds the rest. */
	smp_store_release(&record->ended, now);
}

/* The lock of the processor's queue is held. */
static void switched(void *data, bool preempted, struct task_struct *from, struct task_struct *to,
		     unsigned int state)
{
	u64 now = local_clock();

	/* A task that asked for nothing has its own code run, which the task sleeps for. */
	if (!preempted && state && (from->thread.asks || from->flags & PF_KTHREAD)) {
		from->thread.waiting.asks = from->thread.asks;
		from->thread.waiting.began = now;
	}
	if (to->thread.waiting.began) {
		/* The clocks of two processors differ a little. */
		if (now > to->thread.waiting.began)
			wait_over(to, now);
		to->thread.waiting.began = 0;
	}
}

/*
 * Whoever wakes a task holds its lock (pi_lock) here. The last one before the task runs is the one that
 * woke it: nobody wakes one that is about to run.
 */
static void wakes(void *data, struct task_struct *task)
{
	struct hosted_waiting *waiting = &task->thread.waiting;

	waiting->woken = local_clock();
	if (this_cpu_read(in_timer))
		waiting->how = HOSTED_WOKEN_TIMER;
	else if (in_hardirq() || in_serving_softirq())
		waiting->how = HOSTED_WOKEN_INTERRUPT;
	else
		waiting->how = HOSTED_WOKEN_TASK;
	tell(&waiting->by, current);
}

static void timer_begins(void *data, struct timer_list *timer, unsigned long at)
{
	this_cpu_inc(in_timer);
}

static void timer_ends(void *data, struct timer_list *timer)
{
	this_cpu_dec(in_timer);
}

static void hrtimer_begins(void *data, struct hrtimer *timer, ktime_t *now)
{
	this_cpu_inc(in_timer);
}

static void hrtimer_ends(void *data, struct hrtimer *timer)
{
	this_cpu_dec(in_timer);
}

void hosted_waits_host(const char *what, u64 began)
{
	u64 now = hosted_spent_now();
	struct record *record;

	if (!in_task() || now < began + LEAST)
		return;
	record = next_record();
	if (!record)
		return;
	preempt_disable();
	tell(&record->who, current);
	preempt_enable();
	record->host = what;
	record->how = HOSTED_WOKEN_HOST;
	record->began = began;
	record->woken = now;
	smp_store_release(&record->ended, now);
}

/*
 * Has the log have what woke `at`'s thread and what that one waited for meanwhile. The records are in
 * the order of their ends, but for a few that end at the same time on two processors.
 */
static void look_into(unsigned int at, unsigned int step)
{
	const struct record *wait = &records[at];
	unsigned int before, last = at > BEHIND ? at - BEHIND : 0;

	if (step > STEPS || wait->how != HOSTED_WOKEN_TASK || wait->woken - wait->began < LOOKED_INTO)
		return;
	for (before = at; before-- > last;) {
		struct record *one = &records[before];
		u64 ended = smp_load_acquire(&one->ended);

		if (!ended)
			continue;
		if (ended + NSEC_PER_MSEC < wait->began)
			break;
		if (one->who.pid != wait->by.pid || ended <= wait->began || one->began >= wait->woken ||
		    (one->step && one->step <= step + 1))
			continue;
		one->step = step + 1;
		look_into(before, step + 1);
	}
	cond_resched();
}

/* The names are a program's to choose, and the lines are read by what stands between them. */
static const char *plain(char *to, const char *name)
{
	unsigned int at;

	for (at = 0; at < TASK_COMM_LEN - 1 && name[at]; at++)
		to[at] = name[at] <= ' ' || name[at] == '|' || name[at] > '~' ? '_' : name[at];
	to[at] = 0;
	return to;
}

static const char *call_name(char *to, size_t length, unsigned int asks)
{
	if (!asks)
		strscpy(to, "-", length);
	else if (asks - 1 < hosted_syscall_count)
		snprintf(to, length, "%u", asks - 1);
	else
		strscpy(to, asks - 1 == hosted_syscall_count ? "touch" : "other", length);
	return to;
}

static const char *const how_names[] = {
	[HOSTED_WOKEN_TASK]		= "task",
	[HOSTED_WOKEN_TIMER]		= "timer",
	[HOSTED_WOKEN_INTERRUPT]	= "interrupt",
	[HOSTED_WOKEN_HOST]		= "host",
};

static void say(const struct record *record)
{
	char name[4][TASK_COMM_LEN], call[2][12];

	pr_info("hosted_waits: %u|%llu|%llu|%llu|%d|%d|%s|%s|%s|%s%s%s|%d|%d|%s|%s|%s\n",
		record->step - 1, div_u64(record->ended, NSEC_PER_USEC),
		div_u64(record->woken - record->began, NSEC_PER_USEC),
		div_u64(record->ended - record->woken, NSEC_PER_USEC),
		record->who.pid, record->who.process, plain(name[0], record->who.name),
		plain(name[1], record->who.process_name),
		call_name(call[0], sizeof(call[0]), record->who.asks),
		how_names[record->how], record->host ? " " : "", record->host ?: "",
		record->by.pid, record->by.process, plain(name[2], record->by.name),
		plain(name[3], record->by.process_name),
		call_name(call[1], sizeof(call[1]), record->by.asks));
}

/*
 * How many of the waits that are said in one answer, the last ones. The host keeps no more than some of what
 * the kernel says.
 */
#define SAID	64

/* The records from `first` on, up to the ones that are there now. Returns where those end. */
static unsigned int say_from(unsigned int first)
{
	unsigned int at, end = min_t(unsigned int, atomic_read(&made), RECORDS), lines = 0, many = 0;

	for (at = first; at < end; at++) {
		if (!smp_load_acquire(&records[at].ended) || !is_named(&records[at].who))
			continue;
		records[at].step = 1;
		look_into(at, 1);
	}
	/* What was said before is said again where a wait of now goes back to it. */
	for (at = first > BEHIND ? first - BEHIND : 0; at < end; at++)
		many += !!records[at].step;
	for (at = first > BEHIND ? first - BEHIND : 0; at < end; at++) {
		if (!records[at].step)
			continue;
		records[at].step = 0;
		if (many-- > SAID)
			continue;
		say(&records[at]);
		/* The log keeps less than this may be, so its readers catch up. */
		if (++lines % 32 == 0) {
			console_lock();
			console_unlock();
			cond_resched();
		}
	}
	pr_info("hosted_waits: %u lines of %u records%s; named threads also waited %lld times for less than %llu us, %lld us in all\n",
		lines, end - first, end == RECORDS ? ", and there was no room for more" : "",
		atomic64_read(&short_times), div_u64(LEAST, NSEC_PER_USEC),
		div_s64(atomic64_read(&short_took), NSEC_PER_USEC));
	return end;
}

void hosted_waits_say(void)
{
	static DEFINE_MUTEX(saying);
	static unsigned int said;

	if (!records)
		return;
	mutex_lock(&saying);
	said = say_from(said);
	mutex_unlock(&saying);
}

static DEFINE_PER_CPU(unsigned long, begun);
static bool watches;
/* LONG, but for the test. */
static unsigned int long_ms = LONG;
static void look_at_long(struct timer_list *timer);
static DEFINE_TIMER(long_timer, look_at_long);

/* The timer runs from a request on until none came for LONG: a guest that does nothing is not woken. */
void hosted_waits_begins(u64 now)
{
	WRITE_ONCE(current->thread.asks_since, now);
	this_cpu_inc(begun);
	/* Pairs with the one in look_at_long(): it sees this request, or this sees that it stopped. */
	smp_mb();
	if (unlikely(!READ_ONCE(watches)) && !xchg(&watches, true))
		mod_timer(&long_timer, jiffies + msecs_to_jiffies(long_ms));
}

static unsigned long begun_so_far(void)
{
	unsigned long all = 0;
	unsigned int cpu;

	for_each_possible_cpu(cpu)
		all += READ_ONCE(per_cpu(begun, cpu));
	return all;
}

struct functions {
	unsigned int count;
	unsigned long at[12];
};

static bool keep_function(void *to, unsigned long address)
{
	struct functions *it = to;

	if (!in_sched_functions(address))
		it->at[it->count++] = address;
	return it->count < ARRAY_SIZE(it->at);
}

/* The functions that a task sleeps in, or what its processor is at when it does not. */
static void where_is(struct task_struct *task, unsigned int state, char *where, size_t room)
{
	struct functions in = {};
	size_t length = 0;
	unsigned int at;

	where[0] = 0;
	if (state) {
		/* It may wake meanwhile, which gives a wrong list at worst. */
		if (try_get_task_stack(task)) {
			arch_stack_walk(keep_function, &in, task, NULL);
			put_task_stack(task);
		}
		for (at = 0; at < in.count; at++)
			length += scnprintf(where + length, room - length, "%s%ps", at ? " < " : "",
					    (void *)in.at[at]);
	} else {
		unsigned int cpu = task_cpu(task);

		length = cpu == raw_smp_processor_id() ? 0 :
			hosted_host->processor_doing(cpu, where, room - 1);
		where[min(length, room - 1)] = 0;
	}
}

static void say_long(struct task_struct *task, unsigned int asks, u64 took, unsigned int state)
{
	char name[2][TASK_COMM_LEN], call[12], where[384];

	where_is(task, state, where, sizeof(where));
	pr_info("hosted_waits: long: %d|%d|%s|%s|%s|%llu|%c|%s\n", task->pid, task->tgid,
		plain(name[0], task->comm), plain(name[1], READ_ONCE(task->group_leader)->comm),
		call_name(call, sizeof(call), asks), div_u64(took, NSEC_PER_MSEC),
		task_state_to_char(task), where);
}

static void look_at_long(struct timer_list *timer)
{
	static unsigned long before;
	static unsigned int lines;
	unsigned long now_begun = begun_so_far();
	bool quiet = now_begun == before;
	unsigned int here = 0;
	struct task_struct *process, *task;
	u64 now = hosted_spent_now();

	before = now_begun;
	rcu_read_lock();
	for_each_process_thread(process, task) {
		u64 since = READ_ONCE(task->thread.asks_since);
		unsigned int asks = READ_ONCE(task->thread.asks);
		unsigned int state = READ_ONCE(task->__state);

		if (lines >= LONG_LINES || here >= LONG_AT_ONCE)
			goto said;
		if (!asks || since == task->thread.asks_told || now < since + long_ms * NSEC_PER_MSEC)
			continue;
		/* A program may sleep until something comes as long as it likes, while others go on. */
		if (!quiet && state && (!(state & TASK_UNINTERRUPTIBLE) || (state & TASK_NOLOAD)))
			continue;
		task->thread.asks_told = since;
		say_long(task, asks, now - since, state);
		lines++;
		here++;
	}
said:
	rcu_read_unlock();
	if (quiet && here < LONG_AT_ONCE) {
		WRITE_ONCE(watches, false);
		smp_mb();
		if (begun_so_far() == before || xchg(&watches, true))
			return;
	}
	mod_timer(&long_timer, jiffies + msecs_to_jiffies(long_ms));
}

/* How many tasks and how many processes are told of in one answer, and how many of a queue's changes. */
#define TASKS_SAID	2048
#define CHANGES_SAID	4

static bool sleeps_for_good(unsigned int state)
{
	return (state & TASK_UNINTERRUPTIBLE) && !(state & TASK_NOLOAD);
}

/* The line of a task, in `line`. Nothing here waits, whatever the task holds. */
static void task_line(struct task_struct *task, char *line, size_t room, char *where, size_t where_room)
{
	unsigned int asks = READ_ONCE(task->thread.asks), state = READ_ONCE(task->__state);
	u64 since = READ_ONCE(task->thread.asks_since), now = hosted_spent_now();
	char name[2][TASK_COMM_LEN], call[12];
	unsigned long given[6] = {};

	if (asks && asks - 1 < hosted_syscall_count && !(task->flags & PF_KTHREAD))
		syscall_get_arguments(task, task_pt_regs(task), given);
	where_is(task, state, where, where_room);
	snprintf(line, room, "%d|%d|%s|%s|%s|%llu|%c|%lu|%u|%lx|%lx,%lx,%lx,%lx|%s", task->pid, task->tgid,
		 plain(name[0], task->comm), plain(name[1], READ_ONCE(task->group_leader)->comm),
		 call_name(call, sizeof(call), asks), asks && now > since ? div_u64(now - since, NSEC_PER_MSEC) : 0,
		 task_state_to_char(task), task->nvcsw + task->nivcsw, READ_ONCE(task->thread.carried),
		 READ_ONCE(task->thread.sleeps_for), given[0], given[1], given[2], given[3], where);
}

static void say_tasks(void)
{
	/* The first processor alone is here, in its interrupt. */
	static char line[640], where[384];
	struct task_struct *process, *task;
	unsigned int said = 0, all = 0;

	pr_info("hosted_tasks: the kernel's code begins at %px\n", _stext);
	rcu_read_lock();
	for_each_process_thread(process, task) {
		unsigned int state = READ_ONCE(task->__state);

		if ((task->flags & PF_KTHREAD) && (task == current || (state && !sleeps_for_good(state))))
			continue;
		if (all++ >= TASKS_SAID)
			continue;
		task_line(task, line, sizeof(line), where, sizeof(where));
		pr_info("hosted_tasks: task: %s\n", line);
		said++;
	}
	rcu_read_unlock();
	pr_info("hosted_tasks: %u of %u tasks\n", said, all);
}

/* What the process of `mm` has yet to do with its memory, in `line`. */
static void process_line(struct mm_struct *mm, pid_t pid, const char *name, char *line, size_t room)
{
	const struct hosted_queue *queue = (const struct hosted_queue *)READ_ONCE(mm->context.queue);
	unsigned long at, written, applied, capacity;
	char shown[TASK_COMM_LEN];
	size_t length;

	length = scnprintf(line, room, "%d|%s|%lx", pid, plain(shown, name),
			   atomic_long_read(&mm->mmap_lock.count));
	if (!queue)
		return;
	written = READ_ONCE(queue->written);
	applied = READ_ONCE(queue->applied);
	capacity = READ_ONCE(queue->capacity);
	length += scnprintf(line + length, room - length, "|%lu|%lu|%lu|%lu|%x|%x|%lu|%lu|%lu|%lu|", written, applied,
			    READ_ONCE(queue->needed), READ_ONCE(queue->dropped), READ_ONCE(queue->turn),
			    READ_ONCE(queue->open), READ_ONCE(queue->entered), READ_ONCE(queue->left),
			    READ_ONCE(queue->took), READ_ONCE(queue->owed));
	for (at = applied; capacity && at < written && at < applied + CHANGES_SAID; at++) {
		const struct hosted_change *change = &queue->changes[at % capacity];

		length += scnprintf(line + length, room - length, " %lx+%lu at %lx %lx", READ_ONCE(change->guest),
				    READ_ONCE(change->pages), READ_ONCE(change->at), READ_ONCE(change->flags));
	}
}

/*
 * The value that a task's futex has, which it waits with another one for. The page may have to come back to the
 * kernel for that, so this is behind all the rest, and not done where the process's mappings are held.
 */
static void say_futex(struct task_struct *task, struct mm_struct *mm)
{
	unsigned int asks = READ_ONCE(task->thread.asks);
	unsigned long given[6];
	u32 there;

	if (asks != __NR_futex + 1 || !READ_ONCE(task->__state))
		return;
	syscall_get_arguments(task, task_pt_regs(task), given);
	if (!mmap_read_trylock(mm)) {
		pr_info("hosted_tasks: futex: %d|%lx|%x|its mappings are held\n", task->pid, given[0], (u32)given[2]);
		return;
	}
	mmap_read_unlock(mm);
	if (access_process_vm(task, given[0], &there, sizeof(there), 0) == sizeof(there))
		pr_info("hosted_tasks: futex: %d|%lx|%x|%x\n", task->pid, given[0], (u32)given[2], there);
	else
		pr_info("hosted_tasks: futex: %d|%lx|%x|-\n", task->pid, given[0], (u32)given[2]);
}

/* The task with the lowest number from `from` on, held, or NULL. */
static struct task_struct *task_from(pid_t from)
{
	struct task_struct *task = NULL;
	struct pid *pid;

	rcu_read_lock();
	while ((pid = find_ge_pid(from, &init_pid_ns))) {
		task = pid_task(pid, PIDTYPE_PID);
		if (task) {
			get_task_struct(task);
			break;
		}
		from = pid_nr(pid) + 1;
	}
	rcu_read_unlock();
	return task;
}

static void each_with_memory(bool futexes)
{
	static char line[512];
	struct task_struct *task;
	unsigned int said = 0;
	pid_t from = 1;

	while (said < TASKS_SAID && (task = task_from(from))) {
		struct mm_struct *mm = futexes || thread_group_leader(task) ? get_task_mm(task) : NULL;

		from = task->pid + 1;
		if (mm && futexes) {
			say_futex(task, mm);
		} else if (mm) {
			process_line(mm, task->pid, task->comm, line, sizeof(line));
			pr_info("hosted_tasks: process: %s\n", line);
		}
		if (mm) {
			mmput(mm);
			said++;
		}
		put_task_struct(task);
		cond_resched();
	}
}

static void say_processes(struct work_struct *work)
{
	each_with_memory(false);
	each_with_memory(true);
	pr_info("hosted_tasks: that was all\n");
}
static DECLARE_WORK(processes_work, say_processes);

/* The tasks are told of here: a guest that does not go on may have no worker that does. */
void hosted_tasks_interrupt(void)
{
	say_tasks();
	queue_work(system_unbound_wq, &processes_work);
}

static int __init waits_start(void)
{
	int error;

	BUILD_BUG_ON(HOSTED_TASK_NAME != TASK_COMM_LEN);
	records = vzalloc(array_size(RECORDS, sizeof(*records)));
	if (!records)
		return -ENOMEM;
	error = register_trace_hrtimer_expire_entry(hrtimer_begins, NULL) ?:
		register_trace_hrtimer_expire_exit(hrtimer_ends, NULL) ?:
		register_trace_timer_expire_entry(timer_begins, NULL) ?:
		register_trace_timer_expire_exit(timer_ends, NULL) ?:
		register_trace_sched_waking(wakes, NULL) ?:
		register_trace_sched_switch(switched, NULL);
	if (error)
		pr_err("hosted_waits: nothing is recorded: %d\n", error);
	return error;
}
core_initcall(waits_start);

/*
 * nfr4_a_request_that_lasts_is_told_of_while_it_does
 *
 * One that sleeps where no signal reaches it is told of once, and one that waits for something to come is
 * not while others go on.
 */
struct lasting {
	unsigned int state;
	struct completion begun, over;
};

static int __init lasts(void *with)
{
	struct hosted_spent_began began;
	struct lasting *it = with;

	hosted_spent_begins(&began, HOSTED_SPENT_REST);
	complete(&it->begun);
	if (it->state & TASK_UNINTERRUPTIBLE)
		wait_for_completion(&it->over);
	else
		wait_for_completion_interruptible(&it->over);
	hosted_spent_ends(&began);
	return 0;
}

static int __init long_test(void)
{
	static struct lasting them[] = { { TASK_UNINTERRUPTIBLE }, { TASK_INTERRUPTIBLE } };
	struct task_struct *tasks[ARRAY_SIZE(them)];
	struct hosted_spent_began began;
	bool told[ARRAY_SIZE(them)];
	unsigned int at;

	for (at = 0; at < ARRAY_SIZE(them); at++) {
		init_completion(&them[at].begun);
		init_completion(&them[at].over);
		tasks[at] = kthread_create(lasts, &them[at], "hosted_lasts");
		if (IS_ERR(tasks[at]))
			panic("hosted_waits: no thread for the test");
		get_task_struct(tasks[at]);
		wake_up_process(tasks[at]);
		wait_for_completion(&them[at].begun);
	}
	long_ms = 10;
	msleep(50);
	/* Others go on. */
	hosted_spent_begins(&began, HOSTED_SPENT_REST);
	hosted_spent_ends(&began);
	local_bh_disable();
	look_at_long(NULL);
	local_bh_enable();
	long_ms = LONG;
	for (at = 0; at < ARRAY_SIZE(them); at++) {
		told[at] = READ_ONCE(tasks[at]->thread.asks_told) != 0;
		complete(&them[at].over);
		kthread_stop(tasks[at]);
		put_task_struct(tasks[at]);
	}
	pr_info("hosted_waits_long: %s: %s\n", told[0] && !told[1] ? "PASSED" : "FAILED",
		!told[0] ? "a request that lasts is not told of" :
		told[1] ? "one that waits for something to come is told of as others go on" :
			  "a request that lasts is told of while it does");
	return 0;
}
late_initcall_sync(long_test);

/*
 * nfr4_the_kernel_says_where_every_task_waits_when_asked
 *
 * A thread that sleeps where no signal reaches it has a line with its state, the time of its request and the
 * functions it is in, while it sleeps.
 */
static int __init tasks_test(void)
{
	struct lasting it = { TASK_UNINTERRUPTIBLE };
	char *line = kmalloc(1024, GFP_KERNEL), start[48];
	const char *wrong = NULL, *rest = NULL;
	struct task_struct *task;

	init_completion(&it.begun);
	init_completion(&it.over);
	task = line ? kthread_create(lasts, &it, "hosted_tasks") : ERR_PTR(-ENOMEM);
	if (IS_ERR(task))
		panic("hosted_tasks: no thread for the test");
	get_task_struct(task);
	wake_up_process(task);
	wait_for_completion(&it.begun);
	wait_task_inactive(task, TASK_UNINTERRUPTIBLE);
	msleep(20);
	task_line(task, line, 640, line + 640, 384);
	snprintf(start, sizeof(start), "%d|%d|hosted_tasks|hosted_tasks|other|", task->pid, task->tgid);
	if (!strstarts(line, start))
		wrong = "a task is not told of by its name and its request";
	else
		rest = line + strlen(start);
	if (rest && simple_strtoul(rest, NULL, 10) < 10)
		wrong = "how long its request lasts is not told";
	else if (rest && !strstr(rest, "|D|"))
		wrong = "its state is not told";
	else if (rest && !strrchr(rest, '|')[1])
		wrong = "the functions that it sleeps in are not told";
	complete(&it.over);
	kthread_stop(task);
	put_task_struct(task);
	/* All of it once, as the host's question has it. */
	local_irq_disable();
	say_tasks();
	local_irq_enable();
	say_processes(NULL);
	pr_info("hosted_tasks: %s: %s\n", wrong ? "FAILED" : "PASSED", wrong ?: "the kernel says where a task waits");
	if (wrong)
		pr_info("hosted_tasks: it said: %s\n", line);
	kfree(line);
	return 0;
}
late_initcall_sync(tasks_test);

/*
 * nfr4_the_kernel_says_whom_a_named_thread_waited_for
 *
 * Process 1 waits for a thread that sleeps itself: the first record names the thread, and the one it goes
 * back to says that a timer ended that sleep.
 */
static int __init wakes_later(void *done)
{
	msleep(20);
	complete(done);
	return 0;
}

static int __init waits_test(void)
{
	DECLARE_COMPLETION_ONSTACK(done);
	struct hosted_spent_began began;
	const struct record *wait = NULL, *back = NULL;
	struct task_struct *other;
	unsigned int at, end;
	const char *wrong = NULL;
	pid_t pid;

	if (!records)
		return 0;
	other = kthread_create(wakes_later, &done, "hosted_waits");
	if (IS_ERR(other))
		return PTR_ERR(other);
	pid = other->pid;
	hosted_spent_begins(&began, HOSTED_SPENT_REST);
	wake_up_process(other);
	wait_for_completion(&done);
	hosted_spent_ends(&began);
	end = min_t(unsigned int, atomic_read(&made), RECORDS);
	for (at = 0; at < end; at++) {
		if (!smp_load_acquire(&records[at].ended))
			continue;
		if (records[at].who.pid == current->pid && records[at].by.pid == pid) {
			wait = &records[at];
			records[at].step = 1;
			look_into(at, 1);
		}
	}
	for (at = 0; at < end; at++) {
		if (records[at].who.pid == pid && records[at].step == 2)
			back = &records[at];
		records[at].step = 0;
	}
	if (!wait || wait->how != HOSTED_WOKEN_TASK)
		wrong = "who ended a wait is not told";
	else if (wait->woken - wait->began < 10 * NSEC_PER_MSEC || !wait->who.asks)
		wrong = "a wait is not told with its time and its request";
	else if (!back || back->how != HOSTED_WOKEN_TIMER)
		wrong = "what the one who ended a wait had waited for is not told";
	pr_info("hosted_waits: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "the kernel says whom a named thread waited for");
	return 0;
}
late_initcall_sync(waits_test);
