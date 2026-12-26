/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_CRYPTO_CPUFEATURE_H
#define _ASM_HOSTED_CRYPTO_CPUFEATURE_H

/* A feature of the processor by the name of its bit in AT_HWCAP, which is of the host's own processor. */

#include <linux/bits.h>
#include <linux/log2.h>

#include <asm/elf.h>
#include <asm/hwcap.h>

#define MAX_CPU_FEATURES	64
#define cpu_feature(name)	ilog2(HWCAP_ ## name)

static inline bool cpu_have_feature(unsigned int number)
{
	return hosted_elf_hwcap & BIT(number);
}

#endif
