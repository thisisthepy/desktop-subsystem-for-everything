/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_CRYPTO_CPU_DEVICE_ID_H
#define _ASM_HOSTED_CRYPTO_CPU_DEVICE_ID_H

/*
 * What x86's code for AES asks of its architecture about the processor (kernel/cpu_x86_64.c). Which bit is
 * which feature is x86's own list.
 */

#include <linux/bits.h>
#include <linux/mod_devicetable.h>

#include "../../../../x86/include/asm/cpufeatures.h"

#include <asm/cpu_x86_64.h>

#define X86_MATCH_FEATURE(number, data)	{ .feature = (number), .driver_data = (unsigned long)(data) }

static inline const struct x86_cpu_id *x86_match_cpu(const struct x86_cpu_id *match)
{
	return hosted_cpu_has(match->feature) ? match : NULL;
}

#define boot_cpu_has(number)	hosted_cpu_has(number)

/* The parts of the registers that the host keeps for a thread (XCR0). */
#define XFEATURE_MASK_SSE	BIT_ULL(1)
#define XFEATURE_MASK_YMM	BIT_ULL(2)
#define XFEATURE_MASK_AVX512	(BIT_ULL(5) | BIT_ULL(6) | BIT_ULL(7))
#define cpu_has_xfeatures(mask, name)	hosted_cpu_keeps(mask)

#endif
