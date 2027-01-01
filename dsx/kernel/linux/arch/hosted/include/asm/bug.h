/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_BUG_H
#define _ASM_HOSTED_BUG_H

/*
 * A kernel without CONFIG_BUG goes round and round where it finds that it is broken, with the locks it has: every
 * program stands still, a processor of the host's is busy, and nobody hears why. Here it runs an instruction
 * that cannot run instead. The host ends its process then and says where it was, as with any other fault of the
 * kernel's. The instruction takes no more room than the jump, and nothing is kept for any of these places.
 */
#if !defined(CONFIG_BUG) && !defined(__ASSEMBLY__)
#define HAVE_ARCH_BUG
#define BUG() __builtin_trap()
#endif

#include <asm-generic/bug.h>

#endif
