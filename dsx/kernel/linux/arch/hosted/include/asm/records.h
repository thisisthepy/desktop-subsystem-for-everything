/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_RECORDS_H
#define _ASM_HOSTED_RECORDS_H

#include <linux/types.h>

struct page;

#ifdef CONFIG_HOSTED_WASM
/* The kernel's own array has the records of all pages there, and writes them as it starts. */
static inline int hosted_records_start(unsigned long pages)
{
	return 0;
}

static inline unsigned long hosted_records_again(void)
{
	return 0;
}

static inline void hosted_records_ready(struct page *page, unsigned int order)
{
}

static inline bool hosted_records_inside(struct page *page, unsigned int order)
{
	return false;
}

static inline void hosted_records_emptied(unsigned long *calls, unsigned long *ns, unsigned long *longest)
{
	*calls = *ns = *longest = 0;
}
#else
int hosted_records_start(unsigned long pages);
int hosted_records_later(unsigned long start, unsigned long end);
bool hosted_records_commit(unsigned long pfn, unsigned long count);
unsigned long hosted_records_again(void);
void hosted_records_unused_told(void);
void hosted_records_put_back(struct page *page, unsigned int order);
bool hosted_records_go_under_lock(unsigned int order);
/* Before a round of reports: it tells of the blocks again whose records had to stay (mm/records.c). */
void hosted_records_tell_again(void);
/* Whether that has something to do. */
bool hosted_records_stayed(void);
void hosted_records_taken(struct page *page, unsigned int order);
void hosted_records_emptied(unsigned long *calls, unsigned long *ns, unsigned long *longest);
long hosted_records_give_back(struct page *page, unsigned int order);
unsigned long hosted_records_there(void);
void hosted_records_ready(struct page *page, unsigned int order);
/*
 * Whether `page`, whose record says that a free block of 2^`order` pages begins there, is inside a larger free
 * block: then its record says nothing. The zone's lock is held.
 */
bool hosted_records_inside(struct page *page, unsigned int order);
unsigned long hosted_records_test_missing(void);
bool hosted_records_test_walk(struct page *page);
/* Whether free blocks do not count as free, as the host has no memory for their records. */
bool hosted_records_test_withheld(void);
#endif

#ifdef CONFIG_HOSTED_TEST_PAGES_USED
/* There are `count` pages (mm/used.c). */
void hosted_used_start(unsigned long count);
/* The 2^`order` pages at `page` are used from here on, or no more. */
void hosted_used(struct page *page, unsigned int order, bool is);
/* The host is about to have the memory of the 2^`order` pages from `pfn`, as `whose` says that they are free. */
void hosted_used_goes(unsigned long pfn, unsigned int order, const char *whose);
#else
static inline void hosted_used_start(unsigned long count)
{
}

static inline void hosted_used(struct page *page, unsigned int order, bool is)
{
}

static inline void hosted_used_goes(unsigned long pfn, unsigned int order, const char *whose)
{
}
#endif

/* The bytes of the tables the kernel made at its start for all its memory. Gone after it. */
extern unsigned long hosted_tables_size;

#endif
