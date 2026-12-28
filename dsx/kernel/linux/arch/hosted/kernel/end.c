// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The kernel writes what it holds and ends, with nothing of the guest's programs. The host asks for it
 * when the guest did not shut itself down in the time it has for that, before it ends the kernel by
 * force: what no program synced would be lost then. It is what SysRq's S, U and O do.
 *
 * emergency_sync() and emergency_remount() are not called for it, as nothing tells when they are
 * done. They leave that to the workqueue which also waits for the guest's own program for powering
 * off (orderly_poweroff()), and that program may be what hangs. So the same is done here, one step
 * after the other: the sync first, and then every file system is made read-only, the one that was mounted last
 * first. So is hosted_data, which is on no disk of its own and lies over one: while it may be written, what is
 * written there needs the one below.
 *
 * SysRq's U passes hosted_data over, as it looks for file systems on a disk. A program that has the kernel do that
 * gets this instead (__wrap_emergency_remount()). Android's init does when it could not shut down in time.
 *
 * Also said here, each time the kernel ends by itself: which file systems are still to be written
 * then. The host tells its log from it whether the guest's data was left clean.
 */

#include <linux/blkdev.h>
#include <linux/err.h>
#include <linux/fs.h>
#include <linux/fs_context.h>
#include <linux/init.h>
#include <linux/list.h>
#include <linux/mutex.h>
#include <linux/notifier.h>
#include <linux/printk.h>
#include <linux/reboot.h>
#include <linux/slab.h>
#include <linux/syscalls.h>
#include <linux/workqueue.h>

#include <../fs/internal.h>

#include <asm/host.h>

#include "../fs/data.h"

/* A file system on a disk, or over one, that is mounted to be written. */
struct writable {
	struct list_head list;
	dev_t dev;
};

/* The last one mounted comes first, as it may be in a file of an earlier one. */
static void end_note(struct super_block *sb, void *all)
{
	struct writable *one;

	if ((!sb->s_bdev && !hosted_data_is(sb)) || sb_rdonly(sb))
		return;
	one = kmalloc(sizeof(*one), GFP_KERNEL);
	if (!one) {
		pr_err("hosted: no memory to make the file system on %s read-only\n", sb->s_id);
		return;
	}
	one->dev = sb->s_dev;
	list_add(&one->list, all);
}

/* As do_emergency_remount_callback() in fs/super.c, but what fails is said. */
static void end_writing(dev_t dev)
{
	struct super_block *sb = user_get_super(dev, true);
	struct fs_context *fc;
	int err;

	/* It was unmounted meanwhile. */
	if (!sb)
		return;
	fc = fs_context_for_reconfigure(sb->s_root, SB_RDONLY | SB_FORCE, SB_RDONLY);
	if (IS_ERR(fc)) {
		err = PTR_ERR(fc);
	} else {
		err = parse_monolithic_mount_data(fc, NULL);
		if (!err)
			err = reconfigure_super(fc);
		put_fs_context(fc);
	}
	if (err)
		pr_err("hosted: the file system on %s could not be made read-only: %d\n", sb->s_id,
		       err);
	else
		pr_info("hosted: nothing may write to the %s on %s any more\n", sb->s_type->name, sb->s_id);
	hosted_data_ends(sb);
	drop_super_exclusive(sb);
}

static void end_all_writing(void)
{
	struct writable *one, *next;
	LIST_HEAD(all);

	iterate_supers(end_note, &all);
	list_for_each_entry_safe(one, next, &all, list) {
		end_writing(one->dev);
		kfree(one);
	}
}

static void remount_work(struct work_struct *work)
{
	end_all_writing();
	pr_info("Emergency Remount complete\n");
}
static DECLARE_WORK(remount_all, remount_work);

/* From an interrupt, as the kernel's own (--wrap in the Makefile), which this is in the place of. */
void __wrap_emergency_remount(void);
void __wrap_emergency_remount(void)
{
	queue_work(system_unbound_wq, &remount_all);
}

static void end_work(struct work_struct *work)
{
	pr_warn("hosted: the host has the kernel write what it holds and end\n");
	ksys_sync();
	end_all_writing();
	kernel_power_off();
}
static DECLARE_WORK(end_all, end_work);

/* From an interrupt, or as the kernel starts. */
void hosted_end_now(void)
{
	queue_work(system_unbound_wq, &end_all);
}

#ifdef CONFIG_BLOCK
/*
 * The kernel ends by itself, to power off or to start again. Every file system the guest unmounted, or
 * that is read-only, has all on its disk. One that is neither has its journal played back when it is
 * mounted next, and what is in no journal is lost.
 *
 * Who holds a disk is asked, and no file system: one that hangs as it is unmounted would never answer,
 * and the kernel would not end.
 */
static int end_said(struct notifier_block *block, unsigned long how, void *unused)
{
	struct class_dev_iter iter;
	unsigned int left = 0;
	struct device *dev;

	class_dev_iter_init(&iter, &block_class, NULL, NULL);
	while ((dev = class_dev_iter_next(&iter))) {
		struct block_device *bdev = dev_to_bdev(dev);

		mutex_lock(&bdev->bd_holder_lock);
		if (bdev->bd_holder && bdev->bd_holder_ops == &fs_holder_ops) {
			const struct super_block *sb = bdev->bd_holder;

			if (!sb_rdonly(sb)) {
				/* The host reads these words, and those below. */
				pr_warn("hosted: ended with a file system to be written on %pg\n",
					bdev);
				left++;
			}
		}
		mutex_unlock(&bdev->bd_holder_lock);
	}
	class_dev_iter_exit(&iter);
	if (!left)
		pr_info("hosted: ended with every file system written\n");
	return NOTIFY_DONE;
}

static struct notifier_block end_block = {
	.notifier_call = end_said,
};

static int __init end_init(void)
{
	return register_reboot_notifier(&end_block);
}
device_initcall(end_init);
#endif
