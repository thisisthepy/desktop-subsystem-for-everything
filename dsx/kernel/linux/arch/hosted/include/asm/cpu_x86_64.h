/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_CPU_X86_64_H
#define _ASM_HOSTED_CPU_X86_64_H

#include <linux/types.h>

/* The host's own processor, as it answers any program (kernel/cpu_x86_64.c). */

enum { HOSTED_EAX, HOSTED_EBX, HOSTED_ECX, HOSTED_EDX };

void hosted_cpuid(u32 leaf, u32 subleaf, u32 out[4]);
/* The highest leaf of the range that `leaf` is in, or 0 when the processor has no such range. */
u32 hosted_highest(u32 leaf);
/* A word of x86's list of features (asm/cpufeatures.h). False for one that Linux fills itself. */
bool hosted_cpu_word(unsigned int word, u32 *bits);
/*
 * Whether kernel code may use the feature of that number: the processor has it, and the host keeps the
 * registers that it is about.
 */
bool hosted_cpu_has(unsigned int number);
/* Whether the host keeps all of these parts of the registers for a thread (XCR0). */
bool hosted_cpu_keeps(u64 parts);

#endif
