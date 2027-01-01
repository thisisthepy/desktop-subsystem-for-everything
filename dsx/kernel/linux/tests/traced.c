// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Threads that another process stops, reads and lets go of (ptrace), as the program that writes
 * down why an Android app crashed or hangs does with every thread of it, while their process is
 * copied (fork) again and again. The kernel's first program runs this from its disk.
 *
 * Each thread has registers nobody else would give it, others each time, and then makes a call that
 * may wait, or touches address 0. After it, each register a call leaves alone, the stack pointer and
 * the thread pointer have to be what they were, and so do the words the thread wrote. A touch of
 * address 0 comes to a handler, which has to find the thread's registers in its frame, and has the
 * thread go on behind the touch.
 *
 * Then two processes do so one after the other: the second is refused while the first has the
 * threads, and has them once the first let go of them, and once it ended without doing so.
 *
 * Then threads that only count do so in a register, on a page of their own and on one they share,
 * all the time, while their process is copied: what a thread wrote is what it reads next, whichever
 * thread's write has the page copied. A copy of the process has the pages as they were, whatever is
 * written meanwhile.
 *
 * Then threads write to a page all the time, some of them with calls in between, while the first
 * thread puts another page in its place or has nobody write to it. Once its call returned, no thread
 * writes to the page that was there, and none finds what it held.
 *
 * Then a process reads and writes the memory of another (process_vm_readv and process_vm_writev):
 * pages both have, pages the other has alone, one nobody touched yet, shared memory, pages that may
 * not be read or written, and parts of which some are not there. What is done and what is said are
 * as on any Linux, and reading leaves the other's pages in the other's memory.
 *
 * Then a program gives calls lists of places in its memory: at the end of a page, across two, in one
 * that may not be read, and one that the call before wrote. A debugger that has the thread at the start
 * of its call changes the list, and the call goes by what the debugger wrote.
 *
 * Then as many threads as a large Android process has sleep, in a futex and in a poll, while two processes
 * read what /proc says of each: the call it sleeps in, its state and where it waits. Every read ends and says
 * the call, and the first process goes on meanwhile, with one of the threads that it wakes again and again.
 *
 * Last, those threads wait while another process stops them and
 * reads their registers and memory, and it says how long each of that took. No time is wrong here.
 * But the reader has to run on: each read is answered at once, so a kernel that has the reader's task
 * sleep and wakes it again for every call is what makes a crash report of many threads come too late.
 *
 * It ends with 7 when all is right. Otherwise it says what is not, and ends with 1.
 */

typedef unsigned long word;
typedef unsigned int half;

#define ANSWER 7
#define PAGE 4096
#define ROUNDS 40
#define THREADS 8
#define TOUCHERS 6		/* the threads from this one on touch address 0 */
#define STACK 32768
#define COUNTERS 4
#define TAKES 2000
#define COPIES 100
#define MANY 160
#define SMALL_STACK 8192
#define READS 1000
#define PROC_ROUNDS 5
#define LONGEST 10000000000UL	/* that a wake may take, in ns: far more than any does */
#define THIS_THREAD 1			/* RUSAGE_THREAD */
#define USAGE_WORDS 18
#define SLEPT 16			/* ru_nvcsw's word in a struct rusage */

#define SIGTRAP 5
#define SIGSEGV 11
#define SIGCHLD 17
#define SIGNAL_INFO 0x04000004UL	/* SA_SIGINFO | SA_RESTORER */
#define NOT_THERE 1			/* SEGV_MAPERR */
#define AGAIN (-11)
#define NOT_ALLOWED (-1)
#define NO_FILE (-2)
#define NOT_READ (-5)
#define NO_PROCESS (-3)
#define BAD_ADDRESS (-14)
#define NOT_VALID (-22)

#define WAIT_OWN 128			/* FUTEX_WAIT | FUTEX_PRIVATE_FLAG */
#define WAKE_OWN 129
#define WAIT_ANY 0
#define WAKE_ANY 1

#define NO_WAIT 1			/* WNOHANG */
#define ANY_KIND 0x40000000		/* __WALL */
#define TRACE_ME 0
#define PEEK 2
#define POKE 5
#define TO_NEXT_CALL 24			/* PTRACE_SYSCALL */
#define SIGSTOP 19
#define DETACH 17
#define GET_SET 0x4204
#define SEIZE 0x4206
#define INTERRUPT 0x4207
#define STOPPED (SIGTRAP | 128 << 8)	/* PTRACE_EVENT_STOP */
#define SET_GENERAL 1			/* NT_PRSTATUS */
#define SET_POINTER 0x401		/* NT_ARM_TLS */
#define MONOTONIC 1

/* With this bit an address is none a program has, whatever memory its lower bits lead to. */
#define NO_ADDRESS (1UL << 52)

/*
 * What a thread has for itself, on a page of its own. Its thread pointer is where this is, and the
 * code below knows the first words by their place.
 */
struct own {
	word self;		/* 0: where this is */
	word sp;		/* 8: the stack pointer at the call */
	word seed;		/* 16: what its registers come from */
	word bad;		/* 24: the bits that were not as before */
	word result;		/* 32 */
	word base;		/* 40: the stack pointer to go back to */
	word number;		/* 48: the call and its arguments */
	word arg[6];		/* 56 */
	word count;
	word touching;
	word touched;
	half gone;
	char byte;
} __attribute__((aligned(PAGE)));

_Static_assert(__builtin_offsetof(struct own, base) == 40, "the code below has other places");
_Static_assert(__builtin_offsetof(struct own, arg) == 56, "the code below has other places");

/* Makes the call of `own` with registers of its seed. Where the thread pointer points after. */
struct own *kept(struct own *own);
/* The same with a touch of address 0 in place of the call. */
struct own *touch(struct own *own);
/* Starts work() on the stack that ends at `top`, with the thread pointer `own`. Its number. */
long start_thread(word top, struct own *own);
void handled(void);
void work(struct own *own);
void begin(const word *stack);

static long call_with(long number, long a, long b, long c, long d, long e, long f);

/* The fifth argument is 1 and the sixth 0, for process_vm_readv: the others take fewer. */
static long call(long number, long a, long b, long c, long d)
{
	return call_with(number, a, b, c, d, 1, 0);
}

#if defined(__x86_64__)

enum { READ = 0, WRITE = 1, SIGACTION = 13, NUMBER = 39, FORK = 57, EXIT = 60, WAIT4 = 61,
       PTRACE = 101, USAGE = 98, READ_AT = 17, FUTEX = 202, CLOCK = 228, EXIT_ALL = 231, PIPE = 293,
       READ_OTHER = 310, WRITE_OTHER = 311, OPEN = 257, CLOSE = 3, MAP = 9,
       PROTECT = 10, UNMAP = 11, MEMORY_FILE = 319, TRUNCATE = 77, KILL = 62, READ_LIST = 19, WRITE_LIST = 20,
       EXECVE = 59, MOUNT = 165, REBOOT = 169, POLL = 271 };

static long call_with(long number, long a, long b, long c, long d, long e, long f)
{
	register long r10 __asm__("r10") = d;
	register long r8 __asm__("r8") = e;
	register long r9 __asm__("r9") = f;
	long result;

	__asm__ volatile("syscall" : "=a" (result)
			 : "a" (number), "D" (a), "S" (b), "d" (c), "r" (r10), "r" (r8), "r" (r9)
			 : "rcx", "r11", "memory");
	return result;
}

static long copy_process(void)
{
	return call(FORK, 0, 0, 0, 0);
}

static struct own *thread_pointer(void)
{
	struct own *own;

	__asm__ volatile("movq %%fs:0, %0" : "=r" (own));
	return own;
}

/* The registers of a handler's frame (struct ucontext), and those of ptrace. */
#define FRAME_AT 40
#define FRAME_RESULT 13
#define FRAME_PC 16
#define TOUCH_LENGTH 3
#define PTRACE_SP 19
#define PTRACE_POINTER 21

/* The registers of a seed in that frame: where each is, and what it has beside the seed. */
#define FRAME_KEPT 6
static word frame_place(word which)
{
	return which < 1 ? 11 : which < 2 ? 10 : which + 2;
}
static word frame_more(word which)
{
	return which + 1;
}

#define WITH_REGISTERS(name, how)						\
"	.globl " name "\n"							\
name ":	pushq %rbp\n"								\
"	pushq %rbx\n"								\
"	pushq %r12\n"								\
"	pushq %r13\n"								\
"	pushq %r14\n"								\
"	pushq %r15\n"								\
"	movq %rsp, 40(%rdi)\n"							\
"	movq 16(%rdi), %rax\n"							\
"	movq %rax, %rcx\n"							\
"	andl $15, %ecx\n"							\
"	shll $4, %ecx\n"							\
"	subq %rcx, %rsp\n"							\
"	movq %rsp, 8(%rdi)\n"							\
"	leaq 1(%rax), %rbx\n"							\
"	leaq 2(%rax), %rbp\n"							\
"	leaq 3(%rax), %r12\n"							\
"	leaq 4(%rax), %r13\n"							\
"	leaq 5(%rax), %r14\n"							\
"	leaq 6(%rax), %r15\n"							\
"	movq 48(%rdi), %rax\n"							\
"	movq 64(%rdi), %rsi\n"							\
"	movq 72(%rdi), %rdx\n"							\
"	movq 80(%rdi), %r10\n"							\
"	movq 88(%rdi), %r8\n"							\
"	movq 96(%rdi), %r9\n"							\
"	movq 56(%rdi), %rdi\n"							\
how										\
"	movq %fs:0, %rcx\n"							\
"	movq %rax, 32(%rcx)\n"							\
"	movq 16(%rcx), %rdx\n"							\
"	leaq 1(%rdx), %rsi\n"							\
"	xorq %rbx, %rsi\n"							\
"	leaq 2(%rdx), %rdi\n"							\
"	xorq %rbp, %rdi\n"							\
"	orq %rdi, %rsi\n"							\
"	leaq 3(%rdx), %rdi\n"							\
"	xorq %r12, %rdi\n"							\
"	orq %rdi, %rsi\n"							\
"	leaq 4(%rdx), %rdi\n"							\
"	xorq %r13, %rdi\n"							\
"	orq %rdi, %rsi\n"							\
"	leaq 5(%rdx), %rdi\n"							\
"	xorq %r14, %rdi\n"							\
"	orq %rdi, %rsi\n"							\
"	leaq 6(%rdx), %rdi\n"							\
"	xorq %r15, %rdi\n"							\
"	orq %rdi, %rsi\n"							\
"	movq 8(%rcx), %rdi\n"							\
"	xorq %rsp, %rdi\n"							\
"	orq %rdi, %rsi\n"							\
"	movq %rsi, 24(%rcx)\n"							\
"	movq %rcx, %rax\n"							\
"	movq 40(%rcx), %rsp\n"							\
"	popq %r15\n"								\
"	popq %r14\n"								\
"	popq %r13\n"								\
"	popq %r12\n"								\
"	popq %rbx\n"								\
"	popq %rbp\n"								\
"	ret\n"

__asm__(
"	.text\n"
"	.globl _start\n"
"_start:	xorl %ebp, %ebp\n"
"	movq %rsp, %rdi\n"
"	andq $-16, %rsp\n"
"	call begin\n"
"	ud2\n"
"	.globl start_thread\n"
"start_thread:	movq %rsi, %r8\n"
"	movq %rdi, %rsi\n"
"	movl $0xd0f00, %edi\n"
"	xorl %edx, %edx\n"
"	xorl %r10d, %r10d\n"
"	movl $56, %eax\n"
"	syscall\n"
"	testq %rax, %rax\n"
"	jnz 1f\n"
"	xorl %ebp, %ebp\n"
"	movq %fs:0, %rdi\n"
"	call work\n"
"	ud2\n"
"1:	ret\n"
"	.globl handled\n"
"handled:	movl $15, %eax\n"
"	syscall\n"
"	ud2\n"
WITH_REGISTERS("kept", "	syscall\n")
WITH_REGISTERS("touch", "	xorl %eax, %eax\n	movq (%rax), %rax\n"));

#elif defined(__aarch64__)

enum { READ = 63, WRITE = 64, SIGACTION = 134, NUMBER = 172, EXIT = 93, WAIT4 = 260,
       PTRACE = 117, USAGE = 165, READ_AT = 67, FUTEX = 98, EXIT_ALL = 94, PIPE = 59, CLONE = 220, CLOCK = 113,
       READ_OTHER = 270, WRITE_OTHER = 271, OPEN = 56, CLOSE = 57, MAP = 222,
       PROTECT = 226, UNMAP = 215, MEMORY_FILE = 279, TRUNCATE = 46, KILL = 129, READ_LIST = 65, WRITE_LIST = 66,
       EXECVE = 221, MOUNT = 40, REBOOT = 142, POLL = 73 };

static long call_with(long number, long a, long b, long c, long d, long e, long f)
{
	register long x8 __asm__("x8") = number;
	register long x0 __asm__("x0") = a;
	register long x1 __asm__("x1") = b;
	register long x2 __asm__("x2") = c;
	register long x3 __asm__("x3") = d;
	register long x4 __asm__("x4") = e;
	register long x5 __asm__("x5") = f;

	__asm__ volatile("svc #0" : "+r" (x0)
			 : "r" (x8), "r" (x1), "r" (x2), "r" (x3), "r" (x4), "r" (x5) : "memory");
	return x0;
}

static long copy_process(void)
{
	return call(CLONE, SIGCHLD, 0, 0, 0);
}

static struct own *thread_pointer(void)
{
	struct own *own;

	__asm__ volatile("mrs %0, tpidr_el0" : "=r" (own));
	return own;
}

/* The registers of a handler's frame (struct ucontext, x0 on), and those of ptrace. */
#define FRAME_AT 184
#define FRAME_RESULT 0
#define FRAME_PC 32
#define TOUCH_LENGTH 4
#define PTRACE_SP 31

/* The registers of a seed in that frame: where each is, and what it has beside the seed. */
#define FRAME_KEPT 24
static word frame_place(word which)
{
	return which < 2 ? which + 6 : which + 7;
}
static word frame_more(word which)
{
	return frame_place(which);
}

#define EACH "	.irp r,6,7,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30\n"

#define WITH_REGISTERS(name, how)						\
"	.globl " name "\n"							\
name ":	stp x29, x30, [sp, #-96]!\n"						\
"	stp x19, x20, [sp, #16]\n"						\
"	stp x21, x22, [sp, #32]\n"						\
"	stp x23, x24, [sp, #48]\n"						\
"	stp x25, x26, [sp, #64]\n"						\
"	stp x27, x28, [sp, #80]\n"						\
"	mov x1, sp\n"								\
"	str x1, [x0, #40]\n"							\
"	ldr x2, [x0, #16]\n"							\
"	and x3, x2, #15\n"							\
"	sub x1, x1, x3, lsl #4\n"						\
"	mov sp, x1\n"								\
"	str x1, [x0, #8]\n"							\
EACH										\
"	add x\\r, x2, #\\r\n"							\
"	.endr\n"								\
"	ldr x8, [x0, #48]\n"							\
"	ldp x4, x5, [x0, #88]\n"						\
"	ldp x2, x3, [x0, #72]\n"						\
"	ldp x0, x1, [x0, #56]\n"						\
how										\
"	mrs x1, tpidr_el0\n"							\
"	str x0, [x1, #32]\n"							\
"	ldr x2, [x1, #16]\n"							\
"	mov x5, #0\n"								\
EACH										\
"	add x3, x2, #\\r\n"							\
"	eor x3, x3, x\\r\n"							\
"	orr x5, x5, x3\n"							\
"	.endr\n"								\
"	mov x3, sp\n"								\
"	ldr x4, [x1, #8]\n"							\
"	eor x3, x3, x4\n"							\
"	orr x5, x5, x3\n"							\
"	str x5, [x1, #24]\n"							\
"	mov x0, x1\n"								\
"	ldr x3, [x1, #40]\n"							\
"	mov sp, x3\n"								\
"	ldp x19, x20, [sp, #16]\n"						\
"	ldp x21, x22, [sp, #32]\n"						\
"	ldp x23, x24, [sp, #48]\n"						\
"	ldp x25, x26, [sp, #64]\n"						\
"	ldp x27, x28, [sp, #80]\n"						\
"	ldp x29, x30, [sp], #96\n"						\
"	ret\n"

__asm__(
"	.text\n"
"	.globl _start\n"
"_start:	mov x29, #0\n"
"	mov x0, sp\n"
"	bl begin\n"
"	brk #1\n"
"	.globl start_thread\n"
"start_thread:	mov x3, x1\n"
"	mov x1, x0\n"
"	mov x0, #0x0f00\n"
"	movk x0, #0xd, lsl #16\n"
"	mov x2, #0\n"
"	mov x4, #0\n"
"	mov x8, #220\n"
"	svc #0\n"
"	cbnz x0, 1f\n"
"	mov x29, #0\n"
"	mrs x0, tpidr_el0\n"
"	bl work\n"
"	brk #1\n"
"1:	ret\n"
"	.globl handled\n"
"handled:	mov x8, #139\n"
"	svc #0\n"
"	brk #1\n"
WITH_REGISTERS("kept", "	svc #0\n")
WITH_REGISTERS("touch", "	mov x0, #0\n	ldr x0, [x0]\n"));

#else
#error "this processor has no calls here"
#endif

/* The compiler may make calls of these for loops and copies, library or not. */
void *memset(void *to, int value, word length);
void *memcpy(void *to, const void *from, word length);
void *memset(void *to, int value, word length)
{
	volatile char *at = to;

	while (length--)
		*at++ = (char)value;
	return to;
}
void *memcpy(void *to, const void *from, word length)
{
	volatile char *at = to;
	const char *of = from;

	while (length--)
		*at++ = *of++;
	return to;
}

static struct own owns[THREADS];
static char stacks[THREADS][STACK] __attribute__((aligned(PAGE)));
static long numbers[THREADS];

/* Two threads take turns: a word each pair waits on, and pipes for the third pair. */
static struct { half turn, end; } pairs[2];
static int pipes[2][2];
static volatile half done;

/* The threads that count, and the page they share, a word each. */
static struct own counting[COUNTERS];
/* Those that write to a page that is taken from them, how often it was, and whether they are to end. */
static struct own taken[COUNTERS];
static volatile word *taken_page;
/* A page of the process alone that they write to as well. */
static volatile word *taken_own;
static word takes;
static half took_all;
static char counting_stacks[COUNTERS][STACK] __attribute__((aligned(PAGE)));
static char taken_stacks[COUNTERS][STACK] __attribute__((aligned(PAGE)));
static volatile word together[PAGE / sizeof(word)] __attribute__((aligned(PAGE)));
static volatile half counted;

/* The threads that wait to be read. */
static struct own many[MANY];
static char small_stacks[MANY][SMALL_STACK] __attribute__((aligned(PAGE)));
static long many_numbers[MANY];
static half read_all;
/* The first of them is woken by the one and answers in the other. Every second of the rest polls the pipe. */
static half ping, pong;
static int polled[2];

/* One line, in one write: the text and `count` numbers, four at most. */
static void say(const char *what, const word *numbers_of, word count)
{
	char line[256];
	word at = 0, part;
	const char *from;
	int digit;

	for (from = "traced: "; *from; from++)
		line[at++] = *from;
	for (from = what; *from && at < 180; from++)
		line[at++] = *from;
	for (part = 0; part < count; part++) {
		line[at++] = ' ';
		for (digit = 60; digit >= 0; digit -= 4)
			line[at++] = "0123456789abcdef"[numbers_of[part] >> digit & 15];
	}
	line[at++] = '\n';
	call(WRITE, 1, (long)line, (long)at, 0);
}

static __attribute__((noreturn)) void wrong(const char *what, word one, word two)
{
	const word both[2] = { one, two };

	say(what, both, 2);
	for (;;)
		call(EXIT_ALL, 1, 0, 0, 0);
}

/*
 * Has the kernel say in its log what is known of the page at `at`, where it was made to be tested: what its
 * tables have there, where the host has it, and what was done to it last (arch/hosted/mm/page_said_test.c).
 */
static void say_page(const volatile void *at)
{
	const word address = (word)at;
	long file = call(OPEN, -100, (long)"/proc/hosted_page", 1, 0);

	if (file < 0)
		return;
	call(WRITE, file, (long)&address, sizeof(address), 0);
	call(CLOSE, file, 0, 0, 0);
}

/* A word at `at` is not what its thread wrote last: what it is now, and all that is known of its page. */
static __attribute__((noreturn)) void lost(const char *what, volatile word *at, word had, word has)
{
	const word both[2] = { had, has };
	word now;

	/* First: it is the end of what was done, and the other threads go on. */
	say_page(at);
	now = *at;
	say("... and the word is this by now:", &now, 1);
	say(what, both, 2);
	for (;;)
		call(EXIT_ALL, 1, 0, 0, 0);
}

static long must(long result, const char *what)
{
	if (result < 0 && result >= -4095)
		wrong(what, (word)-result, 0);
	return result;
}

/*
 * The bits in which the frame's registers are not those of `seed`. It says each that is not, and
 * what the frame has there after another call: a frame that reads as something else for a moment is
 * right then, and one that was written wrong, or not at all, is not.
 */
static word frame_bad(volatile const word *frame, word seed)
{
	word found[FRAME_KEPT], at, bad = 0;

	for (at = 0; at < FRAME_KEPT; at++) {
		found[at] = frame[frame_place(at)];
		bad |= found[at] ^ (seed + frame_more(at));
	}
	if (!bad)
		return 0;
	call(NUMBER, 0, 0, 0, 0);
	for (at = 0; at < FRAME_KEPT; at++) {
		word right = seed + frame_more(at), place = frame_place(at);
		const word of[4] = { place, right, found[at], frame[place] };

		if (found[at] != right)
			say("in a frame, place, what is right, found, found again:", of, 4);
	}
	return bad;
}

static void on_fault(int signal, char *info, char *context)
{
	struct own *own = thread_pointer();
	word *frame = (word *)(context + FRAME_AT);
	word address = *(word *)(info + 16);
	word bad;

	(void)signal;
	/* A page that may not be written for now. The thread writes again until it may. */
	if (own >= taken && own < taken + COUNTERS &&
	    (address - (word)taken_page < PAGE || address - (word)taken_own < PAGE)) {
		own->touched++;
		call(NUMBER, 0, 0, 0, 0);
		return;
	}
	/* The process's first thread has no pointer of its own, and touches nothing. */
	if (own < owns || own >= owns + THREADS || !own->touching)
		wrong("a thread touched, at address and code:", address, frame[FRAME_PC]);
	if (address || *(int *)(info + 8) != NOT_THERE) {
		const word was[4] = { *(int *)info, *(int *)(info + 8), address,
				      frame[FRAME_PC] };

		say("a signal's number, code and address, and the pc in its frame:", was, 4);
		call(NUMBER, 0, 0, 0, 0);
		{
			const word now[4] = { *(volatile int *)info, *(volatile int *)(info + 8),
					      *(volatile word *)(info + 16),
					      *(volatile word *)&frame[FRAME_PC] };

			say("the same again:", now, 4);
		}
		(void)frame_bad(frame, own->seed);
		wrong("a touch of address 0 came as another:", address, was[1]);
	}
	bad = frame_bad(frame, own->seed);
	if (bad)
		wrong("a handler's frame has other registers, thread and bits:", own - owns, bad);
	own->touching = 0;
	own->touched++;
	frame[FRAME_RESULT] = ANSWER;
	frame[FRAME_PC] += TOUCH_LENGTH;
}

/* After the call or the touch: everything is as it was, and other registers are next. */
static long looked(struct own *own, struct own *after, word count)
{
	if (after != own)
		wrong("a thread has another thread pointer:", (word)own, (word)after);
	if (own->bad)
		wrong("a thread has other registers, thread and bits:", own - owns, own->bad);
	if (own->count != count)
		wrong("a thread lost what it wrote, had and has:", count, own->count);
	own->seed += 0x0001000100010011UL;
	return (long)own->result;
}

static long kept_call(struct own *own, word count, long number, long a, long b, long c)
{
	own->number = number;
	own->arg[0] = a;
	own->arg[1] = b;
	own->arg[2] = c;
	own->arg[3] = 0;
	return looked(own, kept(own), count);
}

/* Two threads wake each other through a word, in the queues that `wait` and `wake` say. */
static void take_turns(struct own *own, half side, half pair, long wait, long wake)
{
	half *turn = &pairs[pair].turn;
	word count = 0;
	for (;;) {
		half now;
		long result;

		while ((now = __atomic_load_n(turn, __ATOMIC_ACQUIRE)) != side) {
			result = kept_call(own, count, FUTEX, (long)turn, wait, now);
			if (result && result != AGAIN)
				wrong("a wait for a word ended with:", (word)-result, pair);
		}
		own->count = ++count;
		if (pairs[pair].end)
			return;
		if (done)
			pairs[pair].end = 1;
		now = pairs[pair].end;
		__atomic_store_n(turn, !side, __ATOMIC_RELEASE);
		result = kept_call(own, count, FUTEX, (long)turn, wake, 1);
		if (result < 0 || result > 1)
			wrong("a wake ended with:", (word)-result, pair);
		if (now)
			return;
	}
}

static void pass_bytes(struct own *own, half side)
{
	word count = 0;

	for (;;) {
		long result = kept_call(own, count, READ, pipes[side][0], (long)&own->byte, 1);
		char end;

		if (result != 1)
			wrong("a read of a pipe ended with:", (word)-result, side);
		own->count = ++count;
		end = own->byte;
		if (end == 2)
			return;
		/* The other one ends on a 2, and this one with it. */
		own->byte = done ? 2 : 1;
		end = own->byte;
		result = kept_call(own, count, WRITE, pipes[!side][1], (long)&own->byte, 1);
		if (result != 1)
			wrong("a write to a pipe ended with:", (word)-result, side);
		if (end == 2)
			return;
	}
}

static void touch_nothing(struct own *own)
{
	word count = 0;

	do {
		/* A call in between: it goes on with the registers it began with, not the touch's. */
		long result = kept_call(own, count, FUTEX, (long)&own->gone, WAIT_OWN, 1);

		if (result != AGAIN)
			wrong("a wait for another value ended with:", (word)-result, 0);
		own->touching = 1;
		if (looked(own, touch(own), count) != ANSWER)
			wrong("a thread went on without its handler's answer:", own->result, 0);
		own->count = ++count;
		if (own->touched != count)
			wrong("a touch was handled this often, not so often:", own->touched, count);
	} while (!done);
}

/*
 * Counts until told to stop. What it wrote last is in a register, and has to be on both pages: on
 * the shared one another thread's write may have the page copied at any moment.
 */
static void count_on(struct own *own, word side)
{
	volatile word *mine = &own->count, *ours = &together[side];
	word count = 0, has;

	while (!counted) {
		has = *mine;
		if (has != count)
			lost("a page of a thread's own lost what it wrote, had and has:", mine, count, has);
		has = *ours;
		if (has != count)
			lost("a page threads share lost what one wrote, had and has:", ours, count, has);
		count++;
		*mine = count;
		*ours = count;
	}
}

/*
 * Writes to the page how often it was taken, as far as the thread knows, on its own word, and reads the
 * first, which says so of the page that is there now.
 */
static void write_taken(struct own *own, word side)
{
	while (!__atomic_load_n(&took_all, __ATOMIC_ACQUIRE)) {
		word known = __atomic_load_n(&takes, __ATOMIC_ACQUIRE);
		word has;

		__atomic_store_n(&taken_page[side + 1], known, __ATOMIC_RELEASE);
		__atomic_store_n(&taken_own[side + 1], known, __ATOMIC_RELEASE);
		has = __atomic_load_n(&taken_page[0], __ATOMIC_ACQUIRE);
		if (has < known)
			wrong("a thread read a page that was taken before, its number and the one after:",
			      has, known);
		own->count++;
		if (side & 1)
			call(NUMBER, 0, 0, 0, 0);
	}
}

void work(struct own *own)
{
	half number = (half)(own - owns);

	if (own >= taken && own < taken + COUNTERS) {
		write_taken(own, own - taken);
		number = ~0U;
	} else if (own >= counting && own < counting + COUNTERS) {
		count_on(own, own - counting);
		number = ~0U;
	} else if (own >= many && own < many + MANY) {
		struct { int file; short wanted, there; } poll = { polled[0], 1, 0 };

		while (!__atomic_load_n(&read_all, __ATOMIC_ACQUIRE)) {
			half seen = __atomic_load_n(&ping, __ATOMIC_ACQUIRE);

			if (own != many && (own - many) % 2) {
				call_with(POLL, (long)&poll, 1, 0, 0, 0, 0);
			} else if (own != many) {
				call(FUTEX, (long)&read_all, WAIT_OWN, 0, 0);
			} else if (seen == pong) {
				call(FUTEX, (long)&ping, WAIT_OWN, seen, 0);
			} else {
				__atomic_store_n(&pong, seen, __ATOMIC_RELEASE);
				call(FUTEX, (long)&pong, WAKE_OWN, 1, 0);
			}
		}
		number = ~0U;
	}
	switch (number / 2) {
	case 0:
		take_turns(own, number & 1, 0, WAIT_OWN, WAKE_OWN);
		break;
	case 1:
		take_turns(own, number & 1, 1, WAIT_ANY, WAKE_ANY);
		break;
	case 2:
		pass_bytes(own, number & 1);
		break;
	case 3:
		touch_nothing(own);
		break;
	}
	__atomic_store_n(&own->gone, 1, __ATOMIC_RELEASE);
	call(FUTEX, (long)&own->gone, WAKE_OWN, 1, 0);
	for (;;)
		call(EXIT, 0, 0, 0, 0);
}

/* The signal each thread was stopped on its way to, 0 for none. */
static long stopped_by[THREADS];

/* Stops every thread and reads its registers. They stay stopped. */
static void stop_all(void)
{
	word at;

	for (at = 0; at < THREADS; at++) {
		must(call(PTRACE, SEIZE, numbers[at], 0, 0), "seizing a thread failed:");
		must(call(PTRACE, INTERRUPT, numbers[at], 0, 0), "interrupting a thread failed:");
	}
	for (at = 0; at < THREADS; at++) {
		word registers[64] = { 0 };
		struct { word *at; word length; } part = { registers, sizeof(registers) };
		word low = (word)stacks[at], sp;
		int status = 0;

		if (must(call(WAIT4, numbers[at], (long)&status, ANY_KIND, 0),
			 "waiting for a thread to stop failed:") != numbers[at] ||
		    (status & 0xff) != 0x7f)
			wrong("a thread did not stop:", at, status);
		stopped_by[at] = status >> 8 == STOPPED ? 0 : status >> 8;
		if (stopped_by[at] && (stopped_by[at] != SIGSEGV || at < TOUCHERS))
			wrong("a thread stopped for something else:", at, status);
		must(call(PTRACE, GET_SET, numbers[at], SET_GENERAL, (long)&part),
		     "reading a thread's registers failed:");
		sp = registers[PTRACE_SP];
		if (sp <= low || sp > low + STACK)
			wrong("a stopped thread has another stack pointer:", at, sp);
#if defined(__aarch64__)
		part.at = registers;
		part.length = sizeof(registers);
		must(call(PTRACE, GET_SET, numbers[at], SET_POINTER, (long)&part),
		     "reading a thread's pointer failed:");
		if (registers[0] != (word)&owns[at])
			wrong("a stopped thread has another thread pointer:", at, registers[0]);
#else
		if (registers[PTRACE_POINTER] != (word)&owns[at])
			wrong("a stopped thread has another thread pointer:", at,
			      registers[PTRACE_POINTER]);
#endif
	}
}

static void let_all_go(void)
{
	word at;

	for (at = 0; at < THREADS; at++)
		must(call(PTRACE, DETACH, numbers[at], 0, stopped_by[at]),
		     "letting a thread go failed:");
}

static void tell(const int *pipe)
{
	char byte = 1;

	if (call(WRITE, pipe[1], (long)&byte, 1, 0) != 1)
		wrong("telling the other process failed", 0, 0);
}

static void hear(const int *pipe)
{
	char byte;

	if (call(READ, pipe[0], (long)&byte, 1, 0) != 1)
		wrong("hearing of the other process failed", 0, 0);
}

/* Waits for the next child to end, which has to be `process`, and well. */
static void ends_well(long process, const char *what)
{
	int status = 0;
	long ended = must(call(WAIT4, -1, (long)&status, 0, 0), what);

	if (ended != process || status != ANSWER << 8)
		wrong(what, status, ended);
}

static __attribute__((noreturn)) void leave(long status)
{
	for (;;)
		call(EXIT_ALL, status, 0, 0, 0);
}

/* Copies the process, and has the copy write where the threads do, until `process` ended. */
static void copy_until(long process)
{
	for (;;) {
		int status = 0;
		long ended = must(call(WAIT4, process, (long)&status, NO_WAIT, 0),
				  "waiting for the process that stops the threads failed:");
		long child;
		word at;

		if (ended == process) {
			if (status != ANSWER << 8)
				wrong("the process that stops the threads ended with:", status, 0);
			return;
		}
		child = must(copy_process(), "copying the process failed:");
		if (!child) {
			/* What the threads go on with is not this. */
			for (at = 0; at < THREADS; at++) {
				owns[at].count = ~0UL;
				owns[at].seed = 0;
				stacks[at][STACK - 1] = 1;
			}
			leave(ANSWER);
		}
		if (must(call(WAIT4, child, (long)&status, 0, 0), "waiting for a copy failed:") != child ||
		    status != ANSWER << 8)
			wrong("a copy of the process ended with:", status, 0);
	}
}

/* Two processes that want the threads: see the top. */
static void two_after_another(void)
{
	int to_first[2], to_second[2];
	long first, second;

	must(call(PIPE, (long)to_first, 0, 0, 0), "a pipe failed:");
	must(call(PIPE, (long)to_second, 0, 0, 0), "a pipe failed:");
	first = must(copy_process(), "copying the process failed:");
	if (!first) {
		stop_all();
		tell(to_second);
		hear(to_first);
		let_all_go();
		tell(to_second);
		hear(to_first);
		stop_all();
		/* It ends with the threads stopped: they go on by that. */
		leave(ANSWER);
	}
	second = must(copy_process(), "copying the process failed:");
	if (!second) {
		word at;

		hear(to_second);
		for (at = 0; at < THREADS; at++) {
			long result = call(PTRACE, SEIZE, numbers[at], 0, 0);

			if (result != NOT_ALLOWED)
				wrong("a thread another process has was seized:", at, result);
		}
		tell(to_first);
		hear(to_second);
		stop_all();
		let_all_go();
		tell(to_first);
		hear(to_second);
		stop_all();
		let_all_go();
		leave(ANSWER);
	}
	ends_well(first, "the first of two that stop the threads ended with:");
	tell(to_second);
	ends_well(second, "the second of two that stop the threads ended with:");
}

/* Waits until the threads of `these` are at their end. */
static void all_gone(struct own *these, word count)
{
	word at;

	for (at = 0; at < count; at++)
		while (!__atomic_load_n(&these[at].gone, __ATOMIC_ACQUIRE))
			call(FUTEX, (long)&these[at].gone, WAIT_OWN, 0, 0);
}

/*
 * In a copy of the process: a page is what it was however it is read, before this process has one
 * of its own and after, while the threads of the first process go on writing theirs.
 */
static void stays(volatile word *counts, volatile word *beside)
{
	word before = *counts;

	*beside = 1;
	if (*counts != before)
		wrong("a copy of the process has what was written later, had and has:", before,
		      *counts);
}

static void count_while_copied(void)
{
	word at, copy;

	for (at = 0; at < COUNTERS; at++) {
		counting[at].self = (word)&counting[at];
		must(start_thread((word)counting_stacks[at] + STACK, &counting[at]),
		     "starting a thread that counts failed:");
	}
	for (copy = 0; copy < COPIES; copy++) {
		long child = must(copy_process(), "copying the process failed:");

		if (!child) {
			stays(&together[0], &together[COUNTERS]);
			for (at = 0; at < COUNTERS; at++)
				stays(&counting[at].count, &counting[at].touched);
			leave(ANSWER);
		}
		ends_well(child, "a copy of the process that counts ended with:");
	}
	counted = 1;
	all_gone(counting, COUNTERS);
	for (at = 0; at < COUNTERS; at++)
		if (!counting[at].count)
			wrong("a thread did not count:", at, 0);
}

static void take_pages(void)
{
	static const char name[] = "taken";
	long file = must(call(MEMORY_FILE, (long)name, 0, 0, 0), "a file of memory failed:");
	volatile word *seen;
	word at, side;

	must(call(TRUNCATE, file, 2 * PAGE, 0, 0), "a file's length failed:");
	/* Both pages, where no thread writes: MAP_SHARED, to be read and written. */
	seen = (word *)must(call_with(MAP, 0, 2 * PAGE, 3, 1, file, 0), "mapping a file failed:");
	taken_page = (word *)must(call_with(MAP, 0, PAGE, 3, 1, file, 0), "mapping a file failed:");
	/* MAP_PRIVATE | MAP_ANONYMOUS */
	taken_own = (word *)must(call(MAP, 0, PAGE, 3, 0x22), "mapping memory failed:");
	for (side = 0; side < COUNTERS; side++) {
		taken[side].self = (word)&taken[side];
		must(start_thread((word)taken_stacks[side] + STACK, &taken[side]),
		     "starting a thread that writes failed:");
	}
	for (at = 1; at <= TAKES; at++) {
		volatile word *old = seen + (at - 1) % 2 * (PAGE / sizeof(word));
		volatile word *new = seen + at % 2 * (PAGE / sizeof(word));
		word was[COUNTERS], own_was[COUNTERS];

		/* In place of the other one, in one step: MAP_SHARED | MAP_FIXED. */
		new[0] = 2 * at;
		must(call_with(MAP, (long)taken_page, PAGE, 3, 0x11, file, at % 2 * PAGE),
		     "taking a page failed:");
		__atomic_store_n(&takes, 2 * at, __ATOMIC_RELEASE);
		call(NUMBER, 0, 0, 0, 0);
		for (side = 0; side < COUNTERS; side++)
			if (old[side + 1] >= 2 * at)
				wrong("a thread wrote to a page after it was taken, thread and number:",
				      side, at);
		if (at % 8)
			continue;
		/* Nobody writes to it once the call returned, however long that is. */
		must(call(PROTECT, (long)taken_page, PAGE, 1, 0), "closing a page failed:");
		for (side = 0; side < COUNTERS; side++)
			was[side] = new[side + 1];
		must(call(PROTECT, (long)taken_own, PAGE, 1, 0), "closing a page failed:");
		for (side = 0; side < COUNTERS; side++)
			own_was[side] = taken_own[side + 1];
		__atomic_store_n(&takes, 2 * at + 1, __ATOMIC_RELEASE);
		for (side = 0; side < 64; side++)
			call(NUMBER, 0, 0, 0, 0);
		for (side = 0; side < COUNTERS; side++)
			if (new[side + 1] != was[side] || taken_own[side + 1] != own_was[side])
				wrong("a thread wrote to a page that was closed, thread and number:",
				      side, at);
		new[0] = 2 * at + 1;
		must(call(PROTECT, (long)taken_own, PAGE, 3, 0), "opening a page failed:");
		must(call(PROTECT, (long)taken_page, PAGE, 3, 0), "opening a page failed:");
	}
	__atomic_store_n(&took_all, 1, __ATOMIC_RELEASE);
	all_gone(taken, COUNTERS);
	for (side = 0; side < COUNTERS; side++)
		if (!taken[side].count)
			wrong("a thread did not write:", side, 0);
	must(call(UNMAP, (long)taken_page, PAGE, 0, 0), "unmapping a page failed:");
	must(call(UNMAP, (long)taken_own, PAGE, 0, 0), "unmapping a page failed:");
	must(call(UNMAP, (long)seen, 2 * PAGE, 0, 0), "unmapping pages failed:");
	must(call(CLOSE, file, 0, 0, 0), "closing a file failed:");
}

/* The pages that one process reads and writes in another, by their number in `area`. */
enum { FIRST, SECOND, UNTOUCHED, HOLE, READ_ONLY, CLOSED, WRITE_ONLY, FRESH, MORE, AREA = MORE + 16 };
#define ALL_WORDS (PAGE / sizeof(word))

struct piece {
	void *at;
	word length;
};

/* What the process that is read has in a word of its pages before anybody writes there. */
static word first_value(word page, word at)
{
	return (page + 1) << 32 | at;
}

static long reach(long number, long process, const struct piece *mine, long mine_count,
		  const struct piece *theirs, long theirs_count)
{
	return call_with(number, process, (long)mine, mine_count, (long)theirs, theirs_count, 0);
}

static long reach_one(long number, long process, void *mine, void *theirs, word length)
{
	struct piece here = { mine, length }, there = { theirs, length };

	return reach(number, process, &here, 1, &there, 1);
}

static void comes_to(long result, long right, const char *what)
{
	if (result != right)
		wrong(what, (word)result, (word)right);
}

static void reads_as(const word *found, word count, word page, word from, const char *what)
{
	word at;

	for (at = 0; at < count; at++)
		if (found[at] != first_value(page, from + at)) {
			const word was = *(volatile const word *)&found[at];
			word all[3] = { at, count, 0 }, next;

			/* Whether it is so still, and in how many of the words: all of a page, or some. */
			call(NUMBER, 0, 0, 0, 0);
			for (next = 0; next < count; next++)
				all[2] += *(volatile const word *)&found[next] !=
					  first_value(page, from + next);
			say("the first word that is not right, of, not right after another call:", all, 3);
			wrong(what, was, first_value(page, from + at));
		}
}

/* The five words of /proc/hosted_anon: where the bytes of this process's private pages are. */
static void where_pages_are(word *counts)
{
	long file = must(call(OPEN, -100, (long)"/proc/hosted_anon", 0, 0),
			 "opening the counts of pages failed:");

	if (call(READ, file, (long)counts, 5 * sizeof(word), 0) != 5 * sizeof(word))
		wrong("the counts of pages were not read", 0, 0);
	call(CLOSE, file, 0, 0, 0);
}

/* In another process: nothing here writes, and each answer is Linux's. */
static void read_another(long process, char *area, char *shared)
{
	static word mine[2 * ALL_WORDS], small[4];
	struct piece here[2], there[2];
	word at;

	comes_to(reach_one(READ_OTHER, process, mine, area + 800, PAGE), PAGE,
		 "reading across two pages came to, and should to:");
	reads_as(mine, ALL_WORDS - 100, FIRST, 100, "the first of two pages reads as another:");
	reads_as(mine + ALL_WORDS - 100, 100, SECOND, 0, "the second of two pages reads as another:");
	for (at = 0; at < 16; at++) {
		comes_to(reach_one(READ_OTHER, process, mine, area + (MORE + at) * PAGE, PAGE), PAGE,
			 "reading one of many pages came to, and should to:");
		reads_as(mine, ALL_WORDS, MORE + at, 0, "one of many pages reads as another:");
	}

	comes_to(reach_one(READ_OTHER, process, mine, area + UNTOUCHED * PAGE, PAGE), PAGE,
		 "reading a page nobody touched came to, and should to:");
	for (at = 0; at < ALL_WORDS; at++)
		if (mine[at])
			wrong("a page nobody touched does not read as zeros:", at, mine[at]);
	comes_to(reach_one(READ_OTHER, process, mine, area + HOLE * PAGE - 16, 32), 16,
		 "reading up to where nothing is came to, and should to:");
	comes_to(reach_one(READ_OTHER, process, mine, area + HOLE * PAGE, 32), BAD_ADDRESS,
		 "reading where nothing is came to, and should to:");
	comes_to(reach_one(READ_OTHER, process, mine, (char *)((word)area | NO_ADDRESS), 32),
		 BAD_ADDRESS, "reading at an address no program has came to, and should to:");

	comes_to(reach_one(READ_OTHER, process, mine, area + READ_ONLY * PAGE, 64), 64,
		 "reading a page to be read came to, and should to:");
	reads_as(mine, 8, READ_ONLY, 0, "a page to be read reads as another:");
	comes_to(reach_one(READ_OTHER, process, mine, area + CLOSED * PAGE, 64), BAD_ADDRESS,
		 "reading a closed page came to, and should to:");
	comes_to(reach_one(READ_OTHER, process, mine, area + WRITE_ONLY * PAGE, 64), BAD_ADDRESS,
		 "reading a page only to be written came to, and should to:");
	comes_to(reach_one(READ_OTHER, process, mine, shared, 64), 64,
		 "reading shared memory came to, and should to:");
	reads_as(mine, 8, AREA, 0, "shared memory reads as another:");

	/* Pieces of other lengths on each side, and a piece of this side that is not there. */
	here[0] = (struct piece){ small, 8 };
	here[1] = (struct piece){ small + 1, 16 };
	there[0] = (struct piece){ area + PAGE - 16, 16 };
	there[1] = (struct piece){ area + PAGE, 4096 };
	comes_to(reach(READ_OTHER, process, here, 2, there, 2), 24,
		 "reading in pieces came to, and should to:");
	reads_as(small, 2, FIRST, ALL_WORDS - 2, "the first of two pieces reads as another:");
	reads_as(small + 2, 1, SECOND, 0, "the second of two pieces reads as another:");
	there[1].at = area + HOLE * PAGE;
	comes_to(reach(READ_OTHER, process, here, 2, there, 2), 16,
		 "reading in pieces of which one is not there came to, and should to:");
	comes_to(reach_one(READ_OTHER, process, area + CLOSED * PAGE, area, 32), BAD_ADDRESS,
		 "reading to where nothing may be written came to, and should to:");
	comes_to(reach_one(READ_OTHER, process, area + HOLE * PAGE - 16, area, 32), 16,
		 "reading to where only a part may be written came to, and should to:");

	here[0] = (struct piece){ mine, 8 };
	there[0] = (struct piece){ area, 8 };
	comes_to(call_with(READ_OTHER, process, (long)here, 1, (long)there, 1, 1), NOT_VALID,
		 "reading with a flag came to, and should to:");
	comes_to(reach(READ_OTHER, 0x3fffffff, here, 1, there, 1), NO_PROCESS,
		 "reading a process that is not there came to, and should to:");
	there[0].length = 0;
	comes_to(reach(READ_OTHER, 0x3fffffff, here, 1, there, 1), 0,
		 "reading nothing came to, and should to:");
}

/*
 * In another process: `round` is what it writes. It has the pages of the first too, and its own stay
 * as they were, unless `both` is 0: then those pages are the other's alone.
 */
static void write_another(long process, char *area, char *shared, word round, int both)
{
	word mine[8], at;
	char *across = area + SECOND * PAGE - 32;
	volatile word *more = (word *)(area + MORE * PAGE);
	/* Read before, so nothing here has these pages copied. */
	word kept = both ? *(volatile word *)across : 0, kept_more = both ? *more : 0;

	for (at = 0; at < 8; at++)
		mine[at] = round + at;
	comes_to(reach_one(WRITE_OTHER, process, mine, across, 64), 64,
		 "writing across two pages came to, and should to:");
	comes_to(reach_one(WRITE_OTHER, process, mine, (void *)more, 64), 64,
		 "writing one of many pages came to, and should to:");
	comes_to(reach_one(WRITE_OTHER, process, mine, area + FRESH * PAGE, 64), 64,
		 "writing a page nobody touched came to, and should to:");
	comes_to(reach_one(WRITE_OTHER, process, mine, area + WRITE_ONLY * PAGE, 64), 64,
		 "writing a page only to be written came to, and should to:");
	comes_to(reach_one(WRITE_OTHER, process, mine, area + HOLE * PAGE - 16, 64), 16,
		 "writing up to where nothing is came to, and should to:");
	comes_to(reach_one(WRITE_OTHER, process, mine, area + HOLE * PAGE, 64), BAD_ADDRESS,
		 "writing where nothing is came to, and should to:");
	comes_to(reach_one(WRITE_OTHER, process, mine, area + READ_ONLY * PAGE, 64), BAD_ADDRESS,
		 "writing a page only to be read came to, and should to:");
	comes_to(reach_one(WRITE_OTHER, process, mine, area + CLOSED * PAGE, 64), BAD_ADDRESS,
		 "writing a closed page came to, and should to:");
	comes_to(reach_one(WRITE_OTHER, process, mine, shared, 64), 64,
		 "writing shared memory came to, and should to:");
	if (*(volatile word *)shared != round)
		wrong("shared memory has not what was written, had and has:", round, *(word *)shared);
	if (both && *(volatile word *)across != kept)
		wrong("a page the writer has too was changed, had and has:", kept, *(word *)across);
	if (both && *more != kept_more)
		wrong("a page the writer has too was changed, had and has:", kept_more, *more);

	/* From where only a part is there: that part is written, and no more. */
	for (at = 0; at < 2; at++)
		((word *)(area + HOLE * PAGE - 16))[at] = ~(round + at);
	comes_to(reach_one(WRITE_OTHER, process, area + HOLE * PAGE - 16, (void *)more, 64), 16,
		 "writing from where only a part is came to, and should to:");
	comes_to(reach_one(WRITE_OTHER, process, area + HOLE * PAGE, (void *)more, 64), BAD_ADDRESS,
		 "writing from where nothing is came to, and should to:");
}

static void written(const char *at, word count, word round, const char *what)
{
	word one;

	for (one = 0; one < count; one++)
		if (((const word *)at)[one] != round + one)
			wrong(what, ((const word *)at)[one], round + one);
}

static void reach_another(long own_number)
{
	/* MAP_PRIVATE or MAP_SHARED, with MAP_ANONYMOUS: to be read and written. */
	char *area = (char *)must(call(MAP, 0, AREA * PAGE, 3, 0x22), "mapping memory failed:");
	char *shared = (char *)must(call(MAP, 0, PAGE, 3, 0x21), "mapping shared memory failed:");
	word before[5], after[5], page, at, round;
	long process;

	for (page = 0; page < AREA; page++)
		if (page != UNTOUCHED && page != HOLE && page != FRESH)
			for (at = 0; at < ALL_WORDS; at++)
				((word *)(area + page * PAGE))[at] = first_value(page, at);
	for (at = 0; at < ALL_WORDS; at++)
		((word *)shared)[at] = first_value(AREA, at);
	must(call(UNMAP, (long)area + HOLE * PAGE, PAGE, 0, 0), "unmapping a page failed:");
	must(call(PROTECT, (long)area + READ_ONLY * PAGE, PAGE, 1, 0), "closing a page failed:");
	must(call(PROTECT, (long)area + CLOSED * PAGE, PAGE, 0, 0), "closing a page failed:");
	must(call(PROTECT, (long)area + WRITE_ONLY * PAGE, PAGE, 2, 0), "closing a page failed:");

	where_pages_are(before);
	process = must(copy_process(), "copying the process failed:");
	if (!process) {
		read_another(own_number, area, shared);
		leave(ANSWER);
	}
	ends_well(process, "the process that reads another ended with:");
	where_pages_are(after);
	/* The third is of the pages in the kernel's memory, and the fifth says that it counts. */
	if (after[4] && after[2] >= before[2] + 8)
		wrong("reading a process's pages took them from it, there were and are:", before[2],
		      after[2]);

	/* The first time the writer has the pages too, and the second they are this process's alone. */
	for (round = 1UL << 48; round <= 2UL << 48; round += 1UL << 48) {
		word last = round + 64, *more = (word *)(area + MORE * PAGE);
		int both = round == 1UL << 48;

		process = must(copy_process(), "copying the process failed:");
		if (!process) {
			if (!both) {
				must(call(UNMAP, (long)area, HOLE * PAGE - PAGE, 0, 0),
				     "unmapping pages failed:");
				must(call(UNMAP, (long)area + FRESH * PAGE, (AREA - FRESH) * PAGE, 0, 0),
				     "unmapping pages failed:");
			}
			write_another(own_number, area, shared, round, both);
			write_another(own_number, area, shared, last, both);
			leave(ANSWER);
		}
		ends_well(process, "the process that writes to another ended with:");
		written(area + SECOND * PAGE - 32, 8, last, "two pages have not what was written:");
		written(area + FRESH * PAGE, 8, last, "a page nobody touched has not what was written:");
		written(area + HOLE * PAGE - 16, 2, last, "a page's end has not what was written:");
		written(shared, 8, last, "shared memory has not what was written:");
		if (more[0] != ~last || more[1] != ~(last + 1))
			wrong("a page has not the part that was there to write:", more[0], ~last);
		for (at = 2; at < 8; at++)
			if (more[at] != last + at)
				wrong("more was written than was there:", more[at], last + at);
		reads_as(more + 8, ALL_WORDS - 8, MORE, 8, "a page was changed beside what was written:");
		reads_as((word *)(area + READ_ONLY * PAGE), ALL_WORDS, READ_ONLY, 0,
			 "a page only to be read was changed:");
		must(call(PROTECT, (long)area + CLOSED * PAGE, 2 * PAGE, 3, 0),
		     "opening pages failed:");
		reads_as((word *)(area + CLOSED * PAGE), ALL_WORDS, CLOSED, 0,
			 "a closed page was changed:");
		written(area + WRITE_ONLY * PAGE, 8, last,
			"a page only to be written has not what was written:");
		must(call(PROTECT, (long)area + CLOSED * PAGE, PAGE, 0, 0), "closing a page failed:");
		must(call(PROTECT, (long)area + WRITE_ONLY * PAGE, PAGE, 2, 0),
		     "closing a page failed:");
	}
	must(call(UNMAP, (long)area, AREA * PAGE, 0, 0), "unmapping memory failed:");
	must(call(UNMAP, (long)shared, PAGE, 0, 0), "unmapping shared memory failed:");
}

/* What a call that takes a list writes to the pipe has to be `wanted`, of 4 bytes. */
static void list_writes(const int *pipe, const struct piece *list, word count, const char *wanted,
			const char *what)
{
	half found = 0, right;

	memcpy(&right, wanted, sizeof(right));
	comes_to(call(WRITE_LIST, pipe[1], (long)list, count, 0), sizeof(right), what);
	comes_to(call(READ, pipe[0], (long)&found, sizeof(found), 0), sizeof(right), what);
	if (found != right)
		wrong(what, found, right);
}

/* Has the traced `process` go on to where its next call begins or ends. */
static void to_next_call(long process)
{
	int status = 0;

	must(call(PTRACE, TO_NEXT_CALL, process, 0, 0), "having a process go on failed:");
	must(call(WAIT4, process, (long)&status, ANY_KIND, 0), "waiting for a call failed:");
	if (status != (SIGTRAP << 8 | 0x7f))
		wrong("a process did not stop at its call:", status, 0);
}

static void read_lists(void)
{
	static char one[] = "ONE.", other[] = "TWO.";
	char *area = (char *)must(call(MAP, 0, 3 * PAGE, 3, 0x22), "mapping memory failed:");
	struct piece *list = (struct piece *)(area + PAGE) - 1;
	struct piece into;
	int pipe[2], status = 0;
	long process;
	word at;

	must(call(PIPE, (long)pipe, 0, 0, 0), "a pipe failed:");
	list[0] = (struct piece){ one, 2 };
	list[1] = (struct piece){ other + 2, 2 };
	list_writes(pipe, list, 2, "ONO.", "a list across two pages:");
	/* Its second place is at an address that is no multiple of anything. */
	memcpy(area + 1, list, 2 * sizeof(*list));
	list_writes(pipe, (struct piece *)(area + 1), 2, "ONO.", "a list at an odd address:");
	/* As many places as the kernel has to ask for memory for. */
	for (at = 0; at < 12; at++)
		((struct piece *)area)[at] = (struct piece){ one + at / 3, at % 3 == 1 };
	list_writes(pipe, (struct piece *)area, 12, one, "a long list:");

	/* The list is what a call before wrote there, and at once what the next one goes by. */
	into = (struct piece){ list, sizeof(*list) };
	for (at = 0; at < 8; at++) {
		char *from = at % 2 ? other : one;
		struct piece next = { from, 4 };

		must(call(WRITE, pipe[1], (long)&next, sizeof(next), 0), "writing to a pipe failed:");
		comes_to(call(READ_LIST, pipe[0], (long)&into, 1, 0), sizeof(next), "reading a list:");
		list_writes(pipe, list, 1, from, "a list that a call wrote:");
	}

	/* The thread reads the first place of a list whose rest is in a page it may not read. */
	must(call(PROTECT, (long)area + PAGE, PAGE, 0, 0), "closing a page failed:");
	comes_to(call(WRITE_LIST, pipe[1], (long)list, 2, 0), BAD_ADDRESS, "half a list was read:");
	list_writes(pipe, list, 1, other, "a list at the end of a page:");
	must(call(PROTECT, (long)area, PAGE, 0, 0), "closing a page failed:");
	comes_to(call(WRITE_LIST, pipe[1], (long)list, 1, 0), BAD_ADDRESS, "a closed list was read:");
	must(call(PROTECT, (long)area, 2 * PAGE, 3, 0), "opening pages failed:");

	process = must(copy_process(), "copying the process failed:");
	if (!process) {
		must(call(PTRACE, TRACE_ME, 0, 0, 0), "being traced failed:");
		must(call(KILL, call(NUMBER, 0, 0, 0, 0), SIGSTOP, 0, 0), "stopping failed:");
		list[0] = (struct piece){ one, 4 };
		call(WRITE_LIST, pipe[1], (long)list, 1, 0);
		leave(ANSWER);
	}
	must(call(WAIT4, process, (long)&status, ANY_KIND, 0), "waiting for a process failed:");
	if (status != (SIGSTOP << 8 | 0x7f))
		wrong("a process that is to be traced did not stop:", status, 0);
	to_next_call(process);
	must(call(PTRACE, POKE, process, (long)&list->at, (long)other), "changing a list failed:");
	to_next_call(process);
	must(call(PTRACE, DETACH, process, 0, 0), "letting a process go failed:");
	ends_well(process, "the process with the changed list ended with:");
	comes_to(call(READ, pipe[0], (long)area, 4, 0), 4, "a call with a changed list:");
	if (*(half *)area != *(half *)other)
		wrong("a call went by the list from before the debugger:", *(half *)area, 0);

	must(call(CLOSE, pipe[0], 0, 0, 0), "closing a pipe failed:");
	must(call(CLOSE, pipe[1], 0, 0, 0), "closing a pipe failed:");
	must(call(UNMAP, (long)area, 3 * PAGE, 0, 0), "unmapping memory failed:");
}

static word now(void)
{
	word time[2] = { 0, 0 };

	must(call(CLOCK, MONOTONIC, (long)time, 0, 0), "the time failed:");
	return time[0] * 1000000000UL + time[1];
}

/* What each part of reading the threads took, in the order it is said. */
enum { STOPPING, REGISTERS, WORD, SAME_WORD, PART, SAME_PART, LETTING_GO, PARTS };

/* One line: the microseconds that each part took for one thread. */
static void say_times(const word *took)
{
	static const char *const names[PARTS] = {
		"stopping ", ", registers ", ", a word ", ", that word again ",
		", a page ", ", that page again ", ", letting go "
	};
	char line[256];
	word at = 0, part;
	const char *from;

	for (from = "traced: microseconds for each of 160 threads: "; *from; from++)
		line[at++] = *from;
	for (part = 0; part < PARTS; part++) {
		word each = took[part] / MANY / 1000, unit = 1;

		for (from = names[part]; *from; from++)
			line[at++] = *from;
		while (each / unit >= 10)
			unit *= 10;
		for (; unit; unit /= 10)
			line[at++] = '0' + each / unit % 10;
	}
	line[at++] = '\n';
	call(WRITE, 1, (long)line, (long)at, 0);
}

/* Reads a word of a stopped thread through other addresses than the word's own. */
static void peek_other_addresses(struct own *own, long number)
{
	word value = 0;
	long result = call(PTRACE, PEEK, number, (long)((word)&own->self | NO_ADDRESS),
			   (long)&value);

	if (result != NOT_READ)
		wrong("a word was read at an address no program has:", (word)result, value);
#if defined(__aarch64__)
	/* The top byte is the program's to use, and no part of where the word is. */
	must(call(PTRACE, PEEK, number, (long)((word)&own->self | 1UL << 56), (long)&value),
	     "reading a word at a tagged address failed:");
	if (value != (word)own)
		wrong("a word at a tagged address reads as another:", value, (word)own);
#endif
}

/* How often the calling thread slept until now. */
static word slept(void)
{
	word usage[USAGE_WORDS] = { 0 };

	must(call(USAGE, THIS_THREAD, (long)usage, 0, 0), "asking how often a thread slept failed:");
	return usage[SLEPT];
}

/*
 * How many pages the kernel took hold of (pinned) until now, as /proc/vmstat says. It is late by some
 * hundred at most, which each processor counts for itself first.
 */
static word pages_held(void)
{
	static const char name[] = "nr_foll_pin_acquired ";
	static char text[16 * PAGE];
	long file = must(call(OPEN, -100, (long)"/proc/vmstat", 0, 0), "opening /proc/vmstat failed:");
	word length = 0, at, same, value = 0;
	long got;

	while (length < sizeof(text) &&
	       (got = call(READ, file, (long)text + length, sizeof(text) - length, 0)) > 0)
		length += got;
	call(CLOSE, file, 0, 0, 0);
	for (at = 0; at + sizeof(name) < length; at++) {
		for (same = 0; name[same] && text[at + same] == name[same]; same++)
			;
		if (name[same] || (at && text[at - 1] != '\n'))
			continue;
		for (at += same; at < length && text[at] >= '0' && text[at] <= '9'; at++)
			value = value * 10 + text[at] - '0';
		return value;
	}
	wrong("/proc/vmstat does not say how many pages were held:", length, 0);
}

/* The file of the memory of `process`, open. */
static long memory_of(long process)
{
	static const char before[] = "/proc/", after[] = "/mem";
	char path[40];
	word at = 0, unit = 1, digit;

	for (digit = 0; before[digit]; digit++)
		path[at++] = before[digit];
	while ((word)process / unit >= 10)
		unit *= 10;
	for (; unit; unit /= 10)
		path[at++] = '0' + (word)process / unit % 10;
	for (digit = 0; digit < sizeof(after); digit++)
		path[at++] = after[digit];
	return must(call(OPEN, -100, (long)path, 0, 0), "opening a process's memory failed:");
}

/*
 * The three ways to read a stopped thread's memory, each over and over: the reader does not sleep, and
 * the kernel does not take hold of the page, which is there, for each read. (The reader is a copy of
 * the process it reads, so they share the pages, and those are in the kernel's memory.)
 */
static void read_on(long process)
{
	static const char *const sleeps[3] = {
		"a reader of words (ptrace) slept, of as many reads:",
		"a reader of /proc/<pid>/mem slept, of as many reads:",
		"a reader by process_vm_readv slept, of as many reads:"
	};
	long file = memory_of(process);
	word way, at, times[3], held[3];

	for (way = 0; way < 3; way++) {
		word before = slept(), held_before = pages_held();

		for (at = 0; at < READS; at++) {
			word value = 0;
			void *from = &many[at % MANY].self;

			if (way == 0)
				must(call(PTRACE, PEEK, many_numbers[at % MANY], (long)from,
					  (long)&value), "reading a word over and over failed:");
			else if (way == 1)
				must(call(READ_AT, file, (long)&value, sizeof(value), (long)from),
				     "reading a process's memory over and over failed:");
			else
				must(reach_one(READ_OTHER, process, &value, from, sizeof(value)),
				     "reading another process over and over failed:");
			if (value != (word)from)
				wrong("a word read over and over reads as another:", value, (word)from);
		}
		times[way] = slept() - before;
		held[way] = pages_held() - held_before;
	}
	say("how often a reader slept in 0x3e8 reads, by word, by file, by process:", times, 3);
	/* Another task may take the processor, and the clock looks in. Neither is there at each read. */
	for (way = 0; way < 3; way++)
		if (times[way] > READS / 10)
			wrong(sleeps[way], times[way], READS);
	say("how many pages the kernel took hold of in 0x3e8 reads, the same ways:", held, 3);
	for (way = 0; way < 3; way++)
		if (held[way] > READS / 2)
			wrong("the kernel took hold of a page that was there for each read:", way,
			      held[way]);
	call(CLOSE, file, 0, 0, 0);
}

/* As the program that writes down why a process crashed: stops all, then reads each of them. */
static void read_many(long process)
{
	static char page[PAGE];
	word took[PARTS] = { 0 }, at, part, began;

	began = now();
	for (at = 0; at < MANY; at++) {
		int status = 0;

		must(call(PTRACE, SEIZE, many_numbers[at], 0, 0), "seizing one of many failed:");
		must(call(PTRACE, INTERRUPT, many_numbers[at], 0, 0),
		     "interrupting one of many failed:");
		if (must(call(WAIT4, many_numbers[at], (long)&status, ANY_KIND, 0),
			 "waiting for one of many failed:") != many_numbers[at] ||
		    status >> 8 != STOPPED)
			wrong("one of many did not stop:", at, status);
	}
	took[STOPPING] = now() - began;
	began = now();
	for (at = 0; at < MANY; at++) {
		word registers[64];
		struct { word *at; word length; } all = { registers, sizeof(registers) };

		must(call(PTRACE, GET_SET, many_numbers[at], SET_GENERAL, (long)&all),
		     "reading the registers of one of many failed:");
	}
	took[REGISTERS] = now() - began;
	peek_other_addresses(&many[0], many_numbers[0]);
	for (part = WORD; part <= SAME_PART; part++) {
		began = now();
		for (at = 0; at < MANY; at++) {
			char *top = small_stacks[at] + SMALL_STACK - PAGE;
			struct { void *at; word length; } to = { page, PAGE }, from = { top, PAGE };
			word value = 0;

			if (part <= SAME_WORD) {
				must(call(PTRACE, PEEK, many_numbers[at], (long)&many[at].self,
					  (long)&value), "reading a word of one of many failed:");
				if (value != (word)&many[at])
					wrong("a word of one of many reads as another:", at, value);
			} else if (must(call(READ_OTHER, process, (long)&to, 1, (long)&from),
					"reading a page of one of many failed:") != PAGE) {
				wrong("a page of one of many was read in part:", at, 0);
			}
		}
		took[part] = now() - began;
	}
	read_on(process);
	began = now();
	for (at = 0; at < MANY; at++)
		must(call(PTRACE, DETACH, many_numbers[at], 0, 0), "letting one of many go failed:");
	took[LETTING_GO] = now() - began;
	say_times(took);
}

static char *put_text(char *at, const char *text)
{
	while (*text)
		*at++ = *text++;
	return at;
}

static char *put_number(char *at, word number)
{
	char digits[24];
	word count = 0;

	do
		digits[count++] = (char)('0' + number % 10);
	while (number /= 10);
	while (count)
		*at++ = digits[--count];
	return at;
}

/*
 * What /proc says in the file `name` of the thread `number` of `process`: the first number of it, or -1. A kernel
 * without the names of its functions has no wchan.
 */
static long said_in(long process, long number, const char *name)
{
	char path[64], text[512], *at = path;
	long file, length, value = 0;

	at = put_number(put_text(at, "/proc/"), (word)process);
	at = put_number(put_text(at, "/task/"), (word)number);
	*put_text(put_text(at, "/"), name) = 0;
	file = call(OPEN, -100, (long)path, 0, 0);
	if (file == NO_FILE && name[0] == 'w')
		return -1;
	must(file, name);
	length = must(call(READ, file, (long)text, sizeof(text), 0), name);
	must(call(CLOSE, file, 0, 0, 0), "closing a file of a thread's failed:");
	if (!length)
		wrong("a file of a thread's says nothing:", number, 0);
	if (text[0] < '0' || text[0] > '9')
		return -1;
	for (at = text; at < text + length && *at >= '0' && *at <= '9'; at++)
		value = value * 10 + *at - '0';
	return value;
}

static void read_proc(long process)
{
	word round, thread, began = now();

	/* Each is on its way to sleep. */
	for (thread = 1; thread < MANY; thread++)
		while (said_in(process, many_numbers[thread], "syscall") < 0)
			if (now() - began > LONGEST)
				wrong("a thread that waits is in no call:", thread, 0);
	for (round = 0; round < PROC_ROUNDS; round++) {
		for (thread = 0; thread < MANY; thread++) {
			long in = said_in(process, many_numbers[thread], "syscall");

			/* The first one is woken meanwhile, and runs at times. */
			if (thread && in != (thread % 2 ? POLL : FUTEX))
				wrong("a thread that sleeps is said to be in another call:", thread, (word)in);
			if (said_in(process, many_numbers[thread], "stat") != many_numbers[thread])
				wrong("the state of a thread is another one's:", thread, 0);
			said_in(process, many_numbers[thread], "status");
			said_in(process, many_numbers[thread], "wchan");
		}
	}
}

static void read_what_proc_says(long own_number)
{
	long readers[2];
	word at, left = 0, rounds = 0;

	for (at = 0; at < 2; at++) {
		readers[at] = must(copy_process(), "copying the process failed:");
		if (!readers[at]) {
			read_proc(own_number);
			leave(ANSWER);
		}
		left++;
	}
	while (left) {
		half asked = __atomic_add_fetch(&ping, 1, __ATOMIC_RELEASE), answered;
		word began = now();
		int status = 0;
		long ended;

		call(FUTEX, (long)&ping, WAKE_OWN, 1, 0);
		while ((answered = __atomic_load_n(&pong, __ATOMIC_ACQUIRE)) != asked)
			call(FUTEX, (long)&pong, WAIT_OWN, answered, 0);
		if (now() - began > LONGEST)
			wrong("a thread was woken late while /proc was read of it, in ns:", now() - began, 0);
		ended = must(call(WAIT4, -1, (long)&status, NO_WAIT, 0), "waiting for who reads /proc failed:");
		if (!ended)
			continue;
		rounds = ping;
		if ((ended != readers[0] && ended != readers[1]) || status != ANSWER << 8)
			wrong("who reads what /proc says of threads ended with:", status, ended);
		left--;
	}
	say("two read what /proc says of threads that sleep, and one was woken so often meanwhile:", &rounds, 1);
}

static void read_while_waiting(long own_number)
{
	long process;
	word at;

	must(call(PIPE, (long)polled, 0, 0, 0), "a pipe failed:");
	for (at = 0; at < MANY; at++) {
		many[at].self = (word)&many[at];
		/* Each stack's page is there: a page nobody wrote is not read from the process. */
		small_stacks[at][SMALL_STACK - PAGE] = 1;
		many_numbers[at] = must(start_thread((word)small_stacks[at] + SMALL_STACK, &many[at]),
					"starting one of many failed:");
	}
	read_what_proc_says(own_number);
	process = must(copy_process(), "copying the process failed:");
	if (!process) {
		read_many(own_number);
		leave(ANSWER);
	}
	ends_well(process, "the process that reads many threads ended with:");
	__atomic_store_n(&read_all, 1, __ATOMIC_RELEASE);
	call(FUTEX, (long)&read_all, WAKE_OWN, MANY, 0);
	__atomic_add_fetch(&ping, 1, __ATOMIC_RELEASE);
	call(FUTEX, (long)&ping, WAKE_OWN, 1, 0);
	/* It stays there to be read, for all who poll. */
	tell(polled);
	all_gone(many, MANY);
}

#if defined(__x86_64__)
/* The control words a processor starts with, and others that a handler puts in their place. */
#define X87_CONTROL 0x37f
#define SSE_CONTROL 0x1f80
#define X87_OTHER 0x27f
#define SSE_OTHER 0x9f80
#define FRAME_STATE 23			/* struct sigcontext's fpstate, in words */
#define STATE_SSE 24			/* MXCSR in it */
#define STATE_PARTS 512			/* which parts hold values */
#define USER_SIGNAL 10

static word x87_shown, sse_shown, parts_shown;

static void on_control(int signal, char *info, char *context)
{
	char *state = (char *)((word *)(context + FRAME_AT))[FRAME_STATE];

	x87_shown = *(unsigned short *)state;
	sse_shown = *(unsigned int *)(state + STATE_SSE);
	parts_shown = *(word *)(state + STATE_PARTS);
	*(unsigned short *)state = X87_OTHER;
	*(unsigned int *)(state + STATE_SSE) = SSE_OTHER;
}

/*
 * A program that never used the x87 registers finds the control words of a new processor in the frame
 * of a signal, not zeros, and goes on with what the handler writes there.
 */
static void control_words(void)
{
	struct { void (*handler)(int, char *, char *); word flags; void (*restorer)(void);
		 word held; } action = { on_control, SIGNAL_INFO, handled, 0 };
	unsigned int sse = SSE_CONTROL;
	unsigned short x87 = X87_CONTROL;

	must(call(SIGACTION, USER_SIGNAL, (long)&action, 0, sizeof(action.held)),
	     "a handler failed:");
	must(call(KILL, call(NUMBER, 0, 0, 0, 0), USER_SIGNAL, 0, 0), "a signal failed:");
	if (x87_shown != X87_CONTROL || sse_shown != SSE_CONTROL)
		wrong("a signal's frame shows other control words:", x87_shown, sse_shown);
	if ((parts_shown & 3) != 3)
		wrong("a signal's frame says its first parts hold nothing:", parts_shown, 0);
	__asm__ volatile("fnstcw %0\n\tstmxcsr %1" : "=m" (x87), "=m" (sse));
	if (x87 != X87_OTHER || sse != SSE_OTHER)
		wrong("what a handler wrote into its frame did not stay:", x87, sse);
	x87 = X87_CONTROL;
	sse = SSE_CONTROL;
	__asm__ volatile("fldcw %0\n\tldmxcsr %1" : : "m" (x87), "m" (sse));
}
#else
static void control_words(void)
{
}
#endif

static int same(const char *one, const char *other)
{
	while (*one && *one == *other)
		one++, other++;
	return *one == *other;
}

/*
 * The first program of a kernel of its own (rdinit=/traced -- counts <how often>, which
 * .github/scripts/kernel/many-times.sh runs) has the threads that count do so again and again, and nothing
 * else: a write that is lost once in many thousand copies of a process shows there and not in one run of all.
 * Each time is a run of the program, whose memory is as new as it is when it is run once.
 */
static __attribute__((noreturn)) void count_again(const char *program, word times)
{
	static const char again[] = "round";
	const char *const arguments[] = { program, again, 0 }, *const none[] = { 0 };
	word at;

	must(call_with(MOUNT, (long)"proc", (long)"/proc", (long)"proc", 0, 0, 0),
	     "there is no /proc:");
	for (at = 0; at < times; at++) {
		long process = must(copy_process(), "copying the process failed:");

		if (!process) {
			must(call(EXECVE, (long)program, (long)arguments, (long)none, 0),
			     "running the program again failed:");
			leave(1);
		}
		ends_well(process, "the program that counts ended with:");
	}
	say("each word was what its thread wrote, in this many runs with as many copies each:",
	    (const word[]){ times, COPIES }, 2);
	call(REBOOT, 0xfee1dead, 672274793, 0x4321fedc, 0);
	leave(1);
}

void begin(const word *stack)
{
	struct { void (*handler)(int, char *, char *); word flags; void (*restorer)(void);
		 word held; } action = { on_fault, SIGNAL_INFO, handled, 0 };
	static const char well[] =
		"traced: threads that others stopped and let go kept their registers and memory\n";
	const char *const *arguments = (const char *const *)(stack + 1);
	long process;
	word at;

	if (stack[0] == 3 && same(arguments[1], "counts")) {
		word times = 0;

		for (at = 0; arguments[2][at] >= '0' && arguments[2][at] <= '9'; at++)
			times = times * 10 + arguments[2][at] - '0';
		count_again(arguments[0], times);
	}
	if (stack[0] == 2 && same(arguments[1], "round")) {
		count_while_copied();
		leave(ANSWER);
	}
	must(call(SIGACTION, SIGSEGV, (long)&action, 0, sizeof(action.held)), "a handler failed:");
	control_words();
	must(call(PIPE, (long)pipes[0], 0, 0, 0), "a pipe failed:");
	must(call(PIPE, (long)pipes[1], 0, 0, 0), "a pipe failed:");
	for (at = 0; at < THREADS; at++) {
		owns[at].self = (word)&owns[at];
		owns[at].seed = (at + 1) << 40;
		numbers[at] = must(start_thread((word)stacks[at] + STACK, &owns[at]),
				   "starting a thread failed:");
	}
	tell(pipes[0]);

	process = must(copy_process(), "copying the process failed:");
	if (!process) {
		for (at = 0; at < ROUNDS; at++) {
			stop_all();
			let_all_go();
		}
		leave(ANSWER);
	}
	copy_until(process);
	two_after_another();

	done = 1;
	all_gone(owns, THREADS);
	for (at = 0; at < THREADS; at++)
		if (!owns[at].count)
			wrong("a thread did nothing:", at, 0);
	count_while_copied();
	take_pages();
	reach_another(call(NUMBER, 0, 0, 0, 0));
	read_lists();
	read_while_waiting(call(NUMBER, 0, 0, 0, 0));
	call(WRITE, 1, (long)well, sizeof(well) - 1, 0);
	leave(ANSWER);
}
