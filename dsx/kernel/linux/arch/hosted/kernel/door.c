// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A program's system calls in its own compartment, its writes to pages it does not have, and its
 * processor's interrupts while it runs: the kernel's code runs for them there, on the task's own kernel
 * stack, while the processor that runs the task waits in the host.
 *
 * What a call needs that is not in the compartment, the host's calls, a page that is not there or
 * another task, it goes on for in the kernel's process: at the same instruction, on the same stack
 * and with the same registers, up to the call's end. So nothing here is written twice. The code that
 * touches what is not there leaves by that alone, and hosted_go_outside() leaves on purpose.
 *
 * All that a thread leaves behind is in the kernel's memory: its registers in its struct hosted_door,
 * and everything else on its stack.
 */

#include <linux/atomic.h>
#include <linux/bug.h>
#include <linux/cache.h>
#include <linux/compiler.h>
#include <linux/init.h>
#include <linux/irqflags.h>
#include <linux/kallsyms.h>
#include <linux/kernel.h>
#include <linux/mm.h>
#include <linux/mman.h>
#include <linux/overflow.h>
#include <linux/printk.h>
#include <linux/resume_user_mode.h>
#include <linux/sched.h>
#include <linux/string.h>
#include <linux/thread_info.h>
#include <linux/uaccess.h>
#include <linux/vmalloc.h>

#include <asm/carries.h>
#include <asm/direct.h>
#include <asm/door.h>
#include <asm/host.h>
#include <asm/hw_breakpoint.h>
#include <asm/inside.h>
#include <asm/irqflags.h>
#include <asm/processor.h>
#include <asm/queue.h>
#include <asm/shown.h>
#include <asm/spent.h>
#include <asm/sections.h>
#include <asm/stack.h>
#include <asm/syscall.h>
#include <asm/tlbflush.h>
#include <asm/unistd.h>

/* The host's table is in its own memory, which no compartment has. The kernel reads a copy. */
static struct hosted_host table __ro_after_init;
#ifdef CONFIG_HOSTED_ARM64
/* The host's own, which only the kernel's process can read. */
static const unsigned long *outside __ro_after_init;
#endif

/* inside_x86_64.S and inside_arm64.S */
asmlinkage void hosted_inside(struct pt_regs *regs, unsigned long code, unsigned long address);
extern const char hosted_inside_tail[], hosted_inside_tail_end[];
asmlinkage void hosted_take_over(struct pt_regs *record, struct hosted_door *door,
				 unsigned long irqs_on);

#if defined(CONFIG_HOSTED_INSIDE) && defined(CONFIG_SMP) && !defined(CONFIG_HOSTED_LOCK_WAIT)
#error "the kernel's code runs in its programs' processes, so who waits for a lock has to sleep (CONFIG_HOSTED_LOCK_WAIT)"
#endif

void __init hosted_inside_begins(const struct hosted_host *host)
{
	if (!host->inside)
		return;
	table = *host;
	/*
	 * The host may keep the holder of a lock from running once that is a program's thread, and whoever
	 * waits for the lock would spin until it runs again. No thread enters then, and each call leaves its
	 * compartment. No kernel that is to run inside is without it (CONFIG_HOSTED_INSIDE).
	 */
	if (IS_ENABLED(CONFIG_SMP) && !IS_ENABLED(CONFIG_HOSTED_LOCK_WAIT)) {
		static const char spins[] =
			"hosted: this kernel's locks spin, so its code stays out of the compartments (CONFIG_HOSTED_LOCK_WAIT)\n";

		host->print(spins, sizeof(spins) - 1);
		table.inside = 0;
		hosted_host = &table;
		return;
	}
#ifdef CONFIG_HOSTED_ARM64
	outside = (const unsigned long *)host;
#endif
	hosted_host = &table;
	hosted_door_finds();
}

void hosted_go_outside(void)
{
	if (hosted_is_inside()) {
#ifdef CONFIG_HOSTED_ARM64
		/* Back in the kernel's process the same instruction reads it. */
		(void)READ_ONCE(*outside);
#else
		/*
		 * Every task that waits leaves here. A touch would do as well, but the host would ask the
		 * hypervisor for all the registers then.
		 */
		hosted_direct_out(hosted_door_here()->words);
#endif
	}
	/* Whoever took the call over changed what is said of the thread. */
	barrier();
}

/*
 * Most of what wakes a task wakes it on a processor that has nothing to do and sleeps in the host. That
 * takes one word of the kernel's memory and one event of the host's, which the program's process has a
 * handle to, so the call goes on here. A processor that runs something is brought out of it by the
 * kernel's process alone.
 *
 * The processor says that it sleeps before it looks for interrupts a last time, and this writes the
 * interrupt before it reads that a last time, so one of the two sees the other. A process that ends in
 * between rings nobody: the host then looks for what it left (Shared::missed in the host's time.rs).
 */
bool hosted_inside_send(unsigned int cpu, unsigned long interrupt)
{
	const unsigned long *sleeps = hosted_host->timer_asks;

	if (!hosted_is_inside() || !sleeps)
		return false;
	sleeps += HOSTED_ASKS_SLEEPS(hosted_host->processors) + cpu;
	if (!READ_ONCE(*sleeps))
		return false;
	atomic_long_or(interrupt, (atomic_long_t *)&hosted_irq_pending[cpu]);
	smp_mb__after_atomic();
	/* The wake of the very task whose thread sleeps for the processor is that thread's alone. */
	if (hosted_wakes_carrier(cpu)) {
		unsigned long near = hosted_near_of(cpu);

		return !near || hosted_ring(near);
	}
	/* It may have the interrupt already. That it gets it once more from the host changes nothing. */
	return READ_ONCE(*sleeps) && hosted_ring(cpu);
}

static unsigned long door_stack(void)
{
	return (unsigned long)hosted_stack_end() -
	       (IS_ENABLED(CONFIG_HOSTED_ARM64) ? HOSTED_DOOR_STACK_ARM64 : HOSTED_DOOR_STACK);
}

void hosted_door_open(void)
{
	struct thread_struct *thread = &current->thread;

	if (!hosted_host->inside)
		return;
	/* The registers that hosted_take_over() keeps go below this, above the thread's. */
	if (WARN_ON_ONCE(hosted_stack_pointer < door_stack() + 512))
		return;
	memset(&thread->door, 0, sizeof(thread->door));
	/* Whatever its processor remembers is another's. */
	thread->door.forgot = -1;
	/* A thread that the host has no way in for does not run: its process is ended. */
	hosted_host->guest_inside(thread->guest, door_stack(), (unsigned long)&thread->door,
				  (unsigned long)hosted_inside);
}

/* Whether the program has nothing in the `length` bytes from `start`, now. */
static bool nothing_in(unsigned long start, unsigned long length)
{
	unsigned long end;

	/* The call refuses a range that has no end. */
	return check_add_overflow(start, length, &end) || hosted_space_empty(current->mm, start, end);
}

/*
 * The calls that change the program's memory, as far as their arguments tell what each comes to. The host
 * is needed for pages that the program loses. Without any it is the kernel's own work: to note a new
 * mapping, or what one that nobody touched may be used for.
 *
 * It is what is likely, and decides nothing but the way. A call that needs the host after all leaves in the
 * middle, as any other does, but holds the lock of the program's memory as it does.
 */
static bool changes_outside(long number, const unsigned long *arguments)
{
	unsigned long start = arguments[0], length = arguments[1], brk;

	switch (number) {
	case __NR_mmap:
		return (arguments[3] & MAP_FIXED) && !nothing_in(start, length);
	case __NR_brk:
		brk = READ_ONCE(current->mm->brk);
		return start && start < brk &&
		       !nothing_in(PAGE_ALIGN(start), PAGE_ALIGN(brk) - PAGE_ALIGN(start));
	case __NR_mprotect:
	case __NR_pkey_mprotect:
		/* What stays there to be read is changed in the compartment (mm/space.c). */
		return !(arguments[2] & PROT_READ) && !nothing_in(start, length);
	case __NR_mremap:
		return (arguments[3] & MREMAP_FIXED) || !nothing_in(start, length);
	case __NR_madvise:
		if (current->thread.door.takes_to)
			return false;
		switch ((int)arguments[2]) {
		case MADV_NORMAL:
		case MADV_RANDOM:
		case MADV_SEQUENTIAL:
		case MADV_DONTFORK:
		case MADV_DOFORK:
		case MADV_HUGEPAGE:
		case MADV_NOHUGEPAGE:
		case MADV_DONTDUMP:
		case MADV_DODUMP:
		case MADV_WIPEONFORK:
		case MADV_KEEPONFORK:
			return false;
		case MADV_DONTNEED:
		case MADV_FREE:
			return !nothing_in(start, length);
		}
		return true;
	}
	/* munmap */
	return !current->thread.door.takes_to && !nothing_in(start, length);
}

/*
 * Whether pages that the program has for itself can go without the kernel's process: the host process has each
 * at the place of its number, and gives its memory back itself (mm/own.c). Where the pages move among places the
 * kernel's process alone frees one, and it takes back what a driver holds.
 */
static bool own_go(const struct mm_struct *mm)
{
	const struct hosted_queue *queue = (const struct hosted_queue *)mm->context.queue;

	return hosted_host->page_owners && queue && READ_ONCE(queue->open) == 1 &&
	       !READ_ONCE(mm->context.device_holds);
}

/*
 * A call that takes away what a program has of files, and what it has for itself, needs nobody but the host's
 * process of the program: that is to have those pages no more, and to give back the memory of the program's own,
 * which the thread does itself at the call's end. What a call takes otherwise goes on in the kernel's process, as
 * does this one where it comes to a page that the host has more to do with.
 */
static void takes_pages(long number, const unsigned long *arguments)
{
	unsigned long start = arguments[0], end, length = arguments[1];
	struct hosted_door *door = &current->thread.door;
	struct mm_struct *mm = current->mm;
	struct vm_area_struct *vma;
	bool own = own_go(mm), takes = false;

	if (number != __NR_munmap &&
	    (number != __NR_madvise || (int)arguments[2] != MADV_DONTNEED))
		return;
	if (!PAGE_ALIGNED(start) || check_add_overflow(start, PAGE_ALIGN(length), &end) ||
	    nothing_in(start, length) || !mmap_read_trylock(mm))
		return;
	VMA_ITERATOR(vmi, mm, start);
	for_each_vma_range(vmi, vma, end) {
		takes = (vma->vm_file && !vma->anon_vma) || (own && !(vma->vm_flags & VM_SHARED));
		if (vma->vm_flags & (VM_PFNMAP | VM_MIXEDMAP | VM_IO | VM_HUGETLB))
			takes = false;
		if (!takes)
			break;
	}
	mmap_read_unlock(mm);
	if (!takes)
		return;
	door->takes_from = start;
	door->takes_to = end;
	door->changes_only = true;
}

/*
 * The calls that leave the compartment first, since each does most of its work outside of it: it takes
 * some of the program's memory away, changes its threads, waits for a time or for another process, or
 * makes code.
 */
static bool begins_outside(long number, const unsigned long *arguments)
{
	switch (number) {
	case __NR_mmap:
	case __NR_munmap:
	case __NR_mremap:
	case __NR_mprotect:
	case __NR_pkey_mprotect:
	case __NR_brk:
	case __NR_madvise:
		return changes_outside(number, arguments);
	case __NR_process_madvise:
	case __NR_mlock:
	case __NR_mlock2:
	case __NR_munlock:
	case __NR_mlockall:
	case __NR_munlockall:
	case __NR_shmat:
	case __NR_shmdt:
	case __NR_membarrier:
	case __NR_clone:
	case __NR_clone3:
#ifdef __NR_fork
	case __NR_fork:
	case __NR_vfork:
	case __NR_pause:
#endif
	case __NR_execve:
	case __NR_execveat:
	case __NR_exit:
	case __NR_exit_group:
	case __NR_unshare:
	case __NR_rt_sigsuspend:
	case __NR_rt_sigtimedwait:
	case __NR_nanosleep:
	case __NR_clock_nanosleep:
	case __NR_sched_yield:
	case __NR_wait4:
	case __NR_waitid:
	case __NR_ptrace:
	case __NR_process_vm_readv:
	case __NR_process_vm_writev:
	case __NR_mount:
	case __NR_umount2:
	case __NR_pivot_root:
	case __NR_reboot:
	case __NR_bpf:
	case __NR_seccomp:
	case __NR_sync:
	case __NR_syncfs:
	case __NR_fsync:
	case __NR_fdatasync:
		return true;
	}
	return false;
}

/*
 * What the way back to the program does in the kernel's process alone (hosted_guest). A restartable
 * sequence is broken off with all of the thread's registers, which only that process has.
 */
#define WORK	(_TIF_NEED_RESCHED | _TIF_UPROBE | _TIF_SIGPENDING | _TIF_NOTIFY_SIGNAL | \
		 (IS_ENABLED(CONFIG_RSEQ) ? _TIF_NOTIFY_RESUME : 0))
/* A thread that somebody watches: more of its registers are asked for. */
#define WATCHED	(_TIF_SYSCALL_TRACE | _TIF_SINGLESTEP)

/*
 * The end of what the thread came for, whose registers go to `at`, on the thread's stack. It goes on in
 * its program with what is there, unless the kernel's process took the work over: `taken` is set in what
 * this returns then, and hosted_guest() has the thread go on.
 */
static struct hosted_door *ends(struct pt_regs *at)
{
	struct thread_struct *thread = &current->thread;
	unsigned long work;

	local_irq_disable();
	for (;;) {
		work = read_thread_flags();
		if ((work & (WORK | WATCHED)) == _TIF_SIGPENDING) {
			bool begun;

			/* A handler of the program's begins here. Any other signal leaves with the rest below. */
			local_irq_enable();
			begun = hosted_signals_inside();
			local_irq_disable();
			if (!begun)
				break;
		} else if (!(WORK & _TIF_NOTIFY_RESUME) &&
			   (work & (WORK | _TIF_NOTIFY_RESUME)) == _TIF_NOTIFY_RESUME) {
			/*
			 * What a call put off to its end, as the last hold of a file that it closed
			 * (task_work_add()). With anything that leaves the compartment all of it is done
			 * there.
			 */
			local_irq_enable();
			resume_user_mode_work(&thread->regs);
			local_irq_disable();
		} else {
			break;
		}
	}
	if ((read_thread_flags() & WORK) || thread->changed || READ_ONCE(thread->home_left) ||
	    READ_ONCE(thread->wanted) || hosted_debug_owed(current))
		hosted_go_outside();
	else
		thread->in_syscall = false;
	*at = thread->regs;
	hosted_spent_returns();
	return &thread->door;
}

/*
 * A program ends in the kernel's process, whoever ends it: a signal that kills it may come while another one's
 * handler is begun here. The linker sends every caller here (--wrap in the Makefile), but for the call that
 * begins outside.
 */
void __noreturn __real_do_group_exit(int code);
void __noreturn __wrap_do_group_exit(int code);

void __noreturn __wrap_do_group_exit(int code)
{
	hosted_go_outside();
	__real_do_group_exit(code);
}

/* The start of it: nothing changed yet. */
static void begins(bool changes_only)
{
	struct hosted_door *door = &current->thread.door;

	/* What the calls before this one waited awake is over (asm/vdso/processor.h). */
	hosted_stack_end()[-HOSTED_STACK_RELAXES] = 0;
	door->owes = 0;
	door->changes_only = changes_only;
	door->lost = 0;
	door->gained = 0;
	door->takes_from = 0;
	door->takes_to = 0;
}

/* Whether the call makes a task, which starts with the caller's extended state. */
static bool makes_task(long number)
{
	switch (number) {
	case __NR_clone:
	case __NR_clone3:
#ifdef __NR_fork
	case __NR_fork:
	case __NR_vfork:
#endif
		return true;
	default:
		return false;
	}
}

/* One call. */
asmlinkage __visible struct hosted_door *hosted_inside_work(struct pt_regs *at)
{
	struct pt_regs *regs = &current->thread.regs;
	unsigned long arguments[6];
	long number;
	bool makes;

	hosted_shown_visit();
	*regs = *at;
	number = syscall_get_nr(current, regs);
	hosted_spent_enters(number);
	syscall_get_arguments(current, regs, arguments);
	begins(number == __NR_mprotect || number == __NR_pkey_mprotect);
	local_irq_enable();
	takes_pages(number, arguments);
	/* Whoever watches the thread may change its registers before the call is made. */
	makes = makes_task(number) && !(read_thread_flags() & WATCHED);
	if (makes)
		hosted_maker_begins();
	if (begins_outside(number, arguments) || (read_thread_flags() & WATCHED))
		hosted_go_outside();
	hosted_guest_syscall(regs);
	if (makes)
		hosted_maker_ends();
	return ends(at);
}

/*
 * The interrupts of the processor that wait, for which the host stopped the thread in its program. They
 * come as this turns them on, and find that the program ran (hosted_irq_deliver_pending). Another task
 * that is to run, a signal and a call of the host's go on in the kernel's process, as in a call.
 */
static void take_interrupts(struct thread_struct *thread)
{
	thread->broken_off = true;
	local_irq_enable();
	thread->broken_off = false;
}

/*
 * One touch of memory that the program does not have, as `code` says it: the processor brings it here
 * without the host. A new page is queued for the program's process (mm/queue.c), and the host's
 * thread there takes it from the host before the program goes on. All else goes on in the kernel's
 * process, as a call does.
 */
asmlinkage __visible struct hosted_door *hosted_inside_touch(struct pt_regs *at, unsigned long code,
							     unsigned long address)
{
	struct pt_regs *regs = &current->thread.regs;

	hosted_shown_visit();
	hosted_spent_enters(code == HOSTED_INSIDE_INTERRUPT ? HOSTED_SPENT_REST : HOSTED_SPENT_MEMORY);
	*regs = *at;
	begins(false);
	if (code == HOSTED_INSIDE_INTERRUPT) {
		take_interrupts(&current->thread);
		return ends(at);
	}
	local_irq_enable();
	if (read_thread_flags() & WATCHED)
		hosted_go_outside();
	/* What another thread queued may be all there is to it. The process has that first. */
	if (hosted_queue_waits(current->mm))
		return ends(at);
	/* A tag in the address (ARM64's top byte) is no part of where the memory is. */
	hosted_guest_memory(regs, untagged_addr(address), hosted_door_access(code));
	return ends(at);
}

/* Whether the thread came for a touch or an interrupt, and for no call. */
static bool at_touch(struct task_struct *task)
{
	return syscall_get_nr(task, &task->thread.regs) == -1;
}

/* Whether `ip` is one of the host's calls: a call into the host is left at its first instruction. */
static bool host_call(unsigned long ip)
{
	const unsigned long *word = (const unsigned long *)&table;
	const unsigned long *end = word + sizeof(table) / sizeof(*word);

	for (; word < end; word++)
		if (*word == ip)
			return true;
	return false;
}

/*
 * Whether `ip` is the kernel's code: its own, or what was made of a program of BPF's. The kernel does
 * not know the latter by its address when it was a classic one, as the filters of system calls are, so
 * its memory says it, which is the only kind that is made to be run.
 */
static bool is_code(unsigned long ip)
{
	const struct vm_struct *area;

	if (core_kernel_text(ip) || kernel_text_address(ip))
		return true;
	area = is_vmalloc_addr((void *)ip) ? find_vm_area((void *)ip) : NULL;
	return area && (area->flags & VM_FLUSH_RESET_PERMS);
}

/*
 * For a kernel that is made to be tested: code that leaves its compartment for a word among the kernel's constants,
 * which every process has. `why` is what the processor said of the fault.
 */
static void tell_constant(unsigned long ip, unsigned long address, unsigned long why)
{
	static atomic_t times = ATOMIC_INIT(0);
	unsigned int count;

	if (address < (unsigned long)__start_rodata || address >= (unsigned long)__end_rodata)
		return;
	count = atomic_inc_return(&times);
	if (is_power_of_2(count))
		pr_warn("hosted: %u times code left its compartment for one of the kernel's constants: that at vmlinux+%#lx for vmlinux+%#lx, with %#lx\n",
			count, ip - (unsigned long)_text, address - (unsigned long)_text, why);
}

bool hosted_went_outside(unsigned long irqs_on)
{
	struct thread_struct *thread = &current->thread;
	struct hosted_door *door = &thread->door;
	const unsigned long *words = door->words;
	unsigned long ip = READ_ONCE(words[HOSTED_DOOR_IP]);
	unsigned long sp = READ_ONCE(words[HOSTED_DOOR_SP]);
	unsigned long mended = hosted_user_fixup(ip);
	unsigned long bottom = (unsigned long)hosted_stack_end() - THREAD_SIZE;
	struct pt_regs *record;

	if (mended)
		ip = mended;
	/* The thread carried its processor, and what it left is that one's: only the task's own is done here. */
	if (unlikely(READ_ONCE(thread->carried)) && !hosted_carried_own(ip, sp))
		return true;
	/* It stands on this stack, with room for its registers below, and in the kernel's code. */
	if (sp > door_stack() || sp < bottom + 1024 ||
	    (!host_call(ip) && !is_code(ip))) {
		bool on_stack = IS_ALIGNED(sp, sizeof(long)) && sp <= door_stack() && sp >= bottom + 1024;
		/*
		 * Code that returned to nowhere took the address from just below its stack pointer. When the
		 * kernel's process finds an address of its code there, the processor had something else.
		 */
		const unsigned long *took = (const unsigned long *)sp - 1;

		pr_err("hosted: %s[%d] left the kernel at %lx, with its stack at %lx, for %lx with %lx; its stack is %lx to %lx\n",
		       current->comm, task_pid_nr(current), ip, sp, READ_ONCE(words[HOSTED_DOOR_IP + 2]),
		       READ_ONCE(words[HOSTED_DOOR_IP + 3]), bottom, door_stack());
		if (on_stack)
			pr_err("hosted: below its stack pointer and from there on it has %lx, %lx, %lx and %lx: %s\n",
			       READ_ONCE_NOCHECK(took[0]), READ_ONCE_NOCHECK(took[1]),
			       READ_ONCE_NOCHECK(took[2]), READ_ONCE_NOCHECK(took[3]),
			       is_code(READ_ONCE_NOCHECK(took[0])) ? "the first is the kernel's code" :
								     "the first is none of the kernel's code");
		return false;
	}
	if (IS_ENABLED(CONFIG_HOSTED_TEST_PAGES_USED))
		tell_constant(ip, READ_ONCE(words[HOSTED_DOOR_IP + 2]), READ_ONCE(words[HOSTED_DOOR_IP + 3]));
	hosted_spent_leaves();
	/* Of a call of the host's and of hosted_go_outside(), whoever called that. */
	hosted_spent_left(at_touch(current) ? HOSTED_SPENT_MEMORY :
					      syscall_get_nr(current, &thread->regs),
			  hosted_spent_place(host_call(ip) || hosted_door_went(ip) ?
						     hosted_door_caller(words) : ip, sp));
	/* The rest of the program's registers were in thread->regs as the call began. */
	hosted_door_rest(thread, words);
	thread->whole = true;
	thread->changed = true;
	WRITE_ONCE(thread->wanted, false);
	/* The call was at its end, and only its way back is left. */
	if (ip >= (unsigned long)hosted_inside_tail && ip < (unsigned long)hosted_inside_tail_end)
		goto done;

	/* As the host leaves the registers of code that an interrupt broke off. */
	record = hosted_door_record(words, ip, sp);
	WRITE_ONCE(door->taken, 1);
	hosted_take_over(record, door, irqs_on);
	WRITE_ONCE(door->taken, 0);
done:
	WRITE_ONCE(door->state, HOSTED_DOOR_USER);
	return true;
}
