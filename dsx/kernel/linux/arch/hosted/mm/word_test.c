// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr4_a_name_that_ends_with_its_page_is_read_by_words
 *
 * Words are read at each place around the end of a page, where the next page is there, and where it is not.
 * The bytes that are there are as they were written, and zeros stand for the others.
 */

#include <linux/init.h>
#include <linux/mm.h>
#include <linux/string.h>
#include <linux/vmalloc.h>

#include <asm/word-at-a-time.h>

/* How many of the words that begin in the last 16 bytes before `end` are wrong. After it `there` bytes can be read. */
static unsigned int __init wrong(const u8 *end, unsigned int there)
{
	unsigned int before, at, count = 0;

	for (before = 1; before <= 16; before++) {
		unsigned long word = load_unaligned_zeropad(end - before), should = 0;

		for (at = 0; at < sizeof(word); at++)
			if (at < before + there)
				should |= (unsigned long)end[(int)at - (int)before] << (8 * at);
		count += word != should;
	}
	return count;
}

static int __init word_test(void)
{
	/* Behind an area of vmalloc's is a page that is not there. */
	u8 *pages = vmalloc(2 * PAGE_SIZE);
	unsigned int at, inner, outer;

	if (!pages) {
		pr_info("hosted_word: FAILED: no memory\n");
		return 0;
	}
	for (at = 0; at < 2 * PAGE_SIZE; at++)
		pages[at] = at % 251 + 1;
	inner = wrong(pages + PAGE_SIZE, PAGE_SIZE);
	outer = wrong(pages + 2 * PAGE_SIZE, 0);
	pr_info("hosted_word: %s: of 16 words around the end of a page %u were wrong with another page behind it, and %u with none\n",
		inner || outer ? "FAILED" : "PASSED", inner, outer);
	vfree(pages);
	return 0;
}
late_initcall(word_test);
