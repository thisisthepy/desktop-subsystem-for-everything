// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * x_fr2_a_programs_memory_is_only_used_where_it_is_and_is_closed_again
 *
 * What the kernel's code inside a program's compartment relies on (asm/direct.h), as far as code in the
 * kernel's process can see it: here it does nothing, each instruction that may only run inside has a
 * place to go on at outside, which closes the program's memory and says what is left, and no range that
 * goes past the program's addresses is used.
 */

#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/string.h>

#include <asm/change_queue.h>
#include <asm/direct.h>
#include <asm/door.h>
#include <asm/host.h>

#ifdef CONFIG_HOSTED_ARM64
#define WAYS	10
#define TOLD	(&current->thread.door.state)

/*
 * Goes on at `fixup` as code that left with these registers: `left` bytes to go, `result` as what a word
 * held, and `failed` as what the store that was to change it said. Nothing is open on this processor.
 */
static unsigned long goes_on(unsigned long fixup, unsigned long result, unsigned long left, u32 *old,
			     bool *open, unsigned long failed)
{
	register unsigned long x0 asm("x0") = 0;
	register u32 *x1 asm("x1") = old;
	register unsigned long x2 asm("x2") = left;
	register unsigned long x6 asm("x6") = result;
	register unsigned long x7 asm("x7") = failed;

	/* What rings goes back to where x9 says, as it called another function. */
	asm volatile("adr x9, 1f\n\t"
		     "blr %[fixup]\n"
		     "1:"
		     : "+r" (x0), "+r" (x1), "+r" (x2), "+r" (x6), "+r" (x7)
		     : [fixup] "r" (fixup)
		     : "x3", "x4", "x5", "x9", "x30", "memory", "cc");
	*open = false;
	return x0;
}
#else
#define WAYS	19
#define TOLD	true
#define AC	0x40000

/* Goes on at `fixup` as code that left with these registers, and with the program's memory open. */
static unsigned long goes_on(unsigned long fixup, unsigned long result, unsigned long left, u32 *old,
			     bool *open, unsigned long failed)
{
	/* It goes there as the compiler has it, which has one register for it. */
	register unsigned long to asm("r11") = fixup;
	unsigned long flags;

	asm volatile("pushfq\n\t"
		     "orq %[ac], (%%rsp)\n\t"
		     "popfq\n\t"
		     "call __x86_indirect_thunk_r11\n\t"
		     "pushfq\n\t"
		     "popq %[flags]\n\t"
		     "pushfq\n\t"
		     "andq %[not], (%%rsp)\n\t"
		     "popfq"
		     : "+a" (result), "+c" (left), [flags] "=&r" (flags)
		     : "r" (to), "S" (old), [ac] "i" (AC), [not] "i" (~AC)
		     : "memory", "cc");
	*open = flags & AC;
	return result;
}
#endif

static const char *wrong_ways(void)
{
	const struct hosted_direct_way *way;
	unsigned long before = 0;

	for (way = hosted_direct_ways; way < hosted_direct_ways_end; way++) {
		unsigned long begin = (unsigned long)&way->begin + way->begin;
		unsigned long end = (unsigned long)&way->end + way->end;
		unsigned long fixup = (unsigned long)&way->fixup + way->fixup;

		if (begin < before || end <= begin)
			return "the ways are not in order";
		if (hosted_user_fixup(begin) != fixup || hosted_user_fixup(end - 1) != fixup)
			return "an instruction has no place to go on at";
		if (begin != before && hosted_user_fixup(begin - 1))
			return "an instruction before a way goes on elsewhere";
		if (hosted_user_fixup(fixup))
			return "a place to go on at has another";
		before = end;
	}
	if (hosted_direct_ways_end - hosted_direct_ways != WAYS)
		return "a function is not among the ways";
	if (hosted_user_fixup(before) || hosted_user_fixup((unsigned long)wrong_ways))
		return "code that uses no program's memory goes on elsewhere";
	return NULL;
}

static unsigned long goes_to(const struct hosted_direct_way *way)
{
	return (unsigned long)&way->fixup + way->fixup;
}

/* The way that begins right in the function at `at`. */
static const struct hosted_direct_way *way_in(void *at)
{
	const struct hosted_direct_way *way;

	for (way = hosted_direct_ways; way < hosted_direct_ways_end; way++)
		if ((unsigned long)&way->begin + way->begin >= (unsigned long)at)
			break;
	return way;
}

static const char *wrong_fixups(void)
{
	/* The copy's, and those of the word before and after it was changed. */
	const struct hosted_direct_way *word = way_in(hosted_direct_word);
#ifdef CONFIG_HOSTED_ARM64
	unsigned long unrung = goes_to(way_in(hosted_direct_ring));
#else
	unsigned long unrung = goes_to(way_in(hosted_ring));
#endif
	unsigned long left = goes_to(way_in(hosted_direct_from));
	unsigned long not = goes_to(word), done = goes_to(word + 1);
	u32 old = 1;
	bool open;

	if (goes_on(left, 9, 5, &old, &open, 0) != 5 || open)
		return "a copy that stopped does not say what is left, or leaves the memory open";
	if (goes_on(goes_to(way_in(hosted_direct_to)), 9, 5, &old, &open, 0) != 5 || open ||
	    goes_on(goes_to(way_in(hosted_direct_clear)), 9, 5, &old, &open, 0) != 5 || open)
		return "bytes that were not all written are not said to be left";
	if (goes_on(not, 9, 0, &old, &open, 0) || open || old != 1)
		return "a word that was not changed is said to be, or its memory stays open";
	if (IS_ENABLED(CONFIG_HOSTED_ARM64) && (goes_on(done, 9, 0, &old, &open, 1) || old != 1))
		return "a word whose store failed is said to be changed";
	if (goes_on(done, 9, 0, &old, &open, 0) != 1 || open || old != 9)
		return "a word that was changed is not said to be, or its memory stays open";
	if (goes_on(unrung, 9, 0, &old, &open, 0) != 0)
		return "a processor that was not rung is said to be";
	if (goes_on(goes_to(way_in(hosted_direct_save)), 9, 0, &old, &open, 0) ||
	    goes_on(goes_to(way_in(hosted_direct_load)), 9, 0, &old, &open, 0))
		return "registers that were not all kept or given are said to be";
#ifndef CONFIG_HOSTED_ARM64
	if (goes_on(goes_to(way_in(hosted_direct_out)), 9, 5, &old, &open, 0) != 9)
		return "code that was about to leave does not go on as it was";
	if (goes_on(goes_to(way_in(hosted_direct_waits)), 9, 5, &old, &open, 0))
		return "a thread that did not wait is said to be woken";
	if (goes_on(goes_to(way_in(hosted_direct_entry)), 0, 0, &old, &open, 0) != 1)
		return "a page that is not in the program's tables is said to be";
	if (goes_on(goes_to(way_in(hosted_direct_written)), 0, 0, &old, &open, 0) != 1)
		return "a page that can only be read is said to be one that can be written";
	if (goes_on(goes_to(way_in(hosted_direct_taken)), 0, 0, &old, &open, 0) != 1 ||
	    goes_on(goes_to(way_in(hosted_direct_room)), 0, 0, &old, &open, 0) != 1)
		return "a page that the program has is said to be gone, or to have room";
	if (goes_on(goes_to(way_in(hosted_direct_unwritten)), 0, 0, &old, &open, 0) != 1)
		return "a page that can be written is said to be one that can only be read";
	if (goes_on(goes_to(way_in(hosted_direct_show)), 0, 0, &old, &open, 0) != 1)
		return "a page that the kernel's code does not reach is said to be reached";
#endif
#ifdef CONFIG_HOSTED_ARM64
	if (goes_on(goes_to(way_in(hosted_direct_counter)), 9, 0, &old, &open, 0) != ~0UL)
		return "a counter that was not read has a value";
#endif
	if (goes_on(goes_to(way_in(hosted_direct_forget)), 9, 0, &old, &open, 0))
		return "what was not forgotten is said to be";
	return NULL;
}

static const char *wrong_outside(void)
{
	static u8 registers[576] __aligned(64);
	char to[8] = "before", from[8] = "after";
	u32 word = 3, old = 3;
	bool begun;
#ifndef CONFIG_HOSTED_ARM64
	unsigned long words[HOSTED_DOOR_WORDS] = {};
#endif

	if (hosted_is_inside())
		return "the kernel's process is taken for a compartment";
	if (hosted_direct_to(to, from, sizeof(to), TOLD) != sizeof(to) || strcmp(to, "before") ||
	    hosted_direct_from(to, from, sizeof(to), TOLD) != sizeof(to) || strcmp(to, "before"))
		return "a copy was made outside";
	if (hosted_direct_clear(to, sizeof(to), TOLD) != sizeof(to) || strcmp(to, "before"))
		return "bytes were cleared outside";
	if (hosted_direct_word(&word, &old, 4, TOLD) || word != 3 || old != 3)
		return "a word was changed outside";
	if (hosted_ring(0) || hosted_inside_send(0, HOSTED_IRQ_RESCHEDULE))
		return "a processor is rung outside";
	if (hosted_direct_fill(PAGE_SIZE, PAGE_SIZE, &begun) || begun)
		return "a page of a program's is filled outside";
	if (hosted_entry_new(PAGE_SIZE, PAGE_SIZE) || hosted_entry_of_room(PAGE_SIZE) ||
	    hosted_entry_taken(PAGE_SIZE) || hosted_entry_written(PAGE_SIZE) ||
	    hosted_entry_unwritten(PAGE_SIZE))
		return "the compartment's tables are written outside";
	memset(registers, 0x5a, sizeof(registers));
#ifdef CONFIG_HOSTED_ARM64
	if (hosted_direct_save(registers, TOLD) || hosted_direct_load(registers, TOLD) ||
#else
	if (hosted_direct_save(registers) || hosted_direct_load(registers) ||
#endif
	    memchr_inv(registers, 0x5a, sizeof(registers)))
		return "the registers of the host's thread are taken for a program's";
#ifdef CONFIG_HOSTED_ARM64
	if (hosted_direct_counter(TOLD) != ~0UL)
		return "the compartment's counter is used outside";
#endif
#ifndef CONFIG_HOSTED_ARM64
	hosted_direct_out(words);
	if (hosted_direct_waits(words) || memchr_inv(words, 0, sizeof(words)))
		return "code that is outside leaves once more";
#endif
	if (hosted_direct_forget(TOLD))
		return "the compartment's tables are used outside";
	return NULL;
}

static const char *wrong_range(void)
{
	const unsigned long gap = HOSTED_INSIDE_GAP, behind = HOSTED_INSIDE_GAP_END;
	/* On ARM64 the gap is the end of a program's addresses. */
	const unsigned long end = IS_ENABLED(CONFIG_HOSTED_ARM64) ? 1UL << 48 : 1UL << 47;
	const bool more = behind < end;

	if (!hosted_direct_has(0, gap, end) || !hosted_direct_has(gap - 4, 4, end) ||
	    hosted_direct_has(behind, end - behind, end) != more ||
	    hosted_direct_has(end - 4, 4, end) != more)
		return "a program's own bytes are refused";
	if (hosted_direct_has(gap - 4, 5, end) || hosted_direct_has(gap, 4, end) ||
	    hosted_direct_has(behind - 1, 2, end) || hosted_direct_has(0, end, end))
		return "the way into the kernel is taken for a program's bytes";
	if (hosted_direct_has(end - 4, 5, end) || hosted_direct_has(end, 1, end) ||
	    hosted_direct_has(end - 4, 8, end - 4))
		return "bytes behind a program's addresses are used";
	if (hosted_direct_has(16, ULONG_MAX, end) || hosted_direct_has(behind, ULONG_MAX - 3, end) ||
	    hosted_direct_has(ULONG_MAX - 3, 8, end) || hosted_direct_has(-(1UL << 47), 8, end))
		return "bytes that go round the end of all addresses are used";
	return NULL;
}

static int __init direct_test(void)
{
	const char *wrong = wrong_ways() ?: wrong_fixups() ?: wrong_outside() ?: wrong_range();

	pr_info("hosted_direct: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "a program's memory is used only inside, and closed again");
	return 0;
}
late_initcall(direct_test);
