// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A task that runs a guest process: the host runs the process's code in its compartment, and
 * the task is here whenever that code needs the kernel.
 */

#include <linux/build_bug.h>
#include <linux/gfp.h>
#include <linux/mm.h>
#include <linux/nospec.h>
#include <linux/percpu.h>
#include <linux/printk.h>
#include <linux/ptrace.h>
#include <linux/ratelimit.h>
#include <linux/resume_user_mode.h>
#include <linux/sched.h>
#include <linux/sched/debug.h>
#include <linux/sched/signal.h>
#include <linux/sched/stat.h>
#include <linux/sched/task.h>
#include <linux/seccomp.h>
#include <linux/signal.h>
#include <linux/sizes.h>
#include <linux/smp.h>
#include <linux/stddef.h>
#include <linux/uaccess.h>
#include <trace/events/sched.h>

#include <asm/answers.h>
#include <asm/carries.h>
#include <asm/ending.h>
#include <asm/door.h>
#include <asm/host.h>
#include <asm/host_pages.h>
#include <asm/hw_breakpoint.h>
#include <asm/inside.h>
#include <asm/mmu_context.h>
#include <asm/own.h>
#include <asm/pass.h>
#include <asm/processor.h>
#include <asm/program.h>
#include <asm/queue.h>
#include <asm/refused.h>
#include <asm/spent.h>
#include <asm/syscall.h>
#include <asm/touched.h>
#include <asm/unistd.h>

#include "../../../kernel/futex/futex.h"
#include "../net/link.h"

void hosted_regs_whole(struct task_struct *task)
{
	struct thread_struct *thread = &task->thread;

	BUILD_BUG_ON(sizeof(struct thread_struct) - offsetof(struct thread_struct, regs) <
		     HOSTED_REGISTERS * sizeof(unsigned long));

	unsigned long result = regs_return_value(&thread->regs);
	unsigned long told;

	if (thread->whole || !thread->guest)
		return;
	/* In the compartment the processor itself has the rest, and hands it over as the call leaves. */
	if (task == current)
		hosted_go_outside();
	else
		hosted_carried_home(task);
	if (thread->whole)
		return;
	/*
	 * No processor runs the thread: the task is the current one, or stopped for whoever traces
	 * it. So only another question about it can hold it, for as long as that takes.
	 */
	while ((told = hosted_host->guest_registers(thread->guest, (unsigned long *)&thread->regs)) ==
	       HOSTED_REGISTERS_HELD)
		cpu_relax();
	/* A thread that is gone has no registers to give: the next run ends the task. */
	if (told == HOSTED_REGISTERS_ALL)
		thread->whole = true;
	else
		pr_err_ratelimited("hosted: %s[%d] gave no registers (%lu)\n", task->comm,
				   task_pid_nr(task), told);
	/*
	 * The thread still holds the call's number or argument where the result goes; what the
	 * kernel has there is the result so far.
	 */
	if (thread->in_syscall)
		syscall_set_return_value(task, &thread->regs, 0, result);
}

void hosted_regs_general(void)
{
	if (!hosted_is_inside())
		hosted_regs_whole(current);
}

void hosted_regs_change(struct task_struct *task)
{
	hosted_regs_whole(task);
	task->thread.changed = true;
}

/*
 * The thread runs on with exactly the registers the kernel has then, so every one is taken from the
 * host first: those the run did not hand over would go back as they were before it.
 */
void hosted_call_again(bool restart_block)
{
	/* In the compartment the general ones all came with the call, and go back with its end. */
	if (!hosted_is_inside())
		hosted_regs_change(current);
	hosted_syscall_again(&current->thread.regs, restart_block);
}

/*
 * A signal for the thread's touch of `address` that no handler takes ends the process, and nothing
 * else may be left to say what the thread was at. A handler that wrote its report has the thread
 * touch the address again, without a handler.
 */
static void say_unhandled(struct pt_regs *regs, int signal, unsigned long address)
{
	static DEFINE_RATELIMIT_STATE(often, DEFAULT_RATELIMIT_INTERVAL, DEFAULT_RATELIMIT_BURST);

	if (current->sighand->action[signal - 1].sa.sa_handler != SIG_DFL &&
	    !sigismember(&current->blocked, signal))
		return;
	if (!__ratelimit(&often))
		return;
	pr_info("hosted: %s[%d] of %d touched %lx%s, and no handler takes signal %d\n",
		current->comm, task_pid_nr(current), task_tgid_nr(current), address,
		current->ptrace ? " while it is traced" : "", signal);
	show_regs(regs);
}

/*
 * Said whether or not a handler takes the signal: what a handler finds may be gone when it has the
 * thread do the same again, and then this is all there is of it.
 */
void hosted_say_exception(struct pt_regs *regs, int signal, unsigned long exception,
			  unsigned long about)
{
	static DEFINE_RATELIMIT_STATE(often, DEFAULT_RATELIMIT_INTERVAL, DEFAULT_RATELIMIT_BURST);
	u8 code[16];

	if (!__ratelimit(&often))
		return;
	pr_info("hosted: %s[%d] of %d gets signal %d for the processor's exception %lx about %lx%s\n",
		current->comm, task_pid_nr(current), task_tgid_nr(current), signal, exception,
		about, current->ptrace ? " while it is traced" : "");
	show_regs(regs);
	if (!copy_from_user(code, (void __user *)instruction_pointer(regs), sizeof(code)))
		pr_info("hosted: the code it was at is %16ph\n", code);
}

static long carry_out(long number, const unsigned long *arguments)
{
	if (number == __NR_membarrier && hosted_host->passes)
		return hosted_pass_barrier(arguments);
	switch (number) {
	case __NR_mmap:
	case __NR_madvise:
	case __NR_mlock:
	case __NR_mlock2:
	case __NR_ioctl:
		return hosted_call_for_range(number, arguments);
	}
	return hosted_syscalls[number](arguments[0], arguments[1], arguments[2], arguments[3],
				       arguments[4], arguments[5]);
}

void hosted_guest_syscall(struct pt_regs *regs)
{
	bool traced = test_thread_flag(TIF_SYSCALL_TRACE);
	bool step = test_thread_flag(TIF_SINGLESTEP);
	unsigned long arguments[6];
	long number, result;

	current->thread.in_syscall = true;
	hosted_syscall_enter(regs);
	/*
	 * A call that is made in the compartment came with every general register, and those that need more
	 * than these left it before this (begins_outside() in door.c).
	 */
	if (traced || step ||
	    (!hosted_is_inside() && hosted_syscall_needs_registers(syscall_get_nr(current, regs))))
		hosted_regs_whole(current);
	if (traced && ptrace_report_syscall_entry(regs))
		return;
	/*
	 * After the debugger, as on x86-64 and ARM64: the filter judges the call that is made. What
	 * it says instead of a call it refuses is the result. It may ask another process, which may
	 * change the call.
	 */
	if (secure_computing())
		goto done;
	number = syscall_get_nr(current, regs);
	current_thread_info()->told = NULL;
	if (number >= 0 && number < hosted_syscall_count) {
		number = array_index_nospec(number, hosted_syscall_count);
		syscall_get_arguments(current, regs, arguments);
		hosted_say_logged(number, arguments);
		hosted_pass_before(regs, number);
		if (!hosted_pass_here(regs, number, arguments, &result))
			result = carry_out(number, arguments);
		syscall_set_return_value(current, regs, 0, result);
		hosted_pass_after(regs, number);
	} else if (number != -1) {
		/* A call the processor's Linux does not have. -1 is one a debugger took away. */
		syscall_set_return_value(current, regs, -ENOSYS, 0);
	}
done:
	/* The call was the one instruction of a step: that ends here, before the next one. */
	if (traced || step)
		ptrace_report_syscall_exit(regs, step);
}

static void guest_signals(struct pt_regs *regs)
{
	struct thread_struct *thread = &current->thread;
	struct ksignal signal;
	bool handled;

	/*
	 * A frame has the general registers, which are all here in the compartment too, and the extended ones,
	 * which hosted_signal_frame() takes itself. Whoever wants more takes it, and leaves for that.
	 */
	hosted_regs_general();
	handled = get_signal(&signal);
	/* A debugger that gave the thread other registers says so here: no call is made again. */
	if (syscall_get_nr(current, regs) == -1)
		thread->in_syscall = false;
	if (handled) {
		bool step = test_thread_flag(TIF_SINGLESTEP);

		/* A handler runs: the call it broke off fails, or is made again after it. */
		if (thread->in_syscall) {
			switch (syscall_get_return_value(current, regs)) {
			case -ERESTART_RESTARTBLOCK:
			case -ERESTARTNOHAND:
				syscall_set_return_value(current, regs, -EINTR, 0);
				break;
			case -ERESTARTSYS:
				if (!(signal.ka.sa.sa_flags & SA_RESTART)) {
					syscall_set_return_value(current, regs, -EINTR, 0);
					break;
				}
				fallthrough;
			case -ERESTARTNOINTR:
				hosted_call_again(false);
				break;
			}
			thread->in_syscall = false;
		}
		/* The handler's frame has the program's own flags, and a step ends at its entry. */
		if (step)
			user_disable_single_step(current);
		signal_setup_done(hosted_signal_frame(&signal, regs), &signal, step);
		/* A thread that is still inside goes on with what is in `regs`. One that left has this set. */
		if (!hosted_is_inside())
			thread->changed = true;
		return;
	}
	/* No handler runs: a call that a signal broke off is made again. */
	if (thread->in_syscall) {
		switch (syscall_get_return_value(current, regs)) {
		case -ERESTARTNOHAND:
		case -ERESTARTSYS:
		case -ERESTARTNOINTR:
			hosted_call_again(false);
			break;
		case -ERESTART_RESTARTBLOCK:
			hosted_call_again(true);
			break;
		}
		thread->in_syscall = false;
	}
	restore_saved_sigmask();
}

/*
 * Whether every signal that waits for the task is for a handler of its program. The others end the program,
 * stop it or are for whoever traces it, which is the kernel's process's to do.
 */
static bool all_handled(void)
{
	struct task_struct *task = current;
	struct signal_struct *shared = task->signal;
	unsigned long waits, number;
	bool all;

	BUILD_BUG_ON(_NSIG_WORDS != 1);
	spin_lock_irq(&task->sighand->siglock);
	waits = (task->pending.signal.sig[0] | shared->shared_pending.signal.sig[0]) &
		~task->blocked.sig[0];
	/* The first program is kept from signals that it has no handler for, and only from those. */
	all = waits && !(shared->flags & ~SIGNAL_UNKILLABLE) && !shared->group_exec_task && !task->jobctl;
	for_each_set_bit(number, &waits, _NSIG) {
		__sighandler_t handler = task->sighand->action[number].sa.sa_handler;

		all = all && handler != SIG_DFL && handler != SIG_IGN;
	}
	spin_unlock_irq(&task->sighand->siglock);
	return all;
}

bool hosted_signals_inside(void)
{
	const struct hosted_door *door = &current->thread.door;

	/*
	 * A call that changed the program's memory ends first: the frame is written to that memory, and the
	 * program's process may still have it as it was. So with what another thread changed.
	 */
	if (!hosted_is_inside() || current->ptrace || door->owes || door->changes_only || door->takes_to ||
	    hosted_queue_waits(current->mm) || !all_handled())
		return false;
	guest_signals(&current->thread.regs);
	return true;
}

void hosted_guest_memory(struct pt_regs *regs, unsigned long touched, unsigned long detail)
{
	void __user *address = (void __user *)touched;
	struct thread_struct *thread = &current->thread;
	unsigned int access = detail & ~HOSTED_ACCESS_REFUSED;
	int error = -EFAULT;

	/* The page may be mapped already, and the fault below then has the host attach it again. */
	if (detail & HOSTED_ACCESS_REFUSED) {
		struct hosted_refusal refusal = {};

		while (hosted_room(SZ_64K) != HOSTED_ROOM_THERE)
			if (!hosted_refusal_step(GFP_HIGHUSER_MOVABLE, 0, &refusal))
				return;
	}
	/* Outside the addresses a process has, there is nothing the kernel could bring. */
	if (touched >= hosted_user_start && touched < hosted_user_end)
		error = hosted_user_fault(touched, access, true);
	if (!error)
		return;
	/*
	 * What a handler reads of the fault: a page fault of user code, and how it touched. A touch
	 * that found its page is none, for the handler of a later signal and for the probes, which
	 * tell by this whether an instruction they moved had an exception of its own.
	 */
	hosted_note_memory_fault(thread, touched, access, error == -EACCES);
	switch (error) {
	case -ENOMEM:
		pagefault_out_of_memory();
		return;
	case -EACCES:
		hosted_regs_whole(current);
		say_unhandled(regs, SIGSEGV, touched);
		force_sig_fault(SIGSEGV, SEGV_ACCERR, address);
		return;
	case -EIO:
		hosted_regs_whole(current);
		say_unhandled(regs, SIGBUS, touched);
		force_sig_fault(SIGBUS, BUS_ADRERR, address);
		return;
	default:
		hosted_regs_whole(current);
		say_unhandled(regs, SIGSEGV, touched);
		force_sig_fault(SIGSEGV, SEGV_MAPERR, address);
	}
}

/* Whether a wake found one of the `count` futexes at `queued`: it left the queue then. */
static bool futex_woken(struct futex_vector *queued, unsigned int count)
{
	for (; count; count--, queued++)
		if (!READ_ONCE(queued->q.lock_ptr))
			return true;
	return false;
}

/*
 * Whether the SIGKILL that waits for the current task ends its group. One that does not is taken off, and
 * `kept` says so.
 */
static bool group_is_over(bool *kept)
{
	bool over;

	spin_lock_irq(&current->sighand->siglock);
	over = hosted_group_is_over();
	if (!over) {
		sigdelset(&current->pending.signal, SIGKILL);
		*kept = true;
	}
	spin_unlock_irq(&current->sighand->siglock);
	return over;
}

/*
 * The host let the thread go (HOSTED_LEFT_AWAY): the task waits, holding no processor, until
 * the thread asks for something, and the loop runs it again then. When the kernel wants the
 * thread first (a signal, or work for its way back to its code), the host takes it back, and it
 * asks; the task waits for that without heeding signals, which it has seen already. `wanted` is
 * the work it takes the thread back for, and `queued` the `count` futexes a wake of which it takes
 * the thread back for too.
 *
 * A thread may not heed that it is wanted. A kill is heeded all the same: the task waits for the host to
 * stop the process then (kernel/ending.c), and returns with hosted_group_is_over(). The SIGKILL that
 * the group's own exec or dump sends its threads is none: the thread is waited for, since the new program
 * has the old one's memory gone and the dump has its registers. It is taken off meanwhile, so that one
 * from outside is told from it.
 */
static void guest_away(struct thread_struct *thread, unsigned long wanted,
		       struct futex_vector *queued, unsigned int count)
{
	bool taken = false, over = false, kept = false;
	unsigned long ran[2];

	hosted_going_away();
	for (;;) {
		unsigned long waited;

		if (over)
			set_current_state(TASK_IDLE);
		else
			set_current_state(taken ? TASK_KILLABLE | TASK_NOLOAD : TASK_INTERRUPTIBLE);
		/* The host holds the task while it keeps it, for the interrupt that wakes it. */
		get_task_struct(current);
		waited = hosted_host->guest_wait(thread->guest, (unsigned long)current);
		if (waited != HOSTED_WAIT_KEPT)
			put_task_struct(current);
		if (waited == HOSTED_WAIT_ASKED)
			break;
		if (!over && __fatal_signal_pending(current)) {
			__set_current_state(TASK_RUNNING);
			over = group_is_over(&kept);
			/* Somebody else lives in the process: it goes on, and only the thread is to end. */
			if (over && !hosted_group_ends())
				hosted_host->guest_take(thread->guest);
			continue;
		}
		if (!over && !taken && ((read_thread_flags() & wanted) || futex_woken(queued, count))) {
			__set_current_state(TASK_RUNNING);
			hosted_host->guest_take(thread->guest);
			taken = true;
			continue;
		}
		schedule();
	}
	__set_current_state(TASK_RUNNING);
	hosted_host->guest_ran(thread->guest, ran);
	hosted_ran_away(ran[0], ran[1]);
	if (kept) {
		spin_lock_irq(&current->sighand->siglock);
		sigaddset(&current->pending.signal, SIGKILL);
		set_thread_flag(TIF_SIGPENDING);
		spin_unlock_irq(&current->sighand->siglock);
	}
}

/* Whether the wait for the thread ended because the task's group did: the thread is asked nothing more. */
static bool ended_away(void)
{
	bool over = false;

	if (fatal_signal_pending(current)) {
		spin_lock_irq(&current->sighand->siglock);
		over = hosted_group_is_over();
		spin_unlock_irq(&current->sighand->siglock);
	}
	return over;
}

/*
 * The host let the thread go to do something for the kernel, which holds no processor meanwhile.
 * False when the task is killed before the thread says that it did: its process may never say so.
 */
static bool guest_says(struct thread_struct *thread)
{
	unsigned long ran[2], waited;
	bool said = true;

	hosted_going_away();
	for (;;) {
		set_current_state(TASK_KILLABLE | TASK_FREEZABLE);
		/* As in guest_away(). */
		get_task_struct(current);
		waited = hosted_host->guest_wait(thread->guest, (unsigned long)current);
		if (waited != HOSTED_WAIT_KEPT)
			put_task_struct(current);
		if (waited == HOSTED_WAIT_ASKED)
			break;
		if (fatal_signal_pending(current)) {
			/* Otherwise the interrupt has the hold already. */
			if (hosted_host->guest_unwait(thread->guest, (unsigned long)current))
				put_task_struct(current);
			said = false;
			break;
		}
		schedule();
	}
	__set_current_state(TASK_RUNNING);
	hosted_host->guest_ran(thread->guest, ran);
	hosted_ran_away(ran[0], ran[1]);
	return said;
}

int hosted_socket_get(struct sock *sk, long wanted)
{
	struct thread_struct *thread = &current->thread;
	long got;

	if (sk)
		release_sock(sk);
	do {
		got = hosted_host->socket_get(thread->guest, -wanted - HOSTED_SOCKET_WANTED);
		if (got > 0 && !guest_says(thread))
			got = -EINTR;
	} while (got > 0);
	if (sk)
		lock_sock(sk);
	return got;
}

#define AWAY_SIGNALS	(_TIF_SIGPENDING | _TIF_NOTIFY_SIGNAL)
#define AWAY_ALL	(AWAY_SIGNALS | _TIF_NOTIFY_RESUME | _TIF_UPROBE)

void hosted_guest_away(void)
{
	guest_away(&current->thread, AWAY_ALL, NULL, 0);
}

void hosted_guest_away_interruptible(void)
{
	guest_away(&current->thread, AWAY_SIGNALS, NULL, 0);
}

void hosted_guest_away_queued(struct futex_vector *queued, unsigned int count)
{
	guest_away(&current->thread, AWAY_SIGNALS, queued, count);
}

bool hosted_space_wait(unsigned long until)
{
	unsigned long space = current->mm->context.space;
	unsigned long waited;

	for (;;) {
		set_current_state(TASK_KILLABLE | TASK_NOLOAD);
		/* The host holds the task while it keeps it, for the interrupt that wakes it. */
		get_task_struct(current);
		waited = hosted_host->space_wait(space, until, (unsigned long)current);
		if (waited != HOSTED_WAIT_KEPT)
			put_task_struct(current);
		if (waited == HOSTED_WAIT_ASKED)
			break;
		if (fatal_signal_pending(current)) {
			if (hosted_host->space_wait_over((unsigned long)current))
				put_task_struct(current);
			break;
		}
		schedule();
	}
	__set_current_state(TASK_RUNNING);
	return waited == HOSTED_WAIT_ASKED;
}

void hosted_guest_interrupt(void)
{
	unsigned long tasks[16];
	unsigned long count, at;

	do {
		count = hosted_host->guests_woken(tasks, ARRAY_SIZE(tasks));
		for (at = 0; at < count && at < ARRAY_SIZE(tasks); at++) {
			struct task_struct *task = (struct task_struct *)tasks[at];

			wake_up_process(task);
			/* The task still holds itself: this is never the last hold. */
			put_task_struct(task);
		}
	} while (count == ARRAY_SIZE(tasks));
	if (hosted_host->passes)
		hosted_limits_rung();
}

/* Give the host's new thread the extended state its maker left for it. */
static bool take_extended(struct thread_struct *thread)
{
	bool taken;

	if (!thread->extended)
		return true;
	taken = hosted_host->guest_set_extended(thread->guest, __pa(thread->extended),
						thread->extended_length);
	free_pages(thread->extended, HOSTED_EXTENDED_ORDER);
	thread->extended = 0;
	return taken;
}

/*
 * Waits until the host thread made for the task is there. Nothing of the task's is told before, and
 * the task alone waits for it: it is no processor's meanwhile. Whether the thread is there.
 */
static bool thread_begins(struct thread_struct *thread)
{
	struct hosted_left left;

	for (;;) {
		local_irq_disable();
		hosted_host->guest_run(thread->guest, (unsigned long *)&thread->regs, 0, &left);
		local_irq_enable();
		if (left.reason != HOSTED_LEFT_AWAY)
			return left.reason == HOSTED_LEFT_INTERRUPT;
		guest_away(thread, AWAY_ALL, NULL, 0);
		if (ended_away())
			return false;
	}
}

/* Says why a thread that the host made cannot run, but for one whose task is to end anyway. */
static bool not_opened(const char *why)
{
	if (!fatal_signal_pending(current))
		pr_err("hosted: %s[%d]: %s\n", current->comm, task_pid_nr(current), why);
	return false;
}

/*
 * Has the host run a thread for the task. A process it cannot start for want of memory is started
 * once the kernel made room; one it cannot start with memory there is not.
 */
static bool open_thread(struct thread_struct *thread)
{
	/* What a host process takes until it runs, about. */
	const unsigned long length = SZ_4M;
	struct hosted_refusal refusal = {};
	bool again = false, begins;

	/* A process whose threads do not go gets no more of them, and only the task of a new one waits. */
	if (!hosted_space_wait(HOSTED_SPACE_LEFT))
		return false;
	for (;;) {
		/* Also after a refusal: the host may want to be asked for the program again. */
		hosted_program_tell(current->mm);
		thread->guest = hosted_host->guest_open(current->mm->context.space);
		if (thread->guest) {
			thread->guest_mm = current->mm;
			hosted_space_need(thread->guest_mm);
			hosted_door_open();
			if (!hosted_host_thread_pages(&begins))
				return not_opened("there are no addresses for its pages");
			if (begins && !thread_begins(thread))
				return not_opened("it did not begin");
			return take_extended(thread) || not_opened("it has not taken its registers");
		}
		while (hosted_room(length) != HOSTED_ROOM_THERE) {
			again = false;
			if (!hosted_refusal_step(GFP_KERNEL, 0, &refusal) ||
			    fatal_signal_pending(current))
				return false;
		}
		/* There was memory for it. Somebody else may have had it, but not twice. */
		if (again)
			return false;
		again = true;
	}
}

/*
 * A processor that stays near a guest thread (HOSTED_RUN_NEAR) does nothing for it while its code
 * runs. A task that is woken to run there would wait all the same, until the thread asks for
 * something or the scheduler finds at a tick that the thread's task had its share. So a wake has the
 * processor let the thread go, whose code runs on without it. The processor says first that it is
 * near and then looks for a wake, and who wakes does it the other way round: one of the two sees the
 * other.
 */
struct nearness {
	/* The processor is near a thread, or about to be. */
	bool near;
	/* A task was woken here since the processor was last asked for it. */
	bool woken;
};
static DEFINE_PER_CPU(struct nearness, nearness);

/* Called with the lock of the runqueue the task was put on, which it stays on until then. */
static void woken_here(void *unused, struct task_struct *task)
{
	int cpu = task_cpu(task);
	struct nearness *there = per_cpu_ptr(&nearness, cpu);

	WRITE_ONCE(there->woken, true);
	smp_mb();
	if (READ_ONCE(there->near))
		arch_smp_send_reschedule(cpu);
}

static int __init watch_wakes(void)
{
	int error;

	/* Elsewhere a thread's code runs on the kernel's processor itself, as on any computer. */
	if (!hosted_host->passes)
		return 0;
	error = register_trace_sched_wakeup(woken_here, NULL);
	return error ?: register_trace_sched_wakeup_new(woken_here, NULL);
}
core_initcall(watch_wakes);

/*
 * Whether the processor may be near the current thread: not when a task was woken here meanwhile and
 * still waits. Interrupts are off from here until not_near().
 */
static bool may_be_near(void)
{
	struct nearness *here = this_cpu_ptr(&nearness);

	WRITE_ONCE(here->near, true);
	smp_mb();
	/* What is woken after this finds that the processor is near. */
	return !xchg(&here->woken, false) || single_task_running();
}

static void not_near(void)
{
	__this_cpu_write(nearness.near, false);
}

void hosted_guest(void)
{
	struct thread_struct *thread = &current->thread;
	struct pt_regs *regs = &thread->regs;
	struct hosted_spent_began began;
	struct hosted_left left;
	bool asked = false, runs_on = false, over;
	unsigned long answered = 0;

	for (;;) {
		unsigned long how = 0, work;

		/*
		 * The host's thread exists before anything is asked of it: a signal that waits
		 * for a new thread needs the thread's extended state for its frame.
		 */
		/*
		 * Interrupts are off from the look at what waits to the run: one that arrives
		 * in between is kept, and the host returns from the run at once for it.
		 */
		if (!thread->guest) {
			if (!open_thread(thread)) {
				if (!fatal_signal_pending(current))
					pr_err("hosted: the host cannot run a thread of this process\n");
				do_group_exit(SIGKILL);
			}
			hosted_devices_inherit();
		}
		/*
		 * A thread that was let go and asked waits for its request to be taken, which the
		 * run does before anything else is asked of the thread.
		 */
		if (asked) {
			asked = false;
			local_irq_disable();
			goto run;
		}
		/*
		 * The thread ran on while an interrupt was handled. The processor goes back to it, unless
		 * something else wants the one or the other (a task that was woken, too), or the thread
		 * computes: it ran on for a whole tick, and needs no processor of the kernel's for that.
		 */
		if (runs_on) {
			runs_on = false;
			local_irq_disable();
			if (!(read_thread_flags() & (_TIF_NEED_RESCHED | AWAY_ALL)) &&
			    jiffies - answered < 2 && may_be_near()) {
				how = HOSTED_RUN_NEAR;
			} else if (!hosted_quota_enter()) {
				not_near();
				local_irq_enable();
				hosted_quota_prepare();
				runs_on = true;
				continue;
			}
			goto run;
		}
		hosted_limits_prepare();
		hosted_pass_enter();
		if (test_thread_flag(TIF_SINGLESTEP))
			hosted_step_prepare(regs);
		hosted_keys_prepare(current);
		hosted_tagged_prepare(current);
		local_irq_disable();
		/* The breakpoints of the processor, when the host thread has others. */
		if (hosted_debug_owed(current)) {
			local_irq_enable();
			hosted_debug_give(current);
			continue;
		}
		work = read_thread_flags();
		if (work & _TIF_NEED_RESCHED) {
			local_irq_enable();
			schedule();
			continue;
		}
		/* Before signals: one that came meanwhile is for the thread after the instruction. */
		if (work & _TIF_UPROBE) {
			local_irq_enable();
			hosted_regs_change(current);
			uprobe_notify_resume(regs);
			continue;
		}
		if (work & (_TIF_SIGPENDING | _TIF_NOTIFY_SIGNAL)) {
			local_irq_enable();
			guest_signals(regs);
			continue;
		}
		if (work & _TIF_NOTIFY_RESUME) {
			local_irq_enable();
			if (IS_ENABLED(CONFIG_RSEQ))
				hosted_regs_whole(current);
			resume_user_mode_work(regs);
			continue;
		}
		if (hosted_limits_enter()) {
			local_irq_enable();
			continue;
		}
		/*
		 * The processor stays near the thread, whose next request then finds it: a task that slept
		 * for each would wait to be woken and run again every time. What a thread with a limit runs
		 * is counted only while it is away.
		 */
		if (hosted_host->passes) {
			if (!hosted_limited() && may_be_near()) {
				how = HOSTED_RUN_NEAR;
			} else if (!hosted_quota_enter()) {
				not_near();
				local_irq_enable();
				hosted_quota_prepare();
				continue;
			}
			WRITE_ONCE(thread->away, HOSTED_AWAY);
		}
		answered = jiffies;
run:
		if (thread->changed)
			how |= HOSTED_RUN_SET;
		/* The thread would run on with registers of an earlier time. */
		if (unlikely(thread->changed && !thread->whole))
			pr_err_ratelimited("hosted: %s[%d] is given registers that are not whole\n",
					   current->comm, task_pid_nr(current));
		thread->in_syscall = false;
		/* The kernel's code in the compartment may begin a call before this returns. */
		if (hosted_host->inside) {
			thread->whole = false;
			thread->changed = false;
			hosted_test_lends(current);
		}
		hosted_host->guest_run(thread->guest, (unsigned long *)regs, how, &left);
		hosted_test_lends(NULL);
		/*
		 * The task sleeps if its thread carried the processor, and nothing here is to be done for it before it
		 * is woken: the call goes on at once.
		 */
		over = left.reason == HOSTED_LEFT_INSIDE && hosted_went_outside(left.detail);
		not_near();
		hosted_spent_stopped();
		hosted_pages_behind();
		if (left.reason == HOSTED_LEFT_INSIDE) {
			/* The call went on to its end, and what it leaves to do is the loop's. */
			local_irq_enable();
			if (!over)
				do_group_exit(SIGKILL);
			hosted_touched_visit();
			if (unlikely(READ_ONCE(thread->home_left)))
				hosted_look_home();
			continue;
		}
		thread->whole = false;
		thread->changed = false;
		/* What waits is handled as interrupts come on again: it finds the process's code. */
		runs_on = left.reason == HOSTED_LEFT_RUNS_ON;
		thread->broken_off = left.reason == HOSTED_LEFT_INTERRUPT || runs_on;
		local_irq_enable();
		thread->broken_off = false;
		if (runs_on)
			continue;
		if (left.reason != HOSTED_LEFT_INTERRUPT && left.reason != HOSTED_LEFT_AWAY)
			hosted_touched_visit();
		/* It did not go away after all. */
		if (left.reason != HOSTED_LEFT_AWAY && thread->away)
			hosted_limits_back();
		/*
		 * The program ran, if only to be broken off: pages it lent may be back now. One that
		 * the host let go only begins to run, and the look is work the task would take it back
		 * for at once: it comes when the thread asks for something.
		 */
		if (left.reason != HOSTED_LEFT_AWAY && unlikely(READ_ONCE(thread->home_left)))
			hosted_look_home();

		/* No system call: what reads the registers finds that in the call's number. */
		if (left.reason != HOSTED_LEFT_SYSCALL)
			hosted_no_syscall(regs);
		switch (left.reason) {
		case HOSTED_LEFT_SYSCALL:
			hosted_spent_begins(&began, syscall_get_nr(current, regs));
			hosted_inputs_begin(regs);
			hosted_guest_syscall(regs);
			thread->inputs = false;
			hosted_spent_ends(&began);
			break;
		case HOSTED_LEFT_MEMORY:
			hosted_spent_begins(&began, HOSTED_SPENT_MEMORY);
			hosted_guest_memory(regs, left.address, left.detail);
			hosted_spent_ends(&began);
			break;
		case HOSTED_LEFT_FAULT:
			hosted_spent_begins(&began, HOSTED_SPENT_REST);
			hosted_regs_whole(current);
			hosted_guest_fault(regs, &left);
			hosted_spent_ends(&began);
			break;
		case HOSTED_LEFT_INTERRUPT:
			break;
		case HOSTED_LEFT_AWAY:
			guest_away(thread, AWAY_ALL, NULL, 0);
			hosted_limits_back();
			/* The signal ends the task, whatever its thread does. */
			if (ended_away())
				guest_signals(regs);
			asked = true;
			break;
		case HOSTED_LEFT_BROKEN:
			/* As if the thread had made the call here and a signal broke it off. */
			hosted_syscall_broken(regs, left.address, left.detail);
			thread->in_syscall = true;
			if (left.until)
				hosted_pass_wait_broken(regs, left.until);
			if (!signal_pending(current)) {
				/*
				 * Nothing for the thread: the host's kernel makes the call again.
				 * The host writes neither the call's number nor its first
				 * argument, which hosted_syscall_broken() kept, and the result
				 * stays. A wait that goes on to its end does so by way of
				 * restart_syscall.
				 */
				hosted_call_again(left.until != 0);
				thread->in_syscall = false;
			}
			break;
		default:
			hosted_say_gone(current, current->mm->context.space);
			do_group_exit(SIGKILL);
		}
	}
}
