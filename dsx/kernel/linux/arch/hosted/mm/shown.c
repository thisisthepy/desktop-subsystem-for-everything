// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The kernel's own mappings in the compartments of its programs.
 *
 * What the kernel maps (vmalloc: the parts of per-CPU memory made later, large tables, the code made of
 * BPF's programs) the host shows in the kernel's process, as vmap.c tells it. In a compartment the
 * processor itself looks addresses up. So the kernel writes tables for the processor too, once for all
 * compartments: the tables of each lead to these, which are ordinary pages of the kernel's memory. One
 * page for each GiB of addresses is there from the start, and one for 2 MiB once something is mapped in
 * them, as in the kernel's own tables.
 *
 * What is not in them, for whatever reason, is no error: the code leaves its compartment at the touch
 * and goes on in the kernel's process, where it is mapped.
 *
 * A processor may remember what it looked up. The kernel's tables have a number of their own (an ASID, a
 * PCID), and what was looked up in them outlives the way out. Only code in a compartment can have the
 * processors forget what belongs to that compartment. So each flush has a number, and a thread that enters
 * the kernel's code when there was one since then forgets first (hosted_shown_visit()). One that entered
 * before is out once its processor took an interrupt: the kernel takes one of a processor only after that
 * processor's thread left the kernel's code in its compartment.
 *
 * On ARM64 one thread has every processor of its compartment forget, so the last flush that was heard of is
 * the compartment's. On x86-64 a thread has only the processor forget that it is on, so it is the thread's:
 * the host has a processor forget everything when a thread comes to it that was not the last one there.
 */

#include <linux/atomic.h>
#include <linux/cache.h>
#include <linux/gfp.h>
#include <linux/init.h>
#include <linux/memblock.h>
#include <linux/mm.h>
#include <linux/sched.h>
#include <linux/slab.h>
#include <linux/smp.h>

#include <asm/carries.h>
#include <asm/direct.h>
#include <asm/door.h>
#include <asm/host.h>
#include <asm/shown.h>

/* An entry, as the processor reads it. */
#ifdef CONFIG_HOSTED_ARM64
/* A page of the kernel's space alone, of ordinary memory, that EL0 never uses. */
#define SHOWN_PRESENT	((3UL << 0) | (3UL << 8) | (1UL << 10) | (1UL << 11) | (1UL << 54))
#define SHOWN_READ_ONLY	(1UL << 7)
#define SHOWN_WRITE	0UL
#define SHOWN_ACCESSED	0UL
#define SHOWN_DIRTY	0UL
#define SHOWN_NO_EXEC	(1UL << 53)
#define SHOWN_TABLE	(3UL << 0)
#define SHOWN_PLACE	0x0000fffffffff000UL
#else
#define SHOWN_READ_ONLY	0UL
#define SHOWN_PRESENT	(1UL << 0)
#define SHOWN_WRITE	(1UL << 1)
/* The processor would set these two itself, and so never writes here. */
#define SHOWN_ACCESSED	(1UL << 5)
#define SHOWN_DIRTY	(1UL << 6)
#define SHOWN_NO_EXEC	(1UL << 63)
#define SHOWN_TABLE	(SHOWN_PRESENT | SHOWN_WRITE | SHOWN_ACCESSED)
#define SHOWN_PLACE	0x000ffffffffff000UL
#endif

/* An entry for each 2 MiB from VMALLOC_START on, or NULL on a host without compartments. */
static unsigned long *shown __ro_after_init;
/* Where the kernel's memory begins in the compartments. */
static unsigned long begins __ro_after_init;

/* How many mappings were cleared, and how many of them no processor remembers. */
static atomic_long_t cleared = ATOMIC_LONG_INIT(0);
static atomic_long_t forgotten = ATOMIC_LONG_INIT(0);
/* How many flushes began. */
static atomic_long_t flushes = ATOMIC_LONG_INIT(0);

int __init hosted_shown_start(void)
{
	unsigned long count = (VMALLOC_END - VMALLOC_START) >> HOSTED_SHOWN_WHOLE_SHIFT;
	unsigned long *tables;

	if (!hosted_host->inside)
		return 0;
	tables = memblock_alloc(count * PAGE_SIZE, PAGE_SIZE);
	if (!tables)
		return -ENOMEM;
	begins = hosted_host->inside_maps(VMALLOC_START, count, __pa(tables));
	if (!begins)
		panic("hosted: the programs' processes have too few addresses for the kernel's memory of %lu MiB, and its code runs in them\n",
		      hosted_host->memory_size >> 20);
	shown = tables;
	return 0;
}

/* The entry for the page at `address`, or NULL without a table for it. */
static unsigned long *entry_of(unsigned long address, bool make)
{
	unsigned long *table = shown + ((address - VMALLOC_START) >> HOSTED_SHOWN_TABLE_SHIFT);
	unsigned long is = READ_ONCE(*table);

	if (!is) {
		struct page *page;
		unsigned long was;

		/* Whoever maps something may not be able to wait. Without memory it is not shown. */
		page = make && slab_is_available() ?
		       alloc_page(GFP_ATOMIC | __GFP_ZERO | __GFP_NOWARN) : NULL;
		if (!page)
			return NULL;
		is = (begins + page_to_phys(page)) | SHOWN_TABLE;
		was = cmpxchg(table, 0, is);
		if (was) {
			__free_page(page);
			is = was;
		}
	}
	return (unsigned long *)__va((is & SHOWN_PLACE) - begins) +
	       ((address >> PAGE_SHIFT) & (HOSTED_SHOWN_ENTRIES - 1));
}

void hosted_shown_set(unsigned long address, pte_t pte)
{
	unsigned long at = pte_pfn(pte) << PAGE_SHIFT;
	unsigned long *entry, is, was;

	/* The pages of files behind the kernel's memory are the kernel's process's alone. */
	if (!shown || at >= hosted_host->memory_size)
		return;
	entry = entry_of(address, true);
	if (!entry)
		return;
	is = (begins + at) | SHOWN_PRESENT | SHOWN_ACCESSED | SHOWN_DIRTY;
	is |= pte_write(pte) ? SHOWN_WRITE : SHOWN_READ_ONLY;
	if (!pte_exec(pte))
		is |= SHOWN_NO_EXEC;
	was = xchg(entry, is);
	if (was && was != is)
		atomic_long_inc(&cleared);
}

void hosted_shown_clear(unsigned long address)
{
	unsigned long *entry = shown ? entry_of(address, false) : NULL;

	if (!entry || !READ_ONCE(*entry))
		return;
	WRITE_ONCE(*entry, 0);
	atomic_long_inc(&cleared);
}

/* Whether the processor's thread may be in the kernel's code in a compartment, with what it looked up. */
static bool may_remember(int cpu, void *unused)
{
	/* After the entry was cleared: a thread that begins later reads the tables later. */
	return cpu_curr_snapshot(cpu)->mm || hosted_carrier(cpu);
}

static void nothing(void *unused)
{
}

void hosted_shown_visit(void)
{
#ifdef CONFIG_HOSTED_ARM64
	long *forgot = &current->mm->context.forgot;
#else
	long *forgot = &hosted_door_here()->forgot;
#endif
	long flush;

	if (!shown)
		return;
	/* With what was cleared before that flush began. */
	flush = atomic_long_read_acquire(&flushes);
	if (READ_ONCE(*forgot) == flush)
		return;
	/* Another thread that sees the number skips this, so it is written once it is so. */
	if (hosted_direct_forget(HOSTED_DIRECT_TOLD))
		smp_store_release(forgot, flush);
}

void hosted_shown_flush(void)
{
	long upto, was;

	if (!shown)
		return;
	/* Another processor may have cleared an entry of this range and not have waited yet. */
	upto = atomic_long_read(&cleared);
	was = atomic_long_read_acquire(&forgotten);
	if (was - upto >= 0)
		return;
	/* After the entries were cleared, and before it is seen who runs. */
	atomic_long_inc_return(&flushes);
	/* The caller's own processor forgets at its next visit. */
	hosted_go_outside();
	on_each_cpu_cond(may_remember, nothing, NULL, true);
	while (was - upto < 0 && !atomic_long_try_cmpxchg_release(&forgotten, &was, upto))
		;
}

long hosted_shown_at(unsigned long address)
{
	unsigned long *entry = shown ? entry_of(address, false) : NULL;
	unsigned long is = entry ? READ_ONCE(*entry) : 0;

	return is ? (long)((is & SHOWN_PLACE) - begins) : -1;
}
