// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * fr44_the_host_hears_what_each_process_is_to_the_user
 *
 * Android's value of a process is written, and the host is told once what it means, and nothing
 * while it means the same. A process of the system that carries the sound is told of as one in
 * front: it goes by the whole name of its program's file, however long, and not by a part of it.
 */

#include <linux/completion.h>
#include <linux/err.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/kthread.h>
#include <linux/mm.h>
#include <linux/sched/mm.h>
#include <linux/sched/signal.h>
#include <linux/shmem_fs.h>

#include <asm/host.h>
#include <asm/state.h>

/* Longer than what a thread's name has room for. */
#define LONG_NAME	"org.example.hardware.audio-service"

#define NOTHING		ULONG_MAX

/* None of this goes with the rest of the test: another processor may still be in a call. */
static const struct hosted_host *host;
static struct hosted_host listens;
/* What the host was told of the space that the test uses since that was asked last, and how often. */
static unsigned long space, heard = NOTHING;
static unsigned int times;

/* The processes that others start meanwhile are told of as ever. */
static void hears(unsigned long of, unsigned long state)
{
	if (of == READ_ONCE(space)) {
		heard = state;
		times++;
	}
	host->space_state(of, state);
}

/* Whether the host was told `state` once, or nothing for NOTHING. */
static bool __init told(unsigned long state)
{
	bool right = heard == state && times == (state != NOTHING);

	if (!right)
		pr_info("hosted_states: told %ld %u times, not %ld\n", (long)heard, times,
			(long)state);
	heard = NOTHING;
	times = 0;
	return right;
}

/*
 * The running process has the value `adj` from now on. The trace point that a write by Android goes by
 * leaves out who is still between vfork and a program of its own, as every kernel thread looks to be.
 */
static void __init write_adj(short adj)
{
	WRITE_ONCE(current->signal->oom_score_adj, adj);
	hosted_state_tell(current, current->mm);
}

/* `mm` runs a program whose file is called `name` from now on. */
static int __init runs(struct mm_struct *mm, const char *name)
{
	struct file *file = shmem_kernel_file_setup(name, 0, 0);
	int err;

	if (IS_ERR(file))
		return PTR_ERR(file);
	err = set_mm_exe_file(mm, file);
	fput(file);
	return err;
}

static const struct {
	short adj;
	unsigned long told;
} values[] __initconst = {
	{ -900, HOSTED_STATE_UNSEEN },	{ -1000, NOTHING },
	{ -1, NOTHING },		{ 0, HOSTED_STATE_FRONT },
	{ 1, HOSTED_STATE_NOTICED },	{ 200, NOTHING },
	{ 201, HOSTED_STATE_BACKGROUND },
	{ 899, NOTHING },		{ 900, HOSTED_STATE_CACHED },
	{ 999, NOTHING },		{ -900, HOSTED_STATE_UNSEEN },
	{ 0, HOSTED_STATE_FRONT },
};

static const struct {
	const char *program;
	unsigned long told;
} programs[] __initconst = {
	/* Those in front were so before, and nothing is told. */
	{ "sounds", NOTHING },		{ LONG_NAME, NOTHING },
	{ "last", NOTHING },		{ "sound", HOSTED_STATE_UNSEEN },
	{ "sounds2", HOSTED_STATE_UNSEEN },
	{ "org.example.har", HOSTED_STATE_UNSEEN },
	{ LONG_NAME "2", HOSTED_STATE_UNSEEN },
	{ "sounds,last", HOSTED_STATE_UNSEEN },
};

static const char *__init of_values(struct mm_struct *mm)
{
	unsigned int at;

	if (runs(mm, "server"))
		return "no file";
	for (at = 0; at < ARRAY_SIZE(values); at++) {
		write_adj(values[at].adj);
		if (!told(values[at].told))
			return "a value was told of as something else";
	}
	for (at = 0; at < ARRAY_SIZE(programs); at++) {
		if (runs(mm, programs[at].program))
			return "no file";
		write_adj(-900);
		if (!told(programs[at].told))
			return "a program of the sound was taken for another, or another for it";
		write_adj(0);
		if (!told(programs[at].told == NOTHING ? NOTHING : HOSTED_STATE_FRONT))
			return "a process that came in front was not told of";
	}
	return NULL;
}

/* A process that one in front waits for, and what it is after that. */
static const char *__init of_calls(struct mm_struct *mm)
{
	write_adj(500);
	if (!told(HOSTED_STATE_BACKGROUND))
		return "a process out of sight was not told of";
	hosted_state_awaited(mm);
	if (!told(HOSTED_STATE_FRONT))
		return "a process that is waited for is not in front";
	write_adj(-900);
	if (!told(NOTHING))
		return "a process that is waited for went behind";
	hosted_state_answered(mm);
	if (!told(HOSTED_STATE_UNSEEN))
		return "a process that answered stayed in front";
	return NULL;
}

/* A process begins as its maker, before it has a program of its own. */
static const char *__init of_a_child(struct mm_struct *mm, struct mm_struct *child)
{
	if (runs(mm, "sounds"))
		return "no file";
	write_adj(-900);
	told(heard);
	WRITE_ONCE(space, child->context.space);
	hosted_state_tell(current, child);
	if (!told(NOTHING))
		return "what the sound's program makes is not as its maker";
	if (runs(mm, "server"))
		return "no file";
	hosted_state_tell(current, child);
	if (!told(HOSTED_STATE_UNSEEN))
		return "what a system program makes is not as its maker";
	return NULL;
}

/* 0 in the place of a process is no process, and 1 is the running one. */
static const struct {
	const char *said;
	int of;
	int answer;
	unsigned long told;
} sayings[] __initconst = {
	{ "away", 1, 0, HOSTED_STATE_AWAY },	{ "away", 1, 0, NOTHING },
	/* It plays two sounds itself. */
	{ "heard", 1, 0, HOSTED_STATE_FRONT },	{ "heard", 1, 0, NOTHING },
	{ "quiet", 1, 0, NOTHING },		{ "quiet", 1, 0, HOSTED_STATE_AWAY },
	/* Nobody knows whose this one is, so it may be this one's. */
	{ "heard", 0, 0, HOSTED_STATE_FRONT },	{ "quiet", 0, 0, HOSTED_STATE_AWAY },
	{ "shown", 1, 0, HOSTED_STATE_FRONT },	{ "shown", 1, 0, NOTHING },
	/* A sound that was not there is over. */
	{ "quiet", 1, 0, NOTHING },		{ "heard", 1, 0, NOTHING },
	{ "away", 1, 0, NOTHING },		{ "quiet", 1, 0, HOSTED_STATE_AWAY },
	{ "gone", 1, -EINVAL, NOTHING },	{ "away", 0, -ESRCH, NOTHING },
};

/* What the program that shows the windows and the one that plays the sound say. */
static const char *__init of_windows(struct mm_struct *mm, struct mm_struct *child)
{
	struct hosted_said *said, *other;
	const char *wrong = NULL;
	char text[32];
	unsigned int at;

	if (!IS_ENABLED(CONFIG_HOSTED_SAID_STATES))
		return NULL;
	said = hosted_said_open();
	other = hosted_said_open();
	if (!said || !other) {
		wrong = "no memory";
		goto out;
	}
	WRITE_ONCE(space, mm->context.space);
	write_adj(0);
	told(heard);
	for (at = 0; at < ARRAY_SIZE(sayings) && !wrong; at++) {
		snprintf(text, sizeof(text), "%s %d", sayings[at].said,
			 sayings[at].of ? task_pid_vnr(current) : 0);
		if (hosted_said_say(said, text) != sayings[at].answer)
			wrong = "a word of a window or a sound had another answer";
		else if (!told(sayings[at].told))
			wrong = "a word of a window or a sound was told of as something else";
	}
	if (wrong)
		goto out;
	strscpy(text, "away", sizeof(text));
	if (hosted_said_say(said, text) != -EINVAL)
		wrong = "a word about no process was taken";
	/* What an app starts is not away with it, as a terminal's shell is not. */
	WRITE_ONCE(space, child->context.space);
	WRITE_ONCE(child->context.own, HOSTED_STATE_FRONT);
	WRITE_ONCE(child->context.state, HOSTED_STATE_FRONT);
	hosted_state_tell(current, child);
	if (!told(NOTHING))
		wrong = "what an app starts was put away with it";
	/* Two programs say it, and what one said goes with its open. */
	WRITE_ONCE(space, mm->context.space);
	snprintf(text, sizeof(text), "heard %d", task_pid_vnr(current));
	if (hosted_said_say(other, text) || !told(HOSTED_STATE_FRONT))
		wrong = "a sound that another program told of was not heard";
	hosted_said_close(other);
	other = NULL;
	if (!told(HOSTED_STATE_AWAY))
		wrong = "a sound went on after the end of who told of it";
	hosted_said_close(said);
	said = NULL;
	if (!told(HOSTED_STATE_FRONT))
		wrong = "an app stayed away after the end of who told of it";
out:
	if (other)
		hosted_said_close(other);
	if (said)
		hosted_said_close(said);
	return wrong;
}

static DECLARE_COMPLETION(done);

static int __init states_run(void *unused)
{
	struct mm_struct *mm = mm_alloc(), *child = mm_alloc();
	short before = current->signal->oom_score_adj;
	const char *wrong = "no memory";

	if (mm && child) {
		host = hosted_host;
		listens = *host;
		listens.space_state = hears;
		hosted_state_test_at_hand("sounds," LONG_NAME ",last");
		WRITE_ONCE(space, mm->context.space);
		smp_store_release(&hosted_host, &listens);
		kthread_use_mm(mm);
		wrong = of_values(mm) ?: of_calls(mm) ?: of_a_child(mm, child) ?:
			of_windows(mm, child);
		kthread_unuse_mm(mm);
		smp_store_release(&hosted_host, host);
		hosted_state_test_at_hand(NULL);
		current->signal->oom_score_adj = before;
	}
	if (child)
		mmput(child);
	if (mm)
		mmput(mm);
	pr_info("hosted_states: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "the host hears once what each process is to the user");
	complete(&done);
	return 0;
}

static int __init states_test(void)
{
	struct task_struct *task = kthread_run(states_run, NULL, "hosted_states");

	if (IS_ERR(task)) {
		pr_info("hosted_states: FAILED: no thread for it\n");
		return 0;
	}
	/* What it runs goes once the kernel has started. */
	wait_for_completion(&done);
	return 0;
}
late_initcall_sync(states_test);
