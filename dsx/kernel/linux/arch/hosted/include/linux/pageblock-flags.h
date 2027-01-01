/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * The blocks in which pages of a kind are kept apart are as long as a huge page, by Linux's own rule. A
 * huge page is 256 KiB here, as a table of pages is short (asm/pgtable.h), and such small blocks would
 * soon hold pages of every kind: what stays for good would be in more of them, and less of the
 * memory between could go back to the host. So they are 2 MiB, as with a processor's tables.
 */
#ifndef __HOSTED_LINUX_PAGEBLOCK_FLAGS_H
#define __HOSTED_LINUX_PAGEBLOCK_FLAGS_H

#include_next <linux/pageblock-flags.h>

#ifndef CONFIG_HUGETLB_PAGE
#undef pageblock_order
#define pageblock_order		MIN_T(unsigned int, 21 - PAGE_SHIFT, PAGE_BLOCK_MAX_ORDER)
#endif

#endif
