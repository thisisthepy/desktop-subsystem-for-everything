/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * memset() for x86-64, the way memcpy() is (memcpy_x86_64.S): the processor's string instruction from
 * where it is worth it, and registers before.
 */

#include <linux/export.h>
#include <linux/linkage.h>

	.text

#define MANY	256

/* void *memset(void *to, int byte, size_t count) */
SYM_FUNC_START(memset)
	movq	%rdi, %r9
	movzbl	%sil, %esi
	movabsq	$0x0101010101010101, %rax
	imulq	%rsi, %rax
	cmpq	$16, %rdx
	jb	.Lunder_16
	/* The last 16 first: what is before them ends in whole pieces of 16, or runs into them. */
	movq	%rax, -16(%rdi,%rdx)
	movq	%rax, -8(%rdi,%rdx)
	cmpq	$MANY, %rdx
	jae	.Lmany
.Lloop:
	movq	%rax, (%rdi)
	movq	%rax, 8(%rdi)
	addq	$16, %rdi
	subq	$16, %rdx
	cmpq	$16, %rdx
	ja	.Lloop
	movq	%r9, %rax
	RET
.Lmany:
	movq	%rdx, %rcx
	shrq	$3, %rcx
	rep stosq
	movq	%r9, %rax
	RET
.Lunder_16:
	cmpq	$8, %rdx
	jb	.Lunder_8
	movq	%rax, (%rdi)
	movq	%rax, -8(%rdi,%rdx)
	movq	%r9, %rax
	RET
.Lunder_8:
	cmpq	$4, %rdx
	jb	.Lunder_4
	movl	%eax, (%rdi)
	movl	%eax, -4(%rdi,%rdx)
	movq	%r9, %rax
	RET
.Lunder_4:
	cmpq	$2, %rdx
	jb	.Lunder_2
	movw	%ax, (%rdi)
	movw	%ax, -2(%rdi,%rdx)
	movq	%r9, %rax
	RET
.Lunder_2:
	testq	%rdx, %rdx
	jz	.Lnone
	movb	%al, (%rdi)
.Lnone:
	movq	%r9, %rax
	RET
SYM_FUNC_END(memset)
EXPORT_SYMBOL(memset)
