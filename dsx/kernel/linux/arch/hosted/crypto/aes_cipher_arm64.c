// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * One block of AES by ARM64's instructions, and the keys for them, as ARM64's own code has it. It is there
 * where the processor has them (include_arm64/asm/cpufeature.h).
 */

#define CONFIG_GENERIC_CPU_AUTOPROBE 1
#include "../../arm64/crypto/aes-ce-glue.c"
