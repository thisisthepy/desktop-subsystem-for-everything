// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What kernel/door.c needs of an ARM64 processor. The kernel's code is at EL1 in a compartment and at EL0
 * in the kernel's process.
 */

#include <linux/compiler.h>
#include <linux/init.h>
#include <linux/ptrace.h>
#include <linux/sched.h>

#include <asm/door.h>
#include <asm/host.h>
#include <asm/inside.h>
#include <asm/processor.h>

/* The upper half of the addresses begins here, and in a compartment the program's with it. */
#define WINDOW	0xffff000000000000UL

/*
 * EL0 may not ask which exception level it is at. The host writes the word before the kernel's code
 * begins in the compartment and before the kernel's process goes on for it, and nobody else runs with
 * this task's stack meanwhile.
 */
bool hosted_door_inside(void)
{
	return READ_ONCE(current->thread.door.state) == HOSTED_DOOR_INSIDE;
}

void __init hosted_door_finds(void)
{
	hosted_inside_window = WINDOW;
}

/* An abort's syndrome: it wrote (WnR). Only a write to a page that is not there comes here. */
#define ESR_WNR			(1UL << 6)
#define ESR_CLASS(esr)		((esr) >> 26 & 0x3f)
#define ESR_INSTRUCTION_ABORT	0x20

unsigned int hosted_door_access(unsigned long code)
{
	if (ESR_CLASS(code) == ESR_INSTRUCTION_ABORT)
		return HOSTED_ACCESS_EXECUTE;
	return code & ESR_WNR ? HOSTED_ACCESS_WRITE : HOSTED_ACCESS_READ;
}

bool hosted_door_went(unsigned long ip)
{
	return ip - (unsigned long)hosted_go_outside < 64;
}

unsigned long hosted_door_caller(const unsigned long *words)
{
	return words[30];
}

void hosted_door_rest(struct thread_struct *thread, const unsigned long *words)
{
	thread->tp_value = words[HOSTED_DOOR_TP];
}

/* As the host writes one (interrupt_arm64.S): the address to go on at right above the registers. */
struct pt_regs *hosted_door_record(const unsigned long *words, unsigned long ip, unsigned long sp)
{
	struct pt_regs *record = (struct pt_regs *)(sp - 16) - 1;
	unsigned int at;

	*(unsigned long *)(sp - 16) = ip;
	*record = (struct pt_regs) {
		.sp = sp, .pc = ip, .syscallno = -1,
		.pstate = (words[HOSTED_DOOR_FLAGS] & (PSR_N_BIT | PSR_Z_BIT | PSR_C_BIT | PSR_V_BIT)) |
			  PSR_MODE_EL1h,
	};
	for (at = 0; at < ARRAY_SIZE(record->regs); at++)
		record->regs[at] = words[at];
	return record;
}
