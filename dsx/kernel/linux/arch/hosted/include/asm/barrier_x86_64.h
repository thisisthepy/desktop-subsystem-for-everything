/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_BARRIER_X86_64_H
#define _ASM_HOSTED_BARRIER_X86_64_H

/*
 * x86-64 keeps the order of loads and of stores, so only a store followed by a load needs
 * an instruction.
 */
#define mb()	asm volatile("mfence" : : : "memory")
#define rmb()	barrier()
#define wmb()	barrier()

/*
 * x86-64 keeps a load in order with earlier loads, and a store in order with earlier loads and
 * stores. So taking a value (acquire) and handing one over (release) need only the compiler to
 * keep the order as well, and an atomic operation is one locked instruction, which orders
 * everything around it already.
 */
#define __smp_store_release(p, v)		\
do {						\
	barrier();				\
	WRITE_ONCE(*(p), (v));			\
} while (0)

#define __smp_load_acquire(p)					\
({								\
	__unqual_scalar_typeof(*(p)) ___taken = READ_ONCE(*(p));	\
	barrier();						\
	___taken;						\
})

#define __smp_mb__before_atomic()	barrier()
#define __smp_mb__after_atomic()	barrier()

/*
 * A place in an array that is outside of it is 0 while the processor only guesses that it is inside: all
 * ones for one that is inside, by an instruction and no branch.
 */
#define array_index_mask_nospec(index, size)			\
({								\
	typeof((index) + (size)) ___index = (index);		\
	typeof(___index) ___size = (size);			\
	unsigned long ___mask;					\
	asm volatile("cmp %1, %2; sbb %0, %0"			\
		     : "=r" (___mask)				\
		     : "rm" (___size), "r" (___index)		\
		     : "cc");					\
	___mask;						\
})

/* Nothing behind it is begun before what is ahead of it is known. */
#define barrier_nospec()	asm volatile("lfence" : : : "memory")

#include <asm-generic/barrier.h>

#endif
