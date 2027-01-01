/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Where the kernel's indirect branches and returns go by, as its own arch/x86/lib/retpoline.S has it.
 *
 * The compiler makes each of them a jump to a function here (-mretpoline-external-thunk and
 * -mfunction-return=thunk-extern). Linux writes over each such place as it starts, for the processor that
 * it finds. This kernel's code is the pages of a file that all programs have, so nothing is written over
 * but one of its pages: the functions are here once for each kind of processor, in sets of the same layout,
 * and whoever places the image copies one over the first (dsx/kernel/image.rs, by the note in
 * vmlinux.lds.S). A set refers to nothing outside of it but by the distance from where it goes.
 *
 * The kinds are those of dsx/syscall/defences_x86_64.rs, by the same numbers. In each of them every
 * branch that the processor could foresee wrong is in the upper half of a cache line.
 */

#include <linux/linkage.h>

#include <generated/asm-offsets.h>
#include <asm/branches.h>

#define SAFE_RETURN	0x104
#define SAFE_17		0x640

/* The end of the way to the program: hosted_inside()'s last instructions, see kernel/inside_x86_64.S. */
.macro TAIL kind:req, set:req
	.org	\set + HOSTED_BRANCHES_TAIL, 0xcc
	cmpl	$0, HOSTED_DOOR_TAKEN(%rax)
	jne	3f
	cmpl	$0, HOSTED_DOOR_OWES(%rax)
	je	4f
	orq	$HOSTED_ASKS_CHANGES, %gs:HOSTED_ASKS_AT
	jmp	4f
	.org	\set + HOSTED_BRANCHES_TAIL + 0x60, 0xcc
4:
	.if	\kind == HOSTED_BRANCHES_SAFE_17 || \kind == HOSTED_BRANCHES_SAFE_19
	/* No processor foresees a far return. Its selector is the one that this code has. */
	pushq	(%rsp)
	movw	%cs, 8(%rsp)
	lretq
	.else
	ret
	.endif
	int3
	.org	\set + HOSTED_BRANCHES_TAIL_END, 0xcc
	/* In the kernel's process, to whoever called hosted_take_over(). */
3:
	movq	HOSTED_DOOR_BACK(%rax), %rsp
	popq	%r15
	popq	%r14
	popq	%r13
	popq	%r12
	popq	%rbx
	popq	%rbp
	ret
	int3
.endm

/* One function for the branch to what is in a register. */
.macro BRANCH kind:req, set:req, reg:req, number:req
	.org	\set + HOSTED_BRANCHES_REGISTERS + 64 * \number + 32, 0xcc
	.if	\kind == HOSTED_BRANCHES_PLAIN
	jmp	*%\reg
	.else
	call	1f
2:
	pause
	lfence
	jmp	2b
1:
	movq	%\reg, (%rsp)
	.if	\kind == HOSTED_BRANCHES_UNFORESEEN
	ret
	.else
	jmp	\set + HOSTED_BRANCHES_RETURN
	.endif
	.endif
	int3
.endm

.macro SET kind:req, set:req
\set:
	.long	\kind

	.org	\set + HOSTED_BRANCHES_RETURN, 0xcc
	.if	\kind == HOSTED_BRANCHES_SAFE_17
	call	\set + SAFE_17
	ud2
	.elseif	\kind == HOSTED_BRANCHES_SAFE_19
	call	\set + SAFE_RETURN
	ud2
	.else
	ret
	int3
	.endif

	/*
	 * Called first of all on each way into the kernel, before any other function returns: has the
	 * processor forget what the program taught it of the one return that there is.
	 */
	.org	\set + HOSTED_BRANCHES_GUARD, 0xcc
	.if	\kind == HOSTED_BRANCHES_SAFE_17
	jmp	\set + SAFE_17 - 2
	.elseif	\kind == HOSTED_BRANCHES_SAFE_19
	/* jmp hosted_branches_untrain, counted from where the set goes. */
	.byte	0xe9
	.long	-(HOSTED_BRANCHES_APART + HOSTED_BRANCHES_GUARD + 5)
	.else
	ret
	int3
	.endif

	/*
	 * Its address and the one of hosted_branches_untrain differ in four bits alone, by which Zen 3 and 4
	 * take the two for the same place.
	 */
	.if	\kind == HOSTED_BRANCHES_SAFE_19
	.org	\set + SAFE_RETURN, 0xcc
	leaq	8(%rsp), %rsp
	ret
	int3
	.endif

	TAIL	\kind, \set

	BRANCH	\kind, \set, rax, 0
	BRANCH	\kind, \set, rcx, 1
	BRANCH	\kind, \set, rdx, 2
	BRANCH	\kind, \set, rbx, 3
	BRANCH	\kind, \set, rbp, 5
	BRANCH	\kind, \set, rsi, 6
	BRANCH	\kind, \set, rdi, 7
	BRANCH	\kind, \set, r8, 8
	BRANCH	\kind, \set, r9, 9
	BRANCH	\kind, \set, r10, 10
	BRANCH	\kind, \set, r11, 11
	BRANCH	\kind, \set, r12, 12
	BRANCH	\kind, \set, r13, 13
	BRANCH	\kind, \set, r14, 14
	BRANCH	\kind, \set, r15, 15

	/*
	 * Zen 1 and 2 forget a return by running its bytes as the middle of another instruction, which begins
	 * two before them: movabs $0xccccc30824648d48, %rax. Those begin a cache line.
	 */
	.if	\kind == HOSTED_BRANCHES_SAFE_17
	.org	\set + SAFE_17 - 2, 0xcc
	.byte	0x48, 0xb8
	leaq	8(%rsp), %rsp
	ret
	int3
	int3
	lfence
	call	\set + SAFE_17
	ud2
	.endif
	.org	\set + HOSTED_BRANCHES_LEN, 0xcc
.endm

	.section .hosted.branches, "ax", @progbits
	.balign	64
	SET	HOSTED_BRANCHES_PLAIN, hosted_branches_first

.macro NAMES name:req, at:req
	.globl	\name
	.set	\name, hosted_branches_first + \at
	.type	\name, @function
.endm
	NAMES	__x86_return_thunk, HOSTED_BRANCHES_RETURN
	NAMES	hosted_branches_guard, HOSTED_BRANCHES_GUARD
	NAMES	hosted_inside_tail, HOSTED_BRANCHES_TAIL
	NAMES	hosted_inside_tail_end, HOSTED_BRANCHES_TAIL_END
	NAMES	__x86_indirect_thunk_rax, HOSTED_BRANCHES_REGISTERS + 64 * 0 + 32
	NAMES	__x86_indirect_thunk_rcx, HOSTED_BRANCHES_REGISTERS + 64 * 1 + 32
	NAMES	__x86_indirect_thunk_rdx, HOSTED_BRANCHES_REGISTERS + 64 * 2 + 32
	NAMES	__x86_indirect_thunk_rbx, HOSTED_BRANCHES_REGISTERS + 64 * 3 + 32
	NAMES	__x86_indirect_thunk_rbp, HOSTED_BRANCHES_REGISTERS + 64 * 5 + 32
	NAMES	__x86_indirect_thunk_rsi, HOSTED_BRANCHES_REGISTERS + 64 * 6 + 32
	NAMES	__x86_indirect_thunk_rdi, HOSTED_BRANCHES_REGISTERS + 64 * 7 + 32
	NAMES	__x86_indirect_thunk_r8, HOSTED_BRANCHES_REGISTERS + 64 * 8 + 32
	NAMES	__x86_indirect_thunk_r9, HOSTED_BRANCHES_REGISTERS + 64 * 9 + 32
	NAMES	__x86_indirect_thunk_r10, HOSTED_BRANCHES_REGISTERS + 64 * 10 + 32
	NAMES	__x86_indirect_thunk_r11, HOSTED_BRANCHES_REGISTERS + 64 * 11 + 32
	NAMES	__x86_indirect_thunk_r12, HOSTED_BRANCHES_REGISTERS + 64 * 12 + 32
	NAMES	__x86_indirect_thunk_r13, HOSTED_BRANCHES_REGISTERS + 64 * 13 + 32
	NAMES	__x86_indirect_thunk_r14, HOSTED_BRANCHES_REGISTERS + 64 * 14 + 32
	NAMES	__x86_indirect_thunk_r15, HOSTED_BRANCHES_REGISTERS + 64 * 15 + 32

	/* What the others are copied from. Nobody runs them there. */
	.section .hosted.branches.sets, "a", @progbits
	.balign	64
	SET	HOSTED_BRANCHES_PLAIN, .Lset_plain
	SET	HOSTED_BRANCHES_UNFORESEEN, .Lset_unforeseen
	SET	HOSTED_BRANCHES_SAFE_17, .Lset_safe_17
	SET	HOSTED_BRANCHES_SAFE_19, .Lset_safe_19

	.section .hosted.branches.untrain, "ax", @progbits
SYM_CODE_START_NOALIGN(hosted_branches_untrain)
	.byte	0x66, 0x90
	lfence
	jmp	__x86_return_thunk
SYM_CODE_END(hosted_branches_untrain)
