/* SPDX-License-Identifier: Apache-2.0 */
/*
 * The way of a program's thread into the kernel's code in the program's own compartment and back, and what
 * that code does with instructions of ring 0 (hosted_door.c).
 *
 * The code may leave the compartment at any instruction and go on in the host's process, in ring 3, where
 * those instructions are not allowed. So each function here asks the processor which ring it is in, and
 * hosted_door.c knows from which label to which one the code goes on elsewhere, and where.
 */
#include <i386/asm.h>
#include <i386/proc_reg.h>
#include <hosted/hosted_asm.h>
#include <assym.s>

	.section __TEXT, __text
	.code64

/*
 * hosted_door_enter(struct hosted_registers *registers, uint64_t code, uint64_t address)
 *
 * The host enters it in the compartment, on the few bytes below the registers, with interrupts off. The
 * processor walks the kernel's tables from here on, so it says so first, for whoever changes them, and
 * then forgets what it read of them before that: writing to CR4 does both in this order. A change of the
 * bit there that allows global entries, of which there are none, has the processor forget all of them. The
 * host may give the thread another CR3 at any instruction, so nothing here writes back one that it read.
 */
#define FORGET	  \
	movq	%cr4, %rax			; \
	xorq	$(CR4_PGE), %rax		; \
	movq	%rax, %cr4

	.globl	EXT(hosted_door_enter)
	.globl	EXT(hosted_door_entered)
	.align	4, 0x90
EXT(hosted_door_enter):
	movq	(HT_PROCESSOR - HT_REGISTERS)(%rdi), %rax
	movl	$1, CPU_HOSTED_INSIDE(%rax)
	FORGET
	movq	(HT_STACK - HT_REGISTERS)(%rdi), %rsp
	xorl	%ebp, %ebp
EXT(hosted_door_entered):
	call	EXT(hosted_door_work)
	ud2

/*
 * hosted_door_back(struct hosted_registers *registers)
 *
 * To the program, with these. The host's address for that is still below them. It returns when the
 * code is in the host's process.
 */
	.globl	EXT(hosted_door_back)
	.globl	EXT(hosted_door_back_end)
	.align	4, 0x90
EXT(hosted_door_back):
	movl	%cs, %eax
	testb	$3, %al
	jnz	EXT(hosted_door_back_end)
	leaq	-8(%rdi), %rsp
	ret
EXT(hosted_door_back_end):
	ret

/*
 * hosted_go_on(const struct hosted_registers *registers, bool interrupts_on)
 *
 * In the host's process. Goes on with the registers, which stand as the host writes them for an interrupt
 * (hosted_entry.s): the address and the flags are below where the stack pointer was. With interrupts on it is
 * the way of an interrupt, which takes those that wait first. Without, everything is given back at once.
 */
	.globl	EXT(hosted_go_on)
	.align	4, 0x90
EXT(hosted_go_on):
	movq	0(%rdi), %r15
	movq	8(%rdi), %r14
	movq	16(%rdi), %r13
	movq	24(%rdi), %r12
	movq	32(%rdi), %rbp
	movq	40(%rdi), %rbx
	movq	%rdi, %rsp
	testb	%sil, %sil
	jne	EXT(hosted_interrupt_entry)
	movq	48(%rsp), %r11
	movq	56(%rsp), %r10
	movq	64(%rsp), %r9
	movq	72(%rsp), %r8
	movq	80(%rsp), %rax
	movq	88(%rsp), %rcx
	movq	96(%rsp), %rdx
	movq	104(%rsp), %rsi
	movq	112(%rsp), %rdi
	movq	152(%rsp), %rsp
	leaq	-16(%rsp), %rsp
	popfq
	ret

/*
 * vm_size_t hosted_window_copy(void *to, const void *from, vm_size_t length, bool guarded)
 *
 * Returns how many bytes are left. With `guarded` the processor lets ring 0 at a program's page only
 * between stac and clac. Code that leaves the compartment between the two labels goes on at the second,
 * with the flag of stac taken away.
 */
	.globl	EXT(hosted_window_copy)
	.globl	EXT(hosted_window_copy_from)
	.globl	EXT(hosted_window_copy_to)
	.align	4, 0x90
EXT(hosted_window_copy):
	movzbl	%cl, %r8d
	movq	%rdx, %rcx
	cld
EXT(hosted_window_copy_from):
	movl	%cs, %eax
	testb	$3, %al
	jnz	EXT(hosted_window_copy_to)
	testl	%r8d, %r8d
	jz	1f
	stac
1:
	rep
	movsb
	testl	%r8d, %r8d
	jz	EXT(hosted_window_copy_to)
	clac
EXT(hosted_window_copy_to):
	movq	%rcx, %rax
	ret

/*
 * bool hosted_window_word(void *to, const void *from, vm_size_t length, bool guarded)
 *
 * 4 or 8 bytes, each in one access. What was written is not written again, as somebody else may have
 * changed it since: code that leaves behind the write goes on at the end, and before it at the last label.
 */
#define WINDOW_WORD(from, done, to, move, a)	  \
	.globl	EXT(from)			; \
	.globl	EXT(done)			; \
	.globl	EXT(to)				; \
EXT(from):					; \
	movl	%cs, %eax			; \
	testb	$3, %al				; \
	jnz	EXT(hosted_window_word_left)	; \
	testl	%r8d, %r8d			; \
	jz	1f				; \
	stac					; \
1:						; \
	move	(%rsi), a			; \
	move	a, (%rdi)			; \
EXT(done):					; \
	testl	%r8d, %r8d			; \
	jz	EXT(to)				; \
	clac					; \
EXT(to):					; \
	movl	$1, %eax			; \
	ret

	.globl	EXT(hosted_window_word)
	.globl	EXT(hosted_window_word_left)
	.align	4, 0x90
EXT(hosted_window_word):
	movzbl	%cl, %r8d
	cmpq	$8, %rdx
	je	EXT(hosted_window_long_from)
WINDOW_WORD(hosted_window_word_from, hosted_window_word_done, hosted_window_word_to, movl, %eax)
WINDOW_WORD(hosted_window_long_from, hosted_window_long_done, hosted_window_long_to, movq, %rax)
EXT(hosted_window_word_left):
	xorl	%eax, %eax
	ret

/*
 * bool hosted_ring(unsigned long cpu)
 *
 * The program's process wakes the processor, which sleeps, and the code goes on behind the halt. It reads the
 * number in the first word of what the host keeps of the thread, which GS leads to in a compartment. False
 * where the code may not halt, and then nobody was woken.
 */
	.globl	EXT(hosted_ring)
	.globl	EXT(hosted_ring_done)
	.globl	EXT(hosted_ring_not)
	.align	4, 0x90
EXT(hosted_ring):
	movl	%cs, %eax
	testb	$3, %al
	jnz	EXT(hosted_ring_not)
	movq	%rdi, %gs:0
	hlt
EXT(hosted_ring_done):
	movl	$1, %eax
	ret
EXT(hosted_ring_not):
	xorl	%eax, %eax
	ret

/*
 * hosted_tables_forget()
 *
 * The processor forgets what it read of the kernel's tables, as no entry of the kernel's is global. In the
 * host's process there is nothing to forget: no processor walks them there.
 */
	.globl	EXT(hosted_tables_forget)
	.globl	EXT(hosted_tables_forget_end)
	.align	4, 0x90
EXT(hosted_tables_forget):
	movl	%cs, %eax
	testb	$3, %al
	jnz	EXT(hosted_tables_forget_end)
	FORGET
EXT(hosted_tables_forget_end):
	ret

/*
 * hosted_go_outside_keep()
 *
 * For the first line of a function that uses the vector registers: in a program's compartment those are the
 * program's, so the function runs in the host's process. Its arguments stay in their registers.
 */
	.globl	EXT(hosted_go_outside_keep)
	.align	4, 0x90
EXT(hosted_go_outside_keep):
	pushq	%rdi
	pushq	%rsi
	pushq	%rdx
	pushq	%rcx
	pushq	%r8
	pushq	%r9
	call	EXT(hosted_go_outside)
	popq	%r9
	popq	%r8
	popq	%rcx
	popq	%rdx
	popq	%rsi
	popq	%rdi
	ret
