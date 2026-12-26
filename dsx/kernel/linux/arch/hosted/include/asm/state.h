/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_STATE_H
#define _ASM_HOSTED_STATE_H

#include <linux/types.h>

#include <asm/host.h>

struct mm_struct;
struct task_struct;

/* Whether a process of that state goes as fast as those the user notices. */
static inline bool hosted_in_front(unsigned long state)
{
	return state == HOSTED_STATE_FRONT || state == HOSTED_STATE_UNSEEN;
}

/* Tells the host what the guest thinks of the process of an address space (mm/state.c). */
#ifdef CONFIG_HOSTED_PROCESS_STATES
void hosted_state_tell(struct task_struct *task, struct mm_struct *mm);
void hosted_state_awaited(struct mm_struct *mm);
void hosted_state_answered(struct mm_struct *mm);
/* For a test: `names` in place of those that the command line gives, or none. */
void hosted_state_test_at_hand(const char *names);
#else
static inline void hosted_state_tell(struct task_struct *task, struct mm_struct *mm)
{
}
#endif

#endif
