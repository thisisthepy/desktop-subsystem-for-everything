/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_DIRECT_H
#define _ASM_HOSTED_DIRECT_H

#include <linux/nospec.h>
#include <linux/types.h>

#include <asm/inside.h>

/*
 * The memory of the current task's program, used where it is by the kernel's code inside the program's
 * compartment (asm/inside.h). What cannot be done this way is left to the caller, who does it as code
 * outside does. Neither waits, and neither has the program's memory open longer than an instruction or
 * a run of bytes takes.
 */

/* Which way the bytes go: out of the program's memory, into it, or zeros into it. */
enum { FROM_USER, TO_USER, CLEAR_USER };

/* How many of the `count` bytes from `address` on were done, from the first. */
unsigned long hosted_direct_bytes(unsigned long address, void *kernel, unsigned long count, int what);

/*
 * Puts `new` in the word at `address` if it holds `*old`, in one step; what it held goes to `*old`.
 * False when nothing was done.
 */
bool hosted_direct_cmpxchg(unsigned long address, u32 *old, u32 new);

#ifdef CONFIG_HOSTED_DOOR
/*
 * mm/direct_x86_64.S and mm/direct_arm64.S. The copies and the one that clears return how many bytes are
 * left. The last argument is what each processor's needs to know of the thread.
 *
 * hosted_ring(), in a compartment: has the program's process wake processor `cpu`, which sleeps in the
 * host, and goes on. False, with nothing done, outside of one.
 */
#ifdef CONFIG_HOSTED_ARM64
/* Where the word is that says whether the thread is in its compartment. */
typedef const u32 *hosted_direct_told;
#define HOSTED_DIRECT_TOLD	(&current->thread.door.state)
unsigned long hosted_direct_from(void *kernel, const void *user, unsigned long count,
				 hosted_direct_told told);
unsigned long hosted_direct_to(void *user, const void *kernel, unsigned long count,
			       hosted_direct_told told);
bool hosted_direct_ring(unsigned long cpu, hosted_direct_told told);
#define hosted_ring(cpu)	hosted_direct_ring(cpu, HOSTED_DIRECT_TOLD)
/* The counter as the program reads it, or HOSTED_NO_CYCLES outside. */
u64 hosted_direct_counter(hosted_direct_told told);
/*
 * The thread's floating point and vector registers, but for SVE's, into a struct fpsimd_context behind its
 * head, and from there. False outside, or when it was not done.
 */
bool hosted_direct_save(void *record, hosted_direct_told told);
bool hosted_direct_load(const void *record, hosted_direct_told told);
#else
/* Whether the processor refuses a program's memory unless it is opened (SMAP). */
typedef bool hosted_direct_told;
#define HOSTED_DIRECT_TOLD	hosted_inside_smap
unsigned long hosted_direct_copy(void *to, const void *from, unsigned long count,
				 hosted_direct_told told);
#define hosted_direct_from	hosted_direct_copy
#define hosted_direct_to	hosted_direct_copy
bool hosted_ring(unsigned long cpu);
/*
 * In a compartment: writes the registers to `words`, as struct hosted_door has them, and leaves. It returns in
 * the kernel's process, with the registers that a function keeps. Outside it does nothing.
 */
void hosted_direct_out(unsigned long *words);
/*
 * As hosted_direct_out(), for a thread that waits in the host: it returns true in the compartment when that
 * has it go on there, and false in the kernel's process, or when nothing was done.
 */
bool hosted_direct_waits(unsigned long *words);
/*
 * hosted_entry_new() (asm/change_queue.h), where the compartment's first page is at `base`: 0 when it was done.
 * What is before that is for nothing.
 */
unsigned long hosted_direct_entry(unsigned long guest, unsigned long entry, unsigned long, unsigned long base);
/* hosted_entry_of_room(), the same way: the entry goes to `*entry`. */
unsigned long hosted_direct_room(unsigned long beside, unsigned long *entry, unsigned long, unsigned long base);
/* hosted_entry_taken(). */
unsigned long hosted_direct_taken(unsigned long guest, unsigned long, unsigned long, unsigned long base);
/* hosted_entry_written(), as above. `base` is where the other has it, and what is between is for nothing. */
unsigned long hosted_direct_written(unsigned long guest, unsigned long, unsigned long, unsigned long base);
/*
 * In a compartment: has the kernel's code reach at `at` the page that the program would have by the entry `page`, by
 * the entry at `entry` of a table that the program has no way to. With `page` 0 nothing is there any more. 0 when it
 * was done.
 */
unsigned long hosted_direct_show(unsigned long *entry, unsigned long page, unsigned long at);
/* hosted_entry_unwritten(), the same way. */
unsigned long hosted_direct_unwritten(unsigned long guest, unsigned long, unsigned long, unsigned long base);
/*
 * The thread's floating point and vector registers, all that XCR0 has, into an XSAVE area of the standard
 * form at a multiple of 64 bytes, and from there. False outside, or when it was not done. Nobody looks
 * over what is loaded: an area that the processor refuses ends the program's process.
 */
bool hosted_direct_save(void *area);
bool hosted_direct_load(const void *area);
#endif
/*
 * Has the thread's processor, on ARM64 each of the compartment's, forget what it looked up in the kernel's
 * tables there. False outside.
 */
bool hosted_direct_forget(hosted_direct_told told);
unsigned long hosted_direct_clear(void *user, unsigned long count, hosted_direct_told told);
bool hosted_direct_word(u32 *word, u32 *old, u32 new, hosted_direct_told told);

/* Instructions from `begin` up to `end`, and where to go on from any of them, each from its own place. */
struct hosted_direct_way {
	s32 begin, end, fixup;
};
extern const struct hosted_direct_way hosted_direct_ways[], hosted_direct_ways_end[];
#endif

/*
 * Copies the page of the program's at `from` into the new page that it will have by the entry `page`, before it has
 * that. False when it was not done: with `*begun` some of it may have been.
 */
bool hosted_direct_fill(unsigned long from, unsigned long page, bool *begun);

/*
 * Whether the window shows all of the `count` bytes from `address`, for a program whose addresses end
 * at `end`. An address behind them would lead to the kernel's own.
 */
static inline bool hosted_direct_has(unsigned long address, unsigned long count, unsigned long end)
{
	if (address >= end || count > end - address)
		return false;
	return address + count <= HOSTED_INSIDE_GAP || address >= HOSTED_INSIDE_GAP_END;
}

/*
 * `address` where hosted_direct_has() said that the window shows it, and 0 where it did not, by no branch:
 * for the processor, which goes on before it knows what was said.
 */
static inline unsigned long hosted_direct_masked(unsigned long address, unsigned long end)
{
	unsigned long before = array_index_mask_nospec(address, HOSTED_INSIDE_GAP);
	unsigned long behind = array_index_mask_nospec(address - HOSTED_INSIDE_GAP_END,
						       end - HOSTED_INSIDE_GAP_END);

	return address & (before | behind);
}

#endif
