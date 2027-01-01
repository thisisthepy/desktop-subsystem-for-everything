// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What the guest thinks of a process, told to the host: whether the user uses it, whether it works
 * out of sight, or whether it is only kept for the next time. The host gives the process's host
 * process the priority that goes with it.
 *
 * The guest's own word is oom_score_adj. Android's activity manager writes it for each process
 * whenever its state changes, so nothing is added to the guest, and it is told once for each change
 * of what it means here. In a guest that writes it for other reasons it counts for nothing, and the
 * programs that show the windows and play the sound say what they know (mm/state_said.c).
 *
 * A process that one in front waits for is in front too, for as long (mm/calls.c).
 *
 * The parts of the system itself have a value below 0, and no app has. The user notices none of
 * them, so the host may put their memory away while the guest rests, all but those of the programs that
 * the command line names (hosted_at_hand=): what carries the sound is to play at once.
 */

#include <linux/dcache.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/mm.h>
#include <linux/mm_types.h>
#include <linux/oom.h>
#include <linux/sched/signal.h>
#include <linux/sched/task.h>
#include <linux/string.h>

#include <trace/events/oom.h>

#include <asm/host.h>
#include <asm/state.h>
#include <asm/walks.h>

/*
 * Android's values (ProcessList.java): the app that the user works with has FOREGROUND_APP_ADJ, which is 0,
 * and so has every process of a guest that gives none a value. What else they notice is at most
 * PERCEPTIBLE_APP_ADJ: a window beside that app's, a sound, and services that those use.
 */
#define NOTICED_MOST	200
/* CACHED_APP_MIN_ADJ: processes that do nothing and are kept to start fast. */
#define CACHED_LEAST	900

/* The names of programs' files, with a comma between two. */
static char at_hand[256] __ro_after_init;

static int __init at_hand_are(char *names)
{
	return strscpy(at_hand, names, sizeof(at_hand)) >= 0;
}
__setup("hosted_at_hand=", at_hand_are);

#ifdef CONFIG_HOSTED_TEST_PROCESS_STATES
void __init hosted_state_test_at_hand(const char *names)
{
	strscpy(at_hand, names ?: "", sizeof(at_hand));
}
#endif

/* Whether the command line names the file that `mm` runs. */
static bool is_at_hand(struct mm_struct *mm)
{
	const char *name = at_hand;
	struct file *file;
	bool found = false;

	if (!*name)
		return false;
	file = get_mm_exe_file(mm);
	/* A space that fork makes has no program yet: it gets its maker's, who runs this. */
	if (!file && current->mm)
		file = get_mm_exe_file(current->mm);
	if (!file)
		return false;
	while (*name && !found) {
		size_t length = strcspn(name, ",");
		struct name_snapshot program;

		take_dentry_name_snapshot(&program, file_dentry(file));
		found = program.name.len == length && !memcmp(program.name.name, name, length);
		release_dentry_name_snapshot(&program);
		name += length;
		name += *name == ',';
	}
	fput(file);
	return found;
}

/* What oom_score_adj says. */
static unsigned long rated(const struct task_struct *task, struct mm_struct *mm)
{
	short adj = READ_ONCE(task->signal->oom_score_adj);

	if (adj < 0)
		return is_at_hand(mm) ? HOSTED_STATE_FRONT : HOSTED_STATE_UNSEEN;
	if (!adj)
		return HOSTED_STATE_FRONT;
	if (adj <= NOTICED_MOST)
		return HOSTED_STATE_NOTICED;
	return adj < CACHED_LEAST ? HOSTED_STATE_BACKGROUND : HOSTED_STATE_CACHED;
}

static unsigned long state_of(const struct task_struct *task, struct mm_struct *mm)
{
	unsigned long state = HOSTED_STATE_FRONT;

	if (IS_ENABLED(CONFIG_HOSTED_PROCESS_STATES))
		state = rated(task, mm);
	if (hosted_in_front(state) && READ_ONCE(mm->context.away))
		return HOSTED_STATE_AWAY;
	return state;
}

/*
 * Tells the host of what the process of `mm` is now, if that changed. Whoever changes `own` or
 * `callers` does so before it looks whether there is something to tell, and this looks at both
 * again once `state` is written, so of two at once one sees what the other did.
 */
static void tell(struct mm_struct *mm)
{
	unsigned long state;

	spin_lock(&mm->context.telling);
	/* What was written before the call is seen by whoever writes the other. */
	smp_mb();
	/* A process whose space is over has nothing to tell of (mm/space.c). */
	while (mm->context.space) {
		state = atomic_read(&mm->context.callers) ? HOSTED_STATE_FRONT :
							    READ_ONCE(mm->context.own);
		if (mm->context.state == state)
			break;
		WRITE_ONCE(mm->context.state, state);
		hosted_host->space_state(mm->context.space, state);
		smp_mb();
	}
	spin_unlock(&mm->context.telling);
	if (!hosted_in_front(READ_ONCE(mm->context.state)))
		hosted_walks_rest(mm);
}

/*
 * The process of `mm` is what the guest says of `task`. The caller holds the task's lock, or is
 * the only one that knows the address space.
 */
void hosted_state_tell(struct task_struct *task, struct mm_struct *mm)
{
	WRITE_ONCE(mm->context.own, state_of(task, mm));
	tell(mm);
}

/* A process in front begins to wait for an answer of the process of `mm`. */
void hosted_state_awaited(struct mm_struct *mm)
{
	atomic_inc(&mm->context.callers);
	smp_mb__after_atomic();
	if (READ_ONCE(mm->context.state) != HOSTED_STATE_FRONT)
		tell(mm);
}

/* It has the answer, or will have none. */
void hosted_state_answered(struct mm_struct *mm)
{
	if (atomic_dec_and_test(&mm->context.callers) &&
	    READ_ONCE(mm->context.own) != HOSTED_STATE_FRONT)
		tell(mm);
}

/* A process's oom_score_adj was written (fs/proc/base.c). */
static void score_changed(void *data, struct task_struct *task)
{
	struct task_struct *thread;

	/* Between vfork and its own program it is in its parent's address space. */
	if (task->vfork_done)
		return;
	thread = find_lock_task_mm(task);
	if (!thread)
		return;
	hosted_state_tell(thread, thread->mm);
	task_unlock(thread);
}

static int __init hosted_states_start(void)
{
	if (!IS_ENABLED(CONFIG_HOSTED_PROCESS_STATES))
		return 0;
	return register_trace_oom_score_adj_update(score_changed, NULL);
}
early_initcall(hosted_states_start);
