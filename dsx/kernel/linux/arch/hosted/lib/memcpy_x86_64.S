/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * memcpy() and memmove() for x86-64.
 *
 * The kernel's own (arch/x86/lib) choose their way by writing to the kernel's code as it starts
 * (ALTERNATIVE), and this kernel's code is the host's copy of a file, which nobody writes. Unchosen, they
 * have no string instruction at all. So there is one way here, which is a good one on each processor:
 * registers for a few bytes, and `rep movsq` for many, which every x86-64 processor does in whole
 * lines. (`rep movsb` is as good only on those that say so.)
 */

#include <linux/export.h>
#include <linux/linkage.h>

	.text

/* From this many bytes on, starting the string instruction costs less than it saves. */
#define MANY	256

/* void *memmove(void *to, const void *from, size_t count) */
SYM_FUNC_START(memmove)
	movq	%rdi, %rcx
	subq	%rsi, %rcx
	/* As one number without a sign: `to` is before `from`, or behind all of it. */
	cmpq	%rdx, %rcx
	jae	memcpy
	movq	%rdi, %rax
	cmpq	$32, %rdx
	jbe	.Lfew

	/* From the end on, until no more than 32 bytes are left at the beginning. */
.Lbackwards:
	movq	-8(%rsi,%rdx), %r8
	movq	-16(%rsi,%rdx), %r9
	movq	-24(%rsi,%rdx), %r10
	movq	-32(%rsi,%rdx), %r11
	movq	%r8, -8(%rdi,%rdx)
	movq	%r9, -16(%rdi,%rdx)
	movq	%r10, -24(%rdi,%rdx)
	movq	%r11, -32(%rdi,%rdx)
	subq	$32, %rdx
	cmpq	$32, %rdx
	ja	.Lbackwards
	jmp	.Lfew
SYM_FUNC_END(memmove)
EXPORT_SYMBOL(memmove)

/*
 * void *memcpy(void *to, const void *from, size_t count)
 *
 * Also for bytes that overlap when `to` is before `from`: nothing is written over before it was read.
 */
SYM_FUNC_START(memcpy)
	movq	%rdi, %rax
	cmpq	$32, %rdx
	jbe	.Lfew
	cmpq	$MANY, %rdx
	jae	.Lmany

.Lforwards:
	movq	(%rsi), %r8
	movq	8(%rsi), %r9
	movq	16(%rsi), %r10
	movq	24(%rsi), %r11
	addq	$32, %rsi
	movq	%r8, (%rdi)
	movq	%r9, 8(%rdi)
	movq	%r10, 16(%rdi)
	movq	%r11, 24(%rdi)
	addq	$32, %rdi
	subq	$32, %rdx
	cmpq	$32, %rdx
	ja	.Lforwards

	/* Up to 32 bytes: the first and the last of them, which may be some twice, all read before one is
	   written. */
.Lfew:
	cmpq	$16, %rdx
	jb	.Lunder_16
	movq	(%rsi), %r8
	movq	8(%rsi), %r9
	movq	-16(%rsi,%rdx), %r10
	movq	-8(%rsi,%rdx), %r11
	movq	%r8, (%rdi)
	movq	%r9, 8(%rdi)
	movq	%r10, -16(%rdi,%rdx)
	movq	%r11, -8(%rdi,%rdx)
	RET
.Lunder_16:
	cmpq	$8, %rdx
	jb	.Lunder_8
	movq	(%rsi), %r8
	movq	-8(%rsi,%rdx), %r9
	movq	%r8, (%rdi)
	movq	%r9, -8(%rdi,%rdx)
	RET
.Lunder_8:
	cmpq	$4, %rdx
	jb	.Lunder_4
	movl	(%rsi), %r8d
	movl	-4(%rsi,%rdx), %r9d
	movl	%r8d, (%rdi)
	movl	%r9d, -4(%rdi,%rdx)
	RET
.Lunder_4:
	cmpq	$2, %rdx
	jb	.Lunder_2
	movzwl	(%rsi), %r8d
	movzwl	-2(%rsi,%rdx), %r9d
	movw	%r8w, (%rdi)
	movw	%r9w, -2(%rdi,%rdx)
	RET
.Lunder_2:
	testq	%rdx, %rdx
	jz	.Lnone
	movzbl	(%rsi), %r8d
	movb	%r8b, (%rdi)
.Lnone:
	RET

	/* The last eight are read first, since the words before them may be written over them. */
.Lmany:
	movq	-8(%rsi,%rdx), %r8
	leaq	-8(%rdi,%rdx), %r9
	movq	%rdx, %rcx
	shrq	$3, %rcx
	rep movsq
	movq	%r8, (%r9)
	RET
SYM_FUNC_END(memcpy)
EXPORT_SYMBOL(memcpy)
