/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * Reading and writing memory of the kernel that may not be there.
 */

#include <linux/errno.h>
#include <linux/linkage.h>

	.text

/*
 * int hosted_touch_copy(void *to, const void *from, unsigned long count)
 *
 * Copies `count` bytes of the kernel's address space and returns 0, or -EFAULT when some of
 * them cannot be read or written; those before may have been copied then. A touch of memory
 * that is not there ends the kernel, but the host was told of the instructions from
 * hosted_try_begin to hosted_try_end, which may make one (fault_continue), and has the
 * processor go on at hosted_try_failed instead. Neither function has anything on the stack, so
 * both return from there as they would have from where they were.
 */
SYM_FUNC_START(hosted_touch_copy)
	movq	%rdx, %rcx
SYM_INNER_LABEL(hosted_try_begin, SYM_L_GLOBAL)
	rep movsb
	xorl	%eax, %eax
	RET
SYM_FUNC_END(hosted_touch_copy)

/*
 * int hosted_touch_cmpxchg(u32 *word, u32 *old, u32 new)
 *
 * Puts `new` in the word if it holds `*old`, in one step, and what it held in `*old`. Returns
 * 0, or -EFAULT when the word cannot be read or written.
 */
SYM_FUNC_START(hosted_touch_cmpxchg)
	movl	(%rsi), %eax
	lock cmpxchgl %edx, (%rdi)
SYM_INNER_LABEL(hosted_try_end, SYM_L_GLOBAL)
	movl	%eax, (%rsi)
	xorl	%eax, %eax
	RET
SYM_INNER_LABEL(hosted_try_failed, SYM_L_GLOBAL)
	movl	$-EFAULT, %eax
	RET
SYM_FUNC_END(hosted_touch_cmpxchg)
