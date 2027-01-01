/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * What the kernel's code does in a program's compartment with instructions that only EL1 may use, or that
 * lead to the program's memory (asm/direct.h).
 *
 * The code may leave the compartment at any instruction and go on in the kernel's process, at EL0, where
 * none of it is right. So each function is told where the word is that says where the thread is
 * (door.state), looks at it itself, and every instruction from that look to the last that is only right
 * inside is in hosted_direct_ways, with the place to go on at from there. The registers say at each of
 * them what is done, and nothing is on the stack.
 *
 * ldtr and sttr have the program's rights in EL1, so nothing is opened and nothing is to be closed. The word
 * that is changed in one step has instructions of EL1's own rights, and what keeps those off is turned off
 * for them. Code that leaves the compartment there needs nothing turned on again: it does not come back
 * before the call is over, and the next exception does so itself.
 */

#include <linux/linkage.h>

#include <asm/door.h>

/* SCTLR_EL1's bit without which an exception to EL1 turns on what keeps it off a program's memory (PAN). */
#define SPAN	23

.macro WAY begin:req, end:req, fixup:req
	.pushsection .rodata.hosted_direct, "a", %progbits
	.long	\begin - ., \end - ., \fixup - .
	.popsection
.endm

/* Goes to `outside` where the word at `state` does not say that the thread is in its compartment. */
.macro INSIDE state:req, with:req, outside:req
	ldr	\with, [\state]
	cmp	\with, #HOSTED_DOOR_INSIDE
	b.ne	\outside
.endm

	.pushsection .rodata.hosted_direct, "a", %progbits
	.balign	4
	.globl	hosted_direct_ways
hosted_direct_ways:
	.popsection

	.text

/*
 * unsigned long hosted_direct_from(void *kernel, const void *user, unsigned long count, const u32 *state)
 *
 * Returns how many of the bytes are left, all of them outside of a compartment. Bytes that were copied
 * just before it left may be among them, and are copied once more.
 */
SYM_FUNC_START(hosted_direct_from)
.Lfrom_begin:
	INSIDE	x3, w4, .Lfrom_end
1:	cmp	x2, #32
	b.lo	2f
	ldtr	x4, [x1]
	ldtr	x5, [x1, #8]
	ldtr	x6, [x1, #16]
	ldtr	x7, [x1, #24]
	stp	x4, x5, [x0]
	stp	x6, x7, [x0, #16]
	add	x0, x0, #32
	add	x1, x1, #32
	sub	x2, x2, #32
	b	1b
2:	cmp	x2, #8
	b.lo	3f
	ldtr	x4, [x1]
	str	x4, [x0]
	add	x0, x0, #8
	add	x1, x1, #8
	sub	x2, x2, #8
	b	2b
3:	cbz	x2, .Lfrom_end
	ldtrb	w4, [x1]
	strb	w4, [x0]
	add	x0, x0, #1
	add	x1, x1, #1
	sub	x2, x2, #1
	b	3b
.Lfrom_end:
	mov	x0, x2
	ret
SYM_FUNC_END(hosted_direct_from)
	WAY	.Lfrom_begin, .Lfrom_end, hosted_direct_left

/* unsigned long hosted_direct_to(void *user, const void *kernel, unsigned long count, const u32 *state) */
SYM_FUNC_START(hosted_direct_to)
.Lto_begin:
	INSIDE	x3, w4, .Lto_end
1:	cmp	x2, #32
	b.lo	2f
	ldp	x4, x5, [x1]
	ldp	x6, x7, [x1, #16]
	sttr	x4, [x0]
	sttr	x5, [x0, #8]
	sttr	x6, [x0, #16]
	sttr	x7, [x0, #24]
	add	x0, x0, #32
	add	x1, x1, #32
	sub	x2, x2, #32
	b	1b
2:	cmp	x2, #8
	b.lo	3f
	ldr	x4, [x1]
	sttr	x4, [x0]
	add	x0, x0, #8
	add	x1, x1, #8
	sub	x2, x2, #8
	b	2b
3:	cbz	x2, .Lto_end
	ldrb	w4, [x1]
	sttrb	w4, [x0]
	add	x0, x0, #1
	add	x1, x1, #1
	sub	x2, x2, #1
	b	3b
.Lto_end:
	mov	x0, x2
	ret
SYM_FUNC_END(hosted_direct_to)
	WAY	.Lto_begin, .Lto_end, hosted_direct_left

/* unsigned long hosted_direct_clear(void *user, unsigned long count, const u32 *state) */
SYM_FUNC_START(hosted_direct_clear)
	mov	x3, x2
	mov	x2, x1
.Lclear_begin:
	INSIDE	x3, w4, .Lclear_end
1:	cmp	x2, #32
	b.lo	2f
	sttr	xzr, [x0]
	sttr	xzr, [x0, #8]
	sttr	xzr, [x0, #16]
	sttr	xzr, [x0, #24]
	add	x0, x0, #32
	sub	x2, x2, #32
	b	1b
2:	cbz	x2, .Lclear_end
	sttrb	wzr, [x0]
	add	x0, x0, #1
	sub	x2, x2, #1
	b	2b
.Lclear_end:
	mov	x0, x2
	ret
SYM_FUNC_END(hosted_direct_clear)
	WAY	.Lclear_begin, .Lclear_end, hosted_direct_left

SYM_CODE_START(hosted_direct_left)
	mov	x0, x2
	ret
SYM_CODE_END(hosted_direct_left)

/*
 * bool hosted_direct_word(u32 *word, u32 *old, u32 new, const u32 *state)
 *
 * ldaxr and stlxr have EL1's own rights. For the pages of a program those are the program's: EL1 reads
 * what is there, and writes what the program may write.
 *
 * What was done to the word must not be done again. The store says in w7 whether it was, so from the
 * instruction behind it on there is another place to go on at, which looks at that.
 */
SYM_FUNC_START(hosted_direct_word)
	ldr	w5, [x1]
	mov	w7, #0
.Lword_begin:
	INSIDE	x3, w4, .Lword_not
	/* Where an exception turned PAN on, it is off for these alone. */
	mrs	x8, sctlr_el1
	tbnz	x8, #SPAN, 1f
	.inst	0xd500409f				/* msr pan, #0 */
1:	ldaxr	w6, [x0]
	cmp	w6, w5
	b.ne	2f
	stlxr	w7, w2, [x0]
.Lword_tried:
	cbnz	w7, 1b
2:	tbnz	x8, #SPAN, 3f
	.inst	0xd500419f				/* msr pan, #1 */
3:	dmb	ish
.Lword_end:
	str	w6, [x1]
	mov	w0, #1
	ret
.Lword_not:
	mov	w0, #0
	ret
SYM_FUNC_END(hosted_direct_word)
	WAY	.Lword_begin, .Lword_tried, hosted_direct_not
	WAY	.Lword_tried, .Lword_end, hosted_direct_tried

/* It may stand before the comparison again, with a store that failed: nothing was done then. */
SYM_CODE_START(hosted_direct_tried)
	cbnz	w7, hosted_direct_not
	dmb	ish
	str	w6, [x1]
	mov	w0, #1
	ret
SYM_CODE_END(hosted_direct_tried)

SYM_CODE_START(hosted_direct_not)
	mov	w0, #0
	ret
SYM_CODE_END(hosted_direct_not)

/*
 * bool hosted_direct_ring(unsigned long cpu, const u32 *state)
 *
 * The host does what the call of its own function asks for, and goes on behind it. That function is in
 * the compartment, where the host's slot of the thread says (HOSTED_SLOT_RING). Code that left before the
 * call has the kernel's process ask the host instead.
 */
SYM_FUNC_START(hosted_direct_ring)
	mov	x9, x30
.Lring_begin:
	INSIDE	x1, w2, .Lring_not
	mrs	x2, tpidr_el1
	ldr	x2, [x2, #HOSTED_SLOT_RING]
	blr	x2
.Lring_end:
	mov	w0, #1
	ret	x9
.Lring_not:
	mov	w0, #0
	ret	x9
SYM_FUNC_END(hosted_direct_ring)
	WAY	.Lring_begin, .Lring_end, hosted_direct_unrung

SYM_CODE_START(hosted_direct_unrung)
	mov	w0, #0
	ret	x9
SYM_CODE_END(hosted_direct_unrung)

/*
 * u64 hosted_direct_counter(const u32 *state)
 *
 * The processor's counter as the program reads it, or ~0 outside of a compartment, where it may be
 * another one.
 */
SYM_FUNC_START(hosted_direct_counter)
.Lcounter_begin:
	INSIDE	x0, w1, .Lcounter_not
	isb
	mrs	x0, cntvct_el0
	isb
.Lcounter_end:
	ret
.Lcounter_not:
	mov	x0, #-1
	ret
SYM_FUNC_END(hosted_direct_counter)
	WAY	.Lcounter_begin, .Lcounter_end, hosted_direct_uncounted

SYM_CODE_START(hosted_direct_uncounted)
	mov	x0, #-1
	ret
SYM_CODE_END(hosted_direct_uncounted)

/*
 * bool hosted_direct_forget(const u32 *state)
 *
 * Every processor forgets what it looked up for the kernel's code in this compartment. True once that is
 * so, and false where the thread left before.
 */
SYM_FUNC_START(hosted_direct_forget)
.Lforget_begin:
	INSIDE	x0, w1, .Lforget_not
	mov	x1, #(HOSTED_KERNEL_SPACE << 48)
	dsb	ishst
	tlbi	aside1is, x1
	dsb	ish
	isb
.Lforget_end:
	mov	w0, #1
	ret
.Lforget_not:
	mov	w0, #0
	ret
SYM_FUNC_END(hosted_direct_forget)
	WAY	.Lforget_begin, .Lforget_end, hosted_direct_not

/*
 * bool hosted_direct_save(struct fpsimd_context *record, const u32 *state)
 *
 * The thread's floating point and vector registers behind the head of `record`. False outside of a
 * compartment, where they are another thread's, and where the thread left before all was written.
 */
SYM_FUNC_START(hosted_direct_save)
.Lsave_begin:
	INSIDE	x1, w2, .Lsave_not
	mrs	x2, fpsr
	mrs	x3, fpcr
	stp	w2, w3, [x0, #8]
	stp	q0, q1, [x0, #16]
	stp	q2, q3, [x0, #48]
	stp	q4, q5, [x0, #80]
	stp	q6, q7, [x0, #112]
	stp	q8, q9, [x0, #144]
	stp	q10, q11, [x0, #176]
	stp	q12, q13, [x0, #208]
	stp	q14, q15, [x0, #240]
	stp	q16, q17, [x0, #272]
	stp	q18, q19, [x0, #304]
	stp	q20, q21, [x0, #336]
	stp	q22, q23, [x0, #368]
	stp	q24, q25, [x0, #400]
	stp	q26, q27, [x0, #432]
	stp	q28, q29, [x0, #464]
	stp	q30, q31, [x0, #496]
.Lsave_end:
	mov	w0, #1
	ret
.Lsave_not:
	mov	w0, #0
	ret
SYM_FUNC_END(hosted_direct_save)
	WAY	.Lsave_begin, .Lsave_end, hosted_direct_not

/*
 * bool hosted_direct_load(const struct fpsimd_context *record, const u32 *state)
 *
 * The other way. Where the thread left in between the host gives it all of them once more.
 */
SYM_FUNC_START(hosted_direct_load)
.Lload_begin:
	INSIDE	x1, w2, .Lload_not
	ldp	w2, w3, [x0, #8]
	ldp	q0, q1, [x0, #16]
	ldp	q2, q3, [x0, #48]
	ldp	q4, q5, [x0, #80]
	ldp	q6, q7, [x0, #112]
	ldp	q8, q9, [x0, #144]
	ldp	q10, q11, [x0, #176]
	ldp	q12, q13, [x0, #208]
	ldp	q14, q15, [x0, #240]
	ldp	q16, q17, [x0, #272]
	ldp	q18, q19, [x0, #304]
	ldp	q20, q21, [x0, #336]
	ldp	q22, q23, [x0, #368]
	ldp	q24, q25, [x0, #400]
	ldp	q26, q27, [x0, #432]
	ldp	q28, q29, [x0, #464]
	ldp	q30, q31, [x0, #496]
	msr	fpsr, x2
	msr	fpcr, x3
.Lload_end:
	mov	w0, #1
	ret
.Lload_not:
	mov	w0, #0
	ret
SYM_FUNC_END(hosted_direct_load)
	WAY	.Lload_begin, .Lload_end, hosted_direct_not

	.pushsection .rodata.hosted_direct, "a", %progbits
	.globl	hosted_direct_ways_end
hosted_direct_ways_end:
	.popsection
