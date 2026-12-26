/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_SIMD_H
#define _ASM_HOSTED_SIMD_H

/*
 * What the kernel's code for either processor calls to use its vector registers, by the names that
 * architecture has for it (asm/vectors.h).
 */

#ifdef CONFIG_HOSTED_VECTORS
#include <linux/cleanup.h>
#include <linux/compiler_attributes.h>

#include <asm/vectors.h>

static __must_check inline bool may_use_simd(void)
{
	return hosted_vectors_usable();
}

#ifdef CONFIG_HOSTED_ARM64
DEFINE_LOCK_GUARD_0(hosted_vectors, hosted_vectors_begin(), hosted_vectors_end())

/* Nothing of the interrupted code's has to be kept, so there is no room for it on the stack either. */
#define scoped_ksimd()	scoped_guard(hosted_vectors)
#else
static inline void kernel_fpu_begin(void)
{
	hosted_vectors_begin();
}

static inline void kernel_fpu_end(void)
{
	hosted_vectors_end();
}
#endif

#else
#include <asm-generic/simd.h>
#endif

#endif
