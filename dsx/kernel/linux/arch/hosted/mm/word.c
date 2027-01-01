// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A word of a name that goes on in the next page, which may not be there (asm/word-at-a-time.h). x86 and ARM64
 * read it and mend the fault. Here so few words lie so that they are read with care instead.
 */

#include <linux/align.h>
#include <linux/bits.h>
#include <linux/uaccess.h>

#include <asm/word-at-a-time.h>

unsigned long hosted_word_across(const void *address)
{
	const unsigned long *first = PTR_ALIGN_DOWN(address, sizeof(*first));
	unsigned long word;

	if (!copy_from_kernel_nofault(&word, address, sizeof(word)))
		return word;
	/* What is there of it is the end of the last word of its page. */
	return *first >> ((address - (const void *)first) * BITS_PER_BYTE);
}
