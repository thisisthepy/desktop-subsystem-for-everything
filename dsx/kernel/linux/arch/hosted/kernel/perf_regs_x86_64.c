// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A guest process's registers in a sample, by x86-64's numbers for them, and the stack they
 * point at. Where the host still holds the registers, a sample asks for them first.
 */

#include <linux/array_size.h>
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

#define PLACE(name)	(offsetof(struct pt_regs, name) / sizeof(unsigned long))
/* A 64-bit process has no segments but its code's and its stack's. */
#define NO_PLACE	0xff

static const u8 places[PERF_REG_X86_64_MAX] = {
	[PERF_REG_X86_AX] = PLACE(ax),
	[PERF_REG_X86_BX] = PLACE(bx),
	[PERF_REG_X86_CX] = PLACE(cx),
	[PERF_REG_X86_DX] = PLACE(dx),
	[PERF_REG_X86_SI] = PLACE(si),
	[PERF_REG_X86_DI] = PLACE(di),
	[PERF_REG_X86_BP] = PLACE(bp),
	[PERF_REG_X86_SP] = PLACE(sp),
	[PERF_REG_X86_IP] = PLACE(ip),
	[PERF_REG_X86_FLAGS] = PLACE(flags),
	[PERF_REG_X86_CS] = PLACE(cs),
	[PERF_REG_X86_SS] = PLACE(ss),
	[PERF_REG_X86_DS] = NO_PLACE,
	[PERF_REG_X86_ES] = NO_PLACE,
	[PERF_REG_X86_FS] = NO_PLACE,
	[PERF_REG_X86_GS] = NO_PLACE,
	[PERF_REG_X86_R8] = PLACE(r8),
	[PERF_REG_X86_R9] = PLACE(r9),
	[PERF_REG_X86_R10] = PLACE(r10),
	[PERF_REG_X86_R11] = PLACE(r11),
	[PERF_REG_X86_R12] = PLACE(r12),
	[PERF_REG_X86_R13] = PLACE(r13),
	[PERF_REG_X86_R14] = PLACE(r14),
	[PERF_REG_X86_R15] = PLACE(r15),
};

#define SEGMENTS	(BIT_ULL(PERF_REG_X86_DS) | BIT_ULL(PERF_REG_X86_ES) | \
			 BIT_ULL(PERF_REG_X86_FS) | BIT_ULL(PERF_REG_X86_GS))
#define REGISTERS	(GENMASK_ULL(PERF_REG_X86_64_MAX - 1, 0) & ~SEGMENTS)

/* The current task's registers are all there once the host gave the rest, and in its compartment from the start. */
static void whole(struct pt_regs *regs)
{
	if (regs == current_pt_regs())
		hosted_regs_general();
}

u64 perf_reg_value(struct pt_regs *regs, int idx)
{
	if (WARN_ON_ONCE((unsigned int)idx >= ARRAY_SIZE(places)) || places[idx] == NO_PLACE)
		return 0;
	whole(regs);
	return ((unsigned long *)regs)[places[idx]];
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
