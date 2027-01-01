/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * Switching between two tasks' kernel stacks, and the first instructions of a new kernel
 * thread. The kernel is System V x86-64 code, so a task that is switched away from only has
 * to keep the registers a function keeps for its caller; the rest are the compiler's to save
 * around the call that got here.
 */

#include <linux/init.h>
#include <linux/linkage.h>

#include <generated/asm-offsets.h>
#include <asm/stack.h>

/*
 * void hosted_start(const struct hosted_host *host)
 *
 * Where the host process enters the kernel, once, on the thread that becomes the kernel's
 * first processor. The kernel's first task has a stack of its own like every task, so the
 * kernel moves to it before anything else and never uses the host thread's stack again. The
 * stack's last word names its task, as every kernel stack's does (asm/current.h). It
 * does not return: it ends through the host's halt. It is start code like the C code it
 * calls, and goes with it when the kernel frees what only its start needed.
 */
	__INIT
SYM_FUNC_START(hosted_start)
	leaq	init_stack + HOSTED_THREAD_SIZE - HOSTED_STACK_WORDS * 8(%rip), %rsp
	leaq	init_task(%rip), %rax
	movq	%rax, (HOSTED_STACK_WORDS - HOSTED_STACK_TASK) * 8(%rsp)
	movq	$0, (HOSTED_STACK_WORDS - HOSTED_STACK_IRQS_ON) * 8(%rsp)
	movq	$0, (HOSTED_STACK_WORDS - HOSTED_STACK_CPU) * 8(%rsp)
	call	hosted_begin
	ud2
SYM_FUNC_END(hosted_start)

	.text

/*
 * void hosted_secondary_entry(const struct hosted_host *host)
 *
 * Where the thread of a processor after the first enters the kernel. It moves at once to the
 * stack of that processor's idle task, which __cpu_up() made ready (smp.c), and does not
 * return either.
 */
SYM_FUNC_START(hosted_secondary_entry)
	movq	hosted_starting_stack(%rip), %rsp
	call	hosted_secondary_begin
	ud2
SYM_FUNC_END(hosted_secondary_entry)

/*
 * struct task_struct *hosted_switch_stack(unsigned long *keep, unsigned long take,
 *					    struct task_struct *left)
 */
SYM_FUNC_START(hosted_switch_stack)
	pushq	%rbp
	pushq	%rbx
	pushq	%r12
	pushq	%r13
	pushq	%r14
	pushq	%r15
	movq	%rsp, (%rdi)
	movq	%rsi, %rsp
	popq	%r15
	popq	%r14
	popq	%r13
	popq	%r12
	popq	%rbx
	popq	%rbp
	movq	%rdx, %rax
	RET
SYM_FUNC_END(hosted_switch_stack)

/*
 * A new kernel thread arrives here from hosted_switch_stack(), with the task that was left in
 * rax and, from the frame copy_thread() made, its function in r12 and the argument in r13.
 * The stack is 16 bytes aligned.
 */
SYM_FUNC_START(hosted_thread_start)
	movq	%rax, %rdi
	call	schedule_tail
	movq	%r13, %rdi
	call	__x86_indirect_thunk_r12
	/*
	 * A kernel thread's function returns only after it has made the task a guest process
	 * (kernel_execve), to go and run it.
	 */
	call	hosted_guest
	ud2
SYM_FUNC_END(hosted_thread_start)

/*
 * A task made by a guest process's fork or clone arrives here from hosted_switch_stack(), with
 * the task that was left in rax. Its registers are the copy copy_thread() made.
 */
SYM_FUNC_START(hosted_fork_start)
	movq	%rax, %rdi
	call	schedule_tail
	call	hosted_guest
	ud2
SYM_FUNC_END(hosted_fork_start)
