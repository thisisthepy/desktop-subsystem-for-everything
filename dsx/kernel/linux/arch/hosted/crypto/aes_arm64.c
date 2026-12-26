// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The modes of AES by ARM64's instructions, as ARM64's own code has them: ECB, CBC, CTS, CTR, XCTR, XTS and
 * the sums made with it.
 */

#define CONFIG_GENERIC_CPU_AUTOPROBE 1
#include "../../arm64/crypto/aes-glue-ce.c"
