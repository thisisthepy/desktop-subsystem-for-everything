/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_CRYPTO_ASSEMBLER_H
#define _ASM_HOSTED_CRYPTO_ASSEMBLER_H

/* What ARM64's code for AES asks of the header of this name. */

#include <asm/stack.h>

	/* The address of `symbol`, wherever the kernel is. */
	.macro	adr_l, to, symbol
	adrp	\to, \symbol
	add	\to, \to, :lo12:\symbol
	.endm

	/* A frame that keeps no register but the frame pointer and the way back. */
	.macro	frame_push, count
	.if	\count
	.error	"no register is kept here"
	.endif
	stp	x29, x30, [sp, #-16]!
	mov	x29, sp
	.endm

	.macro	frame_pop
	ldp	x29, x30, [sp], #16
	.endm

	/*
	 * Goes to `label` when the processor has something else to do, which is then done before the rest:
	 * an interrupt waits, as they are off here (kernel/interrupt_arm64.S finds the word in the same way).
	 */
	.macro	cond_yield, label, one, other
	mov	\one, sp
	adrp	\other, hosted_memory_base
	ldr	\other, [\other, :lo12:hosted_memory_base]
	sub	\one, \one, \other
	orr	\one, \one, #(THREAD_SIZE - 1)
	add	\one, \one, \other
	add	\one, \one, #1
	ldr	\one, [\one, #-HOSTED_STACK_CPU * 8]
	adrp	\other, hosted_irq_pending
	ldr	\other, [\other, :lo12:hosted_irq_pending]
	ldr	\one, [\other, \one, lsl #3]
	cbnz	\one, \label
	.endm

#endif
