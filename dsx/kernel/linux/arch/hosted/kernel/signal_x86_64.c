// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A signal's frame on a guest process's stack, as x86-64 programs know it: the handler is
 * entered with the frame below it, and rt_sigreturn puts back what the frame holds.
 *
 * The frame is x86-64 Linux's: the address the handler returns to, a ucontext with the
 * registers, the siginfo, and above them the thread's extended state as an XSAVE area in the
 * standard form. The registers are the kernel's; the extended state is the host's, which
 * writes it into pages of the kernel and takes it back from them. In the program's compartment the
 * processor has it, and writes and takes it there itself, in the same form.
 */

#include <linux/errno.h>
#include <linux/gfp.h>
#include <linux/kernel.h>
#include <linux/mm.h>
#include <linux/sched.h>
#include <linux/sched/signal.h>
#include <linux/signal.h>
#include <linux/string.h>
#include <linux/syscalls.h>
#include <linux/uaccess.h>

#include <asm/cpu_x86_64.h>
#include <asm/direct.h>
#include <asm/door.h>
#include <asm/host.h>
#include <asm/processor.h>
#include <asm/processor-flags.h>
#include <asm/sigcontext.h>
#include <asm/ucontext.h>

struct rt_sigframe {
	char __user *pretcode;
	struct ucontext uc;
	struct siginfo info;
	/* The extended state is where uc.uc_mcontext.fpstate says. */
};

/* The stack below the stack pointer that x86-64 code may use without moving the pointer. */
#define RED_ZONE		128

/* An area's first part (what fxsave writes) and its header. */
#define EXTENDED_LEGACY		sizeof(struct _fpstate_64)
#define EXTENDED_HEADER		sizeof(struct _header)
/* The x87 and SSE parts: the ones an area of the first part alone has. */
#define EXTENDED_FIRST_PARTS	3UL

/* The flags a program may set for itself, and so the ones a frame may bring back. */
#define FLAGS_OF_USER	(X86_EFLAGS_AC | X86_EFLAGS_OF | X86_EFLAGS_DF | X86_EFLAGS_TF | \
			 X86_EFLAGS_SF | X86_EFLAGS_ZF | X86_EFLAGS_AF | X86_EFLAGS_PF | \
			 X86_EFLAGS_CF | X86_EFLAGS_RF)

/* Where an area keeps what the kernel says about it: bytes the processor leaves alone. */
static struct _fpx_sw_bytes *said_of(unsigned long area)
{
	return (struct _fpx_sw_bytes *)(area + offsetof(struct _fpstate_64, sw_reserved));
}

/*
 * The parts that the host's compartments may give a thread (USER in dsx/syscall/extended.rs): x87, SSE, AVX,
 * AVX-512's three and the protection keys. Behind the first two each has a place of its own in an area.
 */
#define PARTS			0x2e7UL
#define PART_AVX		(1UL << 2)
#define PARTS_LEAF		0xd
/* What the processor writes of MXCSR in an area, and as what it begins. */
#define MXCSR_BEGINS		0x1f80

/* Where each part ends in an area of the standard form, and the bits of MXCSR that the processor has. */
static unsigned int part_ends[10] __ro_after_init;
static u32 mxcsr_known __ro_after_init;

/* An area's first part as fxsave writes it: outside, of the host's thread. Its mask is the processor's. */
static struct _fpstate_64 own_area __initdata __aligned(64);

void __init hosted_signal_finds(void)
{
	unsigned int part;
	u32 out[4];

	BUILD_BUG_ON(PARTS >> ARRAY_SIZE(part_ends));
	for (part = 2; part < ARRAY_SIZE(part_ends); part++) {
		if (!(PARTS & BIT(part)) || hosted_highest(PARTS_LEAF) < PARTS_LEAF)
			continue;
		hosted_cpuid(PARTS_LEAF, part, out);
		if (out[HOSTED_EAX])
			part_ends[part] = out[HOSTED_EBX] + out[HOSTED_EAX];
	}
	asm volatile("fxsave64 %0" : "=m" (own_area));
	/* A processor from before the mask has what every one has. */
	mxcsr_known = own_area.mxcsr_mask ?: 0xffbf;
}

/* The parts that the processor keeps for the thread here (XCR0). */
static unsigned long parts_here(void)
{
	u32 low, high;

	asm volatile("xgetbv" : "=a" (low), "=d" (high) : "c" (0));
	return low | (unsigned long)high << 32;
}

/* How long an area with `parts` is, or 0 for a part that has no place in one. */
static unsigned long area_length(unsigned long parts)
{
	unsigned long length = EXTENDED_LEGACY + EXTENDED_HEADER, left = parts & ~EXTENDED_FIRST_PARTS;
	unsigned int part;

	if (parts & ~PARTS)
		return 0;
	for_each_set_bit(part, &left, ARRAY_SIZE(part_ends)) {
		if (!part_ends[part])
			return 0;
		length = max_t(unsigned long, length, part_ends[part]);
	}
	return length;
}

/*
 * As guest_extended of the host's, by the processor itself in the thread's compartment: 0 outside, and when
 * the thread left meanwhile, where the host is to be asked. The bytes that the processor does not write
 * are zeros: they go to the program.
 */
static unsigned long extended_here(unsigned long area, unsigned long *features)
{
	unsigned long length, parts;

	if (!hosted_is_inside())
		return 0;
	/* Should the thread leave behind this question, nothing is saved either. */
	parts = parts_here();
	length = area_length(parts);
	if (!length || length > HOSTED_EXTENDED_MOST - FP_XSTATE_MAGIC2_SIZE)
		return 0;
	memset((void *)area, 0, length);
	if (!hosted_direct_save((void *)area))
		return 0;
	*features = parts;
	return length;
}

#ifdef CONFIG_HOSTED_DOOR
unsigned long hosted_extended_here(unsigned long area)
{
	unsigned long parts, length = extended_here(area, &parts);

	/* The processor wrote the first two parts, also where it says that they are as at its start. */
	if (length)
		*(u64 *)(area + EXTENDED_LEGACY) |= EXTENDED_FIRST_PARTS;
	return length;
}
#endif

/*
 * Whether the processor takes the `length` bytes at `area`, which are the program's word, for a thread that
 * has `parts`: as the host looks them over (takes() in dsx/syscall/extended.rs). The rest of the header, which
 * no processor reads, is cleared.
 */
static bool area_fits(unsigned long area, unsigned long length, unsigned long parts)
{
	u64 *header = (u64 *)(area + EXTENDED_LEGACY);
	struct _fpstate_64 *first = (struct _fpstate_64 *)area;
	unsigned long needs;

	/* Behind the parts the header has two words that are zeros in the standard form. */
	if ((header[0] & ~(u64)parts) || header[1] || header[2])
		return false;
	needs = area_length(header[0]);
	if (!needs || needs > length)
		return false;
	/* The processor reads MXCSR also where no part that it belongs to has values. */
	if (first->mxcsr & ~mxcsr_known)
		return false;
	memset(header + 1, 0, EXTENDED_HEADER - sizeof(*header));
	if (!(header[0] & (BIT(1) | PART_AVX)))
		first->mxcsr = MXCSR_BEGINS;
	return true;
}

int hosted_signal_frame(struct ksignal *signal, struct pt_regs *regs)
{
	struct thread_struct *thread = &current->thread;
	sigset_t *blocked = sigmask_to_save();
	bool was_on_stack = on_sig_stack(regs->sp);
	struct rt_sigframe __user *frame;
	struct sigcontext *context;
	struct _fpx_sw_bytes *said;
	unsigned long area, length, sp, top, features = 0;
	void __user *extended;
	struct ucontext uc;
	int error = -EFAULT;

	/* x86-64 has no way back from a handler but the one the program names. */
	if (!(signal->ka.sa.sa_flags & SA_RESTORER))
		return -EFAULT;

	area = __get_free_pages(GFP_KERNEL, HOSTED_EXTENDED_ORDER);
	if (!area)
		return -ENOMEM;
	length = extended_here(area, &features);
	if (!length)
		length = hosted_host->guest_extended(thread->guest, __pa(area),
						     HOSTED_EXTENDED_MOST - FP_XSTATE_MAGIC2_SIZE,
						     &features);
	if (length < EXTENDED_LEGACY + EXTENDED_HEADER ||
	    length > HOSTED_EXTENDED_MOST - FP_XSTATE_MAGIC2_SIZE)
		goto out;
	/*
	 * The first two parts always count, as in every frame of Linux: a handler that changes a control
	 * word there does not look at the header. The host writes out the values of one that has none.
	 */
	*(u64 *)(area + EXTENDED_LEGACY) |= EXTENDED_FIRST_PARTS;
	said = said_of(area);
	memset(said, 0, sizeof(*said));
	said->magic1 = FP_XSTATE_MAGIC1;
	said->extended_size = length + FP_XSTATE_MAGIC2_SIZE;
	said->xfeatures = features;
	said->xstate_size = length;
	*(u32 *)(area + length) = FP_XSTATE_MAGIC2;
	length += FP_XSTATE_MAGIC2_SIZE;

	top = sigsp(regs->sp - RED_ZONE, signal);
	sp = round_down(top - length, 64);
	extended = (void __user *)sp;
	sp -= sizeof(*frame);
	/* As after a call: the handler finds its return address at a multiple of 16 less 8. */
	sp = round_down(sp, 16) - 8;
	frame = (struct rt_sigframe __user *)sp;
	/* A frame that does not fit on the stack for signals is not written below it. */
	if ((was_on_stack || top != regs->sp - RED_ZONE) && !__on_sig_stack(sp))
		goto out;

	memset(&uc, 0, sizeof(uc));
	uc.uc_flags = UC_FP_XSTATE | UC_SIGCONTEXT_SS | UC_STRICT_RESTORE_SS;
	uc.uc_stack.ss_sp = (void __user *)current->sas_ss_sp;
	uc.uc_stack.ss_flags = sas_ss_flags(regs->sp);
	uc.uc_stack.ss_size = current->sas_ss_size;
	uc.uc_sigmask = *blocked;
	context = &uc.uc_mcontext;
	context->r8 = regs->r8;
	context->r9 = regs->r9;
	context->r10 = regs->r10;
	context->r11 = regs->r11;
	context->r12 = regs->r12;
	context->r13 = regs->r13;
	context->r14 = regs->r14;
	context->r15 = regs->r15;
	context->di = regs->di;
	context->si = regs->si;
	context->bp = regs->bp;
	context->bx = regs->bx;
	context->dx = regs->dx;
	context->ax = regs->ax;
	context->cx = regs->cx;
	context->sp = regs->sp;
	context->ip = regs->ip;
	context->flags = regs->flags;
	context->cs = regs->cs;
	context->ss = regs->ss;
	context->err = thread->error_code;
	context->trapno = thread->trap_nr;
	context->oldmask = blocked->sig[0];
	context->cr2 = thread->cr2;
	context->fpstate = (unsigned long)extended;

	if (copy_to_user(extended, (void *)area, length) ||
	    copy_to_user(&frame->uc, &uc, sizeof(uc)) ||
	    put_user((char __user *)signal->ka.sa.sa_restorer, &frame->pretcode))
		goto out;
	if (signal->ka.sa.sa_flags & SA_SIGINFO) {
		if (copy_siginfo_to_user(&frame->info, &signal->info))
			goto out;
	}

	regs->di = signal->sig;
	regs->si = (unsigned long)&frame->info;
	regs->dx = (unsigned long)&frame->uc;
	/* A handler may take any number of arguments: none of them is in a vector register. */
	regs->ax = 0;
	regs->ip = (unsigned long)signal->ka.sa.sa_handler;
	regs->sp = sp;
	regs->flags &= ~(X86_EFLAGS_DF | X86_EFLAGS_RF | X86_EFLAGS_TF);
	error = 0;
out:
	free_pages(area, HOSTED_EXTENDED_ORDER);
	return error;
}

/*
 * Gives the thread the extended state the frame holds. A frame without one leaves the thread
 * with what a processor starts with, and one whose area the kernel did not describe has the
 * first part alone.
 */
static bool extended_back(unsigned long from)
{
	void __user *extended = (void __user *)from;
	struct thread_struct *thread = &current->thread;
	unsigned long area, length = EXTENDED_LEGACY + EXTENDED_HEADER;
	struct _fpx_sw_bytes *said;
	bool taken = false;

	area = __get_free_pages(GFP_KERNEL, HOSTED_EXTENDED_ORDER);
	if (!area)
		return false;
	/* A longer area is copied whole. */
	memset((void *)area, 0, length);
	if (extended) {
		if (copy_from_user((void *)area, extended, EXTENDED_LEGACY))
			goto out;
		said = said_of(area);
		if (said->magic1 == FP_XSTATE_MAGIC1 &&
		    said->xstate_size >= EXTENDED_LEGACY + EXTENDED_HEADER &&
		    said->xstate_size <= HOSTED_EXTENDED_MOST - FP_XSTATE_MAGIC2_SIZE &&
		    said->extended_size >= said->xstate_size + FP_XSTATE_MAGIC2_SIZE) {
			length = said->xstate_size;
			if (copy_from_user((void *)(area + EXTENDED_LEGACY),
					   extended + EXTENDED_LEGACY,
					   length - EXTENDED_LEGACY + FP_XSTATE_MAGIC2_SIZE))
				goto out;
			if (*(u32 *)(area + length) != FP_XSTATE_MAGIC2)
				goto out;
		} else {
			*(u64 *)(area + EXTENDED_LEGACY) = EXTENDED_FIRST_PARTS;
		}
	}
	if (hosted_is_inside()) {
		if (!area_fits(area, length, parts_here()))
			goto out;
		taken = hosted_direct_load((void *)area);
	}
	/* Also when the thread left before it had them all. */
	if (!taken)
		taken = hosted_host->guest_set_extended(thread->guest, __pa(area), length);
out:
	free_pages(area, HOSTED_EXTENDED_ORDER);
	return taken;
}

SYSCALL_DEFINE0(rt_sigreturn)
{
	struct thread_struct *thread = &current->thread;
	struct pt_regs *regs = &thread->regs;
	struct rt_sigframe __user *frame;
	struct sigcontext *context;
	struct ucontext uc;

	/* The handler returned through the frame's first word, which is gone from the stack. */
	frame = (struct rt_sigframe __user *)(regs->sp - sizeof(long));
	if (copy_from_user(&uc, &frame->uc, sizeof(uc)))
		goto bad;
	set_current_blocked(&uc.uc_sigmask);

	context = &uc.uc_mcontext;
	regs->r8 = context->r8;
	regs->r9 = context->r9;
	regs->r10 = context->r10;
	regs->r11 = context->r11;
	regs->r12 = context->r12;
	regs->r13 = context->r13;
	regs->r14 = context->r14;
	regs->r15 = context->r15;
	regs->di = context->di;
	regs->si = context->si;
	regs->bp = context->bp;
	regs->bx = context->bx;
	regs->dx = context->dx;
	regs->ax = context->ax;
	regs->cx = context->cx;
	regs->sp = context->sp;
	regs->ip = context->ip;
	/* The segments stay the kernel's: a guest process has one code and one stack segment. */
	regs->flags = (regs->flags & ~FLAGS_OF_USER) | (context->flags & FLAGS_OF_USER);

	if (!extended_back(context->fpstate))
		goto bad;
	if (restore_altstack(&frame->uc.uc_stack))
		goto bad;

	/*
	 * Not a call that returns a result: the thread goes on with exactly these registers. The way back in the
	 * compartment takes them from here, and one that left it has `changed` set.
	 */
	thread->in_syscall = false;
	if (!hosted_is_inside())
		thread->changed = true;
	return regs->ax;
bad:
	force_sig(SIGSEGV);
	return 0;
}
