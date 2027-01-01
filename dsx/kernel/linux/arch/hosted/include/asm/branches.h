/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_BRANCHES_H
#define _ASM_HOSTED_BRANCHES_H

/*
 * The sets of functions that x86-64's indirect branches and returns go by (lib/branches_x86_64.S): which
 * kinds there are, and where each function is in a set.
 */

/* Nothing of the kernel's code itself is to be done. */
#define HOSTED_BRANCHES_PLAIN		0
/* The processor is never to foresee an indirect branch. */
#define HOSTED_BRANCHES_UNFORESEEN	1
/* Nor a return: Zen 1 and 2, and Zen 3 and 4. */
#define HOSTED_BRANCHES_SAFE_17		2
#define HOSTED_BRANCHES_SAFE_19		3
#define HOSTED_BRANCHES_KINDS		4

#define HOSTED_BRANCHES_RETURN		0x60
#define HOSTED_BRANCHES_GUARD		0xa0
#define HOSTED_BRANCHES_TAIL		0x140
#define HOSTED_BRANCHES_TAIL_END	0x1c0
#define HOSTED_BRANCHES_REGISTERS	0x200
#define HOSTED_BRANCHES_LEN		0x700

/* How far the first set is behind hosted_branches_untrain, whose address has none of 0x104104. */
#define HOSTED_BRANCHES_APART		0x104000

#if !defined(__ASSEMBLY__) && !defined(LINKER_SCRIPT)
#include <linux/types.h>

/* The kind of the set that is there. */
extern const u32 hosted_branches[];
#endif

#endif
