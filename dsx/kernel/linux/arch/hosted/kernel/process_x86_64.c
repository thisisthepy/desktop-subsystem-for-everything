// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What a task's registers are as an x86-64 program has them: when a program begins, after a
 * fork, and when the kernel shows them.
 */

#include <linux/printk.h>
#include <linux/sched/debug.h>
#include <linux/sched.h>
#include <linux/sched/task.h>
#include <linux/string.h>

#include <asm/processor.h>

/*
 * The selectors and flags an x86-64 Linux program starts with: 64-bit code and data of the
 * least privilege, and interrupts on. A compartment gives the program exactly these, and a
 * program or a debugger that looks at its registers finds what it finds on real hardware.
 */
#define HOSTED_USER_CS		0x33
#define HOSTED_USER_SS		0x2b
#define HOSTED_USER_FLAGS	0x202

/*
 * The new thread returns 0 from the call that made it, on its own stack and with its own FS base
 * when the caller gave them. A debugger's breakpoints are the traced thread's.
 */
void hosted_fork_registers(struct thread_struct *thread, const struct kernel_clone_args *args)
{
	thread->regs.ax = 0;
	if (args->stack)
		thread->regs.sp = args->stack;
	if (args->flags & CLONE_SETTLS)
		thread->fsbase = args->tls;
	memset(thread->ptrace_bps, 0, sizeof(thread->ptrace_bps));
	thread->ptrace_dr7 = 0;
	thread->debug_status = 0;
}

/* The four breakpoints of the processor are in the thread's own record. */
void hosted_debug_dup(struct thread_struct *thread)
{
}

void hosted_debug_none(struct thread_struct *thread)
{
	memset(thread->debug_given, 0, sizeof(thread->debug_given));
}

void hosted_debug_release(struct thread_struct *thread)
{
}

/* A program takes the place of the one the task ran: its FS and GS bases go with it. */
void hosted_thread_flush(struct task_struct *task)
{
	task->thread.fsbase = 0;
	task->thread.gsbase = 0;
}

/* The registers a new program begins with: its entry, its stack, and nothing else. */
void start_thread(struct pt_regs *regs, unsigned long ip, unsigned long sp)
{
	memset(regs, 0, sizeof(*regs));
	regs->ip = ip;
	regs->sp = sp;
	regs->cs = HOSTED_USER_CS;
	regs->ss = HOSTED_USER_SS;
	regs->flags = HOSTED_USER_FLAGS;
	current->thread.whole = true;
	current->thread.changed = true;
}

void show_regs(struct pt_regs *regs)
{
	pr_info("ip %016lx sp %016lx flags %016lx\n", regs->ip, regs->sp, regs->flags);
	pr_info("ax %016lx bx %016lx cx %016lx dx %016lx\n",
		regs->ax, regs->bx, regs->cx, regs->dx);
	pr_info("si %016lx di %016lx bp %016lx r8 %016lx\n",
		regs->si, regs->di, regs->bp, regs->r8);
	pr_info("r9 %016lx r10 %016lx r11 %016lx r12 %016lx\n",
		regs->r9, regs->r10, regs->r11, regs->r12);
	pr_info("r13 %016lx r14 %016lx r15 %016lx fs %016lx\n", regs->r13, regs->r14, regs->r15,
		user_mode(regs) ? current->thread.fsbase : 0);
}
