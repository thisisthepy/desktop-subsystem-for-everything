/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * The parts of ARM64's vector registers that a function keeps for whoever called it (AAPCS64), which the
 * kernel's own code for them changes: the lower halves of v8 to v15.
 */

#include <linux/linkage.h>

	.arch	armv8-a+fp+simd
	.text

/* void hosted_vectors_keep(u64 *to) */
SYM_FUNC_START(hosted_vectors_keep)
	stp	d8, d9, [x0]
	stp	d10, d11, [x0, #16]
	stp	d12, d13, [x0, #32]
	stp	d14, d15, [x0, #48]
	ret
SYM_FUNC_END(hosted_vectors_keep)

/* void hosted_vectors_give_back(const u64 *from) */
SYM_FUNC_START(hosted_vectors_give_back)
	ldp	d8, d9, [x0]
	ldp	d10, d11, [x0, #16]
	ldp	d12, d13, [x0, #32]
	ldp	d14, d15, [x0, #48]
	ret
SYM_FUNC_END(hosted_vectors_give_back)
