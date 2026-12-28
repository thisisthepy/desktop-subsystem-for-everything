// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The memory the guest's programs are told of, and its pressure, are the host's.
 *
 * Every guest process is a host process, and its memory is the host's: this kernel holds none of
 * it. So what /proc/meminfo and sysinfo() say there is, is free and is available comes from the
 * host, which counts the memory of the kernel's process and of every guest process together
 * and of the host's other programs (si_meminfo() and si_mem_available() are wrapped, in the
 * Makefile, for those who call them), and /proc/pressure/memory is the host's pressure of that
 * memory. A kernel that was given less than the host has, because the host's user set a limit,
 * says that there is so much, and of it what is left by its own count while the host has that too.
 *
 * A program that writes a trigger into /proc/pressure/memory ("some 150000 1000000", as the low
 * memory killer does) has the host watch for it, and is woken through poll() (EPOLLPRI) when the
 * host says the watch fired (HOSTED_IRQ_PRESSURE). Nothing here looks on a timer. One watch is no
 * program's: with it the host says that its memory began to be short, and the kernel drops pages of
 * files (shortage.c).
 */

#include <linux/init.h>
#include <linux/mm.h>
#include <linux/poll.h>
#include <linux/proc_fs.h>
#include <linux/psi.h>
#include <linux/seq_file.h>
#include <linux/sizes.h>
#include <linux/slab.h>
#include <linux/spinlock.h>
#include <linux/uaccess.h>
#include <linux/wait.h>

#include <asm/host.h>
#include <asm/host_table.h>

/* What memory_figures() writes, in its order. */
enum { FIGURE_TOTAL, FIGURE_FREE, FIGURE_AVAILABLE, FIGURE_USED, FIGURES };

void __real_si_meminfo(struct sysinfo *val);
long __real_si_mem_available(void);
void __wrap_si_meminfo(struct sysinfo *val);
long __wrap_si_mem_available(void);

/*
 * Whether this kernel was given less memory than the host has. All of the host's comes in whole
 * mebibytes, so it is up to one less.
 */
static bool limited(const unsigned long *figures)
{
	return hosted_host->memory_size + SZ_1M <= figures[FIGURE_TOTAL];
}

void __wrap_si_meminfo(struct sysinfo *val)
{
	unsigned long figures[FIGURES];

	__real_si_meminfo(val);
	if (!hosted_host->memory_figures(figures))
		return;
	val->mem_unit = PAGE_SIZE;
	if (limited(figures)) {
		val->totalram = hosted_host->memory_size >> PAGE_SHIFT;
		val->freeram = min(val->freeram, figures[FIGURE_FREE] >> PAGE_SHIFT);
		return;
	}
	val->totalram = figures[FIGURE_TOTAL] >> PAGE_SHIFT;
	val->freeram = figures[FIGURE_FREE] >> PAGE_SHIFT;
}

long __wrap_si_mem_available(void)
{
	unsigned long figures[FIGURES];

	if (!hosted_host->memory_figures(figures))
		return __real_si_mem_available();
	if (limited(figures))
		return min_t(long, __real_si_mem_available(),
			     figures[FIGURE_AVAILABLE] >> PAGE_SHIFT);
	return figures[FIGURE_AVAILABLE] >> PAGE_SHIFT;
}

#ifdef CONFIG_PROC_FS
/* One open file of /proc/pressure/memory, and its trigger once one is written. */
struct trigger {
	struct list_head list;
	unsigned long watch;
	/* A trigger was written, or is being written: the host is asked once. */
	bool written;
	bool fired;
};

static LIST_HEAD(triggers);
static DEFINE_SPINLOCK(triggers_lock);
static DECLARE_WAIT_QUEUE_HEAD(pressure_wait);

/* The longest trigger a program writes: "some " and two numbers. */
#define TRIGGER_ROOM 64
/* The most text the host's pressure has: two lines of four figures. */
#define STALLS_ROOM 256

void hosted_pressure_interrupt(void)
{
	unsigned long watches[16], count, i;
	bool woke = false, began = false;
	struct trigger *each;

	do {
		count = hosted_host->pressure_news(watches, ARRAY_SIZE(watches));
		spin_lock(&triggers_lock);
		for (i = 0; i < count; i++) {
			began |= watches[i] == HOSTED_PRESSURE_SHORT;
			list_for_each_entry(each, &triggers, list) {
				if (each->watch == watches[i]) {
					each->fired = true;
					woke = true;
				}
			}
		}
		spin_unlock(&triggers_lock);
	} while (count == ARRAY_SIZE(watches));
	if (began)
		hosted_shortage();
	if (woke)
		wake_up_interruptible(&pressure_wait);
}

static int stalls_show(struct seq_file *m, void *v)
{
	char *text = kmalloc(STALLS_ROOM, GFP_KERNEL);
	unsigned long length;

	if (!text)
		return -ENOMEM;
	length = hosted_host->pressure_read(text, STALLS_ROOM);
	seq_write(m, text, length);
	kfree(text);
	return 0;
}

static int pressure_open(struct inode *inode, struct file *file)
{
	struct trigger *trigger = kzalloc(sizeof(*trigger), GFP_KERNEL);
	int error;

	if (!trigger)
		return -ENOMEM;
	INIT_LIST_HEAD(&trigger->list);
	error = single_open(file, stalls_show, trigger);
	if (error)
		kfree(trigger);
	return error;
}

static struct trigger *trigger_of(struct file *file)
{
	return ((struct seq_file *)file->private_data)->private;
}

static ssize_t pressure_write(struct file *file, const char __user *from, size_t length,
			      loff_t *ppos)
{
	struct trigger *trigger = trigger_of(file);
	unsigned int stall, window;
	char text[TRIGGER_ROOM];
	bool full;
	long watch;

	if (!length || length >= sizeof(text))
		return -EINVAL;
	if (copy_from_user(text, from, length))
		return -EFAULT;
	text[length] = '\0';
	if (sscanf(text, "some %u %u", &stall, &window) == 2)
		full = false;
	else if (sscanf(text, "full %u %u", &stall, &window) == 2)
		full = true;
	else
		return -EINVAL;
	if (!stall || stall > window)
		return -EINVAL;

	/* As Linux's own file, one trigger for each open file. */
	spin_lock_irq(&triggers_lock);
	if (trigger->written) {
		spin_unlock_irq(&triggers_lock);
		return -EBUSY;
	}
	trigger->written = true;
	spin_unlock_irq(&triggers_lock);
	watch = hosted_host->pressure_watch(full, stall, window);

	spin_lock_irq(&triggers_lock);
	if (watch < 0) {
		trigger->written = false;
	} else {
		trigger->watch = watch;
		trigger->fired = false;
		list_add(&trigger->list, &triggers);
	}
	spin_unlock_irq(&triggers_lock);
	return watch < 0 ? watch : length;
}

static __poll_t pressure_poll(struct file *file, poll_table *wait)
{
	struct trigger *trigger = trigger_of(file);
	__poll_t ready = DEFAULT_POLLMASK;

	poll_wait(file, &pressure_wait, wait);
	spin_lock_irq(&triggers_lock);
	if (list_empty(&trigger->list))
		ready |= EPOLLERR | EPOLLPRI;
	else if (trigger->fired) {
		/* Each time the host says it fired, the waiter hears it once. */
		trigger->fired = false;
		ready |= EPOLLPRI;
	}
	spin_unlock_irq(&triggers_lock);
	return ready;
}

static int pressure_release(struct inode *inode, struct file *file)
{
	struct trigger *trigger = trigger_of(file);
	bool watched;

	spin_lock_irq(&triggers_lock);
	watched = !list_empty(&trigger->list);
	list_del_init(&trigger->list);
	spin_unlock_irq(&triggers_lock);
	if (watched)
		hosted_host->pressure_unwatch(trigger->watch);
	kfree(trigger);
	return single_release(inode, file);
}

static const struct proc_ops pressure_ops = {
	.proc_open	= pressure_open,
	.proc_read	= seq_read,
	.proc_lseek	= seq_lseek,
	.proc_write	= pressure_write,
	.proc_poll	= pressure_poll,
	.proc_release	= pressure_release,
};

/* psi.c makes the folder, where there is PSI and it is not turned off. */
static bool __init has_folder(void)
{
#ifdef CONFIG_PSI
	return !static_key_enabled(&psi_disabled);
#else
	return false;
#endif
}

/*
 * After PSI's own files, where this kernel has PSI for its processor and its disks: its memory
 * file is this one instead, since the memory is the host's.
 */
static int __init pressure_init(void)
{
	if (has_folder())
		remove_proc_subtree("pressure/memory", NULL);
	else if (!proc_mkdir("pressure", NULL))
		return -ENOMEM;
	return proc_create("pressure/memory", 0666, NULL, &pressure_ops) ? 0 : -ENOMEM;
}
late_initcall(pressure_init);
#endif
