// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * AES by the instructions of x86-64 (AES-NI, VAES), as x86's own code has it. What that includes comes first,
 * as it reads the name of the architecture for itself alone.
 */

#include <linux/hardirq.h>
#include <linux/types.h>
#include <linux/module.h>
#include <linux/err.h>
#include <crypto/algapi.h>
#include <crypto/aes.h>
#include <crypto/b128ops.h>
#include <crypto/gcm.h>
#include <crypto/xts.h>
#include <crypto/scatterwalk.h>
#include <crypto/internal/aead.h>
#include <crypto/internal/simd.h>
#include <crypto/internal/skcipher.h>
#include <linux/jump_label.h>
#include <linux/workqueue.h>
#include <linux/spinlock.h>
#include <linux/static_call.h>
#include <asm/cpu_device_id.h>
#include <asm/simd.h>

#define CONFIG_X86_64 1
#include "../../x86/crypto/aesni-intel_glue.c"
