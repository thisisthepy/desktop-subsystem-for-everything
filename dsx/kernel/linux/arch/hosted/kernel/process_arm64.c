// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What a task's registers are as an ARM64 program has them: when a program begins, after a
 * fork, and when the kernel shows them.
 */

#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/sched/debug.h>
#include <linux/sched/task.h>
#include <linux/sched/task_stack.h>
#include <linux/slab.h>
#include <linux/string.h>

#include <asm/processor.h>

/*
 * The new thread returns 0 from the call that made it, on its own stack and with its own thread
 * pointer when the caller gave them; TPIDR2_EL0 begins at 0 with a new thread pointer, as on
 * ARM64's Linux. A debugger's breakpoints and watchpoints are the traced thread's (hosted_debug_dup()).
 */
void hosted_fork_registers(struct thread_struct *thread, const struct kernel_clone_args *args)
{
	thread->regs.regs[0] = 0;
	if (args->stack)
		thread->regs.sp = args->stack;
	if (args->flags & CLONE_SETTLS) {
		thread->tp_value = args->tls;
		thread->tp2_value = 0;
	}
	thread->fault_address = 0;
	thread->fault_code = 0;
	/* The maker's keys, which its code signed the stack with, on a host thread of its own. */
	thread->keys_given = false;
	thread->tagged_given = false;
}

bool hosted_debug_place(struct thread_struct *thread, gfp_t flags)
{
	if (!thread->debugged)
		thread->debugged = kzalloc(sizeof(*thread->debugged), flags);
	return thread->debugged;
}

void hosted_debug_dup(struct thread_struct *thread)
{
	thread->debugged = NULL;
	thread->debug_any = false;
}

void hosted_debug_none(struct thread_struct *thread)
{
	if (thread->debugged)
		memset(thread->debugged->given, 0, sizeof(thread->debugged->given));
}

void hosted_debug_release(struct thread_struct *thread)
{
	kfree(thread->debugged);
	thread->debugged = NULL;
}

/*
 * A program takes the place of the one the task ran: its thread pointers go with it, it gets
 * keys of its own, and it passes untagged pointers to system calls until it says otherwise.
 */
void hosted_thread_flush(struct task_struct *task)
{
	task->thread.tp_value = 0;
	task->thread.tp2_value = 0;
	hosted_keys_new(task);
	clear_tsk_thread_flag(task, TIF_TAGGED_ADDR);
	/* The new program has a new host thread, which starts without them. */
	task->thread.tagged_given = false;
}

/*
 * The registers a new program begins with: its entry, its stack, EL0 with every exception
 * unmasked, and nothing else. It did not enter the kernel by a system call.
 */
void start_thread(struct pt_regs *regs, unsigned long pc, unsigned long sp)
{
	memset(regs, 0, sizeof(*regs));
	regs->pc = pc;
	regs->sp = sp;
	regs->pstate = PSR_MODE_EL0t;
	regs->syscallno = -1;
	current->thread.whole = true;
	current->thread.changed = true;
}

void show_regs(struct pt_regs *regs)
{
	int i;

	pr_info("pc %016llx sp %016llx pstate %08llx\n", regs->pc, regs->sp, regs->pstate);
	for (i = 0; i < 30; i += 3)
		pr_info("x%-2d %016llx x%-2d %016llx x%-2d %016llx\n", i, regs->regs[i],
			i + 1, regs->regs[i + 1], i + 2, regs->regs[i + 2]);
	pr_info("x30 %016llx tpidr %016lx\n", regs->regs[30],
		user_mode(regs) ? current->thread.tp_value : 0);
}
