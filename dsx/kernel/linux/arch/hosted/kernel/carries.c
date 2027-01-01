// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A processor whose idle task runs in a program's compartment (asm/carries.h).
 *
 * To wake a task that sleeps takes the host two switches of threads otherwise: to the thread that is the task's
 * processor, and from there to the program's own thread. Here the program's thread sleeps in the processor's
 * place, so there is one.
 *
 * While it waits all of the idle task's registers are in the kernel's memory, as of any code that left its
 * compartment (hosted_direct_out()). So the processor's own thread goes on with it whenever it is woken: for a
 * timer, for a task that is not the thread's, when the program's process is stopped or gone. It is woken for
 * all but the one wake that is for the thread itself, so no program keeps a processor from the others.
 *
 * The task's kernel stack is the processor's own thread's as well for as long as that waits for the program's:
 * it stands in hosted_guest() at the stack's end. So the task cannot go on elsewhere until that thread went to
 * the idle task's stack. `carried` in thread_struct says until when, and whoever switches to the task waits
 * for it (hosted_carried_home()). Who is waited for takes no lock on that way.
 */

#include <linux/atomic.h>
#include <linux/bug.h>
#include <linux/cpumask.h>
#include <linux/irqflags.h>
#include <linux/panic.h>
#include <linux/percpu.h>
#include <linux/pid.h>
#include <linux/sched.h>
#include <linux/sched/debug.h>
#include <linux/sched/task.h>
#include <linux/sched/task_stack.h>
#include <linux/smp.h>
#include <linux/thread_info.h>

#include <asm/carries.h>
#include <asm/direct.h>
#include <asm/door.h>
#include <asm/host.h>
#include <asm/inside.h>
#include <asm/own.h>
#include <asm/processor.h>
#include <asm/shown.h>
#include <asm/stack.h>

#ifdef HOSTED_CARRIES

/* The task whose thread carries the processor. */
static DEFINE_PER_CPU(struct task_struct *, carrier);

/* kernel/inside_x86_64.S */
asmlinkage void hosted_take_over_idle(struct pt_regs *record, struct hosted_door *door, unsigned long irqs_on,
				      struct task_struct *task);

static unsigned long *sleeps_of(unsigned int cpu)
{
	return &hosted_host->timer_asks[HOSTED_ASKS_SLEEPS(hosted_host->processors) + cpu];
}

unsigned long hosted_near_of(unsigned int cpu)
{
	return READ_ONCE(hosted_host->timer_asks[HOSTED_ASKS_NEARS(hosted_host->processors) + cpu]);
}

struct task_struct *hosted_carrier(unsigned int cpu)
{
	return READ_ONCE(per_cpu(carrier, cpu));
}

struct hosted_door *hosted_door_here(void)
{
	struct task_struct *task = is_idle_task(current) ? this_cpu_read(carrier) : NULL;

	return task ? &task->thread.door : &current->thread.door;
}

/* The thread of `task` carries this processor no more. The task may be another processor's from here on. */
static __always_inline void ends(struct task_struct *task)
{
	this_cpu_write(carrier, NULL);
	if (xchg(&task->thread.carried, HOSTED_CARRIED_NOT) == HOSTED_CARRIED_WANTED)
		hosted_host->lock_kick(&task->thread.carried, ~0UL);
}

/*
 * It is in the scheduler's section as __switch_to() is, whose caller has the lock of the run queue, and so are
 * those below that it calls.
 */
__sched bool hosted_switches_inside(struct task_struct *from, struct task_struct *to)
{
	struct thread_struct *thread = &from->thread;

	if (!hosted_host->carries || !hosted_is_inside())
		return false;
	if (is_idle_task(from))
		return this_cpu_read(carrier) == to;
	/*
	 * One that ends, one that waits for a lock of tasks, whose holder the host is asked to run, and one that is
	 * watched have more to do in the kernel's process.
	 */
	if (!is_idle_task(to) || !from->mm || (READ_ONCE(from->__state) & TASK_DEAD) || thread->sleeps_for ||
	    from->ptrace || test_tsk_thread_flag(from, TIF_SYSCALL_TRACE) ||
	    test_tsk_thread_flag(from, TIF_SINGLESTEP))
		return false;
	thread->carried_on = hosted_this_cpu;
	this_cpu_write(carrier, from);
	/* Before the task can be woken: the lock of the run queue is let go of behind the switch. */
	WRITE_ONCE(thread->carried, HOSTED_CARRIED);
	if (hosted_is_inside())
		return true;
	/* One of the touches above was not in the compartment. */
	ends(from);
	return false;
}

__sched void hosted_switched(void)
{
	/* What left the compartment meanwhile has ended this already. */
	if (likely(!hosted_is_inside()))
		return;
	if (is_idle_task(current)) {
		/*
		 * Whoever takes mappings of the kernel's away looks for the carrier after it said so, and does not
		 * wait for a processor without one (mm/shown.c). The barrier is that of the lock in between.
		 */
		smp_mb();
		hosted_shown_visit();
	} else if (READ_ONCE(current->thread.carried)) {
		ends(current);
	}
}

/*
 * The processor's own thread is asked, and not the program's, which may never run again. It finds the idle task's
 * registers in the kernel's memory while the program's thread waits. While that one runs the idle task, it looks
 * for this before it waits again.
 */
__sched void hosted_carried_home(struct task_struct *task)
{
	u32 *word = &task->thread.carried;

	for (;;) {
		/* All that the other processor's thread wrote of the task is seen behind this. */
		u32 seen = smp_load_acquire(word);

		if (!seen)
			return;
		if (seen == HOSTED_CARRIED) {
			if (cmpxchg(word, HOSTED_CARRIED, HOSTED_CARRIED_WANTED) != HOSTED_CARRIED)
				continue;
			hosted_host->interrupt_send(READ_ONCE(task->thread.carried_on), HOSTED_IRQ_RESCHEDULE);
		}
		hosted_host->lock_wait(word, HOSTED_CARRIED_WANTED, 0, 0);
	}
}

/*
 * Whether another processor has something to run. The last one that has not is to tell the host. One whose
 * thread was rung is about to, and looks for the others itself before it sleeps again: a task that woke another
 * one and then sleeps does so here, although nothing else runs.
 */
static bool others_work(unsigned int cpu)
{
	unsigned int other;

	for_each_online_cpu(other) {
		unsigned long sleeps = READ_ONCE(*sleeps_of(other));

		if (other != cpu && (!sleeps || sleeps == HOSTED_SLEEPS_WOKEN))
			return true;
	}
	return false;
}

bool hosted_idles_inside(void)
{
	unsigned int cpu = hosted_this_cpu;
	struct task_struct *task = this_cpu_read(carrier);
	unsigned long *sleeps, near;
	struct hosted_door *door;

	if (!task || !hosted_is_inside())
		return false;
	door = &task->thread.door;
	sleeps = sleeps_of(cpu);
	/* The processor's own thread alone changes it, which waits for this one. */
	near = hosted_near_of(cpu);
	/*
	 * Said before the interrupts are looked for a last time. Who sends one writes it first and then reads this:
	 * one of the two sees the other. So with two that go to sleep at once, and look for the other's.
	 */
	xchg(sleeps, HOSTED_SLEEPS_CARRIED);
	if (READ_ONCE(hosted_irq_pending[cpu]))
		goto over;
	if (!near || READ_ONCE(task->thread.carried) != HOSTED_CARRIED || !others_work(cpu)) {
		WRITE_ONCE(*sleeps, 0);
		hosted_go_outside();
		return false;
	}
	/* The host reads it as the thread leaves, and takes it away. */
	WRITE_ONCE(door->clock, HOSTED_DOOR_WAITS + near);
	/* It returns here as the thread is woken, or in the kernel's process for anything else. */
	hosted_direct_waits(door->words);
	barrier();
	/*
	 * Only here is the task sure to be there still. Whoever took mappings away since then did not wait for this
	 * thread, and the host may not have had the door to read the word above: what the thread leaves for next is
	 * no wait. In the kernel's process hosted_carried_own() saw to that.
	 */
	if (hosted_is_inside()) {
		WRITE_ONCE(door->clock, 0);
		hosted_shown_visit();
	}
over:
	/* The interrupts are taken as the idle task turns them on, which reads the word after this. */
	xchg(sleeps, 0);
	return true;
}

bool hosted_wakes_carrier(unsigned int cpu)
{
	struct task_struct *task = hosted_carrier(cpu);
	unsigned int state;

	if (!task || READ_ONCE(*sleeps_of(cpu)) != HOSTED_SLEEPS_CARRIED)
		return false;
	state = READ_ONCE(task->__state);
	/* Another task's wake is the processor's own thread's: it would be there after one switch as well. */
	if (state != TASK_WAKING && state != TASK_RUNNING)
		return false;
	return cmpxchg(sleeps_of(cpu), HOSTED_SLEEPS_CARRIED, HOSTED_SLEEPS_WOKEN) == HOSTED_SLEEPS_CARRIED;
}

/* Called from hosted_take_over_idle(), on the idle task's stack below what it goes on with. */
asmlinkage __visible void hosted_carried_over(struct task_struct *task)
{
	hosted_pages_behind();
	ends(task);
}

bool hosted_carried_own(unsigned long ip, unsigned long sp)
{
	struct task_struct *task = current, *idle;
	struct thread_struct *thread = &task->thread;
	struct hosted_door *door = &thread->door;
	unsigned long *end = hosted_stack_end(), irqs_on, bottom;
	struct pt_regs *record;

	if (sp < (unsigned long)end && sp >= (unsigned long)end - THREAD_SIZE) {
		ends(task);
		return true;
	}
	idle = idle_task(hosted_this_cpu);
	bottom = (unsigned long)task_stack_page(idle);
	end = (unsigned long *)(bottom + THREAD_SIZE);
	/* The processor has nothing else to go on with. */
	if (sp > (unsigned long)(end - HOSTED_STACK_WORDS) || sp < bottom + 1024 || !IS_ALIGNED(sp, sizeof(long)))
		panic("hosted: the thread of %s[%d] left as processor %lu at %lx, with its stack at %lx, which is no idle task's\n",
		      task->comm, task_pid_nr(task), hosted_this_cpu, ip, sp);
	irqs_on = READ_ONCE(end[-HOSTED_STACK_IRQS_ON]);
	WRITE_ONCE(end[-HOSTED_STACK_IRQS_ON], 0);

	/* The task is as one that left in the middle of its call: it slept there. */
	WRITE_ONCE(door->clock, 0);
	hosted_door_rest(thread, door->words);
	thread->whole = true;
	thread->changed = true;
	WRITE_ONCE(thread->wanted, false);
	record = hosted_door_record(door->words, ip, sp);
	WRITE_ONCE(door->taken, 1);
	hosted_take_over_idle(record, door, irqs_on, task);
	WRITE_ONCE(door->taken, 0);
	WRITE_ONCE(door->state, HOSTED_DOOR_USER);
	return false;
}
#endif
