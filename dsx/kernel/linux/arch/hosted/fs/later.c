// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * File systems that are begun as the first disk with one is mounted.
 *
 * A kernel without modules has all of its file systems in it, and each makes its caches, work queues and
 * threads as the kernel starts. Those that only a disk of somebody else's has are of no use before one
 * is mounted, which may be never. So their initcalls are not among the kernel's own: the linker script puts
 * them into a list here (vmlinux.lds.S), keeps what they run after the start, and they are called once somebody
 * asks for the file system by its name. That is where a kernel with modules loads the module.
 *
 * Until then such a file system is its code and tables in the image's file, which the host reads when
 * they are used. /proc/filesystems has its name from the start, as with every other one that is in the
 * kernel, and what it has in /sys is there once it was asked for.
 */

#define pr_fmt(fmt) "hosted: " fmt

#include <linux/fs.h>
#include <linux/init.h>
#include <linux/mutex.h>
#include <linux/proc_fs.h>
#include <linux/seq_file.h>
#include <linux/string.h>

#include "later.h"

/* The lists are one after another, each up to where the next one begins. */
extern initcall_entry_t hosted_later_xfs[], hosted_later_btrfs[], hosted_later_vfat[], hosted_later_end[];

static struct later {
	const char *name;
	/* The first of its initcalls that was not called yet, and their end. */
	initcall_entry_t *next, *end;
} laters[] = {
	{ "xfs", hosted_later_xfs, hosted_later_btrfs },
	{ "btrfs", hosted_later_btrfs, hosted_later_vfat },
	{ "vfat", hosted_later_vfat, hosted_later_end },
};
static DEFINE_MUTEX(laters_lock);

static bool later_waits(struct later *later)
{
	/* After all that they made is there to be seen. */
	return smp_load_acquire(&later->next) != later->end;
}

/* Calls what is left of its initcalls. One that failed, as for memory, is called again the next time. */
static void later_begin(struct later *later)
{
	mutex_lock(&laters_lock);
	while (later->next != later->end) {
		int error = initcall_from_entry(later->next)();

		if (error) {
			pr_err("%s does not begin: %d\n", later->name, error);
			break;
		}
		smp_store_release(&later->next, later->next + 1);
	}
	mutex_unlock(&laters_lock);
}

/* Whoever mounts asks for the file system here first (--wrap in the Makefile). */
struct file_system_type *__wrap_get_fs_type(const char *name)
{
	size_t length = strcspn(name, ".");
	unsigned int number;

	for (number = 0; number < ARRAY_SIZE(laters); number++) {
		struct later *later = &laters[number];

		if (strlen(later->name) == length && !strncmp(name, later->name, length) &&
		    later_waits(later))
			later_begin(later);
	}
	return __real_get_fs_type(name);
}

static int (*own_show)(struct seq_file *file, void *nothing);

static int later_show(struct seq_file *file, void *nothing)
{
	int error = own_show(file, nothing);
	unsigned int number;

	/* As the kernel writes one that needs a disk. */
	for (number = 0; !error && number < ARRAY_SIZE(laters); number++)
		if (later_waits(&laters[number]))
			seq_printf(file, "\t%s\n", laters[number].name);
	return error;
}

/* fs/filesystems.c makes /proc/filesystems so (--wrap in the Makefile). */
struct proc_dir_entry *__wrap_proc_create_single_data(const char *name, umode_t mode,
						      struct proc_dir_entry *parent,
						      int (*show)(struct seq_file *, void *), void *data)
{
	if (!parent && !strcmp(name, "filesystems")) {
		own_show = show;
		show = later_show;
	}
	return __real_proc_create_single_data(name, mode, parent, show, data);
}
