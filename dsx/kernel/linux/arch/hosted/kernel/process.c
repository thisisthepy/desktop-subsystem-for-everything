// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Tasks: starting one, switching between two, and what a task shows of itself.
 */

#include <linux/errno.h>
#include <linux/gfp.h>
#include <linux/hw_breakpoint.h>
#include <linux/mm.h>
#include <linux/personality.h>
#include <linux/printk.h>
#include <linux/ptrace.h>
#include <linux/random.h>
#include <linux/sched.h>
#include <linux/sched/debug.h>
#include <linux/sched/signal.h>
#include <linux/sched/task.h>
#include <linux/sched/task_stack.h>
#include <linux/string.h>

#include <asm/carries.h>
#include <asm/ending.h>
#include <asm/host.h>
#include <asm/host_pages.h>
#include <asm/current.h>
#include <asm/door.h>
#include <asm/exec.h>
#include <asm/leave.h>
#include <asm/mmu_context.h>
#include <asm/own.h>
#include <asm/pass.h>
#include <asm/processor.h>
#include <asm/switch_to.h>

/*
 * A new thread of a guest process starts with its maker's floating point and vector registers
 * and their control words, as with its other registers. The host's thread for it is made when
 * it first runs, and takes them then.
 */
static int copy_extended(struct thread_struct *thread)
{
	unsigned long length, parts, area;

	/* The maker's own, which the call kept as it began (hosted_maker_begins()). */
	if (current->thread.extended) {
		thread->extended = current->thread.extended;
		thread->extended_length = current->thread.extended_length;
		current->thread.extended = 0;
		return 0;
	}
	area = __get_free_pages(GFP_KERNEL, HOSTED_EXTENDED_ORDER);
	if (!area)
		return -ENOMEM;
	length = hosted_host->guest_extended(current->thread.guest, __pa(area),
					     HOSTED_EXTENDED_MOST, &parts);
	if (!length) {
		free_pages(area, HOSTED_EXTENDED_ORDER);
		return -EAGAIN;
	}
	thread->extended = area;
	thread->extended_length = length;
	return 0;
}

#ifdef CONFIG_HOSTED_DOOR
void hosted_maker_begins(void)
{
	unsigned long area = __get_free_pages(GFP_KERNEL, HOSTED_EXTENDED_ORDER), length;

	if (!area)
		return;
	length = hosted_extended_here(area);
	if (!length) {
		free_pages(area, HOSTED_EXTENDED_ORDER);
		return;
	}
	current->thread.extended = area;
	current->thread.extended_length = length;
}

void hosted_maker_ends(void)
{
	/* The call made no task. Its next one may have other values. */
	if (current->thread.extended)
		free_pages(current->thread.extended, HOSTED_EXTENDED_ORDER);
	current->thread.extended = 0;
}
#endif

/*
 * A new task starts as if it had been switched away from: a frame on top of its own kernel
 * stack that the first switch to it pops. A kernel thread's frame leads to
 * hosted_thread_start with its function and the argument.
 */
int copy_thread(struct task_struct *task, const struct kernel_clone_args *args)
{
	struct hosted_switch_frame *frame;
	struct thread_struct *thread = &task->thread;
	unsigned long *end = (unsigned long *)(task_stack_page(task) + THREAD_SIZE);
	unsigned long top;

	/*
	 * Below the words at the stack's end (asm/stack.h), which keep the stack 16 bytes
	 * aligned when the frame has been popped and hosted_thread_start makes its first call.
	 */
	top = (unsigned long)(end - HOSTED_STACK_WORDS);
	/*
	 * The stack's last word names its task: it is how the task is found. The word before
	 * it says whether the processor takes interrupts: the task is a copy of one that took
	 * them, and it starts, as every task a processor switches to, with them off. The
	 * processor's number is written when a processor switches to the task.
	 */
	memset(end - HOSTED_STACK_WORDS, 0, HOSTED_STACK_WORDS * sizeof(*end));
	end[-HOSTED_STACK_TASK] = (unsigned long)task;
	frame = (struct hosted_switch_frame *)top - 1;
	memset(frame, 0, sizeof(*frame));
	if (args->fn) {
		hosted_frame_kernel(frame, args->fn, args->fn_arg);
		memset(thread, 0, sizeof(*thread));
	} else {
		/*
		 * The task's copy of the calling thread's registers is whole: a system call
		 * that makes a task fetches them first. The new thread returns 0 from the call,
		 * on its own stack and with its own thread pointer when the caller gave them.
		 */
		hosted_frame_fork(frame);
		hosted_fork_registers(thread, args);
		thread->guest = 0;
		/* The parent's work to send pages home is its own (mm/own.c). */
		thread->home_armed = false;
		thread->home_left = false;
		thread->whole = true;
		thread->changed = true;
		thread->in_syscall = false;
		/* The maker may be in the kernel's code of a compartment: the new thread is not. */
		memset(&thread->door, 0, sizeof(thread->door));
		thread->carried = HOSTED_CARRIED_NOT;
#ifdef CONFIG_HOSTED_TEST_SPENT
		thread->asks = 0;
		thread->asks_since = 0;
		thread->asks_told = 0;
#endif
		/* A new host thread has no breakpoint. */
		hosted_debug_none(thread);
		/*
		 * The calls its seccomp filters may refuse are the maker's, as the filters are, and
		 * the new host thread is told of them before it runs (kernel/pass.c).
		 */
		thread->pass_told = false;
		thread->pass_filter = NULL;
		/* The new host thread's own pages are set aside when it first runs (mm/host.c). */
		thread->host_pages = 0;
		hosted_lives(task, task->mm);
		thread->guest_mm = NULL;
		hosted_pass_clone(task, args->flags);
	}
	thread->sp = (unsigned long)frame;
	thread->stack_given = 0;
	return args->fn ? 0 : copy_extended(thread);
}

DEFINE_PER_CPU(struct task_struct *, hosted_runs);

/*
 * Called with interrupts off. The task that goes on is the current one once the processor is
 * on its stack. It counts as the scheduler's, so that a sleeping task is shown to wait where
 * it called the scheduler. It has the lock of the processor's run queue: see kernel/lock_wait.c for what a
 * change here has to pass before it is merged.
 */
__sched struct task_struct *__switch_to(struct task_struct *from, struct task_struct *to)
{
	unsigned long *end = (unsigned long *)(task_stack_page(to) + THREAD_SIZE);

	if (unlikely(from->mm && READ_ONCE(from->mm->context.ahead)))
		hosted_space_waits(from);
	/*
	 * A program's compartment runs its own thread alone, and the idle task of the processor that the thread
	 * carries. Another task goes on in the kernel's process, once no thread of its program's stands in for a
	 * processor with the task's stack still that processor's.
	 */
	if (!hosted_switches_inside(from, to)) {
		hosted_go_outside();
		if (unlikely(READ_ONCE(to->thread.carried)))
			hosted_carried_home(to);
	}
	/* The scheduler lets go of the task that is left only after this. */
	this_cpu_write(hosted_runs, to);
#ifdef CONFIG_HOSTED_LOCK_WAIT
	if (unlikely(from->thread.sleeps_for) && READ_ONCE(from->__state))
		hosted_sleeps_for(from);
#endif
	/* The scheduler put the task on this processor, which says so on the task's stack. */
	end[-HOSTED_STACK_CPU] = task_thread_info(to)->cpu;
	from = hosted_switch_stack(&from->thread.sp, to->thread.sp, from);
	hosted_switched();
	return from;
}

/* A program takes the place of the one the task ran: nothing of the old one's stays. */
void flush_thread(void)
{
	flush_ptrace_hw_breakpoint(current);
	exit_thread(current);
	hosted_thread_flush(current);
}

/* The host's thread goes with the program it ran: with the task, or with what it ran before. */
void exit_thread(struct task_struct *task)
{
	if (task == current && (task->flags & PF_EXITING))
		hosted_look_home_end();
	/* One that could not be made after all. Any other left its address space before. */
	if (task != current && task->mm)
		hosted_lives_no_more(task, task->mm);
	/* With a new program, or with the last thread. */
	if (task == current && (!(task->flags & PF_EXITING) || !atomic_read(&task->signal->live)))
		hosted_limits_end();
	/* Last: from here on the host does nothing for the program. */
	if (task == current && (task->flags & PF_EXITING) && task->thread.guest_mm)
		hosted_leave_over(task->thread.guest_mm);
	if (task->thread.guest)
		hosted_host->guest_close(task->thread.guest);
	task->thread.guest = 0;
	if (task->thread.guest_mm)
		hosted_space_let_go(task->thread.guest_mm);
	task->thread.guest_mm = NULL;
	/* The next host thread starts with no breakpoint. */
	hosted_debug_none(&task->thread);
	/* A task that ends before it ran still has what it was to start with. */
	if (task->thread.extended)
		free_pages(task->thread.extended, HOSTED_EXTENDED_ORDER);
	task->thread.extended = 0;
}

/* No two programs have their stack at the same place in a page. It is aligned to 16 bytes. */
unsigned long arch_align_stack(unsigned long sp)
{
	if (randomize_va_space && !(current->personality & ADDR_NO_RANDOMIZE))
		sp -= get_random_u32_below(2 * PAGE_SIZE);
	return ALIGN_DOWN(sp, 16);
}

/*
 * Nothing to run: the processor's host thread waits in the host until an interrupt does.
 * Called with interrupts off and returns with them off; the interrupt is taken when the idle
 * loop turns them on.
 */
void arch_cpu_idle(void)
{
	if (!hosted_idles_inside())
		hosted_host->idle();
}
