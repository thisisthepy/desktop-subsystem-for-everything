// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Where the host process enters the kernel, and what the kernel learns from it first.
 */

#include <linux/security.h>
#include <linux/console.h>
#include <linux/cpumask.h>
#include <linux/init.h>
#include <linux/initrd.h>
#include <linux/jump_label.h>
#include <linux/linkage.h>
#include <linux/log2.h>
#include <linux/memblock.h>
#include <linux/panic.h>
#include <linux/pfn.h>
#include <linux/pm.h>
#include <linux/reboot.h>
#include <linux/sizes.h>
#include <linux/mm.h>
#include <linux/mmzone.h>
#include <linux/notifier.h>
#include <linux/panic_notifier.h>
#include <linux/sched.h>
#include <linux/smp.h>
#include <linux/start_kernel.h>
#include <linux/string.h>
#include <linux/uaccess.h>

#include <asm/archrandom.h>
#include <asm/door.h>
#include <asm/host.h>
#include <asm/labels.h>
#include <asm/pgtable.h>
#include <asm/records.h>
#include <asm/sections.h>
#include <asm/setup.h>
#include <asm/shown.h>

const struct hosted_host *hosted_host;

unsigned long hosted_memory_base;
unsigned long hosted_vmemmap_start;
unsigned long hosted_vmemmap_end;
unsigned long hosted_vmalloc_start;
unsigned long hosted_vmalloc_end;
unsigned long hosted_user_start;
unsigned long hosted_user_end;

pgd_t swapper_pg_dir[PTRS_PER_PGD] __page_aligned_bss;
unsigned long empty_zero_page[PAGE_SIZE / sizeof(unsigned long)] __page_aligned_bss;

/*
 * What the address of the kernel's memory has to be a multiple of, for the host to read from the
 * image before it chooses one: the largest block of pages the page allocator hands out. The
 * kernel takes a page's place in its block from the page's address alone, as bh_offset() does for
 * a block of a disk, so a block of pages has to begin at a multiple of its size in addresses as it
 * does in page numbers. Otherwise what is written to a disk lands in other places on it.
 */
#define HOSTED_BLOCK	(PAGE_SIZE << MAX_PAGE_ORDER)

/* An ELF note: the sizes of the name and of what it says, its kind, the name, what it says. */
static const struct {
	u32 name_size, said_size, kind;
	char name[4];
	u64 block;
} hosted_note __used __section(".hosted.note") = {
	.name_size = 4, .said_size = 8, .kind = 1, .name = "DSX", .block = HOSTED_BLOCK,
};

/*
 * Another: where the kernel's stacks are, for the host to find the one a processor is on from its
 * stack pointer (asm/stack.h). How long each is, how far it begins after a multiple of that, how
 * far below its end the words for interrupts and for the processor are, and that the stacks are in
 * the kernel's memory as it lies (0).
 */
static const struct {
	u32 name_size, said_size, kind;
	char name[4];
	u64 size, after, irqs_on, cpu, mapped;
} hosted_stacks_note __used __section(".hosted.note") = {
	.name_size = 4, .said_size = 40, .kind = 2, .name = "DSX",
	.size = THREAD_SIZE, .after = 0,
	.irqs_on = HOSTED_STACK_IRQS_ON * sizeof(long), .cpu = HOSTED_STACK_CPU * sizeof(long),
	.mapped = 0,
};

void hosted_not_yet(const char *what)
{
	static const char before[] = "hosted: not written yet: ";

	hosted_host->print(before, sizeof(before) - 1);
	hosted_host->print(what, strlen(what));
	hosted_host->print("\n", 1);
	hosted_halt(1);
}

void hosted_halt(int code)
{
	smp_send_stop();
	hosted_host->halt(code);
	for (;;)
		;
}

/* The kernel's messages go to wherever the host process shows them. */
static void hosted_console_write(struct console *console, const char *text, unsigned int length)
{
	hosted_host->print(text, length);
}

static struct console hosted_console = {
	.name	= "host",
	.write	= hosted_console_write,
#ifdef CONFIG_TTY
	.device	= hosted_console_device,
#endif
	.flags	= CON_PRINTBUFFER,
	.index	= -1,
};

/*
 * A kernel that panicked has said why and will never run anything again. It ends, so the host
 * process learns of it, instead of spinning for ever. It is called last, after everyone else
 * who wants to know of a panic.
 */
static int hosted_panic(struct notifier_block *block, unsigned long event, void *message)
{
	hosted_host->halt(HOSTED_HALT_PANIC);
	return NOTIFY_DONE;
}

static struct notifier_block hosted_panic_block = {
	.notifier_call	= hosted_panic,
	.priority	= INT_MIN,
};

size_t hosted_random(unsigned long *words, size_t count)
{
	return hosted_host->random(words, count) ? count : 0;
}

/*
 * Settings of the memory manager (vm.*) that this kernel starts with, which a guest can change.
 *
 * Each processor keeps free pages on lists of its own. Those pages are free to the kernel, but the
 * host is not told of them (mm/report.c), so it keeps memory behind them. Left to itself the
 * kernel lets the lists hold as much as the zone's low watermark between them at any time, which
 * Android raises by 192 MiB for a large display, and up to an eighth of all memory while programs
 * allocate. A share this small gives each list its least size, four batches: 1 MiB at most.
 *
 * kcompactd looks twice a second whether free memory is in pieces, and wakes an idle kernel for
 * it. It would act when the pieces are most of the zone. The zone here is as large as the host's
 * memory and most of it is whole blocks that nobody used, so it never would. Compaction for an
 * allocation that finds no block of its size does not need this.
 *
 * Every processor keeps a slab of each kind of object that it makes. With many processors the allocator
 * would choose slabs of up to 32 KiB, so that it takes a lock less often, and most of each would wait
 * for objects that never come. They are of 8 KiB at most, unless one object is larger.
 */
static const char hosted_defaults[] __initconst =
	"sysctl.vm.percpu_pagelist_high_fraction=1048576 sysctl.vm.compaction_proactiveness=0 "
	"slab_max_order=1 ";

#ifdef CONFIG_HOSTED_WASM
/* The module's linker keeps a word of its own behind the kernel's data, for every later instance. */
extern char __heap_base[];
#define image_end __heap_base
#else
#define image_end _end
#endif

void __init setup_arch(char **command_line)
{
	unsigned long max_zone_pfn[MAX_NR_ZONES] = { 0 };
	unsigned long memory = hosted_host->memory_size;
	unsigned long processors;
	unsigned int cpu;

	*command_line = boot_command_line;

	/* First, so that everything the kernel has said and says from here on is seen. */
	register_console(&hosted_console);
	atomic_notifier_chain_register(&panic_notifier_list, &hosted_panic_block);

	/* The kernel only halts for a program that asks for power off where nothing says it can. */
	pm_power_off = machine_power_off;

	/* A process is given no address below the first one its compartment has. */
	if (dac_mmap_min_addr < hosted_user_start)
		dac_mmap_min_addr = hosted_user_start;

	if (IS_ENABLED(CONFIG_HOSTED_SELINUX_AND_APPARMOR))
		hosted_labels_start();

	/*
	 * A host may give a process fewer addresses than the most of its processor. As many bits
	 * chosen at random as the processor's own Linux has for that many: an eighth of them.
	 */
	mmap_rnd_bits_max = min(mmap_rnd_bits_max, ilog2(TASK_SIZE - 1) + 1 - PAGE_SHIFT - 3);
	mmap_rnd_bits = min(mmap_rnd_bits, mmap_rnd_bits_max);

	/*
	 * Physical memory is the one range the host process gave, from address 0, all of it from
	 * the start. It is addresses: the host gives a page memory only while the kernel uses it.
	 * It is one zone, so the kernel's own data and programs' pages may each use all of it: no
	 * split of fixed size runs out for one while the other has memory to spare. The page
	 * allocator keeps the two apart all the same, in blocks of 4 MiB by how their pages move
	 * (pageblocks), and takes a block of the other kind only when its own are used up. So a
	 * piece of 64 KiB that the host makes holds one kind, and the pieces of the kernel's data
	 * are given to no guest process.
	 */
	high_memory = (void *)(hosted_memory_base + memory);
	memblock_add(0, memory);
	min_low_pfn = 0;
	max_low_pfn = PFN_DOWN(memory);
	max_pfn = max_low_pfn;

	/*
	 * The host process put the kernel's image at the start of that range, so the kernel's
	 * own code and data are pages of the memory it manages and must never be handed out.
	 */
	memblock_reserve(0, PAGE_ALIGN((unsigned long)image_end - hosted_memory_base));

	/* So are the words of waiting interrupts, in pages that the host took for nothing else. */
	memblock_reserve((unsigned long)hosted_host->pending - hosted_memory_base,
			 PAGE_ALIGN(hosted_host->processors * sizeof(*hosted_host->pending)));
	if (hosted_host->timer_asks)
		memblock_reserve((unsigned long)hosted_host->timer_asks - hosted_memory_base,
				 PAGE_ALIGN(HOSTED_ASKS_COUNT(hosted_host->processors) *
					    sizeof(*hosted_host->timer_asks)));

	/* The guest's first files are in memory as well, until the kernel has unpacked them. */
	phys_initrd_start = hosted_host->first_files;
	phys_initrd_size = hosted_host->first_files_size;
	reserve_initrd_mem();

	/*
	 * What is allocated before the page allocator runs comes from right after the image, where
	 * the host makes enough ready for it: what every kernel has, the tables that grow with the
	 * memory up to 2 GiB of it (mm/init.c), which are less than a 256th, and what each
	 * processor has. arch_alloc_page() does it for everything after that.
	 */
	memblock_set_bottom_up(true);
	if (hosted_host->memory_ready) {
		unsigned long image = PAGE_ALIGN((unsigned long)image_end - hosted_memory_base);

		if (!hosted_host->memory_commit(image,
						min(memory - image,
						    SZ_8M + min(memory, SZ_2G) / 256 +
						    hosted_host->processors * SZ_256K)))
			panic("hosted: the host refuses the memory the kernel starts with\n");
	}

	/*
	 * What the command line says about the start, which some of what follows depends on. A
	 * parameter may turn a static key on, so the keys are ready first.
	 */
	jump_label_init();
	parse_early_param();

	/*
	 * The processors the host gives, each a thread of it that the kernel starts, as far as the
	 * command line lets the kernel have them (nr_cpus=). Its tables have room for no more.
	 */
	processors = min_t(unsigned long, hosted_host->processors, nr_cpu_ids);
	for (cpu = 0; cpu < processors; cpu++) {
		set_cpu_possible(cpu, true);
		set_cpu_present(cpu, true);
	}

	/* A kernel of WebAssembly maps nothing (mm/vmalloc_wasm.c), and has no such range. */
	if (!IS_ENABLED(CONFIG_HOSTED_WASM) && hosted_vmalloc_start >= hosted_vmalloc_end)
		panic("hosted: the host's range for the kernel's mappings is too small");

	/* The records of the pages, before anything looks at one. */
	hosted_used_start(max_pfn);
	if (hosted_records_start(max_pfn))
		panic("hosted: the host has no room for the records of the kernel's pages");
	sparse_init();
	if (hosted_shown_start())
		panic("hosted: no memory for the tables of the kernel's own mappings\n");

	/* One zone: no device here needs its memory below some address. */
	max_zone_pfn[ZONE_NORMAL] = max_low_pfn;
	free_area_init(max_zone_pfn);
}

void machine_restart(char *command)
{
	hosted_halt(HOSTED_HALT_RESTART);
}

void machine_halt(void)
{
	hosted_halt(0);
}

void machine_power_off(void)
{
	hosted_halt(0);
}

/*
 * The first C code of the kernel, called by hosted_start (switch_<cpu>.S) on the first task's own
 * stack, with the table the host process gave.
 */
asmlinkage __visible void __init hosted_begin(const struct hosted_host *host)
{
	static const char here[] = "hosted: the kernel is in the host process\n";
	static const char cut[] = "hosted: the command line is too long, and its end is lost\n";
	static const char astray[] =
		"hosted: the kernel's memory does not begin at a multiple of its largest block\n";

	hosted_host = host;
	hosted_inside_begins(host);
	hosted_clock_begins();
	hosted_memory_base = host->memory_base;
#ifdef CONFIG_SPARSEMEM_VMEMMAP
	hosted_vmemmap_start = host->vmalloc_start;
	/* Records for all of physical memory and for the pages of files that follow it. */
	hosted_vmemmap_end = host->vmalloc_start +
			     ALIGN(PHYS_PFN(ALIGN(host->memory_size + host->file_room,
						  1UL << SECTION_SIZE_BITS)) *
				   sizeof(struct page), SZ_2M);
	/*
	 * The compartments share the tables of whole GiB (mm/shown.c). What is before and behind
	 * them there, the records and the host's tables, each has by its own.
	 */
	hosted_vmalloc_start = hosted_host->inside ? ALIGN(hosted_vmemmap_end, HOSTED_SHOWN_WHOLE) :
						     hosted_vmemmap_end;
	hosted_vmalloc_end = hosted_host->inside ? ALIGN_DOWN(host->vmalloc_end, HOSTED_SHOWN_WHOLE) :
						   host->vmalloc_end;
#endif
	hosted_irq_pending = host->pending;
	hosted_user_start = host->user_start;
	hosted_user_end = host->user_end;

	/* The first sign of life, before anything of the kernel proper has run. */
	host->print(here, sizeof(here) - 1);

	/* A host that does not read the note must not get as far as a disk. */
	if (!IS_ALIGNED(host->memory_base, HOSTED_BLOCK)) {
		host->print(astray, sizeof(astray) - 1);
		/* The kernel that tests its memory shows what goes wrong there (mm/folio_test.c). */
		if (!IS_ENABLED(CONFIG_HOSTED_TEST_MEMORY) ||
		    !strstr(host->command_line, "hosted_folio.astray"))
			host->halt(1);
	}

	/* Where nothing faults, what may not be there is looked at first (mm/maccess_wasm.c). */
	if (!IS_ENABLED(CONFIG_HOSTED_WASM))
		host->fault_continue((unsigned long)hosted_try_begin, (unsigned long)hosted_try_end,
				     (unsigned long)hosted_try_failed);

	/* The defaults first: a setting the host's line gives as well is the one that counts. */
	if (strscpy(boot_command_line, hosted_defaults, COMMAND_LINE_SIZE) < 0 ||
	    strlcat(boot_command_line, host->command_line, COMMAND_LINE_SIZE) >= COMMAND_LINE_SIZE)
		host->print(cut, sizeof(cut) - 1);

	start_kernel();
}
