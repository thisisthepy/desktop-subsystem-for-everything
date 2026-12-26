// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The names of encrypted files stay with the cipher in C.
 *
 * A name is a few blocks, which take the C code less than a microsecond. The processor's instructions are
 * used only in the kernel's process (kernel/vectors.c), so a call that looks for a name in its program's
 * compartment would go out for them, which alone takes several times as long. The cipher is the same, by the
 * name that says which code: what is on the disk does not depend on it. What files hold is a page at a time,
 * and comes from the host, which the call goes out for anyway.
 */

#include <linux/init.h>

#include <uapi/linux/fscrypt.h>

#include "../../../fs/crypto/fscrypt_private.h"

static int __init names_in_c(void)
{
	fscrypt_modes[FSCRYPT_MODE_AES_256_CTS].cipher_str = "cts(cbc(aes-generic))";
	fscrypt_modes[FSCRYPT_MODE_AES_128_CTS].cipher_str = "cts(cbc(aes-generic))";
	fscrypt_modes[FSCRYPT_MODE_AES_256_HCTR2].cipher_str =
		"hctr2_base(xctr(aes-generic),polyval-lib)";
	return 0;
}
/* Before any file system is mounted. */
core_initcall(names_in_c);
