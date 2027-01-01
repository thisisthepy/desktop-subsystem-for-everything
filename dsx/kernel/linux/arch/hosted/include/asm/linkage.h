/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_LINKAGE_H
#define _ASM_HOSTED_LINKAGE_H

#ifdef CONFIG_HOSTED_WASM
/* An address inside a function does not exist in WebAssembly (asm/compiler_wasm.h). */
#define _THIS_IP_	0UL
#endif

/* As the compiler has a function return (lib/branches_x86_64.S). */
#ifdef CONFIG_HOSTED_X86_64
#define RET	jmp __x86_return_thunk
#endif

#endif
