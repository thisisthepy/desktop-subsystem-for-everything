// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Breakpoints and watchpoints of a guest process's code on ARM64, for perf's events and for
 * debuggers.
 *
 * The processor that runs the code is the host's: the thread's compartment has ARM64's debug
 * registers, as many as the processor has (ID_AA64DFR0_EL1, kernel/cpu_arm64.c), which the host
 * sets for the thread (guest_debug). The kernel keeps what each of its processors has installed,
 * as ARM64's Linux keeps its processors' registers: perf installs the events of the task that
 * runs, and those of the processor. Before a thread's code runs, the host is told when that is
 * not what the thread's host thread has, which is nearly never: a thread with no breakpoint on
 * its processor and none in its host thread looks at two flags.
 *
 * ARM64 stops the code before the instruction a breakpoint is on runs, and before the access a
 * watchpoint watches is made. A breakpoint or watchpoint of perf's is told to its event, and the
 * code then runs that one instruction with none of them on, by a single step, as ARM64's Linux
 * does. A debugger's becomes the debugger's SIGTRAP with the code stopped before it, and the
 * debugger takes it away to go on.
 */

#include <linux/bitops.h>
#include <linux/errno.h>
#include <linux/hw_breakpoint.h>
#include <linux/kdebug.h>
#include <linux/percpu.h>
#include <linux/perf_event.h>
#include <linux/printk.h>
#include <linux/ptrace.h>
#include <linux/sched.h>
#include <linux/string.h>

#include <asm/host.h>
#include <asm/hw_breakpoint.h>
#include <asm/processor.h>

/* The syndrome's exception classes of a debug exception at EL0. */
#define ESR_CLASS(esr)		(((esr) >> 26) & 0x3f)
#define ESR_BREAKPOINT		0x30
#define ESR_STEP		0x32
#define ESR_WATCHPOINT		0x34

/* The single step's bit of PSTATE. */
#define PSTATE_SS		(1UL << 21)

/* A breakpoint is on an instruction, of four bytes. A watchpoint watches bytes of eight. */
#define INSTRUCTION		4
#define WATCHED			8

/*
 * What a processor has installed: each breakpoint's and watchpoint's event, and the words the
 * host gives a thread: a value and a control register for each breakpoint, then for each
 * watchpoint.
 */
struct installed {
	struct perf_event *breakpoints[HOSTED_BREAKPOINTS_MOST];
	struct perf_event *watchpoints[HOSTED_WATCHPOINTS_MOST];
	unsigned long words[HOSTED_DEBUG_WORDS];
	unsigned int count;
};

#define WATCH_WORDS	(2 * HOSTED_BREAKPOINTS_MOST)

static DEFINE_PER_CPU(struct installed, installed);

/* The slots of the kind of `bp`, their number, and where their words start. */
static struct perf_event **slots_of(struct installed *here, const struct arch_hw_breakpoint *info,
				    int *count, unsigned long **words)
{
	if (info->watch) {
		*count = hw_breakpoint_slots(TYPE_DATA);
		*words = here->words + WATCH_WORDS;
		return here->watchpoints;
	}
	*count = hw_breakpoint_slots(TYPE_INST);
	*words = here->words;
	return here->breakpoints;
}

int arch_install_hw_breakpoint(struct perf_event *bp)
{
	struct arch_hw_breakpoint *info = counter_arch_bp(bp);
	struct installed *here = this_cpu_ptr(&installed);
	unsigned long *words;
	int count, slot;
	struct perf_event **slots = slots_of(here, info, &count, &words);

	for (slot = 0; slot < count; slot++) {
		if (!slots[slot]) {
			slots[slot] = bp;
			words[2 * slot] = info->address;
			words[2 * slot + 1] = info->control;
			here->count++;
			return 0;
		}
	}
	/* The generic code counts the slots, and has no more events installed than there are. */
	WARN_ONCE(1, "hosted: no breakpoint is free\n");
	return -EBUSY;
}

void arch_uninstall_hw_breakpoint(struct perf_event *bp)
{
	struct installed *here = this_cpu_ptr(&installed);
	unsigned long *words;
	int count, slot;
	struct perf_event **slots = slots_of(here, counter_arch_bp(bp), &count, &words);

	for (slot = 0; slot < count; slot++) {
		if (slots[slot] == bp) {
			slots[slot] = NULL;
			words[2 * slot] = 0;
			words[2 * slot + 1] = 0;
			here->count--;
			return;
		}
	}
}

/*
 * What the thread's host thread is to have: what its processor has installed, or none while it
 * runs the one instruction past a breakpoint or watchpoint of perf's.
 */
static bool wanted_any(struct task_struct *task)
{
	return this_cpu_ptr(&installed)->count && !task->thread.debug_skip;
}

/* What the thread's host thread has from now on. */
static void given(struct thread_struct *thread, const unsigned long *words, bool any)
{
	if (thread->debugged)
		memcpy(thread->debugged->given, words, sizeof(thread->debugged->given));
	thread->debug_any = any;
}

bool hosted_debug_owed(struct task_struct *task)
{
	const struct thread_struct *thread = &task->thread;

	if (!wanted_any(task))
		return thread->debug_any;
	return !thread->debug_any ||
	       memcmp(this_cpu_ptr(&installed)->words, thread->debugged->given,
		      sizeof(thread->debugged->given)) != 0;
}

/*
 * Called with preemption on: the host waits for the thread. The processor may change meanwhile,
 * which the look before the run finds.
 */
void hosted_debug_give(struct task_struct *task)
{
	struct thread_struct *thread = &task->thread;
	unsigned long words[HOSTED_DEBUG_WORDS];
	bool any;

	BUILD_BUG_ON(sizeof(thread->debugged->given) != sizeof(words));
	preempt_disable();
	any = wanted_any(task);
	if (any)
		memcpy(words, this_cpu_ptr(&installed)->words, sizeof(words));
	else
		memset(words, 0, sizeof(words));
	preempt_enable();
	/*
	 * The host said that it gives breakpoints, and a debugger's were given when it set them
	 * (hosted_debug_try). What is refused here is an event of perf's that the host's kernel has
	 * no free breakpoint for now, which perf counts nothing for, as for one it could not place.
	 */
	if (!hosted_host->guest_debug(thread->guest, words))
		pr_warn_ratelimited("hosted: the host has no free breakpoint for a thread now\n");
	/* An event of perf's may be the thread's first one. The thread has them by now, so there must be a place. */
	if (any)
		hosted_debug_place(thread, GFP_KERNEL | __GFP_NOFAIL);
	given(thread, words, any);
}

/* The words of a debugger's `count` breakpoints or watchpoints at `slots`. */
static bool words_of(struct perf_event **slots, int count, unsigned long *words)
{
	bool any = false;
	int slot;

	for (slot = 0; slot < count; slot++) {
		if (!slots[slot] || slots[slot]->attr.disabled)
			continue;
		words[2 * slot] = counter_arch_bp(slots[slot])->address;
		words[2 * slot + 1] = counter_arch_bp(slots[slot])->control;
		any = true;
	}
	return any;
}

int hosted_debug_try(struct task_struct *task)
{
	struct thread_struct *thread = &task->thread;
	unsigned long words[HOSTED_DEBUG_WORDS] = {};
	bool any;

	if (!hosted_host->passes || !thread->guest || !thread->debugged)
		return 0;
	any = words_of(thread->debugged->ptrace_bps, hw_breakpoint_slots(TYPE_INST), words);
	any |= words_of(thread->debugged->ptrace_wps, hw_breakpoint_slots(TYPE_DATA), words + WATCH_WORDS);
	if (!any && !thread->debug_any)
		return 0;
	if (!hosted_host->guest_debug(thread->guest, words))
		return -ENOSPC;
	given(thread, words, any);
	return 0;
}

/* Only addresses of a guest process: the kernel's own code is host code. */
int arch_check_bp_in_kernelspace(struct arch_hw_breakpoint *hw)
{
	unsigned long length = hw->watch ? WATCHED : INSTRUCTION;

	return hw->address >= TASK_SIZE || TASK_SIZE - hw->address < length;
}

int hw_breakpoint_arch_parse(struct perf_event *bp, const struct perf_event_attr *attr,
			     struct arch_hw_breakpoint *hw)
{
	unsigned long offset;

	switch (attr->bp_type) {
	case HW_BREAKPOINT_X:
		/* An A64 instruction, at its first byte. */
		if (attr->bp_len != HW_BREAKPOINT_LEN_4 || !IS_ALIGNED(attr->bp_addr, INSTRUCTION))
			return -EINVAL;
		hw->watch = false;
		hw->address = attr->bp_addr;
		hw->control = HOSTED_CONTROL_ON | HOSTED_CONTROL_EL0 |
			      0xfU << HOSTED_CONTROL_BYTES_SHIFT;
		break;
	case HW_BREAKPOINT_R:
	case HW_BREAKPOINT_W:
	case HW_BREAKPOINT_R | HW_BREAKPOINT_W:
		/* Up to eight bytes, all within the eight a watchpoint's address starts. */
		offset = attr->bp_addr & (WATCHED - 1);
		if (!attr->bp_len || attr->bp_len > WATCHED || offset + attr->bp_len > WATCHED)
			return -EINVAL;
		hw->watch = true;
		hw->address = attr->bp_addr - offset;
		hw->control = HOSTED_CONTROL_ON | HOSTED_CONTROL_EL0 |
			      (attr->bp_type & HW_BREAKPOINT_R ? HOSTED_CONTROL_LOAD : 0) |
			      (attr->bp_type & HW_BREAKPOINT_W ? HOSTED_CONTROL_STORE : 0) |
			      (u32)(GENMASK(attr->bp_len - 1, 0) << offset)
				      << HOSTED_CONTROL_BYTES_SHIFT;
		break;
	default:
		return -EINVAL;
	}
	/* What the kernel runs is host code, which the guest's registers do not reach. */
	if (arch_check_bp_in_kernelspace(hw))
		return -EINVAL;
	return 0;
}

/* Perf's events have perf's own handler of what they count; a debugger's has its own. */
static bool of_perf(struct perf_event *bp)
{
	return bp->overflow_handler != hosted_ptrace_triggered;
}

/*
 * How far `address` is from what watchpoint `slot` watches: 0 within its bytes. A store of many
 * bytes may name an address before them.
 */
static unsigned long distance(const unsigned long *words, int slot, unsigned long address)
{
	unsigned long bytes = HOSTED_CONTROL_BYTES(words[2 * slot + 1]);
	unsigned long first = words[2 * slot] + __ffs(bytes);
	unsigned long last = words[2 * slot] + __fls(bytes);

	if (address < first)
		return first - address;
	return address > last ? address - last : 0;
}

/*
 * Tells the event of each breakpoint at `pc`, or of the watchpoint nearest to `address`. Whether
 * one of them was perf's, which the code then runs past.
 */
static bool tell(struct pt_regs *regs, bool watch, unsigned long address)
{
	struct installed *here = this_cpu_ptr(&installed);
	struct perf_event *nearest = NULL;
	unsigned long nearest_distance = ULONG_MAX;
	bool perf = false;
	int slot;

	if (!watch) {
		for (slot = 0; slot < hw_breakpoint_slots(TYPE_INST); slot++) {
			struct perf_event *bp = here->breakpoints[slot];

			if (!bp || here->words[2 * slot] != (regs->pc & ~(INSTRUCTION - 1UL)))
				continue;
			perf |= of_perf(bp);
			perf_bp_event(bp, regs);
		}
		return perf;
	}
	for (slot = 0; slot < hw_breakpoint_slots(TYPE_DATA); slot++) {
		struct perf_event *bp = here->watchpoints[slot];
		unsigned long away;

		if (!bp)
			continue;
		away = distance(here->words + WATCH_WORDS, slot, address);
		if (away < nearest_distance) {
			nearest = bp;
			nearest_distance = away;
		}
	}
	if (!nearest)
		return false;
	perf_bp_event(nearest, regs);
	return of_perf(nearest);
}

int hw_breakpoint_exceptions_notify(struct notifier_block *unused, unsigned long val,
				    void *data)
{
	return NOTIFY_DONE;
}

void hw_breakpoint_pmu_read(struct perf_event *bp)
{
}

bool hosted_debug_exception(struct pt_regs *regs, unsigned long syndrome, unsigned long address,
			    int *code)
{
	struct thread_struct *thread = &current->thread;
	bool stepping = test_thread_flag(TIF_SINGLESTEP);

	switch (ESR_CLASS(syndrome)) {
	case ESR_STEP:
		/* The one instruction past perf's breakpoint ran: they are on again. */
		if (thread->debug_skip) {
			thread->debug_skip = false;
			if (!stepping) {
				hosted_regs_change(current);
				regs->pstate &= ~PSTATE_SS;
			}
		}
		*code = TRAP_TRACE;
		return stepping;
	case ESR_BREAKPOINT:
	case ESR_WATCHPOINT:
		thread->debug_hit = false;
		if (tell(regs, ESR_CLASS(syndrome) == ESR_WATCHPOINT, address) &&
		    !thread->debug_hit) {
			/* Perf's alone: the instruction runs once with none of them on. */
			thread->debug_skip = true;
			hosted_regs_change(current);
			regs->pstate |= PSTATE_SS;
			return false;
		}
		*code = TRAP_HWBKPT;
		return thread->debug_hit;
	}
	return false;
}

/* A debugger's breakpoint or watchpoint met: the exception becomes its SIGTRAP. */
void hosted_ptrace_triggered(struct perf_event *bp, struct perf_sample_data *data,
			     struct pt_regs *regs)
{
	current->thread.debug_hit = true;
}

/* A task that runs another program keeps no debugger's breakpoint. */
void flush_ptrace_hw_breakpoint(struct task_struct *task)
{
	struct hosted_debugged *debugged = task->thread.debugged;
	int slot;

	task->thread.debug_skip = false;
	if (!debugged)
		return;
	for (slot = 0; slot < HOSTED_BREAKPOINTS_MOST; slot++) {
		if (debugged->ptrace_bps[slot]) {
			unregister_hw_breakpoint(debugged->ptrace_bps[slot]);
			debugged->ptrace_bps[slot] = NULL;
		}
	}
	for (slot = 0; slot < HOSTED_WATCHPOINTS_MOST; slot++) {
		if (debugged->ptrace_wps[slot]) {
			unregister_hw_breakpoint(debugged->ptrace_wps[slot]);
			debugged->ptrace_wps[slot] = NULL;
		}
	}
}
