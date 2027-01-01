// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A guest process's registers in a sample, by ARM64's numbers for them, and the stack they point
 * at. ARM64 numbers x0 to x30, then sp and pc, which is the order struct pt_regs keeps them in.
 * Where the host still holds the registers, a sample asks for them first.
 */

#include <linux/bits.h>
#include <linux/bug.h>
#include <linux/errno.h>
#include <linux/perf_event.h>
#include <linux/perf_regs.h>
#include <linux/sched.h>
#include <linux/sched/task_stack.h>
#include <linux/stddef.h>

#include <asm/processor.h>
#include <asm/ptrace.h>

#define REGISTERS	GENMASK_ULL(PERF_REG_ARM64_MAX - 1, 0)

/* The current task's registers are all there once the host gave the rest, and in its compartment from the start. */
static void whole(struct pt_regs *regs)
{
	if (regs == current_pt_regs())
		hosted_regs_general();
}

u64 perf_reg_value(struct pt_regs *regs, int idx)
{
	BUILD_BUG_ON(offsetof(struct pt_regs, sp) != PERF_REG_ARM64_SP * sizeof(u64));
	BUILD_BUG_ON(offsetof(struct pt_regs, pc) != PERF_REG_ARM64_PC * sizeof(u64));

	if (WARN_ON_ONCE((unsigned int)idx >= PERF_REG_ARM64_MAX))
		return 0;
	whole(regs);
	return ((u64 *)regs)[idx];
}

int perf_reg_validate(u64 mask)
{
	return !mask || (mask & ~REGISTERS) ? -EINVAL : 0;
}

u64 perf_reg_abi(struct task_struct *task)
{
	return PERF_SAMPLE_REGS_ABI_64;
}

void perf_get_regs_user(struct perf_regs *regs_user, struct pt_regs *regs)
{
	regs_user->regs = task_pt_regs(current);
	regs_user->abi = perf_reg_abi(current);
}

unsigned long hosted_user_stack_pointer(struct pt_regs *regs)
{
	whole(regs);
	return regs->sp;
}
