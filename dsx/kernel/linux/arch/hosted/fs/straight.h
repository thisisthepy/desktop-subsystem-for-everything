/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * Large reads of the host's files (straight.c).
 */
#ifndef _HOSTED_STRAIGHT_H
#define _HOSTED_STRAIGHT_H

#include <linux/sizes.h>
#include <linux/types.h>

struct hosted_part;
struct iov_iter;

/* A read of less goes through memory of the kernel's as it always did. */
#define STRAIGHT_LEAST	SZ_256K
/* The most that one call of the host reads. */
#define STRAIGHT_MOST	SZ_1M

/*
 * Has the host read `length` bytes from `pos` of what `of` is into the `count` places at `parts`. `whole`: all of
 * them are whole pages, and so is the place in the file. How many bytes came, 0 when the read is to be done in
 * another way, or an error.
 */
typedef long straight_fn(void *of, loff_t pos, const struct hosted_part *parts, unsigned int count,
			 size_t length, bool whole);

/*
 * Reads what comes next for `to`, from `pos` of a file, straight into the program's memory, when that is memory
 * that the kernel has and keeps (one the program lent a driver, as the host's CUDA takes it), `left` bytes at the
 * most. How many bytes came, which `to` is past then, or 0 when they are to be read in another way. Nothing of the
 * file may be locked.
 */
#ifdef CONFIG_HOSTED_WASM
static inline ssize_t straight_read(struct iov_iter *to, loff_t pos, loff_t left, straight_fn *read, void *of)
{
	return 0;
}
#else
ssize_t straight_read(struct iov_iter *to, loff_t pos, loff_t left, straight_fn *read, void *of);
#endif

#endif
