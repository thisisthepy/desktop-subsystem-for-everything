/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * The kernel as the host process loads it: one image that begins at address 0 and is moved
 * to wherever the host process has room, with its relocations kept for the host process to
 * apply.
 *
 * It has three parts. Its code and its read-only data are never written but by the host's
 * relocations, so the host shows them from the image file, as pages of its own cache of the
 * file that it may drop and read again; only a page that is written becomes the process's own.
 * The rest, from the code and data that the kernel frees once it has started (init) to the end,
 * is copied into the kernel's memory. Each part begins at a multiple of 64 KiB, in the image and
 * in the file (-z max-page-size), because the host shows a file in pieces of that size.
 *
 * A host that never lets memory be written and run at once (HOSTED_GRANULE_16K) runs the code
 * freed after the start from a part of its own between the read-only data and the rest, which
 * the kernel has the host make writable before it frees it (free_initmem).
 */

#ifdef CONFIG_HOSTED_WASM
/*
 * WebAssembly has no linker that reads this: dsx/kernel/linux/wasm/link.py lays the kernel's data
 * out by it, and its code is no part of memory. Its compiler gives every variable a section of its
 * own name, and the generic header has the patterns that take those in for this option alone.
 */
#define CONFIG_LD_DEAD_CODE_DATA_ELIMINATION 1
#endif

#include <asm-generic/vmlinux.lds.h>
#include <asm/branches.h>
#include <asm/cache.h>
#include <asm/page.h>
#include <asm/thread_info.h>

#if defined(CONFIG_HOSTED_WASM)
OUTPUT_FORMAT("wasm")
#elif defined(CONFIG_HOSTED_ARM64)
OUTPUT_FORMAT("elf64-littleaarch64")
OUTPUT_ARCH(aarch64)
#else
OUTPUT_FORMAT("elf64-x86-64")
OUTPUT_ARCH(i386:x86-64)
#endif
ENTRY(hosted_start)

/* Where a part of the image may begin: the host shows its file in pieces of this size. */
#define HOSTED_PIECE	0x10000

PHDRS {
	text PT_LOAD FLAGS(5);		/* read and run */
	rodata PT_LOAD FLAGS(4);	/* read */
#ifdef CONFIG_HOSTED_GRANULE_16K
	inittext PT_LOAD FLAGS(5);	/* read and run until it is freed */
	data PT_LOAD FLAGS(6);		/* read and write */
#else
	data PT_LOAD FLAGS(7);		/* read, write, and run what is freed after the start */
#endif
	dynamic PT_DYNAMIC FLAGS(6);
	note PT_NOTE FLAGS(4);		/* what the host has to know before it places the image */
}

jiffies = jiffies_64;

SECTIONS
{
	. = 0;
	_text = .;

	.text : {
		_stext = .;
		HEAD_TEXT
#ifdef CONFIG_HOSTED_LATER
		/*
		 * What begins as the first disk with a file system of its kind is mounted (fs/later.c), and is
		 * not freed after the start. A '?' stands for the '/' of a path, which would begin a comment here.
		 */
		*fs?xfs?*.o(.init.text .init.text.*)
		*fs?btrfs?*.o(.init.text .init.text.*)
		*fs?fat?*.o(.init.text .init.text.*)
		*crypto?xor.o(.init.text .init.text.*)
		*lib?raid6?*.o(.init.text .init.text.*)
#endif
		TEXT_TEXT
		SCHED_TEXT
		LOCK_TEXT
		KPROBES_TEXT
		IRQENTRY_TEXT
		SOFTIRQENTRY_TEXT
#ifdef CONFIG_HOSTED_X86_64
		/*
		 * What indirect branches and returns go by (lib/branches_x86_64.S), last, so that the pieces before
		 * it are the file's: the host copies the set for its processor over the first. The two addresses
		 * differ in the bits that the file says, and the host puts the image at a multiple of 2 MiB. What
		 * is between them is addresses, and bytes of the file that nobody reads.
		 */
		. = ALIGN(HOSTED_PIECE);
		. = (. & 0x100000) ? ALIGN(0x200000) : .;
		__hosted_branches_untrain = .;
		KEEP(*(.hosted.branches.untrain))
		. = __hosted_branches_untrain + HOSTED_BRANCHES_APART;
		hosted_branches = .;
		KEEP(*(.hosted.branches))
#endif
		_etext = .;
	} :text

	/* The sections the generic macros make follow the part of the one before. */
	. = ALIGN(HOSTED_PIECE);
	.hosted.rodata : {
		__hosted_rodata = .;
#ifdef CONFIG_HOSTED_X86_64
		__hosted_branches_sets = .;
		KEEP(*(.hosted.branches.sets))
		__hosted_branches_sets_end = .;
#endif
#ifdef CONFIG_HOSTED_LATER
		/* Their initcalls, each list in the order that the kernel's start would have. */
		. = ALIGN(8);
		hosted_later_xfs = .;
		KEEP(*fs?xfs?*.o(.initcall*.init))
		hosted_later_btrfs = .;
		KEEP(*crypto?xor.o(.initcall1.init))
		KEEP(*lib?raid6?*.o(.initcall4.init))
		KEEP(*crypto?xor.o(.initcall6.init))
		KEEP(*fs?btrfs?*.o(.initcall*.init))
		hosted_later_vfat = .;
		KEEP(*fs?fat?*.o(.initcall*.init))
		hosted_later_end = .;
		/* What those read of what is freed otherwise. None of it is written. */
		*fs?xfs?*.o(.init.data .init.data.* .init.rodata .init.rodata.*)
		*fs?btrfs?*.o(.init.data .init.data.* .init.rodata .init.rodata.*)
		*fs?fat?*.o(.init.data .init.data.* .init.rodata .init.rodata.*)
		*crypto?xor.o(.init.data .init.data.* .init.rodata .init.rodata.*)
		*lib?raid6?*.o(.init.data .init.data.* .init.rodata .init.rodata.*)
#endif
	} :rodata
	RO_DATA(PAGE_SIZE)
	EXCEPTION_TABLE(16)
	.hosted.note : {
		KEEP(*(.hosted.note))
#ifdef CONFIG_HOSTED_X86_64
		/* Sizes of the name and of what is said, the kind, "DSX", and where the sets are. */
		LONG(4) LONG(32) LONG(3) LONG(0x00585344)
		QUAD(ABSOLUTE(hosted_branches)) QUAD(ABSOLUTE(__hosted_branches_sets))
		QUAD(HOSTED_BRANCHES_LEN) QUAD(HOSTED_BRANCHES_KINDS)
#endif
	} :rodata :note

	. = ALIGN(HOSTED_PIECE);
#ifdef CONFIG_HOSTED_GRANULE_16K
	.hosted.init : {
		__init_begin = .;
	} :inittext
	INIT_TEXT_SECTION(PAGE_SIZE)
	. = ALIGN(HOSTED_PIECE);
	.hosted.initdata : {
		__hosted_init_text_end = .;
	} :data
#else
	.hosted.init : {
		__init_begin = .;
	} :data
	INIT_TEXT_SECTION(PAGE_SIZE)
#endif
	INIT_DATA_SECTION(16)
	PERCPU_SECTION(L1_CACHE_BYTES)
	/*
	 * What the host process applies after it has chosen where the kernel goes. Nobody reads it
	 * once the kernel runs, so its megabyte is freed with what is used to start alone.
	 */
	.dynamic : { *(.dynamic) } :data :dynamic
	.rela.dyn : {
		__rela_begin = .;
		*(.rela .rela.*)
		__rela_end = .;
	} :data
	. = ALIGN(PAGE_SIZE);
	__init_end = .;

	_sdata = .;
	RW_DATA(L1_CACHE_BYTES, PAGE_SIZE, THREAD_SIZE)

	_edata = .;

	BSS_SECTION(0, 0, 0)
	_end = .;

	STABS_DEBUG
	DWARF_DEBUG
	ELF_DETAILS

#ifdef CONFIG_HOSTED_GRANULE_16K
	/*
	 * The host makes the code freed after the start the kernel's memory again in whole pages of
	 * its own; a part that began or ended inside one could not be, and its memory would be kept.
	 */
	ASSERT(__init_begin % HOSTED_PIECE == 0, "the code freed after the start begins inside a piece")
	ASSERT(__hosted_init_text_end % HOSTED_PIECE == 0, "the code freed after the start ends inside a piece")
#endif

	ASSERT(__rela_begin >= __init_begin && __rela_end <= __init_end,
	       "the relocations are kept after the start")

#ifdef CONFIG_HOSTED_X86_64
	ASSERT((__hosted_branches_untrain & 0x104104) == 0, "the returns are not where they have to be")
	ASSERT(__hosted_branches_sets_end - __hosted_branches_sets ==
	       HOSTED_BRANCHES_LEN * HOSTED_BRANCHES_KINDS, "a set of branches is missing")
#endif

#ifdef CONFIG_HOSTED_LATER
	/* An entry has 4 or 8 bytes: XFS one, Btrfs with what it needs four, and FAT two. */
	ASSERT(hosted_later_btrfs > hosted_later_xfs &&
	       hosted_later_vfat - hosted_later_btrfs == 4 * (hosted_later_btrfs - hosted_later_xfs) &&
	       hosted_later_end - hosted_later_vfat == 2 * (hosted_later_btrfs - hosted_later_xfs),
	       "a file system that is to begin later does not: its initcalls are not where they were looked for")
#endif

	DISCARDS
	/DISCARD/ : {
		*(.dynsym .dynstr .hash .gnu.hash .interp .eh_frame)
#ifdef CONFIG_HOSTED_WASM
		/* What modules are built with. The other kernels' own link takes it out at its end. */
		*(.modinfo)
#endif
	}
}
