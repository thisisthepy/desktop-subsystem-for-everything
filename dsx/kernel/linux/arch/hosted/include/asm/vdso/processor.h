/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_VDSO_PROCESSOR_H
#define _ASM_HOSTED_VDSO_PROCESSOR_H

#ifndef __ASSEMBLY__

#if defined(CONFIG_HOSTED_LOCK_WAIT) && !defined(BUILD_VDSO)
#include <asm/stack.h>

/*
 * How often the processor's hint is given before the host is told of it: some tens of microseconds.
 * x86's hint takes a hundred cycles and more, and ARM64's nearly none.
 */
#ifdef CONFIG_HOSTED_ARM64
#define HOSTED_RELAXES	(1UL << 14)
#else
#define HOSTED_RELAXES	(1UL << 10)
#endif

void hosted_relaxed(void);

/*
 * A loop that waits for a word whose holder nobody can name (a lock of one bit, the count of a
 * seqlock, a mutex whose owner runs) cannot sleep, as nobody would wake it. What it waits for may be
 * at a processor that the host does not run. So the host is told now and then, and runs all of them
 * (kernel/lock_wait.c).
 *
 * To tell it a thread leaves its compartment, and the rest of its call is done in the kernel's process. So each call
 * begins to count anew (kernel/door.c), and what ends its wait by itself does not count: hosted_pause() for a loop
 * that sleeps after so many, and hosted_looked_long() for one that asks it.
 */
#define hosted_relax_counted()							\
do {										\
	if (unlikely(!(++hosted_stack_end()[-HOSTED_STACK_RELAXES] & (HOSTED_RELAXES - 1))))	\
		hosted_relaxed();						\
} while (0)
#else
#define hosted_relax_counted()	do { } while (0)
#endif

/*
 * What a processor does while it waits for another: the processor's hint for a spinning loop. It
 * needs nothing else, so the headers that spin include it without the rest of
 * asm/processor.h.
 */
#if defined(CONFIG_HOSTED_WASM) && !defined(BUILD_VDSO)
/*
 * WebAssembly has no hint for it, and no interrupt can break a loop off: a processor that waits
 * takes the interrupts that wait for it here (kernel/switch_wasm.c).
 */
void hosted_relax(void);
#endif

static inline void hosted_pause(void)
{
#if defined(CONFIG_HOSTED_WASM) && !defined(BUILD_VDSO)
	hosted_relax();
#elif defined(CONFIG_HOSTED_ARM64)
	asm volatile("yield" : : : "memory");
#else
	__builtin_ia32_pause();
#endif
}

static inline void cpu_relax(void)
{
	hosted_pause();
	hosted_relax_counted();
}

#endif /* __ASSEMBLY__ */

#endif
