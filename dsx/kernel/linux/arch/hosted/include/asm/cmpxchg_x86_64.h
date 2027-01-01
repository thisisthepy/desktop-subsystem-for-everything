/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_CMPXCHG_X86_64_H
#define _ASM_HOSTED_CMPXCHG_X86_64_H

/*
 * On x86-64 the compiler's atomic operations are one locked instruction each, which orders
 * everything around it: each is the fully ordered exchange the kernel asks for.
 */

#include <linux/types.h>

#define arch_xchg(ptr, new)							\
({										\
	__typeof__(*(ptr)) __new = (new);					\
	__atomic_exchange_n((ptr), __new, __ATOMIC_SEQ_CST);			\
})

#define arch_cmpxchg(ptr, old, new)						\
({										\
	__typeof__(*(ptr)) __old = (old);					\
	__typeof__(*(ptr)) __new = (new);					\
	__atomic_compare_exchange_n((ptr), &__old, __new, 0,			\
				    __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST);	\
	__old;									\
})

#define arch_cmpxchg64		arch_cmpxchg
#define arch_cmpxchg_local	arch_cmpxchg
#define arch_cmpxchg64_local	arch_cmpxchg
#define arch_sync_cmpxchg	arch_cmpxchg

/*
 * Sixteen bytes at once, at a multiple of sixteen. The compiler would call a library for them. Every
 * x86-64 processor has the instruction but the first ones, on which no host with compartments runs.
 */
static __always_inline u128 arch_cmpxchg128(volatile u128 *ptr, u128 old, u128 new)
{
	u64 low = (u64)old, high = (u64)(old >> 64);

	asm volatile("lock cmpxchg16b %[at]"
		     : [at] "+m" (*ptr), "+a" (low), "+d" (high)
		     : "b" ((u64)new), "c" ((u64)(new >> 64))
		     : "memory", "cc");
	return (u128)high << 64 | low;
}
#define arch_cmpxchg128		arch_cmpxchg128
#define arch_cmpxchg128_local	arch_cmpxchg128
#define system_has_cmpxchg128()	1

#endif
