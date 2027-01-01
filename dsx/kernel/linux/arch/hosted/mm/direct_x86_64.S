/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * The memory of a program, used by the kernel's code in the program's compartment (asm/direct.h).
 *
 * hosted_ring(), which uses none of it, is here for the same reason: it has an instruction that only
 * ring 0 may use.
 *
 * The code may leave the compartment at any instruction and go on in the kernel's process, where the
 * program's memory is not, and where stac and clac are no instructions a program may use. So each
 * function asks the processor itself, in the same stretch, whether it is in ring 0, and every
 * instruction from that question up to and with clac is in hosted_direct_ways, with the place to go on
 * at from there. The registers say at each of them what is done, nothing is on the stack, and no memory
 * of the kernel but the copy's own is touched while the program's is open.
 *
 * A fixup closes the program's memory by the flag itself (AC), which every ring may change, so it does
 * so wherever it runs.
 */

#include <linux/linkage.h>

#include <asm/door.h>

#define AC	0x40000
#define CR4_GLOBAL	0x80

.macro WAY begin:req, end:req, fixup:req
	.pushsection .rodata.hosted_direct, "a", @progbits
	.long	\begin - ., \end - ., \fixup - .
	.popsection
.endm

.macro CLOSE
	pushfq
	andq	$~AC, (%rsp)
	popfq
.endm

	.pushsection .rodata.hosted_direct, "a", @progbits
	.balign	4
	.globl	hosted_direct_ways
hosted_direct_ways:
	.popsection

	.text

/*
 * unsigned long hosted_direct_copy(void *to, const void *from, unsigned long count, bool guarded)
 *
 * Returns how many of the bytes are left, all of them outside of a compartment.
 */
SYM_FUNC_START(hosted_direct_copy)
	movzbl	%cl, %r8d
	movq	%rdx, %rcx
.Lcopy_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lcopied
	testl	%r8d, %r8d
	jz	1f
	stac
1:	rep movsb
	testl	%r8d, %r8d
	jz	.Lcopied
	clac
.Lcopied:
	movq	%rcx, %rax
	RET
SYM_FUNC_END(hosted_direct_copy)
	WAY	.Lcopy_begin, .Lcopied, hosted_direct_left

/* unsigned long hosted_direct_clear(void *to, unsigned long count, bool guarded) */
SYM_FUNC_START(hosted_direct_clear)
	movzbl	%dl, %r8d
	movq	%rsi, %rcx
	xorl	%eax, %eax
.Lclear_begin:
	movl	%cs, %edx
	testb	$3, %dl
	jnz	.Lcleared
	testl	%r8d, %r8d
	jz	1f
	stac
1:	rep stosb
	testl	%r8d, %r8d
	jz	.Lcleared
	clac
.Lcleared:
	movq	%rcx, %rax
	RET
SYM_FUNC_END(hosted_direct_clear)
	WAY	.Lclear_begin, .Lcleared, hosted_direct_left

SYM_CODE_START(hosted_direct_left)
	CLOSE
	movq	%rcx, %rax
	RET
SYM_CODE_END(hosted_direct_left)

/*
 * bool hosted_direct_word(u32 *word, u32 *old, u32 new, bool guarded)
 *
 * What was done to the word must not be done again, so the instructions behind the locked one have a
 * place of their own to go on at.
 */
SYM_FUNC_START(hosted_direct_word)
	movzbl	%cl, %r8d
	movl	(%rsi), %eax
.Lword_begin:
	movl	%cs, %ecx
	testb	$3, %cl
	jnz	.Lword_not
	testl	%r8d, %r8d
	jz	1f
	stac
1:	lock cmpxchgl %edx, (%rdi)
.Lword_done:
	testl	%r8d, %r8d
	jz	.Lword_closed
	clac
.Lword_closed:
	movl	%eax, (%rsi)
	movl	$1, %eax
	RET
.Lword_not:
	xorl	%eax, %eax
	RET
SYM_FUNC_END(hosted_direct_word)
	WAY	.Lword_begin, .Lword_done, hosted_direct_not
	WAY	.Lword_done, .Lword_closed, hosted_direct_done

SYM_CODE_START(hosted_direct_not)
	CLOSE
	xorl	%eax, %eax
	RET
SYM_CODE_END(hosted_direct_not)

SYM_CODE_START(hosted_direct_done)
	CLOSE
	movl	%eax, (%rsi)
	movl	$1, %eax
	RET
SYM_CODE_END(hosted_direct_done)

/*
 * bool hosted_ring(unsigned long cpu)
 *
 * The host does what the halt asks for and goes on behind it. It reads the number where GS leads to and not in
 * the register, which it would have to ask the hypervisor for. Code that left the compartment before the
 * halt has the kernel's process ask the host instead: there it is no instruction a program may use.
 */
SYM_FUNC_START(hosted_ring)
.Lring_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lring_not
	movq	%rdi, %gs:HOSTED_SLOT_RINGS
	hlt
.Lring_done:
	movl	$1, %eax
	RET
.Lring_not:
	xorl	%eax, %eax
	RET
SYM_FUNC_END(hosted_ring)
	WAY	.Lring_begin, .Lring_done, hosted_ring_not

SYM_CODE_START(hosted_ring_not)
	xorl	%eax, %eax
	RET
SYM_CODE_END(hosted_ring_not)

/*
 * void hosted_direct_out(unsigned long *words)
 *
 * The rest is the host's, at an address that is in every compartment. It goes on at %rsi, with the stack as it
 * is here, and in the kernel's process. A far return gets there, which no processor foresees.
 */
SYM_FUNC_START(hosted_direct_out)
.Lout_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lout_end
	leaq	.Lout_end(%rip), %rsi
	movq	%rsp, %rdx
.Lout_pushes:
	pushq	%rax
	movabsq	$HOSTED_DOOR_OUT, %rax
	pushq	%rax
	lretq
.Lout_end:
	RET
SYM_FUNC_END(hosted_direct_out)
	WAY	.Lout_begin, .Lout_pushes, hosted_direct_is_out
	WAY	.Lout_pushes, .Lout_end, hosted_direct_pushed

SYM_CODE_START(hosted_direct_pushed)
	movq	%rdx, %rsp
SYM_INNER_LABEL(hosted_direct_is_out, SYM_L_LOCAL)
	RET
SYM_CODE_END(hosted_direct_pushed)

/*
 * bool hosted_direct_waits(unsigned long *words)
 *
 * As hosted_direct_out(). Where the thread goes on in the compartment is on the stack as it leaves: the host's
 * code goes there. The kernel's process goes on at %rsi, with that still on the stack.
 */
SYM_FUNC_START(hosted_direct_waits)
.Lwaits_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lwaits_not
	leaq	.Lwaits_in(%rip), %rax
	pushq	%rax
.Lwaits_ready:
	leaq	.Lwaits_out(%rip), %rsi
	movl	%cs, %eax
	movq	%rsp, %rdx
.Lwaits_pushes:
	pushq	%rax
	movabsq	$HOSTED_DOOR_OUT, %rax
	pushq	%rax
	lretq
.Lwaits_out:
	addq	$8, %rsp
.Lwaits_not:
	xorl	%eax, %eax
	RET
.Lwaits_in:
	movl	$1, %eax
	RET
SYM_FUNC_END(hosted_direct_waits)
	WAY	.Lwaits_begin, .Lwaits_ready, hosted_direct_waits_not
	WAY	.Lwaits_ready, .Lwaits_pushes, hosted_direct_waits_one
	WAY	.Lwaits_pushes, .Lwaits_out, hosted_direct_waits_two

SYM_CODE_START(hosted_direct_waits_two)
	movq	%rdx, %rsp
SYM_INNER_LABEL(hosted_direct_waits_one, SYM_L_LOCAL)
	addq	$8, %rsp
SYM_INNER_LABEL(hosted_direct_waits_not, SYM_L_LOCAL)
	xorl	%eax, %eax
	RET
SYM_CODE_END(hosted_direct_waits_two)

/*
 * bool hosted_direct_forget(bool smap)
 *
 * No entry of the kernel's is a global one, so the bit that allows them means nothing by itself. Any change
 * of it has the processor forget all that it looked up, in whichever tables. To give CR3 its own value again
 * would do as well, but the host may give the thread another one between the two instructions.
 */
SYM_FUNC_START(hosted_direct_forget)
.Lforget_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lforget_not
	movq	%cr4, %rax
	xorq	$CR4_GLOBAL, %rax
	movq	%rax, %cr4
.Lforget_end:
	movl	$1, %eax
	RET
.Lforget_not:
	xorl	%eax, %eax
	RET
SYM_FUNC_END(hosted_direct_forget)
	WAY	.Lforget_begin, .Lforget_end, hosted_direct_not

/* What the host and this know of the program's tables (dsx/syscall/x86_64.rs, tables.rs, inside_x86_64.rs). */
#define PRESENT		0x1
#define WRITABLE	0x2
#define WRITABLE_BIT	1
#define USER		0x4
/* The process has memory for the whole piece that this page is in. */
#define ROOM_BIT	9
/* The top table's place in the compartment, and how much further on than their place the others are shown. */
#define TOP_TABLE	0x1000
#define TABLES_ON	0x40000000

/* Where the last table's entry for `guest` is, to `entry`. To `none` where a table is missing. */
.macro ENTRY_OF guest:req, entry:req, none=.Lentry_not
	leaq	TOP_TABLE(%rcx), %r10
	.irp	covers, 39, 30, 21
	movq	\guest, \entry
	shrq	$\covers, \entry
	andl	$511, \entry\()d
	movq	(%r10, \entry, 8), \entry
	testb	$PRESENT, \entry\()b
	jz	\none
	andq	%r11, \entry
	leaq	TABLES_ON(%rcx, \entry), %r10
	.endr
	movq	\guest, \entry
	shrq	$12, \entry
	andl	$511, \entry\()d
	leaq	(%r10, \entry, 8), \entry
.endm

/*
 * bool hosted_direct_save(void *area)
 *
 * The thread's floating point and vector registers, all that its program may have (XCR0), into `area` in
 * the standard form. False outside of a compartment, where they are another thread's, and where the thread
 * left before all was written.
 */
SYM_FUNC_START(hosted_direct_save)
.Lsave_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lsave_not
	movl	$-1, %eax
	movl	%eax, %edx
	xsave64	(%rdi)
.Lsave_end:
	movl	$1, %eax
	RET
.Lsave_not:
	xorl	%eax, %eax
	RET
SYM_FUNC_END(hosted_direct_save)
	WAY	.Lsave_begin, .Lsave_end, hosted_direct_not

/*
 * bool hosted_direct_load(const void *area)
 *
 * The other way. The processor has to take what is in `area`: ring 0 has no handler for its refusal.
 */
SYM_FUNC_START(hosted_direct_load)
.Lload_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lload_not
	movl	$-1, %eax
	movl	%eax, %edx
	xrstor64 (%rdi)
.Lload_end:
	movl	$1, %eax
	RET
.Lload_not:
	xorl	%eax, %eax
	RET
SYM_FUNC_END(hosted_direct_load)
	WAY	.Lload_begin, .Lload_end, hosted_direct_not

/*
 * unsigned long hosted_direct_room(unsigned long beside, unsigned long *entry, unsigned long, unsigned long base)
 *
 * The program's tables are at `base` as the kernel's code has them.
 */
SYM_FUNC_START(hosted_direct_room)
	movabsq	$0x000ffffffffff000, %r11
.Lroom_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lentry_not
	ENTRY_OF %rdi, %r8
	movq	(%r8), %r9
	testb	$WRITABLE, %r9b
	jz	.Lentry_not
	btrq	$ROOM_BIT, %r9
	jnc	.Lentry_not
.Lroom_end:
	movq	%r9, (%rsi)
	xorl	%eax, %eax
	RET
SYM_FUNC_END(hosted_direct_room)
	WAY	.Lroom_begin, .Lroom_end, hosted_entry_not

/*
 * unsigned long hosted_direct_entry(unsigned long guest, unsigned long entry, unsigned long, unsigned long base)
 *
 * The one write is what the function does, and what the register holds after it says whether it did.
 */
SYM_FUNC_START(hosted_direct_entry)
	movabsq	$0x000ffffffffff000, %r11
.Lentry_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lentry_not
	ENTRY_OF %rdi, %r8
	xorl	%eax, %eax
	lock cmpxchgq %rsi, (%r8)
.Lentry_done:
	RET
.Lentry_not:
	movl	$1, %eax
	RET
SYM_FUNC_END(hosted_direct_entry)
	WAY	.Lentry_begin, .Lentry_done, hosted_entry_not

/*
 * unsigned long hosted_direct_taken(unsigned long guest, unsigned long, unsigned long, unsigned long base)
 *
 * Where nothing is there, or no table, it is done.
 */
SYM_FUNC_START(hosted_direct_taken)
	movabsq	$0x000ffffffffff000, %r11
.Ltaken_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lentry_not
	ENTRY_OF %rdi, %r8, .Ltaken_done
	movq	$0, (%r8)
.Ltaken_done:
	xorl	%eax, %eax
	RET
SYM_FUNC_END(hosted_direct_taken)
	WAY	.Ltaken_begin, .Ltaken_done, hosted_entry_not

/*
 * unsigned long hosted_direct_written(unsigned long guest, unsigned long, unsigned long, unsigned long base)
 *
 * As above. The entry is read once and written only if it is the same still. One whose page may be run has its
 * highest bit clear, as one has that is not there.
 */
SYM_FUNC_START(hosted_direct_written)
	movabsq	$0x000ffffffffff000, %r11
.Lwritten_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lentry_not
	ENTRY_OF %rdi, %r8
	movq	(%r8), %rax
	testb	$PRESENT, %al
	jz	.Lentry_not
	testq	%rax, %rax
	jns	.Lentry_not
	movq	%rax, %rsi
	movq	%rax, %r9
	orq	$WRITABLE, %r9
	lock cmpxchgq %r9, (%r8)
.Lwritten_done:
	xorq	%rsi, %rax
	RET
SYM_FUNC_END(hosted_direct_written)
	WAY	.Lwritten_begin, .Lwritten_done, hosted_entry_not

/*
 * unsigned long hosted_direct_unwritten(unsigned long guest, unsigned long, unsigned long, unsigned long base)
 *
 * As above. Where nothing is there is nothing to write to, so that is done too. The process may put a mark into the
 * entry meanwhile, which stays.
 */
SYM_FUNC_START(hosted_direct_unwritten)
	movabsq	$0x000ffffffffff000, %r11
.Lunwritten_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lentry_not
	ENTRY_OF %rdi, %r8, .Lunwritten_done
	testb	$PRESENT, (%r8)
	jz	.Lunwritten_done
	lock btrq $WRITABLE_BIT, (%r8)
.Lunwritten_done:
	xorl	%eax, %eax
	RET
SYM_FUNC_END(hosted_direct_unwritten)
	WAY	.Lunwritten_begin, .Lunwritten_done, hosted_entry_not

/*
 * unsigned long hosted_direct_show(unsigned long *entry, unsigned long page, unsigned long at)
 *
 * The processor forgets what it remembers of `at` after the entry is written: it may have it from a thread that
 * was here before. The host keeps a thread on one processor for as long as it runs the kernel's code.
 */
SYM_FUNC_START(hosted_direct_show)
	andq	$~USER, %rsi
.Lshow_begin:
	movl	%cs, %eax
	testb	$3, %al
	jnz	.Lentry_not
	movq	%rsi, (%rdi)
	invlpg	(%rdx)
.Lshow_end:
	xorl	%eax, %eax
	RET
SYM_FUNC_END(hosted_direct_show)
	WAY	.Lshow_begin, .Lshow_end, hosted_entry_not

SYM_CODE_START(hosted_entry_not)
	movl	$1, %eax
	RET
SYM_CODE_END(hosted_entry_not)

	.pushsection .rodata.hosted_direct, "a", @progbits
	.globl	hosted_direct_ways_end
hosted_direct_ways_end:
	.popsection
