/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/* The kernel's own functions that later.c stands before (--wrap in the Makefile). */
#ifndef __HOSTED_LATER_H__
#define __HOSTED_LATER_H__

#include <linux/types.h>

struct file_system_type;
struct proc_dir_entry;
struct seq_file;

struct file_system_type *__real_get_fs_type(const char *name);
struct file_system_type *__wrap_get_fs_type(const char *name);

struct proc_dir_entry *__real_proc_create_single_data(const char *name, umode_t mode,
						      struct proc_dir_entry *parent,
						      int (*show)(struct seq_file *, void *), void *data);
struct proc_dir_entry *__wrap_proc_create_single_data(const char *name, umode_t mode,
						      struct proc_dir_entry *parent,
						      int (*show)(struct seq_file *, void *), void *data);

#endif
