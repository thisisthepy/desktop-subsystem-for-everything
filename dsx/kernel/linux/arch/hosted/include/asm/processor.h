/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_PROCESSOR_H
#define _ASM_HOSTED_PROCESSOR_H

#include <linux/types.h>
#include <asm/page.h>
#include <asm/ptrace.h>
#include <asm/vdso/processor.h>

/* What a thread has of the host's processor beside its registers. */
#ifdef CONFIG_HOSTED_ARM64
#include <asm/processor_arm64.h>
#else
#include <asm/processor_x86_64.h>
#endif

/*
 * A guest process has the addresses the host's compartments give it, which the host says
 * when it starts the kernel. It lives in its compartment, apart from the kernel's addresses,
 * so nothing of the kernel's has to fit above it.
 */
#ifndef __ASSEMBLY__
extern unsigned long hosted_user_start;
extern unsigned long hosted_user_end;
#endif
#define TASK_SIZE		hosted_user_end
#define TASK_SIZE_MAX		TASK_SIZE
#define STACK_TOP		TASK_SIZE
#define STACK_TOP_MAX		TASK_SIZE
/*
 * Where the mappings of a program begin when they grow up: at a third of the addresses, as on
 * x86-64, or at a quarter, as on ARM64. x86-64 also has a rule of its own for which way they grow
 * (mm/places_x86_64.c).
 */
#ifdef CONFIG_HOSTED_ARM64
#define TASK_UNMAPPED_BASE	PAGE_ALIGN(TASK_SIZE / 4)
#else
#define TASK_UNMAPPED_BASE	PAGE_ALIGN(TASK_SIZE / 3)
#define HAVE_ARCH_PICK_MMAP_LAYOUT 1
#endif

#ifndef __ASSEMBLY__

#include <asm/door.h>
#include <asm/touched.h>

struct mm_struct;
struct page;
struct task_struct;
struct perf_event;

/* The words of a set of calls, a bit for each by its number up to 512. */
#define HOSTED_NARROWED_WORDS	8

/* From where to where a task mapped pages, and nothing while `start` is not before `end`. */
struct hosted_mapped {
	unsigned long start, end;
	/* It reads a page of a file, and may enter those around it as well. */
	bool around;
};

/*
 * From where to where a task changed the tables of `mm` so that a process has less of its memory, since
 * it told the host of such changes last (mm/space.c). `mm` is NULL while there are none.
 */
struct hosted_gather {
	/* In the list of `mm`, with its number there: a later one has a higher number. */
	struct list_head node;
	unsigned long number;
	struct mm_struct *mm;
	unsigned long start, end;
};

/* As many bytes as new pages of a run lie side by side, and one call of the host's copies. */
#define HOSTED_RUN_BYTES	(64UL << 10)
/* As many as lie side by side where the program is about to use, or asked for, more than that. */
#define HOSTED_RUN_MOST		(2UL << 20)

/*
 * Pages in a row that the kernel brings to a process in one go, as it is about to write all of them
 * (mm/uaccess.c) or as the process asked for all of them (mm/ranges.c). The host is told of them once,
 * after the last.
 */
struct hosted_run {
	/* What the host was not told of yet. */
	struct hosted_mapped mapped;
	/* Where the run's pages are. The host is told at once of any other that the task enters. */
	unsigned long from, to;
	/* How many new pages the run may still want, the one that is being brought among them. */
	unsigned long wanted;
	/* New pages that lie side by side, for the next ones of the run, and how many are left of them. */
	struct page *pages;
	unsigned long left;
	/* How many new pages came. */
	unsigned long came;
};

#ifdef CONFIG_HOSTED_TEST_SPENT
/* How a task's wait ended: by another task, a timer or another interrupt, or it was a call of the host. */
enum hosted_woken {
	HOSTED_WOKEN_TASK,
	HOSTED_WOKEN_TIMER,
	HOSTED_WOKEN_INTERRUPT,
	HOSTED_WOKEN_HOST,
};

/* As long as a task's name is (TASK_COMM_LEN), which is known only once a task is. */
#define HOSTED_TASK_NAME	16

struct hosted_waiter {
	pid_t pid;
	pid_t process;
	/* What it asked the kernel for, as thread_struct's `asks`. */
	unsigned int asks;
	char name[HOSTED_TASK_NAME];
	char process_name[HOSTED_TASK_NAME];
};

/*
 * Where a thread is between its program's code and the kernel's in its compartment, on the counter of
 * kernel/spent.c: when the kernel's code began, and when it went back to the program. 0 for not known.
 */
struct hosted_inside_times {
	u64 entered;
	u64 returned;
	/* What the thread came for, a row of kernel/spent.c. */
	unsigned int row;
};

struct hosted_waiting {
	/* When it began to sleep within a request; 0 when it does not. */
	u64 began;
	u64 woken;
	unsigned int asks;
	enum hosted_woken how;
	struct hosted_waiter by;
};
#endif

struct thread_struct {
	/* Where the task's kernel stack stood when the task was switched away from. */
	unsigned long sp;
	/* The guest process's registers. A kernel thread has none. */
	struct pt_regs regs;
	/*
	 * The rest of what the host hands over with the registers, right after them: the host
	 * reads on (HOSTED_REGISTERS words in all).
	 */
	HOSTED_THREAD_AFTER_REGS
	/* The host's name for the thread that runs the guest process's code; 0 before it runs. */
	unsigned long guest;
	/*
	 * The registers above are all the thread's now. When it leaves for a system call the
	 * host hands over the call alone, and the rest is fetched by whoever needs it
	 * (hosted_regs_whole).
	 */
	bool whole;
	/* The kernel changed the registers: the thread runs on with exactly them. */
	bool changed;
	/* The task compacts memory, and walks the records of pages without the zone's lock (mm/records.c). */
	bool walks;
	/* The page the task allocates is for the process alone, and stays out of the kernel's. */
	bool leaves_page;
	/* The task fills new pages of its process's with others of its (UFFDIO_COPY, mm/own.c). */
	bool fills_pages;
	/* The page of its process's piece that it filled last, which the program does not have yet (mm/own.c), or 0. */
	unsigned long filled;
	/*
	 * The task handles a fault of the process's own on an anonymous mapping: a large folio
	 * of movable pages it allocates meanwhile is that process's memory (mm/own.c).
	 */
	bool leaves_large;
	/* The thread left for a system call and has not run on since. */
	bool in_syscall;
	/* The task mounts an ext4 from a device that nobody can write (fs/queue.c). */
	bool fills_read_only;
	/* An interrupt broke the thread's own code off, and is being handled. */
	bool broken_off;
	/* The trap flag in the registers is a debugger's doing, not the program's. */
	bool stepped;
	/*
	 * The host has the thread run before others until it leaves its compartment, as somebody waits for a
	 * lock that it has: it does so at the end of what it is at there (kernel/lock_wait.c).
	 */
	bool wanted;
	/*
	 * The new pages that the task took last of its process's piece of them, side by side, by their bytes in
	 * the kernel's memory (mm/own.c). Whoever takes another one or a page from elsewhere begins anew.
	 */
	unsigned long room_from, room_to;
	/*
	 * The task handles a fault, and the host is told of what it enters in the tables once their
	 * lock is free, of all of it together (hosted_space_mapped()). NULL while it does not.
	 */
	struct hosted_mapped *mapped;
	/* The run of pages that the task is bringing, NULL while it brings none. */
	struct hosted_run *run;
	/* What the task took from a process and has yet to tell the host of. */
	struct hosted_gather gather;
	/*
	 * The page that the task handles a fault of, 0 when it handles none, and whether the host was told
	 * of it as the kernel entered it in the tables (hosted_space_around()).
	 */
	unsigned long touched;
	bool touched_told;
	/* The part of a file that the task is not to wait for, as it holds locks for a fault (fs/pieces.c). */
	struct pieces_wanted *pieces_wanted;
	/* The pieces of such files that the task uses, and whether it handles a fault in one (fs/pieces.c). */
	struct pieces_use {
		struct pieces *pieces;
		unsigned long first, last;
	} pieces_uses[3];
	bool pieces_fault;
	/* What the task handles a fault in, its own process's or another's, NULL when it handles none. */
	struct vm_area_struct *faulted;
	/* The thread's way into the kernel's code in its compartment (kernel/door.c). */
	struct hosted_door door;
	/* The lock of tasks that the task waits for, with what kind it is in its lowest bits, or 0. */
	unsigned long sleeps_for;
	/*
	 * Whether the task's thread carries a processor, HOSTED_CARRIED or one of those beside it, and which one
	 * (kernel/carries.c).
	 */
	u32 carried, carried_on;
	/*
	 * The thread may have left what its call reads first with the call (mm/uaccess.c), and how often
	 * the task had been switched away from when the call began.
	 */
	bool inputs;
	unsigned long inputs_since;
	/*
	 * Sends the pages a plain get_user_pages() of the task brought home when the task returns
	 * to its program (mm/own.c), armed when home_armed.
	 */
	struct callback_head home_work;
	bool home_armed;
	/* A page was held still then: the task looks again after its program ran. */
	bool home_left;
	/*
	 * The pages that hold the extended state a new thread starts with, its maker's, and its
	 * length there. 0 once the thread has it.
	 */
	unsigned long extended;
	unsigned long extended_length;
	/*
	 * The thread's last exception, and a debugger's breakpoints of it, as the processor has
	 * them.
	 */
	HOSTED_THREAD_CPU
	/*
	 * Where the host's kernel carries out some calls itself (kernel/pass.c).
	 *
	 * The calls the thread's seccomp filters may refuse, which never pass for it, a bit for
	 * each by its number, and all when that is every call. told: the host's thread knows.
	 */
	unsigned long pass_narrowed[HOSTED_NARROWED_WORDS];
	bool pass_all;
	bool pass_told;
	/* The thread is in a time namespace: its calls that name a time on its clock come here. */
	bool pass_timed;
	/* What hosted_pass_changes said when the thread's call began. */
	unsigned long pass_changes;
	/* The seccomp filter the call is adding, as the thread gave it when the call began. */
	void *pass_filter;
	/*
	 * A file of the host's GPU (kernel/device.c) that the call is made again for, by the host's
	 * kernel: the host's number for it, the rights it passes with and the request, 0 for none.
	 */
	void *pass_device;
	unsigned long pass_object;
	unsigned long pass_device_rights;
	unsigned int pass_command;
	/* Where the host's own pages of the thread are (mm/host.c); 0 for none. */
	unsigned long host_pages;
	/* The task counts among those that run the code of its address space (kernel/ending.c). */
	unsigned int lives;
	/* The address space that the task's host thread was made in (mm/space.c); NULL without one. */
	struct mm_struct *guest_mm;
	/*
	 * Limits on processor time (kernel/limits.c): whether the host's thread runs the program by
	 * itself (HOSTED_AWAY), and what is kept for a process that has a limit, with its first
	 * thread, NULL until then.
	 */
	int away;
	struct hosted_limits *limits;
	/*
	 * The time of the host's thread while the task waits for it (kernel/ran.c): `absence` is odd
	 * meanwhile, and another number each time. `counted` is what was counted of the time already, in
	 * the program's own code and in the host's kernel, because somebody looked. `looked` is with the
	 * process's first thread: what the host's clock of the process said when all of it was counted.
	 */
	unsigned long absence;
	u64 counted[2];
	u64 looked;
#ifdef CONFIG_HOSTED_TOUCHED
	/* What the task touches of the kernel's memory in its visit (mm/touched.c). */
	struct hosted_touched_visit touches;
#endif
	/*
	 * How often the task had been switched away from when the host was given what is unused of its
	 * kernel stack (mm/stacks.c).
	 */
	unsigned long stack_given;
#ifdef CONFIG_HOSTED_TEST_SPENT
	/* Whose time the kernel's calls of the host are counted as (kernel/spent.c), 0 for nobody's. */
	unsigned int asks;
	/* When it began that, and when the one began that the log told of as it lasted (kernel/waits.c). */
	u64 asks_since;
	u64 asks_told;
	/* The task's sleep (kernel/waits.c). */
	struct hosted_waiting waiting;
	/* When it came and went between its program's code and the kernel's (kernel/spent.c). */
	struct hosted_inside_times inside_times;
#endif
};

/* What `away` is: also when the thread's time is waited for as it runs. */
#define HOSTED_HERE		0
#define HOSTED_AWAY		1
#define HOSTED_AWAY_OWED	2

/*
 * The pages the host writes a thread's extended state into: more than any area takes. The
 * largest is of a processor that multiplies matrices (AMX), about 11 KiB.
 */
#define HOSTED_EXTENDED_ORDER	2

#define HOSTED_EXTENDED_MOST	(PAGE_SIZE << HOSTED_EXTENDED_ORDER)

struct ksignal;
/* Makes the thread go on in the signal's handler. 0, or why the frame could not be made. */
int hosted_signal_frame(struct ksignal *signal, struct pt_regs *regs);

/* Make every register of `task`, the current one or one that is stopped, what its thread holds. */
void hosted_regs_whole(struct task_struct *task);
/*
 * For the current task, the general registers alone, its stack pointer and its program's place among them. The
 * kernel's code in the program's compartment has them all, and does not leave it for them.
 */
void hosted_regs_general(void);
/* The same, and the thread will run on with what the caller writes to them. */
void hosted_regs_change(struct task_struct *task);
/* Where a task goes to run its guest process's code, and stays until the process ends. */
void hosted_guest(void) __attribute__((noreturn));

/* What a thread's leaving its code means on the host's processor (kernel/guest_<cpu>.c). */
struct hosted_left;
/* Whether a system call reads registers the host does not hand over with it. */
bool hosted_syscall_needs_registers(long number);
/* The thread may have left what the call in `regs` reads first with it (mm/uaccess.c). */
void hosted_inputs_begin(struct pt_regs *regs);
/* The thread left for a system call, whose number and arguments the host wrote. */
void hosted_syscall_enter(struct pt_regs *regs);
/* Writes to `regs` that the system call is made again, or restart_syscall in its place. */
void hosted_syscall_again(struct pt_regs *regs, bool restart_block);
/* Has the current thread do so, with every other register as it has it. */
void hosted_call_again(bool restart_block);
/* The thread did not leave for a system call. */
void hosted_no_syscall(struct pt_regs *regs);
/*
 * The host's kernel carried out call `number` for the thread, and a signal broke it off with
 * `result`: the registers are as if the thread had made it here.
 */
void hosted_syscall_broken(struct pt_regs *regs, unsigned long number, unsigned long result);
/* What a signal's frame says of a touch of memory the kernel could not answer. */
void hosted_note_memory_fault(struct thread_struct *thread, unsigned long address,
			      unsigned int access, bool present);
/* An exception of the processor in the thread's code, which becomes a signal or a probe's. */
void hosted_guest_fault(struct pt_regs *regs, const struct hosted_left *left);
/*
 * Says what the thread was at, and the code there, as it gets `signal` for an exception that code
 * gives only when something is wrong with it, its registers or its memory: `exception` and `about`
 * are the processor's words of it.
 */
void hosted_say_exception(struct pt_regs *regs, int signal, unsigned long exception,
			  unsigned long about);

#define INIT_THREAD	{ }

#define task_pt_regs(task)	(&(task)->thread.regs)
#define KSTK_EIP(task)		instruction_pointer(task_pt_regs(task))
#define KSTK_ESP(task)		hosted_stack_of(task_pt_regs(task))

void start_thread(struct pt_regs *regs, unsigned long ip, unsigned long sp);

struct kernel_clone_args;
/* The registers of a guest process's new thread, a copy of its maker's (process_<cpu>.c). */
void hosted_fork_registers(struct thread_struct *thread, const struct kernel_clone_args *args);
/*
 * What the kernel keeps of a thread's breakpoints beside its record: a new thread has none of its maker's, its
 * host thread begins with none (hosted_debug_none()), and it goes with the record.
 */
void hosted_debug_dup(struct thread_struct *thread);
void hosted_debug_none(struct thread_struct *thread);
void hosted_debug_release(struct thread_struct *thread);
/* A program takes the place of the one `task` ran: its thread pointers go with it. */
void hosted_thread_flush(struct task_struct *task);
unsigned long __get_wchan(struct task_struct *task);

#endif /* __ASSEMBLY__ */

#endif
