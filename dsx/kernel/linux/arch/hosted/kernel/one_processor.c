// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Whether two run as one processor (CONFIG_HOSTED_TEST_ONE_PROCESSOR).
 *
 * The number of a processor is on the stack of the task it runs. The task's code runs on the host's thread that is
 * the processor, or in the compartment of the task's program while that thread waits in the host. So this looks,
 * as a lock is taken or let go of:
 *
 * - In a compartment: the processor waits for this very task, and what the task does in the kernel was not
 *   taken over by the kernel's process, which leaves the registers of that work in the compartment.
 * - On the host's thread: it waits for nobody, and runs the task that it switched to last. While it switches the
 *   two differ, which it does with interrupts off.
 * - A lock that is let go of has this processor's number.
 */

#include <linux/export.h>
#include <linux/panic.h>
#include <linux/percpu.h>
#include <linux/pid.h>
#include <linux/sched.h>
#include <linux/spinlock.h>

#include <asm/carries.h>
#include <asm/door.h>
#include <asm/inside.h>
#include <asm/lock_wait.h>
#include <asm/processor.h>
#include <asm/stack.h>
#include <asm/switch_to.h>

/* The task whose thread each processor waits for in the host. */
static DEFINE_PER_CPU(struct task_struct *, lent);
/* Only the first is told, and the panic takes locks itself. */
static bool told;

void notrace hosted_test_lends(struct task_struct *task)
{
	WRITE_ONCE(per_cpu(lent, hosted_this_cpu), task);
}

static void __cold two(const char *what, struct task_struct *other)
{
	if (xchg(&told, true))
		return;
	panic("hosted: two run as processor %lu: %s[%d] at %pS %s, and the other is %s[%d]\n",
	      hosted_this_cpu, current->comm, task_pid_nr(current), __builtin_return_address(0), what,
	      other ? other->comm : "nobody", other ? task_pid_nr(other) : 0);
}

void notrace hosted_test_one(const unsigned int *word)
{
	unsigned long cpu = hosted_this_cpu;
	struct task_struct *waits, *runs;
	bool inside;
	u32 state;

	if (READ_ONCE(told))
		return;
	inside = hosted_is_inside();
	waits = READ_ONCE(per_cpu(lent, cpu));
	runs = hosted_irqs_on ? READ_ONCE(per_cpu(hosted_runs, cpu)) : NULL;
	state = READ_ONCE(current->thread.door.state);
	/* Each of these may have had it go on in the kernel's process, and then what was read is of both. */
	if (inside == hosted_is_inside()) {
		/* The thread that the processor waits for runs its idle task, too. */
		if (inside && waits != current && !(is_idle_task(current) && hosted_carrier(cpu) == waits))
			two("is in its compartment, and the processor does not wait for it", waits);
		else if (inside && state != HOSTED_DOOR_INSIDE)
			two("goes on in its compartment with what was taken over", current);
		else if (!inside && waits)
			two("is on the host's thread, which waits for another", waits);
		else if (!inside && runs && runs != current)
			two("is not whom the processor runs", runs);
	}
	if (word && (hosted_lock_seen(word) & HOSTED_LOCK_OWNER) != cpu + 1 && !xchg(&told, true))
		panic("hosted: processor %lu lets go of a lock that has %#x, for %s[%d]\n", cpu,
		      hosted_lock_seen(word), current->comm, task_pid_nr(current));
}
EXPORT_SYMBOL(hosted_test_one);
