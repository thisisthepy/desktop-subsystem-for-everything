// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A signal's frame on a guest process's stack, as ARM64 programs know it: the handler is entered
 * with the frame at its stack pointer, and rt_sigreturn puts back what the frame holds.
 *
 * The frame is ARM64 Linux's: the siginfo, then a ucontext whose sigcontext has the registers
 * and, in its __reserved bytes, records: the floating point and vector registers first, what the
 * processor said of the thread's last exception (ESR), the thread's other extended state (SVE and
 * the rest), and a record that ends them. Records that do not fit there continue after the frame,
 * where an extra_context record says. Above the frame is a frame record (x29 and x30), so a
 * handler's stack can be walked through it. The registers are the kernel's; the extended state
 * is the host's, which writes its records into pages of the kernel and takes them back from them. In the
 * program's compartment the processor has it, and without SVE the kernel's code writes and takes the one
 * record there itself.
 *
 * A handler returns to the address the program named (SA_RESTORER), or else to the vDSO's code
 * that makes rt_sigreturn (vdso/sigreturn_arm64.S).
 */

#include <linux/errno.h>
#include <linux/gfp.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/mm.h>
#include <linux/mman.h>
#include <linux/sched.h>
#include <linux/sched/signal.h>
#include <linux/signal.h>
#include <linux/string.h>
#include <linux/syscalls.h>
#include <linux/uaccess.h>

#include <asm/direct.h>
#include <asm/door.h>
#include <asm/elf.h>
#include <asm/host.h>
#include <asm/processor.h>
#include <asm/sigcontext.h>
#include <asm/ucontext.h>
#include <asm/unistd.h>
#include <asm/vdso.h>

#include "cpu_arm64.h"

struct rt_sigframe {
	struct siginfo info;
	struct ucontext uc;
};

struct frame_record {
	u64 fp;
	u64 lr;
};

/* Records are in 16-byte steps. */
#define RECORD_ALIGN		16
/* The room in __reserved for records, less an extra_context record and the end. */
#define RESERVED		sizeof_field(struct sigcontext, __reserved)
#define END_SIZE		round_up(sizeof(struct _aarch64_ctx), RECORD_ALIGN)
#define EXTRA_SIZE		round_up(sizeof(struct extra_context), RECORD_ALIGN)
#define BASE_ROOM		(RESERVED - EXTRA_SIZE - END_SIZE)

/* The single step's bit, and what a program may have in PSTATE. */
#define PSTATE_SS		(1UL << 21)
#define PSTATE_USER		(PSR_N_BIT | PSR_Z_BIT | PSR_C_BIT | PSR_V_BIT | PSTATE_SS | \
				 PSR_DIT_BIT | PSR_SSBS_BIT | PSR_TCO_BIT | PSR_BTYPE_MASK)
#define PSTATE_RUNS		(PSR_MODE_MASK | PSR_MODE32_BIT | PSR_D_BIT | PSR_A_BIT | \
				 PSR_I_BIT | PSR_F_BIT)

u64 hosted_user_pstate(struct task_struct *task, u64 pstate)
{
	/* A state that is not EL0's with no exception masked keeps only the flags. */
	if (pstate & PSTATE_RUNS)
		pstate &= PSR_N_BIT | PSR_Z_BIT | PSR_C_BIT | PSR_V_BIT;
	pstate &= PSTATE_USER;
	if (test_tsk_thread_flag(task, TIF_SINGLESTEP))
		return pstate | PSTATE_SS;
	return pstate & ~PSTATE_SS;
}

/*
 * Where the records go: in __reserved while they fit with room left for an extra_context and the
 * end, and after the frame from the first one that does not.
 */
struct layout {
	size_t base;
	size_t extra;
	bool spilled;
};

static size_t place_record(struct layout *layout, size_t size)
{
	size_t at;

	if (!layout->spilled && layout->base + size <= BASE_ROOM) {
		at = layout->base;
		layout->base += size;
		return at;
	}
	layout->spilled = true;
	at = RESERVED + layout->extra;
	layout->extra += size;
	return at;
}

unsigned long hosted_signal_minsigstksz __ro_after_init;

/*
 * The least stack a signal's handler needs: the frame with every record a thread may have (its
 * floating point and vector registers, the ESR, and SVE's when the compartments give it), the
 * frame record above it, and what aligning them may take, as ARM64's Linux works it out for its
 * processor. The compartments keep none of SME's state or FPMR (cpu_arm64.c), so a thread has
 * no record of them.
 */
static int __init hosted_signal_stack(void)
{
	struct layout layout = {};
	unsigned int length = hosted_sve_vl();

	place_record(&layout, round_up(sizeof(struct fpsimd_context), RECORD_ALIGN));
	place_record(&layout, round_up(sizeof(struct esr_context), RECORD_ALIGN));
	if (length)
		place_record(&layout, round_up(SVE_SIG_CONTEXT_SIZE(sve_vq_from_vl(length)),
					       RECORD_ALIGN));
	if (layout.spilled)
		layout.extra += END_SIZE;
	hosted_signal_minsigstksz = sizeof(struct rt_sigframe) + layout.extra +
				    round_up(sizeof(struct frame_record), 16) + 16;
	return 0;
}
/* After the processor's features are known (cpu_arm64.c, a core initcall). */
postcore_initcall(hosted_signal_stack);

/* Checks the host's records: each with a size in 16-byte steps, within `length`. */
static bool records_whole(unsigned long area, unsigned long length)
{
	unsigned long at = 0;

	while (at < length) {
		const struct _aarch64_ctx *head = (const void *)(area + at);

		if (length - at < sizeof(*head) || head->size < sizeof(*head) ||
		    head->size % RECORD_ALIGN || head->size > length - at)
			return false;
		at += head->size;
	}
	return at == length;
}

#ifdef CONFIG_HOSTED_DOOR
/*
 * As guest_extended of the host's, in the thread's compartment: 0 outside, when the thread left meanwhile, and
 * for one that may have more than this record.
 */
unsigned long hosted_extended_here(unsigned long area)
{
	struct fpsimd_context *record = (void *)area;

	BUILD_BUG_ON(offsetof(struct fpsimd_context, fpsr) != 8 ||
		     offsetof(struct fpsimd_context, vregs) != 16 || sizeof(*record) != 16 + 32 * 16);
	if (!hosted_is_inside() || hosted_sve_vl())
		return 0;
	record->head.magic = FPSIMD_MAGIC;
	record->head.size = sizeof(*record);
	return hosted_direct_save(record, HOSTED_DIRECT_TOLD) ? sizeof(*record) : 0;
}

/* The other way: false where the host is to be asked, also for records that it is to refuse. */
static bool extended_here_back(unsigned long area, unsigned long length)
{
	const struct fpsimd_context *record = (const void *)area;

	return hosted_is_inside() && !hosted_sve_vl() && length == sizeof(*record) &&
	       record->head.magic == FPSIMD_MAGIC && record->head.size == sizeof(*record) &&
	       hosted_direct_load(record, HOSTED_DIRECT_TOLD);
}
#else
static unsigned long hosted_extended_here(unsigned long area)
{
	return 0;
}

static bool extended_here_back(unsigned long area, unsigned long length)
{
	return false;
}
#endif

int hosted_signal_frame(struct ksignal *signal, struct pt_regs *regs)
{
	struct thread_struct *thread = &current->thread;
	sigset_t *blocked = sigmask_to_save();
	bool was_on_stack = on_sig_stack(regs->sp);
	unsigned long area, length, sp, top, at, features = 0, returns_to;
	struct rt_sigframe __user *frame;
	struct frame_record __user *record;
	struct layout layout = {};
	struct esr_context esr = {};
	struct extra_context extra = {};
	struct _aarch64_ctx end = {};
	size_t first, esr_at = 0, extra_at = 0, total;
	struct ucontext *uc;
	char *records;
	int error = -EFAULT;

	if (signal->ka.sa.sa_flags & SA_RESTORER)
		returns_to = (unsigned long)signal->ka.sa.sa_restorer;
	else
		returns_to = hosted_vdso_sigreturn(current->mm);
	if (!returns_to)
		return -EFAULT;

	area = __get_free_pages(GFP_KERNEL, HOSTED_EXTENDED_ORDER);
	if (!area)
		return -ENOMEM;
	length = hosted_extended_here(area);
	if (!length)
		length = hosted_host->guest_extended(thread->guest, __pa(area), HOSTED_EXTENDED_MOST,
						     &features);
	if (length < sizeof(struct fpsimd_context) || length > HOSTED_EXTENDED_MOST ||
	    !records_whole(area, length) ||
	    ((struct _aarch64_ctx *)area)->magic != FPSIMD_MAGIC)
		goto out_area;

	/* Where each record goes: the host's first, the ESR after it, then the host's others. */
	first = ((struct _aarch64_ctx *)area)->size;
	place_record(&layout, first);
	if (thread->fault_code)
		esr_at = place_record(&layout, round_up(sizeof(esr), RECORD_ALIGN));
	for (at = first; at < length; at += ((struct _aarch64_ctx *)(area + at))->size)
		place_record(&layout, ((struct _aarch64_ctx *)(area + at))->size);
	if (layout.spilled) {
		extra_at = layout.base;
		layout.base += EXTRA_SIZE;
		layout.extra += END_SIZE;
	}
	total = sizeof(*frame) + layout.extra;
	/* The ucontext as it will be on the stack, with what follows the frame right after it. */
	uc = kzalloc(sizeof(*uc) + layout.extra, GFP_KERNEL);
	if (!uc) {
		error = -ENOMEM;
		goto out_area;
	}
	BUILD_BUG_ON(offsetof(struct rt_sigframe, uc) + sizeof(*uc) != sizeof(struct rt_sigframe));
	BUILD_BUG_ON(offsetof(struct ucontext, uc_mcontext.__reserved) + RESERVED !=
		     sizeof(struct ucontext));
	records = (char *)uc->uc_mcontext.__reserved;

	top = sigsp(regs->sp, signal);
	record = (struct frame_record __user *)round_down(top - sizeof(*record), 16);
	sp = round_down((unsigned long)record - total, 16);
	frame = (struct rt_sigframe __user *)sp;
	/* A frame that does not fit on the stack for signals is not written below it. */
	if ((was_on_stack || top != regs->sp) && !__on_sig_stack(sp))
		goto out;

	/* The records, as they will be on the stack from __reserved on. */
	memset(&layout, 0, sizeof(layout));
	memcpy(records + place_record(&layout, first), (void *)area, first);
	if (thread->fault_code) {
		place_record(&layout, round_up(sizeof(esr), RECORD_ALIGN));
		esr.head.magic = ESR_MAGIC;
		esr.head.size = sizeof(esr);
		esr.esr = thread->fault_code;
		memcpy(records + esr_at, &esr, sizeof(esr));
	}
	for (at = first; at < length; at += ((struct _aarch64_ctx *)(area + at))->size) {
		size_t size = ((struct _aarch64_ctx *)(area + at))->size;

		memcpy(records + place_record(&layout, size), (void *)(area + at), size);
	}
	if (layout.spilled) {
		extra.head.magic = EXTRA_MAGIC;
		extra.head.size = sizeof(extra);
		extra.datap = (unsigned long)frame + sizeof(*frame);
		extra.size = layout.extra + END_SIZE;
		memcpy(records + extra_at, &extra, sizeof(extra));
		/* The end of the records after the frame; the one in __reserved follows extra's. */
		memcpy(records + RESERVED + layout.extra, &end, sizeof(end));
		layout.base = extra_at + EXTRA_SIZE;
	}
	memcpy(records + layout.base, &end, sizeof(end));

	uc->uc_stack.ss_sp = (void __user *)current->sas_ss_sp;
	uc->uc_stack.ss_flags = sas_ss_flags(regs->sp);
	uc->uc_stack.ss_size = current->sas_ss_size;
	uc->uc_sigmask = *blocked;
	memcpy(uc->uc_mcontext.regs, regs->regs, sizeof(uc->uc_mcontext.regs));
	uc->uc_mcontext.sp = regs->sp;
	uc->uc_mcontext.pc = regs->pc;
	uc->uc_mcontext.pstate = regs->pstate;
	uc->uc_mcontext.fault_address = thread->fault_address;

	if (put_user(regs->regs[29], &record->fp) || put_user(regs->regs[30], &record->lr) ||
	    copy_to_user(&frame->uc, uc, total - offsetof(struct rt_sigframe, uc)))
		goto out;
	if (signal->ka.sa.sa_flags & SA_SIGINFO) {
		if (copy_siginfo_to_user(&frame->info, &signal->info))
			goto out;
	}

	regs->regs[0] = signal->sig;
	regs->regs[1] = (unsigned long)&frame->info;
	regs->regs[2] = (unsigned long)&frame->uc;
	regs->regs[29] = (unsigned long)&record->fp;
	regs->regs[30] = returns_to;
	regs->sp = sp;
	regs->pc = (unsigned long)signal->ka.sa.sa_handler;
	/* The handler starts on no branch's target, and with no step of the code it broke into. */
	regs->pstate &= ~(PSR_BTYPE_MASK | PSTATE_SS);
	error = 0;
out:
	kfree(uc);
out_area:
	free_pages(area, HOSTED_EXTENDED_ORDER);
	return error;
}

/*
 * The records of a frame, from `from` (__reserved) and, past an extra_context, from where it
 * says, as the host takes them: the floating point and vector registers first, then the rest of
 * the extended state, without what only the frame has (ESR, the end, extra_context). False for
 * records that are not whole.
 */
static bool records_back(const char __user *from, unsigned long area, unsigned long *length)
{
	const char __user *end = from + RESERVED;
	bool extra_seen = false;
	unsigned long held = 0;

	for (;;) {
		struct _aarch64_ctx head;

		if (end - from < sizeof(head) || copy_from_user(&head, from, sizeof(head)))
			return false;
		if (head.magic == 0) {
			if (head.size)
				return false;
			break;
		}
		if (head.size < sizeof(head) || head.size % RECORD_ALIGN || head.size > end - from)
			return false;
		switch (head.magic) {
		case ESR_MAGIC:
		case TPIDR2_MAGIC:
			break;
		case EXTRA_MAGIC: {
			struct extra_context extra;

			if (extra_seen || head.size < sizeof(extra) ||
			    copy_from_user(&extra, from, sizeof(extra)))
				return false;
			extra_seen = true;
			/* The rest of the records are there, after this one's end in __reserved. */
			from = (const char __user *)(unsigned long)extra.datap;
			end = from + extra.size;
			if (extra.size > HOSTED_EXTENDED_MOST)
				return false;
			continue;
		}
		default:
			/* The floating point and vector registers come first. */
			if (!held && head.magic != FPSIMD_MAGIC)
				return false;
			if (head.size > HOSTED_EXTENDED_MOST - held ||
			    copy_from_user((void *)(area + held), from, head.size))
				return false;
			held += head.size;
		}
		from += head.size;
	}
	*length = held;
	return held != 0;
}

SYSCALL_DEFINE0(rt_sigreturn)
{
	struct thread_struct *thread = &current->thread;
	struct pt_regs *regs = &thread->regs;
	struct rt_sigframe __user *frame;
	struct user_pt_regs saved;
	unsigned long area, length;
	sigset_t blocked;
	bool taken;

	/* The handler returned with its stack as it found it: at the frame. */
	if (regs->sp & 15)
		goto bad;
	frame = (struct rt_sigframe __user *)regs->sp;
	/* The sigcontext's registers are in the order of struct user_pt_regs. */
	BUILD_BUG_ON(offsetof(struct sigcontext, pstate) - offsetof(struct sigcontext, regs) !=
		     offsetof(struct user_pt_regs, pstate));
	if (copy_from_user(&blocked, &frame->uc.uc_sigmask, sizeof(blocked)) ||
	    copy_from_user(&saved, frame->uc.uc_mcontext.regs, sizeof(saved)))
		goto bad;
	set_current_blocked(&blocked);

	regs->user_regs = saved;
	regs->pstate = hosted_user_pstate(current, saved.pstate);

	area = __get_free_pages(GFP_KERNEL, HOSTED_EXTENDED_ORDER);
	if (!area)
		goto bad;
	taken = records_back(frame->uc.uc_mcontext.__reserved, area, &length) &&
		(extended_here_back(area, length) ||
		 hosted_host->guest_set_extended(thread->guest, __pa(area), length));
	free_pages(area, HOSTED_EXTENDED_ORDER);
	if (!taken)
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
	return regs->regs[0];
bad:
	force_sig(SIGSEGV);
	return 0;
}
