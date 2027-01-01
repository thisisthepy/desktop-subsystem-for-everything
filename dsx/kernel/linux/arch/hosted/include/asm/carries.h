/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_CARRIES_H
#define _ASM_HOSTED_CARRIES_H

/*
 * A program's thread that goes to sleep in the kernel's code in its compartment, and leaves its processor with
 * nothing to run, carries that processor: it goes on as the processor's idle task there, and its own thread of
 * the host's waits for what the idle task waits for. Whoever wakes the task wakes that thread, which goes on to
 * its program, and the processor's own thread, which waits for the program's, is never up (kernel/carries.c).
 */

#include <linux/types.h>

/* What the host's words say of a processor (HOSTED_ASKS_SLEEPS). Any but 0 is a processor that sleeps. */
#define HOSTED_SLEEPS_ITSELF	1UL	/* the processor's own thread does */
#define HOSTED_SLEEPS_CARRIED	2UL	/* a program's thread does, for it */
#define HOSTED_SLEEPS_WOKEN	3UL	/* that thread was rung, and nobody rings it again */

/* What `carried` in thread_struct says. */
#define HOSTED_CARRIED_NOT	0U
#define HOSTED_CARRIED		1U	/* the task's thread carries the processor `carried_on` */
#define HOSTED_CARRIED_WANTED	2U	/* and somebody waits until it does not */

/*
 * The host's thread is to wait on what is rung with this number: in struct hosted_door's `clock`, above the 1
 * that the clock says there.
 */
#define HOSTED_DOOR_WAITS	2UL

struct task_struct;
struct hosted_door;

#if defined(CONFIG_HOSTED_X86_64) && defined(CONFIG_HOSTED_DOOR) && defined(CONFIG_HOSTED_LOCK_WAIT)
#define HOSTED_CARRIES

/*
 * Whether the processor goes from `from` to `to` without leaving the compartment: to its idle task, as the
 * thread begins to carry it, or from there back to the thread's own task. Called with interrupts off, right
 * before the switch.
 */
bool hosted_switches_inside(struct task_struct *from, struct task_struct *to);
/* The current task was switched to. */
void hosted_switched(void);
/* Returns once the thread of `task` carries no processor: what the kernel has of the task is whole then. */
void hosted_carried_home(struct task_struct *task);
/* The idle task's wait in a compartment. False, with nothing done, where the host is to be asked. */
bool hosted_idles_inside(void);
/* The door of the thread that runs this code: the current task's, or whose thread carries the processor. */
struct hosted_door *hosted_door_here(void);
/* The task whose thread carries `cpu`, or NULL. It is there for whoever has interrupts off. */
struct task_struct *hosted_carrier(unsigned int cpu);
/* In a compartment: whether `cpu`, for which an interrupt was just written, is woken by the thread that carries it. */
bool hosted_wakes_carrier(unsigned int cpu);
/*
 * What hosted_ring() is given to wake the thread that carries `cpu`, 0 for none. Read behind
 * hosted_wakes_carrier(): where the processor's own thread went on with it since, that has the interrupt.
 */
unsigned long hosted_near_of(unsigned int cpu);
/*
 * The current task's thread left the kernel's code while it carried the processor, at `ip` with its stack at
 * `sp`. True when that was still or again the task's own work. Otherwise the processor goes on as its idle task,
 * and this returns false in the task once its call is over, on whichever processor that is.
 */
bool hosted_carried_own(unsigned long ip, unsigned long sp);
#else
static inline bool hosted_switches_inside(struct task_struct *from, struct task_struct *to)
{
	return false;
}
static inline void hosted_switched(void) { }
static inline void hosted_carried_home(struct task_struct *task) { }
static inline bool hosted_idles_inside(void)
{
	return false;
}
static inline struct task_struct *hosted_carrier(unsigned int cpu)
{
	return NULL;
}
static inline bool hosted_wakes_carrier(unsigned int cpu)
{
	return false;
}
static inline unsigned long hosted_near_of(unsigned int cpu)
{
	return 0;
}
static inline bool hosted_carried_own(unsigned long ip, unsigned long sp)
{
	return true;
}
#define hosted_door_here()	(&current->thread.door)
#endif

#endif
