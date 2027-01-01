/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_PROCESSOR_ARM64_H
#define _ASM_HOSTED_PROCESSOR_ARM64_H

/*
 * The guest process's thread pointers, which follow its registers: TPIDR_EL0, which the code
 * writes itself, and TPIDR2_EL0, which a processor with SME has.
 */
#define HOSTED_THREAD_AFTER_REGS					\
	unsigned long tp_value;						\
	unsigned long tp2_value;

/* struct pt_regs, then TPIDR_EL0 and TPIDR2_EL0. */
#define HOSTED_REGISTERS	38

/* The most breakpoints and watchpoints an ARM64 processor has. */
#define HOSTED_BREAKPOINTS_MOST	16
#define HOSTED_WATCHPOINTS_MOST	16

/*
 * What guest_debug gives a thread: each breakpoint's address and control (DBGBVR, DBGBCR), then
 * each watchpoint's (DBGWVR, DBGWCR), as many as HOSTED_*_MOST, in pairs.
 */
#define HOSTED_DEBUG_WORDS	(2 * (HOSTED_BREAKPOINTS_MOST + HOSTED_WATCHPOINTS_MOST))

/*
 * The thread's pointer authentication keys, each low then high in the order APIA, APIB, APDA,
 * APDB and APGA, as guest_keys gives them to the thread's host thread.
 */
#define HOSTED_KEY_WORDS	10

/*
 * The thread's last exception as a signal's frame shows it (esr_context): what the processor
 * said of it (ESR, fault_code) and the address it was about (FAR, fault_address).
 *
 * What breakpoints and watchpoints the thread has or had (debugged), NULL for a thread that never had one,
 * as nearly none has. It would be 768 bytes in the record of each. debug_any: whether any of what its host
 * thread has is on (kernel/hw_breakpoint_arm64.c), and never without `debugged`. debug_skip: the thread runs one
 * instruction with none of them on, past a breakpoint or a watchpoint of perf's that it met.
 * debug_hit: a debugger's breakpoint or watchpoint was met, and is the debugger's signal.
 *
 * Its pointer authentication keys (keys), which of APIA, APIB, APDA and APDB sign and
 * authenticate (keys_enabled, as PR_PAC_APIAKEY to PR_PAC_APDBKEY), and whether its host thread
 * has them (keys_given). tagged_given: whether the host's kernel takes tagged addresses from its
 * host thread, where that kernel carries out calls itself. sve_inherit: PR_SVE_VL_INHERIT, which a new program keeps.
 */
#define HOSTED_THREAD_CPU						\
	unsigned long fault_address;					\
	unsigned long fault_code;					\
	struct hosted_debugged *debugged;				\
	bool debug_any;							\
	bool debug_skip;						\
	bool debug_hit;							\
	unsigned long keys[HOSTED_KEY_WORDS];				\
	unsigned long keys_enabled;					\
	bool keys_given;						\
	bool tagged_given;						\
	bool sve_inherit;

#ifndef __ASSEMBLY__
struct pt_regs;
struct perf_event;

/*
 * A debugger's breakpoints and watchpoints of a thread, as ptrace's NT_ARM_HW_BREAK and
 * NT_ARM_HW_WATCH set them, and what the thread's host thread has. It is there from the first one on,
 * until the task's record goes.
 */
struct hosted_debugged {
	struct perf_event *ptrace_bps[HOSTED_BREAKPOINTS_MOST];
	struct perf_event *ptrace_wps[HOSTED_WATCHPOINTS_MOST];
	unsigned long given[HOSTED_DEBUG_WORDS];
};

struct thread_struct;

/*
 * Has the thread have the place for its breakpoints (struct hosted_debugged). Only the thread itself and the
 * debugger that has it stopped ask. False without memory, which `flags` can rule out.
 */
bool hosted_debug_place(struct thread_struct *thread, gfp_t flags);

/*
 * Does the system register instruction a program's code trapped on, as ARM64's Linux does for
 * the ID registers a program may read: the host processor's own values (kernel/cpu_arm64.c).
 * False when it is not one of those.
 */
bool hosted_emulate_system(struct pt_regs *regs, unsigned long esr);

/*
 * A thread that runs one instruction at a time (TIF_SINGLESTEP) runs each with PSTATE.SS set,
 * which the processor clears when it leaves the thread's code: it is set again before each run
 * (kernel/ptrace_arm64.c).
 */
void hosted_step_prepare(struct pt_regs *regs);

struct task_struct;
/*
 * A state (PSTATE) given by a program or its debugger, as a program may have it: EL0 with no
 * exception masked, stepping exactly while the thread steps (kernel/signal_arm64.c).
 */
u64 hosted_user_pstate(struct task_struct *task, u64 pstate);

/*
 * The thread's pointer authentication keys, which a new program gets afresh and a new thread
 * gets from its maker, go to its host thread before it runs once they changed
 * (kernel/abi_arm64.c).
 */
void hosted_keys_new(struct task_struct *task);
void hosted_keys_prepare(struct task_struct *task);

/*
 * A thread that may pass tagged addresses to system calls may pass them to those the host's
 * kernel carries out itself too: that kernel is told before the thread runs once the program
 * changed it (kernel/abi_arm64.c).
 */
void hosted_tagged_prepare(struct task_struct *task);

/*
 * What prctl() answers on ARM64 (kernel/abi_arm64.c), as ARM64's Linux does on a processor with
 * what the host's has and its compartments give: pointer authentication, SVE, and the tagged
 * address ABI. SME is not given (kernel/cpu_arm64.c), so its calls fail as they do without it.
 */
long hosted_pac_reset_keys(struct task_struct *task, unsigned long keys);
long hosted_pac_set_enabled_keys(struct task_struct *task, unsigned long keys,
				 unsigned long enabled);
long hosted_pac_get_enabled_keys(struct task_struct *task);
#define PAC_RESET_KEYS(task, keys)		hosted_pac_reset_keys(task, keys)
#define PAC_SET_ENABLED_KEYS(task, keys, enabled) \
	hosted_pac_set_enabled_keys(task, keys, enabled)
#define PAC_GET_ENABLED_KEYS(task)		hosted_pac_get_enabled_keys(task)

int hosted_sve_set_vl(unsigned long arg);
int hosted_sve_get_vl(void);
#define SVE_SET_VL(arg)		hosted_sve_set_vl(arg)
#define SVE_GET_VL()		hosted_sve_get_vl()

long hosted_set_tagged_addr_ctrl(struct task_struct *task, unsigned long arg);
long hosted_get_tagged_addr_ctrl(struct task_struct *task);
#define SET_TAGGED_ADDR_CTRL(arg)	hosted_set_tagged_addr_ctrl(current, arg)
#define GET_TAGGED_ADDR_CTRL()		hosted_get_tagged_addr_ctrl(current)

#endif

#endif
