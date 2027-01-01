/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * How blocks are added up for a RAID. Only the general registers are the kernel's, so what there is are the
 * generic ways, and one of them is taken without measuring all of them first.
 */
#ifndef _ASM_HOSTED_XOR_H
#define _ASM_HOSTED_XOR_H

#include <asm-generic/xor.h>

#define XOR_SELECT_TEMPLATE(fastest)	(&xor_block_32regs)

#endif
