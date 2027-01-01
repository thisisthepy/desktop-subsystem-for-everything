// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The memory of the current task's program, used where it is: asm/direct.h.
 *
 * On ARM64 the bytes are moved with ldtr and sttr, which have the program's rights in EL1. A word is
 * changed with the exclusive load and store of EL1's own rights, which are the program's for its pages.
 */

#include <linux/cache.h>
#include <linux/irqflags.h>
#include <linux/minmax.h>
#include <linux/sched.h>
#include <linux/sizes.h>

#include <asm/change_queue.h>
#include <asm/direct.h>
#include <asm/processor.h>

unsigned long hosted_inside_window __ro_after_init;
bool hosted_inside_smap __ro_after_init;

#ifdef CONFIG_HOSTED_DOOR

/* As many bytes as are done before the interrupts are looked at, as code outside does at each page. */
#define RUN	(64UL << 10)

/*
 * The address in the window, or 0 when the way outside is to be taken. While the processor only guesses that
 * the program has the address, it is the program's first one, or in the gap the program's last before it.
 */
static unsigned long window(unsigned long address, unsigned long count)
{
	if (!hosted_is_inside() || !current->mm || !hosted_direct_has(address, count, TASK_SIZE_MAX))
		return 0;
	return hosted_inside_window + hosted_direct_masked(address, TASK_SIZE_MAX);
}

unsigned long hosted_direct_bytes(unsigned long address, void *kernel, unsigned long count, int what)
{
	unsigned long at = window(address, count);
	unsigned long done = 0;

	if (!at)
		return 0;
	while (done < count) {
		unsigned long now = min(count - done, RUN);
		void *user = (void *)(at + done);
		unsigned long left;

		if (what == CLEAR_USER)
			left = hosted_direct_clear(user, now, HOSTED_DIRECT_TOLD);
		else if (what == TO_USER)
			left = hosted_direct_to(user, kernel + done, now, HOSTED_DIRECT_TOLD);
		else
			left = hosted_direct_from(kernel + done, user, now, HOSTED_DIRECT_TOLD);
		done += now - left;
		if (left)
			break;
		/* What came meanwhile is heard of as they go on. */
		if (done < count && !irqs_disabled()) {
			local_irq_disable();
			local_irq_enable();
		}
	}
	return done;
}

bool hosted_direct_cmpxchg(unsigned long address, u32 *old, u32 new)
{
	unsigned long at = window(address, sizeof(u32));

	return at && hosted_direct_word((u32 *)at, old, new, HOSTED_DIRECT_TOLD);
}

/* An ARM64 processor's code has every new page go by the queue. */
bool hosted_entry_new(unsigned long guest, unsigned long entry)
{
#ifdef CONFIG_HOSTED_X86_64
	return hosted_is_inside() &&
	       !hosted_direct_entry(guest, entry, 0, hosted_inside_window + HOSTED_INSIDE_GAP);
#else
	return false;
#endif
}

unsigned long hosted_entry_of_room(unsigned long beside)
{
#ifdef CONFIG_HOSTED_X86_64
	unsigned long entry = 0;

	if (!beside || !hosted_is_inside() ||
	    hosted_direct_room(beside, &entry, 0, hosted_inside_window + HOSTED_INSIDE_GAP))
		return 0;
	return entry;
#else
	return 0;
#endif
}

bool hosted_entry_taken(unsigned long guest)
{
#ifdef CONFIG_HOSTED_X86_64
	return hosted_is_inside() &&
	       !hosted_direct_taken(guest, 0, 0, hosted_inside_window + HOSTED_INSIDE_GAP);
#else
	return false;
#endif
}

#ifdef CONFIG_HOSTED_X86_64
/*
 * The table of the threads' slots (inside_x86_64.rs) covers 2 MiB, 1 GiB behind the compartment's first page. Its
 * last entry leads to itself, and from here on there is one for each of this many processors.
 */
#define SHOWS		256
#define SHOWS_MOST	255
#define SLOTS_ON	(1UL << 30)
#endif

bool hosted_direct_fill(unsigned long from, unsigned long page, bool *begun)
{
	*begun = false;
#ifdef CONFIG_HOSTED_X86_64
	{
		unsigned long base = hosted_inside_window + HOSTED_INSIDE_GAP, user = window(from, PAGE_SIZE);
		unsigned long table = base + SLOTS_ON, flags, at, left = PAGE_SIZE;
		unsigned int cpu;
		unsigned long *entry;

		if (!user)
			return false;
		/* Nobody else uses the entry of this processor meanwhile. */
		local_irq_save(flags);
		cpu = raw_smp_processor_id();
		entry = (unsigned long *)(table + 511 * PAGE_SIZE) + SHOWS + cpu;
		at = table + (SHOWS + cpu) * PAGE_SIZE;
		if (cpu < SHOWS_MOST && !hosted_direct_show(entry, page, at)) {
			*begun = true;
			left = hosted_direct_from((void *)at, (void *)user, PAGE_SIZE, HOSTED_DIRECT_TOLD);
			hosted_direct_show(entry, 0, at);
		}
		local_irq_restore(flags);
		return !left;
	}
#else
	return false;
#endif
}

bool hosted_entry_written(unsigned long guest)
{
#ifdef CONFIG_HOSTED_X86_64
	return hosted_is_inside() &&
	       !hosted_direct_written(guest, 0, 0, hosted_inside_window + HOSTED_INSIDE_GAP);
#else
	return false;
#endif
}

bool hosted_entry_unwritten(unsigned long guest)
{
#ifdef CONFIG_HOSTED_X86_64
	return hosted_is_inside() &&
	       !hosted_direct_unwritten(guest, 0, 0, hosted_inside_window + HOSTED_INSIDE_GAP);
#else
	return false;
#endif
}

unsigned long hosted_user_fixup(unsigned long at)
{
	const struct hosted_direct_way *way;

	for (way = hosted_direct_ways; way < hosted_direct_ways_end; way++) {
		if (at >= (unsigned long)&way->begin + way->begin &&
		    at < (unsigned long)&way->end + way->end)
			return (unsigned long)&way->fixup + way->fixup;
	}
	return 0;
}

#else

unsigned long hosted_direct_bytes(unsigned long address, void *kernel, unsigned long count, int what)
{
	return 0;
}

bool hosted_direct_cmpxchg(unsigned long address, u32 *old, u32 new)
{
	return false;
}

unsigned long hosted_user_fixup(unsigned long at)
{
	return 0;
}

#endif
