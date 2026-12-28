// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * More than one processor. Each processor of the kernel is a thread of the host process: the
 * host's thread that entered the kernel is the first, and the kernel starts the others, as
 * many as the host gives (hosted_host->processors). One processor interrupts another through
 * the host, which sets a bit in that processor's word of waiting interrupts and wakes it.
 */

#include <linux/completion.h>
#include <linux/cpu.h>
#include <linux/cpumask.h>
#include <linux/init.h>
#include <linux/jiffies.h>
#include <linux/mm.h>
#include <linux/nmi.h>
#include <linux/percpu.h>
#include <linux/pfn.h>
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/sched/debug.h>
#include <linux/sched/mm.h>
#include <linux/sched/task_stack.h>
#include <linux/slab.h>
#include <linux/smp.h>
#include <linux/string.h>
#include <linux/time64.h>
#include <linux/topology.h>

#include <asm/door.h>
#include <asm/host.h>
#include <asm/processor.h>
#include <asm/sections.h>
#include <asm/stack.h>
#include <asm/switch_to.h>
#include <asm/vmalloc.h>

/*
 * The stack a processor that is starting takes first: the end of its idle task's, as
 * __cpu_up() left it. One processor starts at a time, and __cpu_up() waits for it.
 */
unsigned long hosted_starting_stack;

static DECLARE_COMPLETION(hosted_cpu_running);

/* Where the thread of a processor that starts enters the kernel (switch_<cpu>.S). */
void hosted_secondary_entry(const struct hosted_host *host);

/*
 * The processors that count as sharing a cache: those of one group of the host's, which are all of
 * them on nearly every computer. The host moves the threads of a group among its real processors,
 * so none of the kernel's has a cache of its own that lasts. Told nothing, the kernel takes each for
 * alone with its cache, and then keeps worker threads for every processor, and seldom moves a task
 * to another that is idle.
 */
static DEFINE_PER_CPU(const struct cpumask *, group_mask) = cpu_possible_mask;

const struct cpumask *cpu_coregroup_mask(int cpu)
{
	return per_cpu(group_mask, cpu);
}

static void __init find_groups(void)
{
	unsigned int *group = kcalloc(nr_cpu_ids, sizeof(*group), GFP_KERNEL);
	unsigned int cpu, other;
	struct cpumask *mask;
	bool one = true;

	/* With no memory for it here, all count as one group. */
	if (!group)
		return;
	for_each_possible_cpu(cpu) {
		group[cpu] = hosted_host->processor_group(cpu);
		one &= group[cpu] == group[0];
	}
	for_each_possible_cpu(cpu) {
		if (one)
			break;
		/* The first of a group makes its mask. */
		for_each_possible_cpu(other)
			if (group[other] == group[cpu])
				break;
		if (other < cpu) {
			per_cpu(group_mask, cpu) = per_cpu(group_mask, other);
			continue;
		}
		mask = kzalloc(cpumask_size(), GFP_KERNEL);
		if (!mask)
			continue;
		for_each_possible_cpu(other)
			if (group[other] == group[cpu])
				cpumask_set_cpu(other, mask);
		per_cpu(group_mask, cpu) = mask;
	}
	kfree(group);
}

/* How many pages of the processors' areas went back to the host at the start. */
static unsigned long areas_given __initdata;

/*
 * The kernel has just copied its variables that each processor has its own of into an area for each.
 * Some of them are large and seldom used: the stacks that a trace is put together on are 32 KiB for
 * each processor, and nobody touches them until somebody traces. Pages there that hold nothing but
 * zeroes go back to the host, which has them there again, as zeroes, when they are first touched: that is all
 * they ever had, and the host leaves nothing else in a page.
 * No other processor runs yet and this one takes no interrupts, so nobody writes to them meanwhile.
 */
void __init smp_prepare_boot_cpu(void)
{
	unsigned long length = __per_cpu_end - __per_cpu_start;
	unsigned int cpu;

	for_each_possible_cpu(cpu) {
		unsigned long at = __pa(__per_cpu_start + per_cpu_offset(cpu));
		unsigned long end = (at + length) & HOSTED_GRANULE_MASK, from;

		at = HOSTED_GRANULE_ALIGN(at);
		while (at < end) {
			for (from = at; at < end; at += HOSTED_GRANULE)
				if (memchr_inv(__va(at), 0, HOSTED_GRANULE))
					break;
			if (at > from && hosted_host->memory_empty(from, at - from))
				areas_given += PFN_DOWN(at - from);
			at += HOSTED_GRANULE;
		}
	}
}

void __init smp_prepare_cpus(unsigned int max_cpus)
{
	find_groups();
}

/* Asked for the processors of `mask` when some of them stand still. It waits for none of them. */
void arch_trigger_cpumask_backtrace(const struct cpumask *mask, int exclude_cpu)
{
	unsigned int cpu;

	for_each_cpu(cpu, mask) {
		struct task_struct *task;
		char text[384];
		unsigned long length;

		if (cpu == exclude_cpu)
			continue;
		length = hosted_host->processor_doing(cpu, text, sizeof(text));
		pr_info("CPU%u on the host: %.*s\n", cpu, (int)length, text);
		/* Not the run queue's word, whose lock a processor that stands still may have. */
		rcu_read_lock();
		task = READ_ONCE(per_cpu(hosted_runs, cpu));
		if (task)
			sched_show_task(task);
		rcu_read_unlock();
	}
}

#ifdef CONFIG_HOSTED_TEST_MEMORY
/*
 * nfr5_the_host_says_what_a_processor_is_with
 *
 * A report of a processor that stands still has nothing else to tell why.
 */
static int __init doing_test(void)
{
	static const char says[] = "interrupts ";
	unsigned int cpu, wrong = 0;
	char text[384];

	for_each_online_cpu(cpu)
		if (hosted_host->processor_doing(cpu, text, sizeof(text)) < sizeof(says) ||
		    memcmp(text, says, sizeof(says) - 1))
			wrong++;
	/* No more than there is room for. */
	if (hosted_host->processor_doing(0, text, 4) != 4)
		wrong++;
	pr_info("hosted_doing: %s: %u processors, %u wrong\n", wrong ? "FAILED" : "PASSED",
		num_online_cpus(), wrong);
	return 0;
}
late_initcall(doing_test);

/*
 * nfr1_the_processors_of_one_group_of_the_host_share_one_cache
 *
 * That is what the kernel keeps its worker threads by.
 */
static int __init groups_test(void)
{
	unsigned int cpu, other, wrong = 0, groups = 0;

	for_each_online_cpu(cpu) {
		if (cpumask_first(cpu_coregroup_mask(cpu)) == cpu)
			groups++;
		for_each_online_cpu(other)
			if (cpus_share_cache(cpu, other) !=
			    (hosted_host->processor_group(cpu) == hosted_host->processor_group(other)))
				wrong++;
	}
	pr_info("hosted_groups: %s: %u processors in %u groups, %u pairs wrong\n",
		wrong || !groups ? "FAILED" : "PASSED", num_online_cpus(), groups, wrong);
	return 0;
}
late_initcall(groups_test);

/*
 * nfr1_what_a_processor_has_of_its_own_takes_no_memory_before_it_is_used
 *
 * The pages that went back at the start and that nobody touched since are still the host's, and are
 * zeroes when they are read.
 */
static int __init areas_test(void)
{
	unsigned long pages = PFN_DOWN(__per_cpu_end - __per_cpu_start), at, away = 0, wrong = 0;
	u8 *held = kmalloc(pages, GFP_KERNEL);
	unsigned int cpu;

	for_each_possible_cpu(cpu) {
		char *area = __per_cpu_start + per_cpu_offset(cpu);

		if (!held)
			break;
		hosted_host->memory_held(__pa(area), pages, held);
		for (at = 0; at < pages; at++) {
			if (held[at])
				continue;
			away++;
			if (memchr_inv(area + (at << PAGE_SHIFT), 0, PAGE_SIZE))
				wrong++;
		}
	}
	kfree(held);
	pr_info("hosted_areas: %s: %lu pages of %u processors went back at the start, %lu of %lu are not there now, %lu wrong\n",
		areas_given && away >= areas_given / 2 && !wrong ? "PASSED" : "FAILED",
		areas_given, num_possible_cpus(), away, pages * num_possible_cpus(), wrong);
	return 0;
}
late_initcall(areas_test);
#endif

void __init smp_cpus_done(unsigned int max_cpus)
{
}

int __cpu_up(unsigned int cpu, struct task_struct *idle)
{
	unsigned long *end = (unsigned long *)(task_stack_page(idle) + THREAD_SIZE);

	/* The words at the end of the stack that every kernel stack has (asm/stack.h). */
	task_thread_info(idle)->cpu = cpu;
	end[-HOSTED_STACK_TASK] = (unsigned long)idle;
	end[-HOSTED_STACK_IRQS_ON] = 0;
	end[-HOSTED_STACK_CPU] = cpu;
	hosted_starting_stack = (unsigned long)(end - HOSTED_STACK_WORDS);

	if (!hosted_host->processor_start(cpu, (unsigned long)hosted_secondary_entry)) {
		pr_crit("CPU%u: the host could not start a thread for it\n", cpu);
		return -EIO;
	}
	wait_for_completion_timeout(&hosted_cpu_running, msecs_to_jiffies(1000));
	if (!cpu_online(cpu)) {
		pr_crit("CPU%u: failed to come online\n", cpu);
		return -EIO;
	}
	return 0;
}

/*
 * The first C code of a processor after the first, on its idle task's stack, with interrupts
 * off. It ends in the idle loop, as the first processor does once the kernel has started.
 */
asmlinkage __visible void hosted_secondary_begin(void)
{
	unsigned int cpu = raw_smp_processor_id();
	struct mm_struct *mm = &init_mm;

	/* Kernel threads run in the kernel's own address space. */
	mmgrab(mm);
	current->active_mm = mm;

	notify_cpu_starting(cpu);
	hosted_timer_start(cpu);
	set_cpu_online(cpu, true);
	complete(&hosted_cpu_running);

	local_irq_enable();
	cpu_startup_entry(CPUHP_AP_ONLINE_IDLE);
}

static void hosted_send(unsigned int cpu, unsigned long interrupt)
{
	if (!hosted_inside_send(cpu, interrupt))
		hosted_host->interrupt_send(cpu, interrupt);
}

void arch_smp_send_reschedule(int cpu)
{
	hosted_send(cpu, HOSTED_IRQ_RESCHEDULE);
}

void arch_send_call_function_single_ipi(int cpu)
{
	hosted_send(cpu, HOSTED_IRQ_CALL);
}

void arch_send_call_function_ipi_mask(struct cpumask *mask)
{
	unsigned int cpu;

	for_each_cpu(cpu, mask)
		hosted_send(cpu, HOSTED_IRQ_CALL);
}

void hosted_stop_this_cpu(void)
{
	set_cpu_online(raw_smp_processor_id(), false);
	hosted_host->processor_stop();
}

/*
 * Stops the other processors, when the kernel halts or panics. The kernel ends only when every
 * processor's thread has left it, so they are stopped before it ends. A processor stops when
 * it next takes interrupts, which is at once unless it has them off; one that keeps them off
 * is waited for a second, and the host's halt then waits for its thread.
 */
void smp_send_stop(void)
{
	unsigned int self = raw_smp_processor_id();
	unsigned long until;
	unsigned int cpu;

	if (num_online_cpus() <= 1)
		return;
	for_each_online_cpu(cpu)
		if (cpu != self)
			hosted_send(cpu, HOSTED_IRQ_STOP);

	until = hosted_host->clock() + NSEC_PER_SEC;
	while (num_online_cpus() > 1 && (long)(hosted_host->clock() - until) < 0)
		cpu_relax();
}
