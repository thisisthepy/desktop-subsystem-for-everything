// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Interrupts: the host process delivers them to the kernel's processors.
 */

#include <linux/atomic.h>
#include <linux/hardirq.h>
#include <linux/init.h>
#include <linux/irq.h>
#include <linux/irq_work.h>
#include <linux/irqflags.h>
#include <linux/preempt.h>
#include <linux/reboot.h>
#include <linux/sched.h>
#include <linux/smp.h>

#include <asm/host.h>
#include <asm/irq_regs.h>
#include <asm/irqflags.h>
#include <asm/program.h>
#include <asm/ptrace.h>
#include <asm/refused.h>
#include <asm/inside.h>
#include <asm/shown.h>
#include <asm/spent.h>
#include <asm/stack.h>

/*
 * The host's words of waiting interrupts, from its table, one for each processor. Nothing waits
 * before the kernel starts, when only the first processor runs.
 */
static unsigned long hosted_irq_none;
unsigned long *hosted_irq_pending = &hosted_irq_none;

struct pt_regs hosted_kernel_regs = HOSTED_KERNEL_REGS_INIT;

/*
 * As a machine's power button: the guest's own program for it ends the programs and writes what
 * is not on the disks yet. Where there is none, the kernel writes what it can and powers off.
 *
 * That takes devices away, which the kernel can do only once it has all of its own, so a press
 * before then counts then. So does what the host asks for when the guest's program does not end it: that
 * the kernel writes and powers off at once (end.c).
 */
#define HOSTED_POWER_PRESSED	1
#define HOSTED_POWER_READY	2
#define HOSTED_POWER_END	4
static atomic_t hosted_power;

static void hosted_power_button(void)
{
	if (atomic_fetch_or(HOSTED_POWER_PRESSED, &hosted_power) & HOSTED_POWER_READY)
		orderly_poweroff(true);
}

static void hosted_power_end(void)
{
	if (atomic_fetch_or(HOSTED_POWER_END, &hosted_power) & HOSTED_POWER_READY)
		hosted_end_now();
}

static int __init hosted_power_ready(void)
{
	int asked = atomic_fetch_or(HOSTED_POWER_READY, &hosted_power);

	if (asked & HOSTED_POWER_END)
		hosted_end_now();
	else if (asked & HOSTED_POWER_PRESSED)
		orderly_poweroff(true);
	return 0;
}
late_initcall_sync(hosted_power_ready);

/* Each interrupt in `waiting`, as on any machine: with interrupts off, inside irq_enter(). */
static void hosted_irq_handle(unsigned long waiting, struct pt_regs *regs)
{
	struct pt_regs *before;

	irq_enter();
	before = set_irq_regs(regs);

	/*
	 * Whoever takes mappings of the kernel's away asks each processor whose thread may be in a compartment, and
	 * takes the answer for one that remembers none of them.
	 */
	if ((waiting & HOSTED_IRQ_CALL) && hosted_is_inside())
		hosted_shown_visit();
	if (waiting & HOSTED_IRQ_STOP)
		hosted_stop_this_cpu();
	if (waiting & HOSTED_IRQ_TIMER)
		hosted_timer_interrupt();
	if (waiting & HOSTED_IRQ_RESCHEDULE)
		scheduler_ipi();
	if (waiting & HOSTED_IRQ_CALL)
		generic_smp_call_function_interrupt();
	if (waiting & HOSTED_IRQ_INPUT)
		hosted_console_input();
	if (waiting & HOSTED_IRQ_WORK)
		irq_work_run();
	if (waiting & HOSTED_IRQ_LINK)
		hosted_link_interrupt();
	if (waiting & HOSTED_IRQ_NETWORK)
		hosted_network_interrupt();
	if (waiting & HOSTED_IRQ_POWER)
		hosted_power_button();
	if (waiting & HOSTED_IRQ_END)
		hosted_power_end();
	if (waiting & HOSTED_IRQ_PRESSURE)
		hosted_pressure_interrupt();
	if (waiting & HOSTED_IRQ_DEVICE)
		hosted_device_interrupt();
	if (waiting & HOSTED_IRQ_GUEST)
		hosted_guest_interrupt();
	if (waiting & HOSTED_IRQ_CLOCK)
		hosted_clock_interrupt();
	if (waiting & HOSTED_IRQ_CENSUS)
		hosted_census_interrupt();
	if (waiting & HOSTED_IRQ_FREEZE)
		hosted_freeze_interrupt();
	if (waiting & HOSTED_IRQ_ROOM)
		hosted_room_came();
	if (waiting & HOSTED_IRQ_LET_GO)
		hosted_let_go_interrupt();
	if (waiting & HOSTED_IRQ_QUEUE)
		hosted_queue_interrupt();
	if (waiting & HOSTED_IRQ_PROGRAM)
		hosted_program_interrupt();
	if (waiting & HOSTED_IRQ_GONE)
		hosted_gone_interrupt();
	if (waiting & HOSTED_IRQ_PIECES)
		hosted_pieces_interrupt();
	if (waiting & HOSTED_IRQ_GOES)
		hosted_goes_interrupt();
#ifdef CONFIG_HOSTED_TEST_SPENT
	if (waiting & HOSTED_IRQ_TASKS)
		hosted_tasks_interrupt();
#endif

	set_irq_regs(before);
	irq_exit();
}

/*
 * Called when the processor takes interrupts again and some wait. More may arrive meanwhile,
 * so it goes round until none waits. Then the task gives way here if another should run, as it
 * does when a machine's interrupt returns to the kernel: a machine's processor takes what waited
 * at the instruction that turns interrupts on. Code that has them off for nearly all of its
 * time, such as a long copy to a process's pages, is interrupted almost only here.
 *
 * The word is found and taken with interrupts off. With them on, the task could be preempted
 * between the two and go on at another processor, where it would take the interrupts of the
 * one it left: that one, waiting for its timer, would never hear of it.
 */
void hosted_irq_deliver_pending(void)
{
	unsigned long waiting;
	struct pt_regs *regs = &hosted_kernel_regs;

	/* What a processor was doing is asked when its time is shared out. */
	if (current->thread.broken_off && !in_interrupt())
		regs = current_pt_regs();
	do {
		hosted_irqs_on = 0;
		barrier();
		waiting = xchg(hosted_irq_mine, 0);
		if (waiting)
			hosted_irq_handle(waiting, regs);
		barrier();
		hosted_irqs_on = 1;
		barrier();
		/* Another processor's word, if the task moves here, only makes it look once more. */
	} while (READ_ONCE(*hosted_irq_mine));
	preempt_check_resched();
}

/*
 * The host brought the processor here from the kernel's own code, which ran with interrupts
 * on, and turned them off (kernel/interrupt_<cpu>.S). `regs` is what that code had. The interrupts
 * are handled, and the task that ran gives way here if another should run, as it does when a
 * machine's interrupt returns to the kernel. It returns with interrupts off, and the code it
 * came from goes on.
 */
/*
 * The way out of an interrupt goes back with the record's stack pointer, and takes the flags
 * and the address below it: one outside the stack the record is on sends the processor
 * somewhere else. Said with the whole record before it happens.
 */
static void __maybe_unused hosted_interrupt_check(struct pt_regs *regs)
{
	unsigned long end = (unsigned long)hosted_stack_end();
	unsigned long sp = hosted_stack_of(regs);
	unsigned long *words = (unsigned long *)regs;
	unsigned int i;

	if (sp > (unsigned long)(regs + 1) && sp <= end)
		return;
	pr_emerg("hosted: interrupt record at %px on processor %d holds stack pointer %#lx, outside its stack (%#lx to %#lx)\n",
		 regs, raw_smp_processor_id(), sp, end - THREAD_SIZE, end);
	for (i = 0; i < sizeof(*regs) / sizeof(unsigned long); i++)
		pr_emerg("hosted: interrupt record word %u: %#lx\n", i, words[i]);
	BUG();
}

asmlinkage __visible void hosted_interrupt(struct pt_regs *regs)
{
	unsigned long waiting;

	while ((waiting = xchg(hosted_irq_mine, 0)) != 0)
		hosted_irq_handle(waiting, regs);
	if (IS_ENABLED(CONFIG_PREEMPTION) && !preempt_count() && need_resched())
		preempt_schedule_irq();
#ifdef __x86_64__
	hosted_interrupt_check(regs);
#endif
}

/*
 * The calling processor has work for when it takes interrupts: at once, if it takes them now,
 * and as soon as it does again if not. Without it the work would wait for the next tick, and
 * what it is for, such as the memory BPF's maps take their elements from, would run out.
 */
void arch_irq_work_raise(void)
{
	unsigned long flags;

	local_irq_save(flags);
	atomic_long_or(HOSTED_IRQ_WORK, (atomic_long_t *)hosted_irq_mine);
	local_irq_restore(flags);
}

/* Where the kernel's own code takes an interrupt (kernel/interrupt_<cpu>.S). */
void hosted_interrupt_entry(void);
void hosted_interrupt_on(void);
void hosted_interrupt_out(void);
void hosted_interrupt_flags(void);
void hosted_interrupt_return(void);

/*
 * No interrupt controller exists here, and no device with an interrupt line. What interrupts
 * the kernel is an event of the host process (a timer that ran out, another processor's
 * request), which arrives through hosted_irq_pending. The host is told where a processor
 * that runs the kernel's own code takes one.
 */
void __init init_IRQ(void)
{
	/*
	 * WebAssembly's code cannot be stopped between two instructions. It takes an interrupt
	 * where it turns them on, where it waits (kernel/switch_wasm.c), and when it is idle.
	 */
	if (IS_ENABLED(CONFIG_HOSTED_WASM))
		return;
	hosted_host->interrupt_entry((unsigned long)hosted_interrupt_entry,
				     (unsigned long)hosted_interrupt_on,
				     (unsigned long)hosted_interrupt_out,
				     (unsigned long)hosted_interrupt_flags,
				     (unsigned long)hosted_interrupt_return);
}
