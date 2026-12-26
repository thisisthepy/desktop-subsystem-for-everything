/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_MMU_H
#define _ASM_HOSTED_MMU_H

#include <linux/atomic.h>
#include <linux/spinlock_types.h>
#include <linux/types.h>

struct hosted_leave;
struct hosted_touched;
struct hosted_walks;
struct hosted_program_name;
struct mm_struct;
struct task_struct;
struct xarray;

/*
 * What the host keeps for one address space of guest processes: the memory attached to
 * their compartments. The kernel only holds it and hands it back to the host's calls.
 */
typedef struct {
	/*
	 * Held from reading the tables to telling the host of what they say. Without it a
	 * processor could tell of a page it read just before another took it away and said so,
	 * and the host would attach a page the kernel has given to something else.
	 */
	spinlock_t lock;
	/*
	 * Under the lock: the tasks that changed the tables and have not told the host of it yet, each
	 * with where (struct hosted_gather), in the order in which they began, and how many ever did.
	 */
	struct list_head gathers;
	unsigned long gathered;
	/* The host's name for the address space; 0 for one that holds no guest process. */
	unsigned long space;
	/* The pages the kernel gave the host with the space, to free when the space ends. */
	unsigned long queue;
	/*
	 * What the space is still there for: one for the address space's users together, and one for
	 * each host thread of a task's in it. The space ends as it comes to 0 (mm/space.c).
	 */
	atomic_t needed;
	/* Whether a process was made by fork from this one, and may share pages with it. */
	bool forked;
	/* Nobody uses the address space any more, and the host's process has nothing of it. */
	bool emptied;
	/*
	 * The task that makes a process by fork from this one, once the host was told that nothing the
	 * two share is written any more (mm/space.c), until that holds. NULL otherwise.
	 */
	struct task_struct *forking;
	/*
	 * Whether the process is a child made by fork whose maker had a device's memory mapped, and
	 * has yet to have it mapped too (kernel/device.c).
	 */
	bool devices_due;
	/*
	 * Whether a driver of the host's may hold pages it has, more than this kernel knows of
	 * (mm/own.c).
	 */
	bool device_holds;
	/* The pieces of memory that hold its pages alone (mm/own.c), under their own lock. */
	struct list_head pieces;
	/* Its pages that a plain get_user_pages() took and that are held (mm/own.c), or NULL. */
	struct xarray *held;
	/* Where the program writes new memory from one end to the other (mm/walks.c), or NULL. */
	struct hosted_walks *walks;
	/*
	 * The descriptors whose calls the host's kernel carries out for the process, where it
	 * does (kernel/pass.c). NULL until the first is passed.
	 */
	struct hosted_passes *passes;
	/*
	 * The commands of membarrier() that the process registered itself with, where the host's
	 * kernel carries barriers out (kernel/pass.c): bit n is command 1 << n. A process made by
	 * fork has its maker's, and a new program none.
	 */
	unsigned long barriers;
	/*
	 * Where the host's own pages of the process are (mm/host.c), 0 for none. Before a program
	 * is loaded into a space that a host process goes on with, where they were for the old
	 * program, which the new one has them at too: the host's code runs there.
	 */
	unsigned long host_at;
	/* The pages of its own it had when it ended (mm/small.c), 0 until then. */
	unsigned long had;
#ifdef CONFIG_HOSTED_ARM64
	/* The last flush of the kernel's mappings that its compartment knows of (mm/shown.c). */
	long forgot;
#endif
	/* Where [vdso] is (vdso/vma.c). */
	unsigned long vdso;
	/* What the host was last told the process is (mm/state.c), HOSTED_STATE_FRONT at first. */
	unsigned long state;
	/*
	 * What `state` comes from: what the guest itself says of the process, and how many calls of
	 * processes in front wait for its answer (mm/calls.c). The lock is held while the host is
	 * told.
	 */
	unsigned long own;
	atomic_t callers;
	spinlock_t telling;
#ifdef CONFIG_HOSTED_TOUCHED
	/* The kernel's memory that was touched for the process (mm/touched.c), or NULL. */
	struct hosted_touched *touched;
#endif
	/*
	 * Whether the host has a process ready for the next child of the program's, and is to hear
	 * when the program waits without one (mm/space.c).
	 */
	bool ahead;
	/*
	 * Whose host process may be the next child's of its maker (mm/leave.c). How many filters of system
	 * calls the process began with. As it ends by itself and is like its maker, what it is and that
	 * maker's address space, held; then whether the host keeps its process. And in a maker, under the
	 * lock, what the child was whose process the host kept last. NULL otherwise.
	 */
	int filters;
	struct hosted_leave *leaves;
	struct mm_struct *maker;
	bool goes_on;
	struct hosted_leave *kept;
#ifdef CONFIG_HOSTED_PROGRAM_NAMES
	/* The name the process goes by for the host (kernel/program.c), or NULL. */
	struct hosted_program_name *name;
	/* What it said of the next process it makes by fork: whether anything, and what. */
	struct hosted_program_name *child_name;
	bool child_said;
	bool child_names;
	/* Whether it may say so without being root. */
	bool names;
#endif
} mm_context_t;

/* The pages of memory a space is given for the host's use: 2 to this power. */
#define HOSTED_QUEUE_ORDER	2

#endif
