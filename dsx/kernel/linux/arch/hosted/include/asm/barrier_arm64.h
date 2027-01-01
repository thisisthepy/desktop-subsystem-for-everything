/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_BARRIER_ARM64_H
#define _ASM_HOSTED_BARRIER_ARM64_H

/*
 * ARM64 orders hardly any accesses on its own, so each barrier is an instruction. The kernel's
 * processors are threads of one host process, which share one domain of the caches (inner
 * shareable), and the kernel has no device of its own to order accesses to: a barrier of that
 * domain does for every one.
 */
#define mb()		asm volatile("dmb ish" : : : "memory")
#define rmb()		asm volatile("dmb ishld" : : : "memory")
#define wmb()		asm volatile("dmb ishst" : : : "memory")

#define __smp_mb()	mb()
#define __smp_rmb()	rmb()
#define __smp_wmb()	wmb()

/* Taking a value (acquire) and handing one over (release) are loads and stores of their own. */
#include <asm/barrier_values.h>

/*
 * All ones for a place inside an array of `size`, and 0 for one outside, by no branch. What the processor
 * does with it waits until that is known, and is not a guess of it (csdb).
 */
#define array_index_mask_nospec array_index_mask_nospec
static inline unsigned long array_index_mask_nospec(unsigned long index, unsigned long size)
{
	unsigned long mask;

	asm volatile("cmp %1, %2\n\t"
		     "sbc %0, xzr, xzr\n\t"
		     "hint #20"					/* csdb */
		     : "=r" (mask)
		     : "r" (index), "r" (size)
		     : "cc", "memory");
	return mask;
}

#include <asm-generic/barrier.h>

#endif
