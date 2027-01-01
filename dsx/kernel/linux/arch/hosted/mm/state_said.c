// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What the guest's own programs say of a process that nobody else says anything of: a Linux
 * distribution has no manager of apps that rates them, but the program that shows their windows knows
 * when the user sees none of an app's, and the one that plays their sound whose is heard.
 *
 * Both write to the device dsx-state, one line in each write:
 *
 *   away <process>    the user sees no window of the process: each is minimized, or behind others
 *   shown <process>   not so any more
 *   heard <process>   a sound of the process plays, or with 0 one of nobody knows whom
 *   quiet <process>   it is over
 *
 * What was said over an open of the device holds until it is taken back there or the open ends, so a
 * program that falls leaves nothing behind.
 *
 * A process is told of as away while that is so and its app is not heard. An app may show its windows in
 * one process and play its sound in another, as browsers do. The guest's session manager keeps an app's
 * processes in a cgroup of their own, so a sound of any process there is the app's. A sound of nobody
 * knows whom may be anybody's: while one plays, none is away.
 *
 * It is told of the process that has the windows alone: what it starts, as a terminal's shell and what that
 * builds, begins as any other, and so does another program that it goes on with. The number is the
 * writer's own for the process.
 *
 * The device is root's, and who opened it as root may go on as another user, who then speaks of that
 * user's processes only.
 */

#include <linux/cgroup.h>
#include <linux/cred.h>
#include <linux/errno.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/list.h>
#include <linux/miscdevice.h>
#include <linux/mm_types.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/oom.h>
#include <linux/pid.h>
#include <linux/rcupdate.h>
#include <linux/sched.h>
#include <linux/sched/mm.h>
#include <linux/sched/signal.h>
#include <linux/sched/task.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/uaccess.h>
#include <linux/uidgid.h>

#include <asm/state.h>

/* One thing that was said. */
struct saying {
	/* In its open, and in `aways` or `sounds`. */
	struct list_head own;
	struct list_head all;
	bool heard;
	/* As it was written, and the process, or NULL for a sound of nobody knows whom. */
	pid_t number;
	struct pid *pid;
	/* Of one that is away: the address space of the program that has the windows. Its record is held. */
	struct mm_struct *mm;
};

/* An open of the device. */
struct hosted_said {
	struct list_head sayings;
};

/* Held to change or read what was said, and while the host is told. */
static DEFINE_MUTEX(saying);
static LIST_HEAD(aways);
static LIST_HEAD(sounds);

static bool may_say(struct task_struct *task)
{
	kuid_t own = current_euid();

	return uid_eq(own, GLOBAL_ROOT_UID) || uid_eq(own, task_uid(task));
}

/* Whether two processes are of one app. An app may divide its cgroup further. Called under RCU. */
static bool of_one_app(struct task_struct *one, struct task_struct *other)
{
#ifdef CONFIG_CGROUPS
	struct cgroup *own = task_dfl_cgroup(one), *its = task_dfl_cgroup(other);

	return cgroup_is_descendant(own, its) || cgroup_is_descendant(its, own);
#else
	/* Nobody can say. */
	return true;
#endif
}

static bool is_heard(struct task_struct *app)
{
	struct saying *sound;
	bool heard = false;

	rcu_read_lock();
	list_for_each_entry(sound, &sounds, all) {
		struct task_struct *plays = pid_task(sound->pid, PIDTYPE_TGID);

		/* Who made the connection may have handed it on and ended. */
		heard = !plays || of_one_app(app, plays);
		if (heard)
			break;
	}
	rcu_read_unlock();
	return heard;
}

/* Has the process of `one` be away or not, if it still runs the program that has the windows. */
static void set_away(const struct saying *one, bool away, struct task_struct *task)
{
	struct task_struct *thread = find_lock_task_mm(task);

	if (!thread)
		return;
	if (thread->mm == one->mm && thread->mm->context.away != away) {
		WRITE_ONCE(thread->mm->context.away, away);
		hosted_state_tell(thread, thread->mm);
	}
	task_unlock(thread);
}

/* Something else is said now. */
static void settle(void)
{
	struct saying *one;

	list_for_each_entry(one, &aways, all) {
		struct task_struct *task = get_pid_task(one->pid, PIDTYPE_TGID);

		if (!task)
			continue;
		set_away(one, !is_heard(task), task);
		put_task_struct(task);
	}
}

static void take_back(struct saying *one)
{
	list_del(&one->own);
	list_del(&one->all);
	if (one->mm) {
		struct task_struct *task = get_pid_task(one->pid, PIDTYPE_TGID);

		if (task) {
			set_away(one, false, task);
			put_task_struct(task);
		}
		mmdrop(one->mm);
	}
	put_pid(one->pid);
	kfree(one);
}

/* What was said of process `number` over this open, or NULL. */
static struct saying *said_of(struct hosted_said *said, pid_t number, bool heard)
{
	struct saying *one;

	list_for_each_entry(one, &said->sayings, own)
		if (one->number == number && one->heard == heard)
			return one;
	return NULL;
}

/*
 * Finds the process that `one` is of. A sound whose process is gone still plays, and is of nobody knows
 * whom from then on.
 */
static int find(struct saying *one)
{
	struct task_struct *task, *thread;
	int err = 0;

	one->pid = find_get_pid(one->number);
	task = get_pid_task(one->pid, PIDTYPE_TGID);
	if (!task)
		return one->heard ? 0 : -ESRCH;
	if (!may_say(task)) {
		err = -EPERM;
	} else if (!one->heard) {
		thread = find_lock_task_mm(task);
		if (thread) {
			one->mm = thread->mm;
			mmgrab(one->mm);
			task_unlock(thread);
		} else {
			err = -ESRCH;
		}
	}
	put_task_struct(task);
	return err;
}

static int say(struct hosted_said *said, pid_t number, bool heard)
{
	struct saying *one = kzalloc(sizeof(*one), GFP_KERNEL), *before;
	int err;

	if (!one)
		return -ENOMEM;
	one->number = number;
	one->heard = heard;
	err = find(one);
	if (err) {
		put_pid(one->pid);
		kfree(one);
		return err;
	}
	/* The number may have been another process's, or this one's with another program. */
	before = heard ? NULL : said_of(said, number, false);
	if (before && before->pid == one->pid && before->mm == one->mm) {
		mmdrop(one->mm);
		put_pid(one->pid);
		kfree(one);
		return 0;
	}
	if (before)
		take_back(before);
	list_add(&one->own, &said->sayings);
	list_add(&one->all, heard ? &sounds : &aways);
	return 0;
}

int hosted_said_say(struct hosted_said *said, char *text)
{
	const char *word = strsep(&text, " ");
	struct saying *one;
	bool heard;
	pid_t number;
	int err;

	if (!text)
		return -EINVAL;
	err = kstrtoint(text, 10, &number);
	if (err)
		return err;
	if (number < 0)
		return -EINVAL;
	mutex_lock(&saying);
	heard = !strcmp(word, "heard") || !strcmp(word, "quiet");
	if (!strcmp(word, "away") || !strcmp(word, "heard")) {
		err = say(said, number, heard);
	} else if (!strcmp(word, "shown") || !strcmp(word, "quiet")) {
		one = said_of(said, number, heard);
		if (one)
			take_back(one);
	} else {
		err = -EINVAL;
	}
	settle();
	mutex_unlock(&saying);
	return err;
}

struct hosted_said *hosted_said_open(void)
{
	struct hosted_said *said = kmalloc(sizeof(*said), GFP_KERNEL);

	if (said)
		INIT_LIST_HEAD(&said->sayings);
	return said;
}

void hosted_said_close(struct hosted_said *said)
{
	struct saying *one, *next;

	mutex_lock(&saying);
	list_for_each_entry_safe(one, next, &said->sayings, own)
		take_back(one);
	settle();
	mutex_unlock(&saying);
	kfree(said);
}

static int state_open(struct inode *inode, struct file *file)
{
	file->private_data = hosted_said_open();
	return file->private_data ? 0 : -ENOMEM;
}

static int state_release(struct inode *inode, struct file *file)
{
	hosted_said_close(file->private_data);
	return 0;
}

static ssize_t state_write(struct file *file, const char __user *from, size_t count,
			   loff_t *position)
{
	char text[32];
	int err;

	if (!count || count >= sizeof(text))
		return -EINVAL;
	if (copy_from_user(text, from, count))
		return -EFAULT;
	text[count - (text[count - 1] == '\n')] = 0;
	err = hosted_said_say(file->private_data, text);
	return err ? err : count;
}

static const struct file_operations state_operations = {
	.owner = THIS_MODULE,
	.open = state_open,
	.release = state_release,
	.write = state_write,
	.llseek = noop_llseek,
};

static struct miscdevice state_device = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "dsx-state",
	.mode = 0600,
	.fops = &state_operations,
};
builtin_misc_device(state_device);
