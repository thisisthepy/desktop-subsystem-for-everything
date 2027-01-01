// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What a debugger does to a guest process on ARM64 beyond the kernel's common requests: it reads
 * and writes a stopped thread's registers through the regsets ARM64 debuggers know (the general
 * registers, the floating point and vector registers, the thread pointer, the breakpoints and
 * watchpoints, and the number of the system call), and has the thread run one instruction at a
 * time.
 */

#include <linux/array_size.h>
#include <linux/bitops.h>
#include <linux/build_bug.h>
#include <linux/elf.h>
#include <linux/errno.h>
#include <linux/gfp.h>
#include <linux/hw_breakpoint.h>
#include <linux/prctl.h>
#include <linux/ptrace.h>
#include <linux/regset.h>
#include <linux/sched.h>
#include <linux/stddef.h>
#include <linux/string.h>

#include <asm/host.h>
#include <asm/hw_breakpoint.h>
#include <asm/processor.h>
#include <asm/sigcontext.h>

#include "cpu_arm64.h"

#define WORD		sizeof(u64)

/* The single step's bit of PSTATE. */
#define PSTATE_SS	(1UL << 21)

static int general_get(struct task_struct *task, const struct user_regset *regset,
		       struct membuf to)
{
	hosted_regs_whole(task);
	return membuf_write(&to, &task_pt_regs(task)->user_regs, sizeof(struct user_pt_regs));
}

static int general_set(struct task_struct *task, const struct user_regset *regset,
		       unsigned int place, unsigned int count,
		       const void *from_kernel, const void __user *from_user)
{
	struct pt_regs *regs = task_pt_regs(task);
	struct user_pt_regs given;
	int error;

	hosted_regs_whole(task);
	given = regs->user_regs;
	error = user_regset_copyin(&place, &count, &from_kernel, &from_user, &given, 0,
				   sizeof(given));
	if (error)
		return error;
	hosted_regs_change(task);
	regs->user_regs = given;
	regs->pstate = hosted_user_pstate(task, given.pstate);
	return 0;
}

/*
 * The thread's extended state, as the records of a signal's frame with the floating point and
 * vector registers first, in pages of its own; or 0.
 */
static unsigned long extended_read(struct task_struct *task, unsigned long *length)
{
	struct fpsimd_context *first;
	unsigned long area, features;

	if (!task->thread.guest)
		return 0;
	area = __get_free_pages(GFP_KERNEL | __GFP_ZERO, HOSTED_EXTENDED_ORDER);
	if (!area)
		return 0;
	*length = hosted_host->guest_extended(task->thread.guest, __pa(area),
					      HOSTED_EXTENDED_MOST, &features);
	first = (struct fpsimd_context *)area;
	if (*length < sizeof(*first) || first->head.magic != FPSIMD_MAGIC) {
		free_pages(area, HOSTED_EXTENDED_ORDER);
		return 0;
	}
	return area;
}

static int fpsimd_get(struct task_struct *task, const struct user_regset *regset,
		      struct membuf to)
{
	unsigned long length, area = extended_read(task, &length);
	struct fpsimd_context *first = (struct fpsimd_context *)area;
	struct user_fpsimd_state state = {};

	if (!area)
		return -EIO;
	memcpy(state.vregs, first->vregs, sizeof(state.vregs));
	state.fpsr = first->fpsr;
	state.fpcr = first->fpcr;
	free_pages(area, HOSTED_EXTENDED_ORDER);
	return membuf_write(&to, &state, sizeof(state));
}

static int fpsimd_set(struct task_struct *task, const struct user_regset *regset,
		      unsigned int place, unsigned int count,
		      const void *from_kernel, const void __user *from_user)
{
	unsigned long length, area = extended_read(task, &length);
	struct fpsimd_context *first = (struct fpsimd_context *)area;
	struct user_fpsimd_state state = {};
	int error;

	if (!area)
		return -EIO;
	memcpy(state.vregs, first->vregs, sizeof(state.vregs));
	state.fpsr = first->fpsr;
	state.fpcr = first->fpcr;
	error = user_regset_copyin(&place, &count, &from_kernel, &from_user, &state, 0,
				   sizeof(state));
	if (!error) {
		memcpy(first->vregs, state.vregs, sizeof(state.vregs));
		first->fpsr = state.fpsr;
		first->fpcr = state.fpcr;
		if (!hosted_host->guest_set_extended(task->thread.guest, __pa(area), length))
			error = -EINVAL;
	}
	free_pages(area, HOSTED_EXTENDED_ORDER);
	return error;
}

/* The thread pointer, TPIDR_EL0, which the host hands over with the registers. */
static int tls_get(struct task_struct *task, const struct user_regset *regset, struct membuf to)
{
	hosted_regs_whole(task);
	return membuf_store(&to, (u64)task->thread.tp_value);
}

static int tls_set(struct task_struct *task, const struct user_regset *regset,
		   unsigned int place, unsigned int count,
		   const void *from_kernel, const void __user *from_user)
{
	u64 value;
	int error;

	hosted_regs_whole(task);
	value = task->thread.tp_value;
	error = user_regset_copyin(&place, &count, &from_kernel, &from_user, &value, 0, WORD);
	if (error)
		return error;
	hosted_regs_change(task);
	task->thread.tp_value = value;
	return 0;
}

/* The number of the system call the thread is in, or -1. */
static int system_call_get(struct task_struct *task, const struct user_regset *regset,
			   struct membuf to)
{
	return membuf_store(&to, (int)task_pt_regs(task)->syscallno);
}

static int system_call_set(struct task_struct *task, const struct user_regset *regset,
			   unsigned int place, unsigned int count,
			   const void *from_kernel, const void __user *from_user)
{
	int number = task_pt_regs(task)->syscallno;
	int error;

	error = user_regset_copyin(&place, &count, &from_kernel, &from_user, &number, 0,
				   sizeof(number));
	if (error)
		return error;
	task_pt_regs(task)->syscallno = number;
	return 0;
}

/*
 * The debugger's breakpoints (`watch` false) or watchpoints, as struct user_hwdebug_state has
 * them: the debug architecture and how many there are, then each one's address and control
 * register as ARM64 encodes them. NULL for a task that never had one.
 */
static struct perf_event **debug_slots(struct task_struct *task, bool watch, int *count)
{
	*count = hw_breakpoint_slots(watch ? TYPE_DATA : TYPE_INST);
	if (!task->thread.debugged)
		return NULL;
	return watch ? task->thread.debugged->ptrace_wps : task->thread.debugged->ptrace_bps;
}

static void debug_read(struct task_struct *task, bool watch, struct user_hwdebug_state *state)
{
	int count, slot;
	struct perf_event **slots = debug_slots(task, watch, &count);

	memset(state, 0, sizeof(*state));
	if (count)
		state->dbg_info = (hosted_id(HOSTED_ID_AA64DFR0) & 0xf) << 8 | count;
	for (slot = 0; slots && slot < count; slot++) {
		struct perf_event *bp = slots[slot];

		if (!bp)
			continue;
		state->dbg_regs[slot].addr = counter_arch_bp(bp)->address;
		state->dbg_regs[slot].ctrl = counter_arch_bp(bp)->control &
					     ~(bp->attr.disabled ? HOSTED_CONTROL_ON : 0);
	}
}

static int debug_get(struct task_struct *task, const struct user_regset *regset,
		     struct membuf to)
{
	struct user_hwdebug_state state;

	debug_read(task, regset->core_note_type == NT_ARM_HW_WATCH, &state);
	return membuf_write(&to, &state, sizeof(state));
}

/*
 * The attributes of perf's event for an address and a control register a debugger gave: the
 * bytes the control register names from the address. False for one that names none, or bytes
 * that are not in a row.
 */
static bool debug_attributes(bool watch, u64 address, u32 control, struct perf_event_attr *attr)
{
	unsigned long bytes = HOSTED_CONTROL_BYTES(control), offset, length;

	if (!bytes)
		return false;
	offset = __ffs(bytes);
	length = fls(bytes >> offset);
	if (bytes >> offset != GENMASK(length - 1, 0))
		return false;
	attr->bp_addr = address + offset;
	attr->bp_len = length;
	if (!watch) {
		attr->bp_type = HW_BREAKPOINT_X;
		return true;
	}
	attr->bp_type = (control & HOSTED_CONTROL_LOAD ? HW_BREAKPOINT_R : 0) |
			(control & HOSTED_CONTROL_STORE ? HW_BREAKPOINT_W : 0);
	return attr->bp_type != 0;
}

/* The task has a place for them (hosted_debug_place()). */
static int debug_write(struct task_struct *task, bool watch, int slot, u64 address, u32 control)
{
	int count;
	struct perf_event **slots = debug_slots(task, watch, &count);
	struct perf_event *bp = slots[slot];
	struct perf_event_attr attr;

	if (bp) {
		attr = bp->attr;
	} else {
		if (!(control & HOSTED_CONTROL_ON) && !address)
			return 0;
		ptrace_breakpoint_init(&attr);
		attr.bp_type = watch ? HW_BREAKPOINT_W : HW_BREAKPOINT_X;
		attr.bp_len = watch ? HW_BREAKPOINT_LEN_1 : HW_BREAKPOINT_LEN_4;
		attr.bp_addr = 0;
		attr.disabled = 1;
	}
	if (control & HOSTED_CONTROL_ON) {
		if (!debug_attributes(watch, address, control, &attr))
			return -EINVAL;
		attr.disabled = 0;
	} else {
		/* Off: the address is kept, in a form the processor takes. */
		attr.bp_addr = address & ~(watch ? 7UL : 3UL);
		attr.disabled = 1;
	}
	if (bp)
		return modify_user_hw_breakpoint(bp, &attr);
	bp = register_user_hw_breakpoint(&attr, hosted_ptrace_triggered, NULL, task);
	if (IS_ERR(bp))
		return PTR_ERR(bp);
	slots[slot] = bp;
	return 0;
}

static int debug_set(struct task_struct *task, const struct user_regset *regset,
		     unsigned int place, unsigned int count,
		     const void *from_kernel, const void __user *from_user)
{
	bool watch = regset->core_note_type == NT_ARM_HW_WATCH;
	struct user_hwdebug_state state;
	int slots, slot, error;

	debug_read(task, watch, &state);
	error = user_regset_copyin(&place, &count, &from_kernel, &from_user, &state, 0,
				   sizeof(state));
	if (error)
		return error;
	if (!hosted_debug_place(&task->thread, GFP_KERNEL))
		return -ENOMEM;
	debug_slots(task, watch, &slots);
	for (slot = 0; slot < ARRAY_SIZE(state.dbg_regs); slot++) {
		u64 address = state.dbg_regs[slot].addr;
		u32 control = state.dbg_regs[slot].ctrl;

		if (slot >= slots) {
			/* The processor has no such one: only nothing can be set there. */
			if (address || control)
				return -EINVAL;
			continue;
		}
		error = debug_write(task, watch, slot, address, control);
		if (error)
			return error;
	}
	error = hosted_debug_try(task);
	/* What the host has no room for is off: the debugger is not told that it is on. */
	for (slot = 0; error && slot < slots; slot++)
		debug_write(task, watch, slot, state.dbg_regs[slot].addr, 0);
	return error;
}

/*
 * The bits of a program's pointer that pointer authentication signs, for data and for code: from
 * the top of the 48 bits of its addresses to the top byte, which is the tag's (TBI).
 */
#define PAC_MASK	GENMASK_ULL(54, 48)

static int pac_mask_get(struct task_struct *task, const struct user_regset *regset,
			struct membuf to)
{
	struct user_pac_mask mask = { .data_mask = PAC_MASK, .insn_mask = PAC_MASK };

	if (hosted_pac_get_enabled_keys(task) < 0)
		return -EINVAL;
	return membuf_write(&to, &mask, sizeof(mask));
}

static int pac_enabled_keys_get(struct task_struct *task, const struct user_regset *regset,
				struct membuf to)
{
	long enabled = hosted_pac_get_enabled_keys(task);

	if (enabled < 0)
		return enabled;
	return membuf_write(&to, &enabled, sizeof(enabled));
}

static int pac_enabled_keys_set(struct task_struct *task, const struct user_regset *regset,
				unsigned int place, unsigned int count,
				const void *from_kernel, const void __user *from_user)
{
	long enabled = hosted_pac_get_enabled_keys(task);
	int error;

	if (enabled < 0)
		return enabled;
	error = user_regset_copyin(&place, &count, &from_kernel, &from_user, &enabled, 0,
				   sizeof(enabled));
	if (error)
		return error;
	return hosted_pac_set_enabled_keys(task, PR_PAC_APIAKEY | PR_PAC_APIBKEY |
					   PR_PAC_APDAKEY | PR_PAC_APDBKEY, enabled);
}

static int tagged_addr_ctrl_get(struct task_struct *task, const struct user_regset *regset,
				struct membuf to)
{
	long control = hosted_get_tagged_addr_ctrl(task);

	return membuf_write(&to, &control, sizeof(control));
}

static int tagged_addr_ctrl_set(struct task_struct *task, const struct user_regset *regset,
				unsigned int place, unsigned int count,
				const void *from_kernel, const void __user *from_user)
{
	long control = hosted_get_tagged_addr_ctrl(task);
	int error;

	error = user_regset_copyin(&place, &count, &from_kernel, &from_user, &control, 0, -1);
	if (error)
		return error;
	return hosted_set_tagged_addr_ctrl(task, control);
}

enum {
	GENERAL, FLOATING_POINT, TLS, BREAKPOINTS, WATCHPOINTS, SYSTEM_CALL, PAC_MASK_SET,
	PAC_ENABLED_KEYS, TAGGED_ADDR_CTRL
};

static const struct user_regset regsets[] = {
	[GENERAL] = {
		USER_REGSET_NOTE_TYPE(PRSTATUS),
		.n = sizeof(struct user_pt_regs) / WORD,
		.size = WORD,
		.align = WORD,
		.regset_get = general_get,
		.set = general_set,
	},
	[FLOATING_POINT] = {
		USER_REGSET_NOTE_TYPE(PRFPREG),
		.n = sizeof(struct user_fpsimd_state) / sizeof(u32),
		.size = sizeof(u32),
		.align = sizeof(u32),
		.regset_get = fpsimd_get,
		.set = fpsimd_set,
	},
	[TLS] = {
		USER_REGSET_NOTE_TYPE(ARM_TLS),
		.n = 1,
		.size = WORD,
		.align = WORD,
		.regset_get = tls_get,
		.set = tls_set,
	},
	[BREAKPOINTS] = {
		USER_REGSET_NOTE_TYPE(ARM_HW_BREAK),
		.n = sizeof(struct user_hwdebug_state) / sizeof(u32),
		.size = sizeof(u32),
		.align = sizeof(u32),
		.regset_get = debug_get,
		.set = debug_set,
	},
	[WATCHPOINTS] = {
		USER_REGSET_NOTE_TYPE(ARM_HW_WATCH),
		.n = sizeof(struct user_hwdebug_state) / sizeof(u32),
		.size = sizeof(u32),
		.align = sizeof(u32),
		.regset_get = debug_get,
		.set = debug_set,
	},
	[SYSTEM_CALL] = {
		USER_REGSET_NOTE_TYPE(ARM_SYSTEM_CALL),
		.n = 1,
		.size = sizeof(int),
		.align = sizeof(int),
		.regset_get = system_call_get,
		.set = system_call_set,
	},
	[PAC_MASK_SET] = {
		USER_REGSET_NOTE_TYPE(ARM_PAC_MASK),
		.n = sizeof(struct user_pac_mask) / WORD,
		.size = WORD,
		.align = WORD,
		.regset_get = pac_mask_get,
	},
	[PAC_ENABLED_KEYS] = {
		USER_REGSET_NOTE_TYPE(ARM_PAC_ENABLED_KEYS),
		.n = 1,
		.size = sizeof(long),
		.align = sizeof(long),
		.regset_get = pac_enabled_keys_get,
		.set = pac_enabled_keys_set,
	},
	[TAGGED_ADDR_CTRL] = {
		USER_REGSET_NOTE_TYPE(ARM_TAGGED_ADDR_CTRL),
		.n = 1,
		.size = sizeof(long),
		.align = sizeof(long),
		.regset_get = tagged_addr_ctrl_get,
		.set = tagged_addr_ctrl_set,
	},
};

static const struct user_regset_view view = {
	.name = "aarch64",
	.e_machine = EM_AARCH64,
	.regsets = regsets,
	.n = ARRAY_SIZE(regsets),
};

const struct user_regset_view *task_user_regset_view(struct task_struct *task)
{
	return &view;
}

/* The names perf's probes give the registers, as ARM64's Linux has them. */
#define REGISTER(name, place)	{ name, offsetof(struct pt_regs, place) }
static const struct {
	const char *name;
	int offset;
} register_names[] = {
	REGISTER("x0", regs[0]),   REGISTER("x1", regs[1]),   REGISTER("x2", regs[2]),
	REGISTER("x3", regs[3]),   REGISTER("x4", regs[4]),   REGISTER("x5", regs[5]),
	REGISTER("x6", regs[6]),   REGISTER("x7", regs[7]),   REGISTER("x8", regs[8]),
	REGISTER("x9", regs[9]),   REGISTER("x10", regs[10]), REGISTER("x11", regs[11]),
	REGISTER("x12", regs[12]), REGISTER("x13", regs[13]), REGISTER("x14", regs[14]),
	REGISTER("x15", regs[15]), REGISTER("x16", regs[16]), REGISTER("x17", regs[17]),
	REGISTER("x18", regs[18]), REGISTER("x19", regs[19]), REGISTER("x20", regs[20]),
	REGISTER("x21", regs[21]), REGISTER("x22", regs[22]), REGISTER("x23", regs[23]),
	REGISTER("x24", regs[24]), REGISTER("x25", regs[25]), REGISTER("x26", regs[26]),
	REGISTER("x27", regs[27]), REGISTER("x28", regs[28]), REGISTER("x29", regs[29]),
	REGISTER("x30", regs[30]), REGISTER("sp", sp),        REGISTER("pc", pc),
	REGISTER("pstate", pstate),
};

int regs_query_register_offset(const char *name)
{
	unsigned int at;

	for (at = 0; at < ARRAY_SIZE(register_names); at++)
		if (!strcmp(register_names[at].name, name))
			return register_names[at].offset;
	return -EINVAL;
}

/*
 * The processor raises a step exception after one instruction of code that runs with PSTATE.SS
 * set, and clears it as it leaves the code: the bit is set again before each run while the
 * thread steps (hosted_step_prepare).
 */
void user_enable_single_step(struct task_struct *task)
{
	set_tsk_thread_flag(task, TIF_SINGLESTEP);
	hosted_regs_change(task);
	task_pt_regs(task)->pstate |= PSTATE_SS;
}

void user_disable_single_step(struct task_struct *task)
{
	clear_tsk_thread_flag(task, TIF_SINGLESTEP);
	/* The step past a breakpoint of perf's stays. */
	hosted_regs_whole(task);
	if ((task_pt_regs(task)->pstate & PSTATE_SS) && !task->thread.debug_skip) {
		hosted_regs_change(task);
		task_pt_regs(task)->pstate &= ~PSTATE_SS;
	}
}

void hosted_step_prepare(struct pt_regs *regs)
{
	hosted_regs_whole(current);
	if (!(regs->pstate & PSTATE_SS)) {
		hosted_regs_change(current);
		regs->pstate |= PSTATE_SS;
	}
}

void ptrace_disable(struct task_struct *child)
{
	user_disable_single_step(child);
}

/* ARM64 debuggers use the regsets alone: the requests of struct user are not ARM64's. */
long arch_ptrace(struct task_struct *child, long request, unsigned long addr, unsigned long data)
{
	return ptrace_request(child, request, addr, data);
}
