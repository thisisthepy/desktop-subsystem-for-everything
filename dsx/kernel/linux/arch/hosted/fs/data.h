/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * What other files of the kernel ask of hosted_data (data.c).
 */
#ifndef _HOSTED_DATA_H
#define _HOSTED_DATA_H

#include <linux/err.h>
#include <linux/fs.h>

#ifdef CONFIG_HOSTED_DATA
/* Whether `file` is a file of hosted_data, whose contents a file of the host holds. */
bool hosted_data_file(struct file *file);

/*
 * Opens the host's file with what `file` of hosted_data holds, through the host's cache, for its
 * pages to be shown: the host's number for it, which file_close() ends, or an error, with why in
 * `why`. The first `length` bytes are all there and stay as they are for as long as the caller
 * lets nobody write the file (deny_write_access()), which it does before it asks.
 */
long hosted_data_open_shown(struct file *file, loff_t length, const char **why);

/*
 * The host's open file with what `file` of hosted_data holds, for as long as the caller holds `file`, or an error
 * where the host's has something else. `past`: the host's disk has all that was written to it, so it may be
 * read past the host's cache.
 */
int hosted_data_lent(struct file *file, unsigned long *open, bool *past);
#else
static inline int hosted_data_lent(struct file *file, unsigned long *open, bool *past)
{
	return -EOPNOTSUPP;
}

static inline bool hosted_data_file(struct file *file)
{
	return false;
}

static inline long hosted_data_open_shown(struct file *file, loff_t length, const char **why)
{
	return -EOPNOTSUPP;
}
#endif

#endif
