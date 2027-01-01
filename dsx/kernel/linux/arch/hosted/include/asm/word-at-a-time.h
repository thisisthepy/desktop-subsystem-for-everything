/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_WORD_AT_A_TIME_H
#define _ASM_HOSTED_WORD_AT_A_TIME_H

/*
 * The parts of a path are read, hashed and compared eight bytes at a time (DCACHE_WORD_ACCESS). What reads
 * them may read past the end of a name, but not into a page that is not there.
 */

#include <asm-generic/word-at-a-time.h>

#include <linux/compiler.h>
#include <linux/unaligned.h>

#include <asm/page.h>

/* The word at `address`, which goes on in the next page (mm/word.c). */
unsigned long hosted_word_across(const void *address);

/* The word at `address`, with zeros for what lies in a page that is not there. */
static __always_inline unsigned long load_unaligned_zeropad(const void *address)
{
	if (likely(((unsigned long)address & (PAGE_SIZE - 1)) <= PAGE_SIZE - sizeof(unsigned long)))
		return get_unaligned((const unsigned long *)address);
	return hosted_word_across(address);
}

#endif
