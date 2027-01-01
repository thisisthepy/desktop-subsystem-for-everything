// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What kernel/door.c needs of an x86-64 processor. The kernel's code is in ring 0 in a compartment and in
 * ring 3 in the kernel's process.
 */

#include <linux/align.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/mm.h>
#include <linux/ptrace.h>
#include <linux/sched.h>
#include <linux/unaligned.h>

#include <asm/direct.h>
#include <asm/door.h>
#include <asm/host.h>
#include <asm/inside.h>
#include <asm/processor.h>
#include <asm/stack.h>

/* The addresses of a program begin here in the kernel's tables of a compartment. */
#define WINDOW	0xffff800000000000UL

/* CPUID 7, EBX: the processor refuses ring 0 a program's page (SMAP). */
#define FEATURES	7
#define FEATURE_SMAP	(1u << 20)

void __init hosted_door_finds(void)
{
	unsigned int a = FEATURES, b, c = 0, d;

	asm("cpuid" : "+a" (a), "=b" (b), "+c" (c), "=d" (d));
	hosted_inside_smap = b & FEATURE_SMAP;
	hosted_inside_window = WINDOW;
	hosted_signal_finds();
}

/* The bits of the processor's error code of a page fault. */
#define FAULT_WRITE	(1UL << 1)
#define FAULT_FETCH	(1UL << 4)

unsigned int hosted_door_access(unsigned long code)
{
	return code & FAULT_WRITE ? HOSTED_ACCESS_WRITE :
	       code & FAULT_FETCH ? HOSTED_ACCESS_EXECUTE :
				    HOSTED_ACCESS_READ;
}

/* The code of hosted_go_outside(), as of the few instructions that it is on this processor. */
static bool goes_out(unsigned long ip)
{
	return ip - (unsigned long)hosted_go_outside < 64;
}

bool hosted_door_went(unsigned long ip)
{
	return goes_out(ip) || ip - (unsigned long)hosted_direct_out < 32;
}

/*
 * A call of the host's is left with the address it returns to on top of the stack. hosted_go_outside() may
 * have a frame of its own there, with whatever its caller had in the registers it keeps, so the first of the
 * values that is the kernel's code is its caller.
 */
unsigned long hosted_door_caller(const unsigned long *words)
{
	const unsigned long *values = (const unsigned long *)words[HOSTED_DOOR_SP];
	const unsigned long *end = (const unsigned long *)hosted_stack_end();
	unsigned int at;

	for (at = 0; at < 8 && values + at < end; at++) {
		unsigned long value = READ_ONCE(values[at]);

		if (core_kernel_text(value) && !goes_out(value))
			return value;
	}
	return words[HOSTED_DOOR_IP];
}

void hosted_door_rest(struct thread_struct *thread, const unsigned long *words)
{
	thread->fsbase = words[HOSTED_DOOR_FSBASE];
	thread->gsbase = words[HOSTED_DOOR_GSBASE];
}

/* The flags the kernel's code computes with, and the one that is always set. */
#define FLAGS_KEPT	0xcd5UL
#define FLAGS_FIXED	0x202UL

/* lretq, by its two bytes. */
#define FAR_RETURN	0xcb48

/*
 * BPF's code may return by a far return, and writes the selector that it has for that just before
 * (net/bpf_jit_x86_64.c). When it left in between, that is ring 0's, and this process goes on with its own. The
 * kernel's own far returns are among hosted_direct_ways, or at the end of a call.
 */
static void selects_here(unsigned long ip, unsigned long sp)
{
	unsigned short here;

	if (!is_vmalloc_addr((void *)ip) || get_unaligned((const u16 *)ip) != FAR_RETURN)
		return;
	asm("movw %%cs, %0" : "=r" (here));
	put_unaligned((unsigned long)here, (unsigned long *)(sp + 8));
}

/* As the host leaves the registers of code that an interrupt broke off (interrupt_x86_64.S). */
struct pt_regs *hosted_door_record(const unsigned long *words, unsigned long ip, unsigned long sp)
{
	unsigned long flags = words[HOSTED_DOOR_FLAGS];
	struct pt_regs *record;

	selects_here(ip, sp);
	put_unaligned(ip, (unsigned long *)(sp - 8));
	put_unaligned((flags & FLAGS_KEPT) | FLAGS_FIXED, (unsigned long *)(sp - 16));
	record = (struct pt_regs *)ALIGN_DOWN(sp - 16 - sizeof(*record), 16);
	*record = (struct pt_regs) {
		.ax = words[0], .cx = words[1], .dx = words[2], .bx = words[3],
		.sp = sp, .bp = words[5], .si = words[6], .di = words[7],
		.r8 = words[8], .r9 = words[9], .r10 = words[10], .r11 = words[11],
		.r12 = words[12], .r13 = words[13], .r14 = words[14], .r15 = words[15],
		.orig_ax = -1, .ip = ip, .flags = flags,
	};
	return record;
}
