/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_CRYPTO_FRAME_H
#define _ASM_HOSTED_CRYPTO_FRAME_H

/* The kernel has frame pointers here (ARCH_WANT_FRAME_POINTERS), so that a stack can be read. */
.macro FRAME_BEGIN
	push	%rbp
	mov	%rsp, %rbp
.endm

.macro FRAME_END
	pop	%rbp
.endm

#endif
