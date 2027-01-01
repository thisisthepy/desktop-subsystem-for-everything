// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The functions that led to an event, for who records it: the kernel's from its stack, and a
 * guest process's from the records its functions leave on theirs, where they leave any.
 */

#include <linux/align.h>
#include <linux/perf_event.h>
#include <linux/ptrace.h>
#include <linux/sched.h>
#include <linux/stacktrace.h>
#include <linux/uaccess.h>

#include <asm/processor.h>

unsigned long hosted_perf_ip(struct pt_regs *regs)
{
	if (regs == current_pt_regs())
		hosted_regs_general();
	return instruction_pointer(regs);
}

static bool store(void *entry, unsigned long address)
{
	return !perf_callchain_store(entry, address);
}

void perf_callchain_kernel(struct perf_callchain_entry_ctx *entry, struct pt_regs *regs)
{
	arch_stack_walk(store, entry, current, regs);
}

void perf_callchain_user(struct perf_callchain_entry_ctx *entry, struct pt_regs *regs)
{
	struct {
		unsigned long caller;
		unsigned long returns_to;
	} record;
	unsigned long at;

	if (regs == current_pt_regs())
		hosted_regs_general();
	if (perf_callchain_store(entry, instruction_pointer(regs)) || !current->mm)
		return;
	for (at = frame_pointer(regs); at && IS_ALIGNED(at, sizeof(at)); at = record.caller) {
		if (copy_from_user_nofault(&record, (const void __user *)at, sizeof(record)) ||
		    !record.returns_to || perf_callchain_store(entry, record.returns_to) ||
		    record.caller <= at)
			return;
	}
}
