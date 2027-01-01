/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_DOOR_H
#define _ASM_HOSTED_DOOR_H

/*
 * The way of a program's thread into the kernel's code in its own compartment (kernel/door.c). It
 * is made of memory of the kernel's alone, so the kernel's process goes on from there with whatever
 * the thread did not finish.
 */

/* What `state` says: the thread runs its program, runs the kernel's code, or left that in the middle. */
#define HOSTED_DOOR_USER	0
#define HOSTED_DOOR_INSIDE	1
#define HOSTED_DOOR_OUTSIDE	2

/* What the words are: the registers in the order the host has them, and the rest behind them. */
#ifdef CONFIG_HOSTED_ARM64
/* x0 to x30, and behind the state the syndrome and the address of an exception. */
#define HOSTED_DOOR_SP		31
#define HOSTED_DOOR_IP		32
#define HOSTED_DOOR_FLAGS	33
#define HOSTED_DOOR_TP		36
#define HOSTED_DOOR_WORDS	37
#else
#define HOSTED_DOOR_SP		4
#define HOSTED_DOOR_IP		16
#define HOSTED_DOOR_FLAGS	17
#define HOSTED_DOOR_FSBASE	20
#define HOSTED_DOOR_GSBASE	21
#define HOSTED_DOOR_WORDS	22
#endif

/* The end of the thread's registers on its kernel stack, below that stack's own end. */
#define HOSTED_DOOR_STACK	(2048 + 8)
/* The same on ARM64, whose stack pointer is at a multiple of 16. */
#define HOSTED_DOOR_STACK_ARM64	2048

/*
 * What the host keeps of the thread, for its way in and out, begins at GS while the kernel's code runs in
 * the compartment, and on ARM64 where TPIDR_EL1 says. This word of it has the thread leave before the
 * program goes on: the host has the same in its door_x86_64.rs and door_aarch64.rs (Slot::asked,
 * ASKED_CHANGES).
 */
#define HOSTED_SLOT_ASKED	96
#define HOSTED_ASKED_CHANGES	4
/*
 * What hosted_ring() is given in place of a processor's number to have the program's process apply all that is
 * queued for it. No computer has as many processors.
 */
#define HOSTED_RINGS_CHANGES	1073741824
/*
 * Where the kernel's code goes to leave the compartment by itself, on x86-64 (Doorway::out): 0xffffff8000003200,
 * in the numbers that the host reads here.
 */
#define HOSTED_DOOR_OUT		18446743523953750528
/* Where hosted_ring() says what it rings with, on x86-64 (Slot::code). */
#define HOSTED_SLOT_RINGS	0
/* Where the function of the host's that rings a processor is, on ARM64 (Slot::ring). */
#define HOSTED_SLOT_RING	112
/* The number of the kernel's own tables in a compartment (its ASID), on ARM64. */
#define HOSTED_KERNEL_SPACE	1

#ifndef __ASSEMBLY__

#include <linux/types.h>

struct hosted_door {
	/* The host writes this one and the words, and has them side by side. */
	u32 state;
	/* The kernel's process went on with the call: its end is there and not in the compartment. */
	u32 taken;
	/* The kernel's registers when its code left the compartment. */
	unsigned long words[HOSTED_DOOR_WORDS];
	/* Where the stack of whoever took the call over stands. */
	unsigned long back;
	/*
	 * Set by code that leaves the compartment only because the processor does not say how its counter
	 * goes with the host's. The host clears it, and has the processor say it once this came often.
	 */
	unsigned long clock;
	/*
	 * The thread waits for the lock of its queue of changes or has it (mm/queue.c). Who has
	 * that lock is waited for by the host's part of the kernel's process, with things held that
	 * bringing a piece of the kernel's memory to the program's process needs. So none is brought
	 * meanwhile: the thread leaves, and is done with the lock in the kernel's process.
	 */
	unsigned int turn;
	/*
	 * The call took something of the program's memory away, which nobody else's code has: the thread
	 * leaves its compartment at the end of the call, and its process does it before the program goes
	 * on. Only what ends in the compartment looks at this: the kernel's process has a thread do so
	 * anyway before it runs on.
	 */
	unsigned int owes;
	/*
	 * On the host's counter, for a kernel made to be measured: when the host last had the program's own code
	 * go on, and when the thread last left its compartment, for whatever. A host that is not made for that
	 * writes neither, and 0 is for not known.
	 */
	unsigned long resumed, left;
	/* The call reads and writes nothing of the program's memory after it changed that (`owes`). */
	bool changes_only;
	/*
	 * What the pages of a program's lost or gained by the call so far, as HOSTED_ACCESS_* of what the
	 * host knows, and in `lost` a bit for what is more than that (mm/space.c).
	 */
	unsigned int lost, gained;
	/*
	 * From where to where the call takes away what the program has of files and for itself alone, both 0
	 * for a call that does anything else (kernel/door.c).
	 */
	unsigned long takes_from, takes_to;
	/*
	 * x86-64: the last flush of the kernel's own mappings that the thread's processor forgot them for
	 * (mm/shown.c), or -1 for none yet. ARM64 has that of the whole compartment (asm/mmu.h).
	 */
	long forgot;
};

/* The host reads it there. */
#define HOSTED_DOOR_TURN	(8 + 8 * HOSTED_DOOR_WORDS + 16)
_Static_assert(__builtin_offsetof(struct hosted_door, turn) == HOSTED_DOOR_TURN,
	       "the host looks elsewhere for whether a thread has the lock of its queue");

#define HOSTED_DOOR_RESUMED	(HOSTED_DOOR_TURN + 8)
_Static_assert(__builtin_offsetof(struct hosted_door, resumed) == HOSTED_DOOR_RESUMED,
	       "the host writes elsewhere when a program goes on");

struct hosted_host;
struct pt_regs;

/* A call of the current task's thread (kernel/guest.c), with `regs` as the thread's. */
void hosted_guest_syscall(struct pt_regs *regs);
/* Its touch of `address`, which `detail` says as HOSTED_LEFT_MEMORY does (kernel/guest.c). */
void hosted_guest_memory(struct pt_regs *regs, unsigned long address, unsigned long detail);

/*
 * In a compartment, as the thread is about to go back to its program: has a handler of the program's begin for
 * a signal of the current task's. False, with nothing done, where the kernel's process is to see to it.
 */
bool hosted_signals_inside(void);

struct task_struct;
#ifdef CONFIG_HOSTED_TEST_ONE_PROCESSOR
/*
 * This processor waits in the host for the thread of `task` from here on, which runs the kernel's code in its
 * compartment in the processor's place, or NULL once it is back (kernel/one_processor.c).
 */
void hosted_test_lends(struct task_struct *task);
#else
static inline void hosted_test_lends(struct task_struct *task)
{
}
#endif

#ifdef CONFIG_HOSTED_DOOR
/* As the kernel begins: it reads a copy of the host's table where a compartment has none. */
void hosted_inside_begins(const struct hosted_host *host);
/* The program's calls of the current task enter the kernel's code in the compartment from here on. */
void hosted_door_open(void);
/*
 * The current task's thread left the kernel's code in the middle of a call, which goes on here to its
 * end. Its interrupts were on with `irqs_on`; they are off when this is called and when it returns.
 * False when what the thread left is nothing the kernel can go on with.
 */
bool hosted_went_outside(unsigned long irqs_on);
/* In a compartment: goes on in the kernel's process, from here to the end of the call. */
void hosted_go_outside(void);
/*
 * In a compartment: has `cpu`, which sleeps, take `interrupt`, with the program's process alone waking
 * it. False when that cannot be done here, and the host is to be asked.
 */
bool hosted_inside_send(unsigned int cpu, unsigned long interrupt);
/*
 * The code for a thread that was stopped in its program for an interrupt of its processor
 * (INTERRUPTED in the host's door.rs). No page fault's error code or syndrome has this bit.
 */
#define HOSTED_INSIDE_INTERRUPT	(1UL << 63)
/*
 * As a call that makes a task begins in a compartment: keeps the thread's extended state for the new task,
 * so that the host is not asked for it (kernel/process.c). What no task took goes as the call ends.
 */
void hosted_maker_begins(void);
void hosted_maker_ends(void);
/*
 * In a compartment: writes the thread's extended state to `area` as the host does, and returns its length. 0
 * where the host is to be asked (kernel/signal_x86_64.c, kernel/signal_arm64.c).
 */
unsigned long hosted_extended_here(unsigned long area);
/* What is the processor's own of it (kernel/door_x86_64.c, kernel/door_arm64.c). */
struct thread_struct;
/* Finds out what the processor does with a program's memory (asm/inside.h). */
void hosted_door_finds(void);
/* Finds out how the processor lays out the registers of a signal's frame (kernel/signal_x86_64.c). */
void hosted_signal_finds(void);
/* What the processor said of a touch, as HOSTED_ACCESS_*. */
unsigned int hosted_door_access(unsigned long code);
/* Whether the code that goes on at `ip` left by hosted_go_outside(). */
bool hosted_door_went(unsigned long ip);
/* Where the code that left at the first instruction of a function goes on behind it. */
unsigned long hosted_door_caller(const unsigned long *words);
/* Keeps what of the program's registers did not come with its call. */
void hosted_door_rest(struct thread_struct *thread, const unsigned long *words);
/*
 * Writes the registers of code that left at `ip` with its stack at `sp` below that, as the host writes
 * those of code that an interrupt broke off, and says where.
 */
struct pt_regs *hosted_door_record(const unsigned long *words, unsigned long ip, unsigned long sp);
/* The kernel's side of kernel/inside_x86_64.S and kernel/inside_arm64.S. */
struct hosted_door *hosted_inside_work(struct pt_regs *at);
struct hosted_door *hosted_inside_touch(struct pt_regs *at, unsigned long code, unsigned long address);
#else
static inline void hosted_inside_begins(const struct hosted_host *host) { }
static inline void hosted_door_open(void) { }
static inline bool hosted_went_outside(unsigned long irqs_on) { return false; }
static inline void hosted_go_outside(void) { }
static inline bool hosted_inside_send(unsigned int cpu, unsigned long interrupt) { return false; }
#endif

#endif /* __ASSEMBLY__ */

#endif
