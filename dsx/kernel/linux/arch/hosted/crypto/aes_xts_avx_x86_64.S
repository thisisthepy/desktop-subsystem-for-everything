/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/* XTS with AVX, and with VAES in vectors of 256 and 512 bits. */
#define RET	ret
#include "../../x86/crypto/aes-xts-avx-x86_64.S"
