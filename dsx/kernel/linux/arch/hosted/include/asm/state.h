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
	return state == HOSTED_STATE_FRONT || state == HOSTED_STATE_NOTICED ||
	       state == HOSTED_STATE_UNSEEN;
}

/* Tells the host what the guest thinks of the process of an address space (mm/state.c). */
#ifdef CONFIG_HOSTED_STATES
void hosted_state_tell(struct task_struct *task, struct mm_struct *mm);
void hosted_state_awaited(struct mm_struct *mm);
void hosted_state_answered(struct mm_struct *mm);
/*
 * What one of the guest's programs says of processes over an open of the device, each time without the
 * line's end, and the end of that open, with which it holds no more (mm/state_said.c).
 */
struct hosted_said;
struct hosted_said *hosted_said_open(void);
int hosted_said_say(struct hosted_said *said, char *text);
void hosted_said_close(struct hosted_said *said);
/* For a test: `names` in place of those that the command line gives, or none. */
void hosted_state_test_at_hand(const char *names);
#else
static inline void hosted_state_tell(struct task_struct *task, struct mm_struct *mm)
{
}
#endif

#endif
