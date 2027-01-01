/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * Where a program's system call, or its touch of memory it does not have, enters the kernel's code in its compartment, and where the kernel's
 * process goes on with one that left it (door.c).
 */

#include <linux/linkage.h>

#include <generated/asm-offsets.h>

	.text

/*
 * void hosted_inside(struct pt_regs *regs, unsigned long code, unsigned long address)
 *
 * Called in the compartment, on the task's stack, for a call when `code` is 0, and for an
 * interrupt that stopped the program when it is HOSTED_INSIDE_INTERRUPT. Otherwise the program
 * touched `address`, and `code` is the processor's error code of that. It returns there, or, when the kernel's process
 * took the call over meanwhile, to whoever called hosted_take_over(): the code is the same, and only
 * its last instructions tell the two apart. Between hosted_inside_tail and its end the call is over
 * and nothing is taken over any more. So only the thread itself, in its compartment, gets to where it
 * asks the host to have its process do what the call changed (`owes` in asm/door.h).
 */
SYM_FUNC_START(hosted_inside)
	call	hosted_branches_guard
	subq	$8, %rsp
	testq	%rsi, %rsi
	jne	2f
	call	hosted_inside_work
1:
	addq	$8, %rsp
	/* Its last instructions differ from processor to processor: lib/branches_x86_64.S. */
	jmp	hosted_inside_tail
2:
	call	hosted_inside_touch
	jmp	1b
SYM_FUNC_END(hosted_inside)

/*
 * void hosted_take_over(struct pt_regs *record, struct hosted_door *door, unsigned long irqs_on)
 *
 * Called with interrupts off. Goes on with the registers in `record`, which is written as the host
 * writes one for an interrupt, and returns when hosted_inside() is over.
 */
SYM_FUNC_START(hosted_take_over)
	pushq	%rbp
	pushq	%rbx
	pushq	%r12
	pushq	%r13
	pushq	%r14
	pushq	%r15
	movq	%rsp, HOSTED_DOOR_BACK(%rsi)
.Lgoes_on:
	movq	HOSTED_PT_R15(%rdi), %r15
	movq	HOSTED_PT_R14(%rdi), %r14
	movq	HOSTED_PT_R13(%rdi), %r13
	movq	HOSTED_PT_R12(%rdi), %r12
	movq	HOSTED_PT_BP(%rdi), %rbp
	movq	HOSTED_PT_BX(%rdi), %rbx
	movq	%rdi, %rsp
	/* With interrupts on it goes on as after one, and takes those that came meanwhile first. */
	testq	%rdx, %rdx
	jne	hosted_interrupt_resume
	movq	HOSTED_PT_AX(%rsp), %rax
	movq	HOSTED_PT_CX(%rsp), %rcx
	movq	HOSTED_PT_DX(%rsp), %rdx
	movq	HOSTED_PT_SI(%rsp), %rsi
	movq	HOSTED_PT_DI(%rsp), %rdi
	movq	HOSTED_PT_R8(%rsp), %r8
	movq	HOSTED_PT_R9(%rsp), %r9
	movq	HOSTED_PT_R10(%rsp), %r10
	movq	HOSTED_PT_R11(%rsp), %r11
	movq	HOSTED_PT_SP(%rsp), %rsp
	leaq	-16(%rsp), %rsp
	popfq
	ret
SYM_FUNC_END(hosted_take_over)

/*
 * void hosted_take_over_idle(struct pt_regs *record, struct hosted_door *door, unsigned long irqs_on,
 *			      struct task_struct *task)
 *
 * As hosted_take_over(), with a record that is on the stack of the processor's idle task, while `task` sleeps,
 * whose stack this is called on. Once this is off that one, and not before, hosted_carried_over() says so of
 * the task. It returns in the task, as its hosted_inside() is over.
 */
SYM_FUNC_START(hosted_take_over_idle)
	pushq	%rbp
	pushq	%rbx
	pushq	%r12
	pushq	%r13
	pushq	%r14
	pushq	%r15
	movq	%rsp, HOSTED_DOOR_BACK(%rsi)
	/* The record is at a multiple of 16. */
	movq	%rdi, %rsp
	movq	%rdi, %rbx
	movq	%rdx, %r12
	movq	%rcx, %rdi
	call	hosted_carried_over
	movq	%rbx, %rdi
	movq	%r12, %rdx
	jmp	.Lgoes_on
SYM_FUNC_END(hosted_take_over_idle)
