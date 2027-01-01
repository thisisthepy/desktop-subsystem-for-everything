// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What the kernel's answers cost a program, timed one by one with the processor's own counter: a
 * system call, a byte read and written, a wake of another thread, a page's first touch, a process
 * made and ended, and a program run in it, in a small process and in one as large as an app's.
 * It says of a process where the time from its making to its end goes, what its maker's pages cost
 * both of them after a fork, and what the kernel takes to copy much at once to a program.
 *
 * Where the kernel counts what it has the host do (/proc/hosted_data_calls, in a kernel that is
 * made to be tested), it says that too for what costs more than a call: how often the program was
 * answered, how long the kernel and the way to it took, and each thing that the host was asked for.
 *
 * It uses no library, so the same file runs as a check of the kernel's first program and in a
 * guest that is up, as an ordinary user:
 *
 *   clang --target=x86_64-linux-gnu -O2 -ffreestanding -fno-stack-protector -nostdlib -static \
 *     -fuse-ld=lld -o cost cost.c
 *   cost          the whole table, in well under a minute
 *   cost check    a tenth of the rounds, and status 7 when nothing took far too long
 *   cost write <folder>   what a file of that folder takes to write and read 4 KiB at a time
 *   cost much     what 256 MiB and 2 GiB of new memory take, written in order and here and there. It
 *                 needs that much memory. The same file runs in any Linux, to compare. model.c beside it
 *                 does so with a large file
 *
 * It also checks that limits on the time on a processor hold for a program that makes no calls, and
 * that whoever reads how long it ran finds what it ran until then. Threads that let go of the same memory
 * at once each find nothing there when their own call is over. No thread reaches a page that was taken from it.
 *
 * On x86-64 the first two lines tell where a call's time goes. `cpuid` leaves the compartment and is
 * answered in the program's own host process, so it costs the way out and back alone. A system
 * call has that too, and the way to the kernel's process and back on top. `cpuid` also says on
 * what kind of processor the program's host thread runs, and the length of a loop how fast that
 * is. Where the host runs the program's code itself, `cpuid` leaves nothing and costs next to none.
 */

typedef unsigned long word;
typedef unsigned int half;

#define PAGE 4096UL
#define MIB (256 * PAGE)
#define ROUNDS 5000
#define LARGE_PAGES 2048
#define LARGE_MAPS 1000
#define ANSWER 7

#define READ_WRITE 3
#define READ_ONLY 1
#define MAP_OWN 0x22		/* MAP_PRIVATE | MAP_ANONYMOUS */
#define MAP_BOTH 0x21		/* MAP_SHARED | MAP_ANONYMOUS */
#define SIGKILL 9
#define SIGUSR1 10
#define SIGCHLD 17
#define SIGXCPU 24
#define SIGPROF 27
#define ITIMER_REAL 0
#define ITIMER_PROF 2
#define RLIMIT_CPU 0
#define SECOND 1000000000UL
#define NONE (~0UL)
#define TICK 10000000UL		/* what Linux tells programs times in: a hundredth of a second */
#define REMOVE_DIRECTORY 0x200
#define FUTEX_WAIT 0
#define FUTEX_WAIT_OWN 128
#define FUTEX_WAKE_OWN 129
#define AT_CWD (-100)
#define DO_NOT_WAIT 0x800	/* O_NONBLOCK */
#define ENOENT 2
#define EFAULT 14
#define EBUSY 16
#define EEXIST 17
#define ENOMEM 12
#define ENAMETOOLONG 36
#define MAP_JUST_THERE 0x100022	/* MAP_FIXED_NOREPLACE | MAP_PRIVATE | MAP_ANONYMOUS */
/* O_TMPFILE | O_RDWR, whose O_DIRECTORY has another number on ARM64 */
#ifdef __aarch64__
#define UNNAMED 0x404002
#else
#define UNNAMED 0x410002
#endif
#define DEVICE 0x2180		/* S_IFCHR, for its owner to read and write */

#if defined(__x86_64__)

enum { READ = 0, WRITE = 1, MREMAP = 25, MMAP = 9, MPROTECT = 10, MUNMAP = 11, GETPPID = 110, CLONE = 56,
       EXECVE = 59, EXIT = 60, WAIT4 = 61, FUTEX = 202, SETAFFINITY = 203, GETAFFINITY = 204,
       SOCKETPAIR = 53, CLOCK = 228, EXIT_ALL = 231, OPENAT = 257, GETPID = 39, KILL = 62, SIGACTION = 13,
       SET_TID_ADDRESS = 218, PIPE = 293, GETRUSAGE = 98, MKNODAT = 259, UNLINKAT = 263, MKDIRAT = 258,
       PRLIMIT = 302, SETITIMER = 38, NANOSLEEP = 35, MOUNT = 165, UMOUNT = 166, CLOSE = 3,
       GETITIMER = 36, TIMES = 100, TIMER_CREATE = 222, TIMER_SETTIME = 223, TIMER_GETTIME = 224,
       SOCKET = 41, SENDTO = 44, RECVFROM = 45, SENDMSG = 46, GETUID = 102, PPOLL = 271,
       PREAD = 17, PWRITE = 18, MEMFD = 319, MADVISE = 28, MINCORE = 27,
       IOCTL = 16, USERFAULTFD = 323 };

static long call(long number, long a, long b, long c, long d, long e, long f)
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

static inline word counter(void)
{
	half low, high;

	__asm__ volatile("lfence\n\trdtsc\n\tlfence" : "=a" (low), "=d" (high) : : "memory");
	return (word)high << 32 | low;
}

#define HAS_CPUID 1
static half cpuid(half leaf)
{
	half a = leaf, b, c = 0, d;

	__asm__ volatile("cpuid" : "+a" (a), "=b" (b), "+c" (c), "=d" (d));
	return a;
}

/* `rounds` steps that wait for one another, one cycle each. */
static void steps(word rounds)
{
	__asm__ volatile("1:	dec %0\n\tjnz 1b" : "+r" (rounds) : : "cc");
}

/* Starts `other` on the stack that ends at `top`, as a thread. */
long start_thread(word top);
__asm__(
"	.text\n"
"	.globl _start\n"
"_start:	xorl %ebp, %ebp\n"
"	movq %rsp, %rdi\n"
"	andq $-16, %rsp\n"
"	call begin\n"
"	ud2\n"
"	.globl start_thread\n"
"start_thread:	movq %rdi, %rsi\n"
"	movl $0x50f00, %edi\n"
"	xorl %edx, %edx\n"
"	xorl %r10d, %r10d\n"
"	xorl %r8d, %r8d\n"
"	movl $56, %eax\n"
"	syscall\n"
"	testq %rax, %rax\n"
"	jnz 1f\n"
"	xorl %ebp, %ebp\n"
"	call other\n"
"	ud2\n"
"1:	ret\n"
/* What a clone that sets no word of the thread's ignores keeps what the child needs. */
"	.globl start_program\n"
"start_program:	movq %rsi, %r9\n"
"	movq %rcx, %r10\n"
"	movq %rdi, %rsi\n"
"	movl $0x4111, %edi\n"
"	xorl %r8d, %r8d\n"
"	movl $56, %eax\n"
"	syscall\n"
"	testq %rax, %rax\n"
"	jnz 1f\n"
"	movq %r9, %rdi\n"
"	movq %rdx, %rsi\n"
"	movq %r10, %rdx\n"
"	movl $59, %eax\n"
"	syscall\n"
"	movl $1, %edi\n"
"	movl $231, %eax\n"
"	syscall\n"
"	ud2\n"
"1:	ret\n"
"	.globl handled\n"
"handled:	movl $15, %eax\n"
"	syscall\n"
"	ud2\n"
/* signals_itself(): the sixteen vectors, and rbx, r12 to r15, rdx, r8 and r9. */
"	.globl signals_itself\n"
"signals_itself:	pushq %rbx\n"
"	pushq %r12\n"
"	pushq %r13\n"
"	pushq %r14\n"
"	pushq %r15\n"
"	pushq %rdx\n"
"	.irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15\n"
"	movdqu \\n * 16(%rsi), %xmm\\n\n"
"	.endr\n"
"	movq 256(%rsi), %rbx\n"
"	movq 264(%rsi), %r12\n"
"	movq 272(%rsi), %r13\n"
"	movq 280(%rsi), %r14\n"
"	movq 288(%rsi), %r15\n"
"	movq 296(%rsi), %rdx\n"
"	movq 304(%rsi), %r8\n"
"	movq 312(%rsi), %r9\n"
"	movl $10, %esi\n"
"	movl $62, %eax\n"
"	syscall\n"
"	popq %rcx\n"
"	.irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15\n"
"	movdqu %xmm\\n, \\n * 16(%rcx)\n"
"	.endr\n"
"	movq %rbx, 256(%rcx)\n"
"	movq %r12, 264(%rcx)\n"
"	movq %r13, 272(%rcx)\n"
"	movq %r14, 280(%rcx)\n"
"	movq %r15, 288(%rcx)\n"
"	movq %rdx, 296(%rcx)\n"
"	movq %r8, 304(%rcx)\n"
"	movq %r9, 312(%rcx)\n"
"	popq %r15\n"
"	popq %r14\n"
"	popq %r13\n"
"	popq %r12\n"
"	popq %rbx\n"
"	ret\n"
"	.globl spoils_vectors\n"
"spoils_vectors:\n"
"	.irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15\n"
"	pcmpeqd %xmm\\n, %xmm\\n\n"
"	.endr\n"
"	ret\n");

#define VECTOR_WORDS 32UL
/* In words of the context a handler is given: rdx, and where the extended state is. */
#define FRAME_THIRD 17
#define FRAME_THIRD_KEPT (VECTOR_WORDS + 5)
/*
 * The words there of the fourth vector, and what breaks the state: MXCSR's bits, which parts there are, the word
 * behind that, which is a zero, and MXCSR's bits where no part has values.
 */
#define STATE_VECTOR 26
static word *state_of(word *context)
{
	return (word *)context[28];
}
static void breaks(word *context, int how)
{
	word *state = state_of(context);

	if (how == 0 || how == 3)
		((half *)state)[6] = ~0U;
	if (how == 1)
		state[64] = ~0UL;
	if (how == 2)
		state[65] = 1;
	if (how == 3)
		state[64] = 0;
}

#elif defined(__aarch64__)

enum { READ = 63, WRITE = 64, MREMAP = 216, MMAP = 222, MPROTECT = 226, MUNMAP = 215, GETPPID = 173, CLONE = 220,
       EXECVE = 221, EXIT = 93, WAIT4 = 260, FUTEX = 98, SETAFFINITY = 122, GETAFFINITY = 123,
       SOCKETPAIR = 199, CLOCK = 113, EXIT_ALL = 94, OPENAT = 56, GETPID = 172, KILL = 129, SIGACTION = 134,
       SET_TID_ADDRESS = 96, PIPE = 59, GETRUSAGE = 165, MKNODAT = 33, UNLINKAT = 35, MKDIRAT = 34,
       PRLIMIT = 261, SETITIMER = 103, NANOSLEEP = 101, MOUNT = 40, UMOUNT = 39, CLOSE = 57,
       GETITIMER = 102, TIMES = 153, TIMER_CREATE = 107, TIMER_SETTIME = 110, TIMER_GETTIME = 108,
       SOCKET = 198, SENDTO = 206, RECVFROM = 207, SENDMSG = 211, GETUID = 174, PPOLL = 73,
       PREAD = 67, PWRITE = 68, MEMFD = 279, MADVISE = 233, MINCORE = 232,
       IOCTL = 29, USERFAULTFD = 282 };

static long call(long number, long a, long b, long c, long d, long e, long f)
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

static inline word counter(void)
{
	word now;

	__asm__ volatile("isb\n\tmrs %0, cntvct_el0\n\tisb" : "=r" (now) : : "memory");
	return now;
}

#define HAS_CPUID 0
static half cpuid(half leaf)
{
	return leaf - leaf;
}

static void steps(word rounds)
{
	__asm__ volatile("1:	subs %0, %0, #1\n\tb.ne 1b" : "+r" (rounds) : : "cc");
}

long start_thread(word top);
__asm__(
"	.text\n"
"	.globl _start\n"
"_start:	mov x29, #0\n"
"	mov x0, sp\n"
"	bl begin\n"
"	brk #1\n"
"	.globl start_thread\n"
"start_thread:	mov x1, x0\n"
"	mov x0, #0x0f00\n"
"	movk x0, #0x5, lsl #16\n"
"	mov x2, #0\n"
"	mov x3, #0\n"
"	mov x4, #0\n"
"	mov x8, #220\n"
"	svc #0\n"
"	cbnz x0, 1f\n"
"	mov x29, #0\n"
"	bl other\n"
"	brk #1\n"
"1:	ret\n"
"	.globl start_program\n"
"start_program:	mov x9, x1\n"
"	mov x10, x2\n"
"	mov x11, x3\n"
"	mov x1, x0\n"
"	mov x0, #0x4111\n"
"	mov x2, #0\n"
"	mov x3, #0\n"
"	mov x4, #0\n"
"	mov x8, #220\n"
"	svc #0\n"
"	cbnz x0, 1f\n"
"	mov x0, x9\n"
"	mov x1, x10\n"
"	mov x2, x11\n"
"	mov x8, #221\n"
"	svc #0\n"
"	mov x0, #1\n"
"	mov x8, #94\n"
"	svc #0\n"
"	brk #1\n"
"1:	ret\n"
"	.globl handled\n"
"handled:	mov x8, #139\n"
"	svc #0\n"
"	brk #1\n"
/* signals_itself(): the first sixteen vectors, and x19 to x23, x2, x3 and x4. */
"	.globl signals_itself\n"
"signals_itself:	stp x19, x20, [sp, #-128]!\n"
"	stp x21, x22, [sp, #16]\n"
"	stp x23, x2, [sp, #32]\n"
"	stp d8, d9, [sp, #48]\n"
"	stp d10, d11, [sp, #64]\n"
"	stp d12, d13, [sp, #80]\n"
"	stp d14, d15, [sp, #96]\n"
"	.irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15\n"
"	ldr q\\n, [x1, #\\n * 16]\n"
"	.endr\n"
"	ldp x19, x20, [x1, #256]\n"
"	ldp x21, x22, [x1, #272]\n"
"	ldp x23, x2, [x1, #288]\n"
"	ldp x3, x4, [x1, #304]\n"
"	mov x1, #10\n"
"	mov x8, #129\n"
"	svc #0\n"
"	ldr x5, [sp, #40]\n"
"	.irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15\n"
"	str q\\n, [x5, #\\n * 16]\n"
"	.endr\n"
"	stp x19, x20, [x5, #256]\n"
"	stp x21, x22, [x5, #272]\n"
"	stp x23, x2, [x5, #288]\n"
"	stp x3, x4, [x5, #304]\n"
"	ldp d14, d15, [sp, #96]\n"
"	ldp d12, d13, [sp, #80]\n"
"	ldp d10, d11, [sp, #64]\n"
"	ldp d8, d9, [sp, #48]\n"
"	ldr x23, [sp, #32]\n"
"	ldp x21, x22, [sp, #16]\n"
"	ldp x19, x20, [sp], #128\n"
"	ret\n"
/* A handler keeps d8 to d15 for whoever calls it, but nobody calls this one. */
"	.globl spoils_vectors\n"
"spoils_vectors:\n"
"	.irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15\n"
"	movi v\\n\\().16b, #255\n"
"	.endr\n"
"	ret\n");

#define VECTOR_WORDS 32UL
/* In words of the context a handler is given: x2. The records begin at the 58th. */
#define FRAME_THIRD 25
#define FRAME_THIRD_KEPT (VECTOR_WORDS + 5)
#define STATE_VECTOR 8
static word *state_of(word *context)
{
	return context + 58;
}
/* The first record has a length that none has or none at all, is of a kind that nobody knows, or is the end. */
static void breaks(word *context, int how)
{
	half *record = (half *)state_of(context);

	if (how == 0)
		record[1] = 24;
	if (how == 1 || how == 3)
		record[1] = 0;
	if (how == 2)
		record[0] = 0x12345678;
	if (how == 3)
		record[0] = 0;
}

#else
#error "this processor has no calls here"
#endif

/*
 * Runs the program at `path` in a new process, as vfork and exec do: the maker waits until the program
 * is there. The process begins on the stack that ends at `top`.
 */
long start_program(word top, const char *path, char **arguments, char **environment);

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

static word took[ROUNDS];
static char stack[16384] __attribute__((aligned(16)));
static char line[512];
static word filled;

/* Counts in 2^20 ns: a slow counter has few in one. */
static word rate;

static void put(const char *text)
{
	while (*text && filled < sizeof(line))
		line[filled++] = *text++;
}

static void put_number(word number, word width)
{
	char digits[20];
	word count = 0;

	do {
		digits[count++] = (char)('0' + number % 10);
		number /= 10;
	} while (number);
	for (; width > count; width--)
		put(" ");
	while (count && filled < sizeof(line))
		line[filled++] = digits[--count];
}

static void say(void)
{
	put("\n");
	call(WRITE, 1, (long)line, (long)filled, 0, 0, 0);
	filled = 0;
}

static void leave(long status)
{
	for (;;)
		call(EXIT_ALL, status, 0, 0, 0, 0, 0);
}

static word clock_now(void)
{
	word at[2];

	call(CLOCK, 1, (long)at, 0, 0, 0, 0);
	return at[0] * 1000000000 + at[1];
}

/* What the kernel was asked for has to be there: a measurement of a call that failed says nothing. */
static long must(long result, const char *what)
{
	if (result >= 0 || result < -4095)
		return result;
	put("cost: failed, error ");
	put_number((word)-result, 0);
	put(": ");
	put(what);
	say();
	leave(1);
	return result;
}

/* How long this thread ran on a processor so far, by the kernel's own count. */
static word ran_now(void)
{
	word at[2];

	must(call(CLOCK, 3, (long)at, 0, 0, 0, 0), "the thread's own time");
	return at[0] * 1000000000 + at[1];
}

static word nanoseconds(word counts)
{
	return (counts << 20) / rate;
}

static void sort(word *of, word count)
{
	word gap, at, to;

	for (gap = count / 2; gap; gap /= 2)
		for (at = gap; at < count; at++) {
			word one = of[at];

			for (to = at; to >= gap && of[to - gap] > one; to -= gap)
				of[to] = of[to - gap];
			of[to] = one;
		}
}

/* Whether something took so long that it is no longer a question of a slow or busy computer. */
static int far_too_long;

/* What the kernel counts its calls to the host with, once it was opened: a negative number for none. */
static long calls;

/* Has the kernel count from here on. The answer to this is the first that is counted. */
static void count_calls(void)
{
	if (!calls)
		calls = call(OPENAT, AT_CWD, (long)"/proc/hosted_data_calls", 2, 0, 0, 0);
	if (calls > 0)
		must(call(WRITE, calls, (long)"7", 1, 0, 0, 0), "the count of the calls");
}

/* Whether `text` begins with `words`. */
static int begins(const char *text, const char *words)
{
	while (*words && *text == *words)
		text++, words++;
	return !*words;
}

/* Ends the count, and says what was counted, `times` times what the line before is about. */
static void say_calls(word times)
{
	static char text[16384];
	static const char *const said[] = { ", memory:", ", program:" };
	word at, which;
	long length;

	if (calls <= 0)
		return;
	must(call(WRITE, calls, (long)"x", 1, 0, 0, 0), "the count of the calls");
	length = must(call(PREAD, calls, (long)text, sizeof(text) - 1, 0, 0, 0), "the calls");
	text[length] = 0;
	for (at = 0; text[at] && !begins(text + at, "\n7: "); at++)
		;
	for (which = 0; which < 2; which++) {
		for (; text[at] && !begins(text + at, said[which]); at++)
			;
		if (!text[at])
			return;
		put("cost: ... for ");
		put_number(times, 0);
		for (at++; text[at] && text[at] != ',' && text[at] != '\n'; at++) {
			char one[2] = { text[at], 0 };

			put(one);
		}
		say();
	}
}

/*
 * One line of the table for the first `count` of `took`. `far` is the median, in microseconds, past
 * which the check fails. Returns the median in nanoseconds.
 */
static word tell(const char *what, word count, word far)
{
	word sum = 0, over = 0, at, median;

	for (at = 0; at < count; at++) {
		sum += took[at];
		over += nanoseconds(took[at]) > 20000;
	}
	sort(took, count);
	median = nanoseconds(took[count / 2]);
	put("cost: ");
	put(what);
	for (at = filled; at < 50; at++)
		put(" ");
	put_number(nanoseconds(took[count / 10]), 10);
	put_number(median, 11);
	put_number(nanoseconds(took[count * 9 / 10]), 11);
	put_number(nanoseconds(sum / count), 11);
	/* A side that waits longer than this sleeps and has to be woken (Channel::SPIN). */
	put_number(over * 100 / count, 6);
	put("%");
	if (median / 1000 > far) {
		put("  far too long");
		far_too_long = 1;
	}
	say();
	return median;
}

static char *map(word pages, long access)
{
	return (char *)must(call(MMAP, 0, (long)(pages * PAGE), access, MAP_OWN, -1, 0), "mmap");
}

/* Where a signal's handler returns to, which ends the handling of it (rt_sigreturn). */
void handled(void);

static volatile word signals;

static void on_signal(int signal)
{
	(void)signal;
	signals++;
}

/*
 * A signal the program sends itself: the call, the handler's frame with the thread's whole state in
 * it, and the way back from it, which gives the thread that state again.
 */
static void ends_with(half status, half wanted, const char *what);
static half child_that(void (*does)(void));

static void time_signals(word rounds)
{
	/* SA_RESTORER: the handler returns to `handled`. No signal is held back meanwhile. */
	struct { void (*handler)(int); word flags; void (*restorer)(void); word held; } action = {
		on_signal, 0x04000000, handled, 0,
	};
	long self = call(GETPID, 0, 0, 0, 0, 0, 0);
	word at, from;

	must(call(SIGACTION, SIGUSR1, (long)&action, 0, sizeof(action.held), 0, 0), "rt_sigaction");
	count_calls();
	for (at = 0; at < rounds; at++) {
		from = counter();
		must(call(KILL, self, SIGUSR1, 0, 0, 0, 0), "kill");
		took[at] = counter() - from;
	}
	if (signals != rounds)
		must(-1, "a signal was not handled");
	tell("a signal of its own, handled", rounds, 2000);
	say_calls(rounds);
}

/*
 * x_fr33_a_handler_gives_the_thread_back_what_it_had
 *
 * A handler that spoils the vectors leaves the thread with its own, what it writes to its frame is what the
 * thread has then, and a frame that no processor takes ends the program and nothing else.
 */
#define KEPT 40UL
/* Loads what `with` has, sends this process, which is `self`, a signal, and writes what it has then to `after`. */
void signals_itself(long self, const word *with, word *after);
void spoils_vectors(void);

/* The ways that breaks() has. */
#define WAYS_TO_BREAK 4
static enum { SPOILS, CHANGES, BREAKS } handler_does;
static int breaks_how;

static void on_signal_with(int signal, void *about, word *context)
{
	(void)signal;
	(void)about;
	signals++;
	if (handler_does == CHANGES) {
		context[FRAME_THIRD] = 12345;
		state_of(context)[STATE_VECTOR] = 54321;
	}
	if (handler_does == BREAKS)
		breaks(context, breaks_how);
	spoils_vectors();
}

static void takes_signals(void)
{
	/* SA_SIGINFO and SA_RESTORER. */
	struct { void (*handler)(int, void *, word *); word flags; void (*restorer)(void); word held; } action = {
		on_signal_with, 0x04000004, handled, 0,
	};
	long self = call(GETPID, 0, 0, 0, 0, 0, 0);
	word with[KEPT], after[KEPT], at, round;

	must(call(SIGACTION, SIGUSR1, (long)&action, 0, sizeof(action.held), 0, 0), "rt_sigaction");
	for (at = 0; at < KEPT; at++)
		with[at] = (at + 1) * 0x9e3779b97f4a7c15UL;
	for (round = 0; round < 64; round++) {
		signals = 0;
		signals_itself(self, with, after);
		if (signals != 1)
			leave(2);
		for (at = 0; at < KEPT; at++) {
			word is = with[at];

			if (handler_does == CHANGES && at == FRAME_THIRD_KEPT)
				is = 12345;
			/* The first half of the fourth vector. */
			if (handler_does == CHANGES && at == 6)
				is = 54321;
			if (after[at] != is)
				leave(3);
		}
	}
	leave(ANSWER);
}

static void check_signals(void)
{
	half status;

	handler_does = SPOILS;
	ends_with(child_that(takes_signals), ANSWER << 8, "a program whose handler spoils the vectors");
	handler_does = CHANGES;
	ends_with(child_that(takes_signals), ANSWER << 8, "a program whose handler changes its frame");
	handler_does = BREAKS;
	for (breaks_how = 0; breaks_how < WAYS_TO_BREAK; breaks_how++) {
		status = child_that(takes_signals);
		/* With or without a dump of its memory. */
		ends_with(status & 0x7f, 11, "a program whose handler breaks its frame");
	}
}

/*
 * Opens the kernel's own device `path`, whose number is `number`. The kernel's first program has no
 * node for it, so one is made for as long as it takes to open it.
 */
static long device(const char *path, long access, long number)
{
	long file = call(OPENAT, AT_CWD, (long)path, access, 0, 0, 0);

	if (file != -ENOENT)
		return must(file, path);
	must(call(MKNODAT, AT_CWD, (long)path, DEVICE, number, 0, 0), path);
	file = must(call(OPENAT, AT_CWD, (long)path, access, 0, 0, 0), path);
	must(call(UNLINKAT, AT_CWD, (long)path, 0, 0, 0, 0), path);
	return file;
}

static void time_calls(word rounds)
{
	long zero = device("/dev/zero", 0, 0x105);
	long null = device("/dev/null", 1, 0x103);
	word at, from;
	char byte = 0;

	if (HAS_CPUID) {
		for (at = 0; at < rounds; at++) {
			from = counter();
			cpuid(0);
			took[at] = counter() - from;
		}
		tell("out of the compartment and back (cpuid)", rounds, 1000);
	}
	for (at = 0; at < rounds; at++) {
		from = counter();
		call(GETPPID, 0, 0, 0, 0, 0, 0);
		took[at] = counter() - from;
	}
	tell("a system call (getppid)", rounds, 2000);
	for (at = 0; at < rounds; at++) {
		from = counter();
		call(READ, zero, (long)&byte, 1, 0, 0, 0);
		took[at] = counter() - from;
	}
	tell("a byte read (/dev/zero)", rounds, 2000);
	for (at = 0; at < rounds; at++) {
		from = counter();
		call(WRITE, null, (long)&byte, 1, 0, 0, 0);
		took[at] = counter() - from;
	}
	tell("a byte written (/dev/null)", rounds, 2000);
	/* By the call itself. The kernel reads the processor's counter for it. */
	for (at = 0; at < rounds; at++) {
		from = counter();
		clock_now();
		took[at] = counter() - from;
	}
	tell("the time asked of the kernel", rounds, 2000);
}

/* Whose turn it is: 0 the first thread's, 1 the other's, 2 the other's to end, 3 to only compute,
 * 4 to read a word of each of the RUN_PAGES pages from `meanwhile`, from the last to the first.
 */
static half turn;
#define RUN_PAGES 40UL
static char *volatile meanwhile;

static void pass_turn(half to)
{
	__atomic_store_n(&turn, to, __ATOMIC_SEQ_CST);
	call(FUTEX, (long)&turn, FUTEX_WAKE_OWN, 1, 0, 0, 0);
}

static void await_turn(half mine)
{
	half now;

	/* `mine` is 0 or 1. 2 is the other thread's as well. */
	while ((now = __atomic_load_n(&turn, __ATOMIC_SEQ_CST)) == 1 - mine)
		call(FUTEX, (long)&turn, FUTEX_WAIT_OWN, now, 0, 0, 0);
}

/* What the other threads do instead of taking turns, NULL when they do that. */
static void (*others_do)(void);

/* 1 from before a thread is made until the kernel is done with it, once the thread said that this is its word. */
static half thread_there;

static void ends_at_once(void)
{
	call(SET_TID_ADDRESS, (long)&thread_there, 0, 0, 0, 0, 0);
	for (;;)
		call(EXIT, 0, 0, 0, 0, 0, 0);
}

static void await_end(void)
{
	/* The kernel wakes who waits for the word, by its page, as anybody's. */
	while (__atomic_load_n(&thread_there, __ATOMIC_SEQ_CST))
		call(FUTEX, (long)&thread_there, FUTEX_WAIT, 1, 0, 0, 0);
}

void other(void);
void other(void)
{
	if (others_do)
		others_do();
	for (;;) {
		half now;

		await_turn(1);
		now = __atomic_load_n(&turn, __ATOMIC_SEQ_CST);
		if (now == 2)
			break;
		if (now == 1)
			pass_turn(0);
		while (__atomic_load_n(&turn, __ATOMIC_SEQ_CST) == 3)
			steps(1000);
		while (__atomic_load_n(&turn, __ATOMIC_SEQ_CST) == 4) {
			word at = RUN_PAGES;

			while (at--)
				(void)*(volatile char *)(meanwhile + at * PAGE);
		}
	}
	ends_at_once();
}

static void time_wakes(word rounds)
{
	word at, from;

	thread_there = 1;
	must(start_thread((word)(stack + sizeof(stack))), "a thread");
	for (at = 0; at < rounds; at++) {
		from = counter();
		pass_turn(1);
		await_turn(0);
		took[at] = counter() - from;
	}
	tell("another thread woken, and its wake back", rounds, 10000);
	/* The other thread sleeps again by then, and the caller has more to do. */
	for (at = 0; at < rounds; at++) {
		steps(50000);
		from = counter();
		pass_turn(1);
		took[at] = counter() - from;
		await_turn(0);
	}
	pass_turn(2);
	/* The next one has its stack. */
	await_end();
	tell("a sleeping thread woken, the call alone", rounds, 10000);
}

/* What the thread that sends a byte back reads from and writes to, a pipe each. */
static half there_pipe[2], back_pipe[2];

static void sends_back(void)
{
	char byte;

	while (call(READ, there_pipe[0], (long)&byte, 1, 0, 0, 0) == 1)
		must(call(WRITE, back_pipe[1], (long)&byte, 1, 0, 0, 0), "write");
	ends_at_once();
}

/*
 * What a binder call and a lock that is handed over have in them: the caller sleeps until the other
 * thread has woken and answered. And a thread as a program makes one for a short task, from the call to
 * the word that it is gone.
 */
static void time_threads(word rounds)
{
	word at, from;
	char byte = 0;

	must(call(PIPE, (long)there_pipe, 0, 0, 0, 0, 0), "pipe2");
	must(call(PIPE, (long)back_pipe, 0, 0, 0, 0, 0), "pipe2");
	others_do = sends_back;
	thread_there = 1;
	must(start_thread((word)(stack + sizeof(stack))), "a thread");
	count_calls();
	for (at = 0; at < rounds; at++) {
		from = counter();
		must(call(WRITE, there_pipe[1], (long)&byte, 1, 0, 0, 0), "write");
		must(call(READ, back_pipe[0], (long)&byte, 1, 0, 0, 0), "read");
		took[at] = counter() - from;
	}
	tell("a byte to another thread and back", rounds, 10000);
	say_calls(rounds);
	must(call(CLOSE, there_pipe[1], 0, 0, 0, 0, 0), "close");
	await_end();
	must(call(CLOSE, there_pipe[0], 0, 0, 0, 0, 0), "close");
	must(call(CLOSE, back_pipe[0], 0, 0, 0, 0, 0), "close");
	must(call(CLOSE, back_pipe[1], 0, 0, 0, 0, 0), "close");

	others_do = ends_at_once;
	rounds /= 4;
	count_calls();
	for (at = 0; at < rounds; at++) {
		from = counter();
		thread_there = 1;
		must(start_thread((word)(stack + sizeof(stack))), "a thread");
		await_end();
		took[at] = counter() - from;
	}
	others_do = 0;
	tell("a thread made, ended and waited for", rounds, 20000);
	say_calls(rounds);
}

static void time_pages(word rounds)
{
	char *pages = map(rounds, READ_WRITE);
	word at, from;

	for (at = 0; at < rounds; at++) {
		from = counter();
		*(volatile char *)(pages + at * PAGE) = 1;
		took[at] = counter() - from;
	}
	tell("a page's first touch", rounds, 10000);
	must(call(MUNMAP, (long)pages, (long)(rounds * PAGE), 0, 0, 0, 0), "munmap");
	rounds /= 4;
	for (at = 0; at < rounds; at++) {
		from = counter();
		pages = map(1, READ_WRITE);
		*(volatile char *)pages = 1;
		call(MUNMAP, (long)pages, PAGE, 0, 0, 0, 0);
		took[at] = counter() - from;
	}
	tell("a page mapped, touched and unmapped", rounds, 20000);
}

/* How many of the `count` pages from `pages` on are there. */
static word there(const char *pages, word count)
{
	static unsigned char is[4096];
	word at, page, sum = 0;

	for (at = 0; at < count; at += sizeof(is)) {
		word some = count - at < sizeof(is) ? count - at : sizeof(is);

		must(call(MINCORE, (long)(pages + at * PAGE), (long)(some * PAGE), (long)is, 0, 0, 0), "mincore");
		for (page = 0; page < some; page++)
			sum += is[page] & 1;
	}
	return sum;
}

/*
 * What much new memory takes: `pages` of them, each `apart` pages behind the one before, the first word of
 * each written once. By how long all took, since most touches of a run cost nothing, and with how many
 * pages are there then that were not touched, which is memory that it took and did not use.
 */
static void time_new(word pages, word apart)
{
	char *memory = map(pages * apart, READ_WRITE);
	word at, from = clock_now(), all, is;

	for (at = 0; at < pages; at++)
		*(volatile word *)(memory + at * apart * PAGE) = at + 1;
	all = clock_now() - from;
	is = there(memory, pages * apart);
	put("cost: ");
	put_number(pages / 256, 0);
	put(" MiB of new memory, ");
	if (apart == 1) {
		put("in order");
	} else {
		put("one page of each ");
		put_number(apart, 0);
	}
	put(": ns for a page");
	put_number(all / pages, 8);
	put(", ms for all");
	put_number(all / 1000000, 7);
	put(", KiB there and not touched");
	put_number((is - pages) * 4, 7);
	say();
	for (at = 0; at < pages; at++)
		if (*(volatile word *)(memory + at * apart * PAGE) != at + 1)
			must(-1, "new memory does not hold what was written");
	from = clock_now();
	must(call(MUNMAP, (long)memory, (long)(pages * apart * PAGE), 0, 0, 0, 0), "munmap");
	put("cost: ... and gone after, ns for a page");
	put_number((clock_now() - from) / pages, 8);
	say();
}

/*
 * A thousand steps of plain work, which asks the kernel for nothing: integer steps, then reads of
 * one word in each page of so much memory, each of which says where the next one is.
 */
static void time_work(word rounds, word most)
{
	static const struct {
		word pages;
		const char *what;
	} walks[] = {
		{ 512, "1000 reads, one a page, over 2 MiB" },
		{ 8192, "1000 reads, one a page, over 32 MiB" },
		{ 65536, "1000 reads, one a page, over 256 MiB" },
	};
	word at, step, from, walk;

	for (at = 0; at < rounds; at++) {
		from = counter();
		steps(1000);
		took[at] = counter() - from;
	}
	tell("1000 integer steps", rounds, 1000);
	for (walk = 0; walk < sizeof(walks) / sizeof(walks[0]); walk++) {
		word pages = walks[walk].pages;
		char *memory;
		word *next;

		if (pages > most)
			break;
		memory = map(pages, READ_WRITE);
		/* An odd number of pages on is no stride a processor foresees, and meets every page. */
		for (at = 0; at < pages; at++) {
			word to = (at + 2531) % pages;

			*(word *)(memory + at * PAGE + at % 61 * 64) =
				(word)(memory + to * PAGE + to % 61 * 64);
		}
		next = (word *)memory;
		for (at = 0; at < rounds; at++) {
			from = counter();
			for (step = 0; step < 1000; step++)
				next = (word *)*(volatile word *)next;
			took[at] = counter() - from;
		}
		tell(walks[walk].what, rounds, 10000);
		must(call(MUNMAP, (long)memory, (long)(pages * PAGE), 0, 0, 0, 0), "munmap");
	}
}

/* A process that ends at once, or one that runs this program for it, `rounds` times. */
static void time_processes(char *own, char **environment, word rounds, const char *made,
			   const char *all, const char *run)
{
	static word forks[64];
	char *arguments[] = { own, "=", 0 };
	word programs, at, from;

	for (programs = 0; programs < 2; programs++) {
		for (at = 0; at < rounds; at++) {
			half status = 0;
			long child;

			from = counter();
			child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
			if (!child) {
				if (programs)
					call(EXECVE, (long)own, (long)arguments, (long)environment,
					     0, 0, 0);
				leave(programs ? 1 : ANSWER);
			}
			forks[at] = counter() - from;
			must(call(WAIT4, child, (long)&status, 0, 0, 0, 0), "wait4");
			took[at] = counter() - from;
			if (status != ANSWER << 8)
				must(-1, "a process did not end as it should");
		}
		tell(programs ? run : all, rounds, 5000000);
		if (programs)
			break;
		for (at = 0; at < rounds; at++)
			took[at] = forks[at];
		tell(made, rounds, 5000000);
	}
}

static void ends_with(half status, half wanted, const char *what);
static half child_that(void (*does)(void));

/*
 * nfr4_a_string_is_read_to_its_end_and_no_further
 *
 * A path or an argument of a program may end with the last byte of a page after which there is
 * nothing, begin in one page and end in the next, or in one that was never touched, and is refused
 * where the program's memory or its addresses end before it does.
 */
#define LONG_STRING 1000
static char *own_name;

/* What comes of opening the path at `path`, which is the file system's root if it is any. */
static long opens(const char *path)
{
	long file = call(OPENAT, AT_CWD, (long)path, 0, 0, 0, 0);

	if (file < 0)
		return file;
	call(CLOSE, file, 0, 0, 0, 0, 0);
	return 0;
}

static void path_is(const char *path, long wanted, const char *what)
{
	long came = opens(path);

	if (came == wanted)
		return;
	put("cost: a path ");
	put(what);
	put(": ");
	put_number((word)-came, 0);
	say();
	must(-1, "a path was not read to its end alone");
}

/* The program goes on as itself, with two arguments that end where its pages do. */
static void runs_with_long(void)
{
	char *pages = map(3, READ_WRITE), *last = pages + 2 * PAGE - LONG_STRING - 1;
	char *arguments[] = { own_name, last - 2, last, 0 };
	word at;

	must(call(MUNMAP, (long)(pages + 2 * PAGE), PAGE, 0, 0, 0, 0), "munmap");
	last[-2] = '~';
	for (at = 0; at < LONG_STRING; at++)
		last[at] = '~';
	call(EXECVE, (long)own_name, (long)arguments, (long)(arguments + 3), 0, 0, 0);
	leave(1);
}

/* An argument that never ends before the program's memory does: there is nothing to run. */
static void runs_without_end(void)
{
	char *pages = map(2, READ_WRITE);
	char *arguments[] = { own_name, pages + PAGE - 100, 0 };
	word at;

	must(call(MUNMAP, (long)(pages + PAGE), PAGE, 0, 0, 0, 0), "munmap");
	for (at = PAGE - 100; at < PAGE; at++)
		pages[at] = '=';
	leave(call(EXECVE, (long)own_name, (long)arguments, (long)(arguments + 2), 0, 0, 0) ==
		      -EFAULT ? ANSWER : 1);
}

static void check_strings(char *own)
{
	char *pages = map(4, READ_WRITE), *end = pages + 2 * PAGE;
	word at, below = 1UL << 30, above = 1UL << 56;
	long there;

	/* Into a page that was never touched, whose first byte is the string's end. */
	for (at = 1; at <= 40; at++)
		end[-(long)at] = '/';
	path_is(end - 40, 0, "that ends in a page never touched");
	for (at = 0; at < 40; at++)
		end[at] = '/';
	path_is(end - 40, 0, "in two pages");
	must(call(MUNMAP, (long)end, PAGE, 0, 0, 0, 0), "munmap");
	path_is(end - 40, -EFAULT, "without an end before its memory ends");
	end[-1] = 0;
	path_is(end - 40, 0, "that ends with its memory");
	path_is(end - 1, -ENOENT, "of no letter");
	path_is(end, -EFAULT, "where nothing is");
	/* The longest there may be, and one more. */
	for (at = 0; at < 2 * PAGE - 1; at++)
		pages[at] = '/';
	path_is(end - PAGE, 0, "of 4095 letters");
	path_is(end - PAGE - 1, -ENAMETOOLONG, "of 4096 letters");
	must(call(MUNMAP, (long)pages, 4 * PAGE, 0, 0, 0, 0), "munmap");

	/* The last page a program may have: one more is refused, whatever is there. */
	while (above - below > PAGE) {
		word middle = (below + (above - below) / 2) & ~(PAGE - 1);

		there = call(MMAP, (long)middle, PAGE, READ_WRITE, MAP_JUST_THERE, -1, 0);
		if (there == (long)middle)
			must(call(MUNMAP, there, PAGE, 0, 0, 0, 0), "munmap");
		if (there == -ENOMEM)
			above = middle;
		else
			below = middle;
	}
	path_is((char *)above, -EFAULT, "past the program's addresses");
	path_is((char *)-8L, -EFAULT, "at the kernel's addresses");
	there = call(MMAP, (long)below, PAGE, READ_WRITE, MAP_JUST_THERE, -1, 0);
	if (there == (long)below) {
		pages = (char *)below;
		for (at = 0; at < PAGE; at++)
			pages[at] = '/';
		path_is(pages + PAGE - 40, -EFAULT, "without an end before the addresses end");
		pages[PAGE - 1] = 0;
		path_is(pages + PAGE - 40, 0, "that ends with the addresses");
		must(call(MUNMAP, there, PAGE, 0, 0, 0, 0), "munmap");
	} else if (there != -EEXIST) {
		must(there, "the last page of the addresses");
	}

	own_name = own;
	ends_with(child_that(runs_with_long), ANSWER << 8, "a program with a long argument");
	ends_with(child_that(runs_without_end), ANSWER << 8, "a program with an argument without an end");
}

/* The line of the table for `count` times in nanoseconds of the monotonic clock. */
static void tell_times(const char *what, const word *times, word count)
{
	word at;

	/* tell() takes counts of the processor's counter. */
	for (at = 0; at < count; at++)
		took[at] = (times[at] * rate) >> 20;
	tell(what, count, 5000000);
}

/* The time on a processor of this process, or of its children that it waited for. */
static void used(long whose, word *own, word *kernel)
{
	static word usage[18];

	must(call(GETRUSAGE, whose, (long)usage, 0, 0, 0, 0), "getrusage");
	*own = usage[0] * SECOND + usage[1] * 1000;
	*kernel = usage[2] * SECOND + usage[3] * 1000;
}

/*
 * Where the time from a process's making to its end goes: until its maker goes on, until the first
 * instruction of the process or of the program it runs, and from its last one until its maker hears.
 * All by the monotonic clock, which every process reads alike. The processes are made by fork, by fork
 * and exec, and by vfork and exec.
 *
 * How long the maker itself was on a processor until it goes on is a line of its own: the rest of that time
 * it waited, for the host or for a turn on a processor, and not for its own work.
 */
#define MOST_STEPS 32
static void time_steps(char *own, char **environment, word rounds)
{
	static const char *const lines[3][5] = {
		{ "fork, until the maker goes on", "... until the child's first instruction",
		  "... its last, until the maker hears of its end", "... all of it",
		  "... on a processor, until its maker goes on" },
		{ "fork and exec, until the maker goes on", "... until the program's first instruction",
		  "... its last, until the maker hears of its end", "... all of it",
		  "... on a processor, until its maker goes on" },
		{ "vfork and exec, until the maker goes on",
		  "... until the program's first instruction",
		  "... its last, until the maker hears of its end", "... all of it",
		  "... on a processor, until its maker goes on" },
	};
	static word times[5][MOST_STEPS];
	char place[2] = { 0, 0 };
	char *arguments[] = { own, "+", place, 0 };
	half pipe[2];
	word way, at, line_of;

	must(call(PIPE, (long)pipe, 0, 0, 0, 0, 0), "pipe2");
	/* As one sign, from '0' on, whatever number it is. */
	if (pipe[1] > '~' - '0')
		must(-1, "the pipe's number is too large to be handed on");
	place[0] = (char)('0' + pipe[1]);
	for (way = 0; way < 3; way++) {
		word before[4], after[4], processor;

		used(0, &before[0], &before[1]);
		used(-1, &before[2], &before[3]);
		for (at = 0; at < rounds; at++) {
			word ran = ran_now(), from = clock_now(), goes_on, began, heard;
			half status = 0;
			long child;

			if (way == 2) {
				child = must(start_program((word)(stack + sizeof(stack)), own, arguments,
							   environment), "vfork");
			} else {
				child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
				if (!child && way) {
					call(EXECVE, (long)own, (long)arguments, (long)environment,
					     0, 0, 0);
					leave(1);
				}
				if (!child) {
					word now = clock_now();

					call(WRITE, pipe[1], (long)&now, sizeof(now), 0, 0, 0);
					leave(ANSWER);
				}
			}
			goes_on = clock_now();
			times[4][at] = ran_now() - ran;
			must(call(WAIT4, child, (long)&status, 0, 0, 0, 0), "wait4");
			heard = clock_now();
			if (status != ANSWER << 8)
				must(-1, "a process did not end as it should");
			must(call(READ, pipe[0], (long)&began, sizeof(began), 0, 0, 0), "read");
			times[0][at] = goes_on - from;
			times[1][at] = began - from;
			times[2][at] = heard - began;
			times[3][at] = heard - from;
		}
		used(0, &after[0], &after[1]);
		used(-1, &after[2], &after[3]);
		for (line_of = 0; line_of < 5; line_of++)
			tell_times(lines[way][line_of], times[line_of], rounds);
		put("cost: ... on a processor (ns), the maker's code and kernel, the child's:");
		for (processor = 0; processor < 4; processor++)
			put_number((after[processor] - before[processor]) / rounds, 11);
		say();
	}
	call(CLOSE, pipe[0], 0, 0, 0, 0, 0);
	call(CLOSE, pipe[1], 0, 0, 0, 0, 0);
}

static word faults(void);

/* Touches each of `count` pages of one's own, which hold `count` pages of data, and says what it cost. */
static void time_touches(const char *what, char *pages, word count, int write)
{
	word at, from, asked = faults();

	count_calls();
	for (at = 0; at < count; at++) {
		volatile word *there = (volatile word *)(pages + at * PAGE);

		from = counter();
		if (write)
			*there = at + 1;
		else if (*there != at + 1)
			must(-1, "a page after a fork holds something else");
		took[at] = counter() - from;
	}
	asked = faults() - asked;
	tell(what, count, 20000);
	put("cost: ... pages asked for in the ");
	put_number(count, 0);
	put(" touches:");
	put_number(asked, 6);
	say();
	say_calls(count);
}

/*
 * What a fork costs afterwards. The maker reads its pages, and writes to them while its child has them
 * too, so that each is copied. The child reads and writes them then. After a child that ended at once
 * they are the maker's alone again: it writes to them with nothing to copy, and that is what every
 * program does that starts others.
 */
static void time_after_fork(word count)
{
	char *pages = map(count, READ_WRITE);
	half pipe[2], status = 0;
	char byte = 0;
	long child;
	word at;

	/* What a program maps to share with its children, as Python does unless told otherwise. */
	char *both = (char *)must(call(MMAP, 0, (long)(count * PAGE), READ_WRITE, MAP_BOTH, -1, 0), "mmap");

	time_touches("the first touch of a page to share", both, count, 1);
	must(call(MUNMAP, (long)both, (long)(count * PAGE), 0, 0, 0, 0), "munmap");
	for (at = 0; at < count; at++)
		*(volatile word *)(pages + at * PAGE) = at + 1;
	child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
	if (!child)
		leave(ANSWER);
	must(call(WAIT4, child, (long)&status, 0, 0, 0, 0), "wait4");
	time_touches("a page written once a forked child has ended", pages, count, 1);

	must(call(PIPE, (long)pipe, 0, 0, 0, 0, 0), "pipe2");
	child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
	if (!child) {
		must(call(READ, pipe[0], (long)&byte, 1, 0, 0, 0), "a byte of the maker's");
		time_touches("... read by the child", pages, count, 0);
		time_touches("... written by the child", pages, count, 1);
		leave(far_too_long ? 2 : ANSWER);
	}
	time_touches("a page read while a forked child has it", pages, count, 0);
	time_touches("... written, and copied for that", pages, count, 1);
	must(call(WRITE, pipe[1], (long)&byte, 1, 0, 0, 0), "a byte for the child");
	must(call(WAIT4, child, (long)&status, 0, 0, 0, 0), "wait4");
	ends_with(status, ANSWER << 8, "a child that touches its maker's pages");
	call(CLOSE, pipe[0], 0, 0, 0, 0, 0);
	call(CLOSE, pipe[1], 0, 0, 0, 0, 0);
	must(call(MUNMAP, (long)pages, (long)(count * PAGE), 0, 0, 0, 0), "munmap");
}

/*
 * The write end of a pipe that only a message still holds, which goes with the socket it waits at. The
 * kernel puts the close off to the end of the call, and has done it before the program goes on: a read
 * that does not wait then finds the pipe's end.
 */
static void time_close_put_off(word rounds)
{
	struct { word length; half level, type; int file; } right = { 20, 1, 1, 0 };
	char byte = 1;
	struct { char *at; word length; } bytes = { &byte, 1 };
	struct {
		void *name; word name_length;
		void *bytes; word bytes_count;
		void *control; word control_length;
		word flags;
	} message = { 0, 0, &bytes, 1, &right, sizeof(right), 0 };
	word at, from;

	for (at = 0; at < rounds; at++) {
		int pair[2], pipe[2];

		must(call(PIPE, (long)pipe, DO_NOT_WAIT, 0, 0, 0, 0), "pipe2");
		must(call(SOCKETPAIR, 1, 2, 0, (long)pair, 0, 0), "socketpair");
		right.file = pipe[1];
		must(call(SENDMSG, pair[0], (long)&message, 0, 0, 0, 0), "a file sent");
		call(CLOSE, pipe[1], 0, 0, 0, 0, 0);
		from = counter();
		call(CLOSE, pair[1], 0, 0, 0, 0, 0);
		took[at] = counter() - from;
		if (must(call(READ, pipe[0], (long)&byte, 1, 0, 0, 0), "a pipe closed with a socket"))
			must(-1, "a pipe that nobody writes to gave a byte");
		call(CLOSE, pair[0], 0, 0, 0, 0, 0);
		call(CLOSE, pipe[0], 0, 0, 0, 0, 0);
	}
	tell("a socket closed, and a file sent to it", rounds, 50000);
}

/* Much at once, which the kernel brings to a program or takes from it page by page. */
#define MUCH 256UL
#define PIPED 16UL
static void time_copies(char *own, word rounds)
{
	long zero = device("/dev/zero", 0, 0x105);
	char *pages = map(MUCH, READ_WRITE);
	half pipe[2];
	word at, from, page;
	long file;

	for (page = 0; page < MUCH; page++)
		*(volatile char *)(pages + page * PAGE) = 1;
	count_calls();
	for (at = 0; at < rounds; at++) {
		from = counter();
		if (must(call(READ, zero, (long)pages, MUCH * PAGE, 0, 0, 0), "read") != MUCH * PAGE)
			must(-1, "a read gave less than was asked for");
		took[at] = counter() - from;
	}
	tell("1 MiB read (/dev/zero), to pages that are there", rounds, 200000);
	say_calls(rounds);
	/* As a file that the kernel has in its cache: its pages are the kernel's. */
	file = must(call(MEMFD, (long)"cost", 0, 0, 0, 0, 0), "memfd_create");
	*(volatile word *)(pages + (MUCH - 1) * PAGE) = ANSWER;
	if (must(call(WRITE, file, (long)pages, MUCH * PAGE, 0, 0, 0), "write") != MUCH * PAGE)
		must(-1, "a file took less than was written");
	count_calls();
	for (at = 0; at < rounds; at++) {
		*(volatile word *)(pages + (MUCH - 1) * PAGE) = 0;
		from = counter();
		if (must(call(PREAD, file, (long)pages, MUCH * PAGE, 0, 0, 0), "pread") != MUCH * PAGE)
			must(-1, "a read gave less than was asked for");
		took[at] = counter() - from;
		if (*(volatile word *)(pages + (MUCH - 1) * PAGE) != ANSWER)
			must(-1, "a file gave other bytes than it took");
	}
	tell("1 MiB read (a file that is cached)", rounds, 200000);
	say_calls(rounds);
	call(CLOSE, file, 0, 0, 0, 0, 0);
	must(call(PIPE, (long)pipe, 0, 0, 0, 0, 0), "pipe2");
	count_calls();
	for (at = 0; at < rounds; at++) {
		*(volatile word *)pages = at;
		*(volatile word *)(pages + (PIPED - 1) * PAGE) = at + 1;
		from = counter();
		if (must(call(WRITE, pipe[1], (long)pages, PIPED * PAGE, 0, 0, 0), "write") !=
		    PIPED * PAGE)
			must(-1, "a pipe took less than it has room for");
		if (must(call(READ, pipe[0], (long)(pages + PIPED * PAGE), PIPED * PAGE, 0, 0, 0),
			 "read") != PIPED * PAGE)
			must(-1, "a pipe gave less than it had");
		took[at] = counter() - from;
		if (*(volatile word *)(pages + PIPED * PAGE) != at ||
		    *(volatile word *)(pages + (2 * PIPED - 1) * PAGE) != at + 1)
			must(-1, "a pipe gave other bytes than it took");
	}
	tell("64 KiB into a pipe and out of it", rounds, 100000);
	say_calls(rounds);
	call(CLOSE, pipe[0], 0, 0, 0, 0, 0);
	call(CLOSE, pipe[1], 0, 0, 0, 0, 0);
	must(call(MUNMAP, (long)pages, (long)(MUCH * PAGE), 0, 0, 0, 0), "munmap");
	count_calls();
	for (at = 0; at < rounds; at++) {
		from = counter();
		pages = map(MUCH, READ_WRITE);
		if (must(call(READ, zero, (long)pages, MUCH * PAGE, 0, 0, 0), "read") != MUCH * PAGE)
			must(-1, "a read gave less than was asked for");
		took[at] = counter() - from;
		must(call(MUNMAP, (long)pages, (long)(MUCH * PAGE), 0, 0, 0, 0), "munmap");
	}
	tell("1 MiB read (/dev/zero), to pages not there yet", rounds, 200000);
	say_calls(rounds);
	call(CLOSE, zero, 0, 0, 0, 0, 0);
	for (at = 0; at < rounds; at++) {
		long file = must(call(OPENAT, AT_CWD, (long)own, 0, 0, 0, 0), own);

		from = counter();
		call(CLOSE, file, 0, 0, 0, 0, 0);
		took[at] = counter() - from;
	}
	tell("a file closed", rounds, 20000);
	time_close_put_off(rounds);
}

/* One pass over the first `count` pages of `file`, a page at a time, each call timed. */
static void time_pass(const char *what, long number, long file, char *page, word count)
{
	word at, from;

	count_calls();
	for (at = 0; at < count; at++) {
		if (number == PWRITE)
			*(volatile word *)page = at + 1;
		from = counter();
		if (must(call(number, file, (long)page, PAGE, (long)(at * PAGE), 0, 0), what) != PAGE)
			must(-1, "a file took or gave less than a page");
		took[at] = counter() - from;
		if (number == PREAD && *(volatile word *)page != at + 1)
			must(-1, "a page of a file came with other bytes");
	}
	tell(what, count, 20000);
	say_calls(count);
}

/*
 * A file written and read 4 KiB at a time, as most programs do: to pages it does not have yet, to those it
 * has, and out of them. One in memory costs the call, the copy and the page. What a file of a folder costs
 * more is its file system's.
 */
static void time_file(const char *folder, word count)
{
	static const char *const what[2][3] = {
		{ "4 KiB written to a file in memory, a new page", "... to a page that it has",
		  "... read from it" },
		{ "4 KiB written to a file of the folder, a new page", "... to a page that it has",
		  "... read from it" },
	};
	char *page = map(1, READ_WRITE);
	long file;

	*(volatile char *)page = 1;
	/* A file without a name (O_TMPFILE), so that nothing is left of it. */
	file = folder ? must(call(OPENAT, AT_CWD, (long)folder, UNNAMED, 0600, 0, 0), folder) :
			must(call(MEMFD, (long)"cost", 0, 0, 0, 0, 0), "memfd_create");
	time_pass(what[!!folder][0], PWRITE, file, page, count);
	time_pass(what[!!folder][1], PWRITE, file, page, count);
	time_pass(what[!!folder][2], PREAD, file, page, count);
	call(CLOSE, file, 0, 0, 0, 0, 0);
	must(call(MUNMAP, (long)page, PAGE, 0, 0, 0, 0), "munmap");
}

/*
 * A process made by fork has what its maker had when it was made, whatever the maker writes next,
 * and the maker goes on with its own. The pages are in many maps that lie together, some of which
 * nobody may write, so the maker's are taken from it as a range that its maps are only parts of.
 */
#define SHARED 64
static void check_shared(void)
{
	char *pages = map(SHARED + 1, READ_WRITE);
	half ends[2], status = 0;
	word at;
	long child;
	char byte = 0;

	for (at = 0; at < SHARED; at++)
		*(volatile word *)(pages + at * PAGE) = at + 1;
	for (at = 3; at < SHARED; at += 8)
		must(call(MPROTECT, (long)(pages + at * PAGE), PAGE, READ_ONLY, 0, 0, 0), "mprotect");
	must(call(PIPE, (long)ends, 0, 0, 0, 0, 0), "pipe2");
	child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
	if (!child) {
		must(call(READ, ends[0], (long)&byte, 1, 0, 0, 0), "a byte of the maker's");
		for (at = 0; at < SHARED; at++)
			if (*(volatile word *)(pages + at * PAGE) != at + 1)
				leave(1);
		leave(ANSWER);
	}
	for (at = 0; at < SHARED; at++)
		if (at % 8 != 3)
			*(volatile word *)(pages + at * PAGE) = at + 1000;
	/* One it had not touched before either. */
	*(volatile word *)(pages + SHARED * PAGE) = 1;
	must(call(WRITE, ends[1], (long)&byte, 1, 0, 0, 0), "a byte for the child");
	must(call(WAIT4, child, (long)&status, 0, 0, 0, 0), "wait4");
	if (status != ANSWER << 8)
		must(-1, "a process made by fork saw what its maker wrote after");
	for (at = 0; at < SHARED; at++)
		if (*(volatile word *)(pages + at * PAGE) != (at % 8 != 3 ? at + 1000 : at + 1))
			must(-1, "a process that forked lost what it wrote after");
	must(call(MUNMAP, (long)pages, (SHARED + 1) * PAGE, 0, 0, 0, 0), "munmap");
}

/* How many pages the program asked the kernel for so far, by touching them. */
static word faults(void)
{
	static word usage[18];

	must(call(GETRUSAGE, 0, (long)usage, 0, 0, 0, 0), "getrusage");
	/* Those that waited for a disk, and those that did not. */
	return usage[8] + usage[9];
}

/*
 * A page that a process touches for the first time brings those around it that the kernel has for
 * the process already, and that it has not used: here the ones a child has from its maker. So it
 * reads them without asking for any. They are in the 64 KiB that the page is in.
 */
#define AROUND 16
static void check_neighbours(void)
{
	word pages = (word)map(3 * AROUND, READ_WRITE);
	half status = 0;
	word at, turn_of;
	long child;

	pages = (pages + AROUND * PAGE - 1) & ~(AROUND * PAGE - 1);
	/* Two such places, and in each a page that its maker never touched, not at an end. */
	for (at = 0; at < 2 * AROUND; at++)
		if (at % AROUND != 5)
			*(volatile word *)(pages + at * PAGE) = at + 1;
	child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
	if (!child) {
		word asked = 0, wrong = 0;

		/* The first place has the child's own code and stack there. The second is judged. */
		for (turn_of = 0; turn_of < 2; turn_of++) {
			word place = pages + turn_of * AROUND * PAGE;

			asked = faults();
			*(volatile word *)(place + 5 * PAGE) = 1;
			for (at = 0; at < AROUND; at++)
				if (at != 5)
					wrong += *(volatile word *)(place + at * PAGE) !=
						 turn_of * AROUND + at + 1;
			asked = faults() - asked;
		}
		/* The status says how many it asked for. */
		leave(wrong ? 99 : asked);
	}
	must(call(WAIT4, child, (long)&status, 0, 0, 0, 0), "wait4");
	if (status != 1 << 8) {
		put("cost: a page touched among 15 that the kernel had: status ");
		put_number(status, 0);
		put(", 256 for one fault");
		say();
		must(-1, "a page did not bring the ones around it");
	}
}

/*
 * Once a child of a fork has ended, the pages it had with its maker are the maker's alone again. The
 * maker writes to one, and may write to those around it. What a next child has stays as it was.
 */
#define ALONE 128
static void check_alone(void)
{
	char *pages = map(ALONE, READ_WRITE);
	half pipe[2], status = 0;
	word at, asked;
	char byte = 0;
	long child;

	for (at = 0; at < ALONE; at++)
		*(volatile word *)(pages + at * PAGE) = at + 1;
	child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
	if (!child)
		leave(ANSWER);
	must(call(WAIT4, child, (long)&status, 0, 0, 0, 0), "wait4");
	asked = faults();
	for (at = 0; at < ALONE; at++)
		*(volatile word *)(pages + at * PAGE) = at + 1000;
	asked = faults() - asked;
	/* Another processor may still hold the last of the new ones, up to 31. */
	if (asked > ALONE / 2) {
		put("cost: pages asked for:");
		put_number(asked, 6);
		say();
		must(-1, "a page that is a process's alone again did not bring those around it");
	}

	must(call(PIPE, (long)pipe, 0, 0, 0, 0, 0), "pipe2");
	child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
	if (!child) {
		must(call(READ, pipe[0], (long)&byte, 1, 0, 0, 0), "a byte of the maker's");
		for (at = 0; at < ALONE; at++)
			if (*(volatile word *)(pages + at * PAGE) != at + 1000)
				leave(1);
		leave(ANSWER);
	}
	/* While both have them, one that is written brings none. */
	for (at = 0; at < ALONE; at += 3)
		*(volatile word *)(pages + at * PAGE) = 1;
	must(call(WRITE, pipe[1], (long)&byte, 1, 0, 0, 0), "a byte for the child");
	must(call(WAIT4, child, (long)&status, 0, 0, 0, 0), "wait4");
	ends_with(status, ANSWER << 8, "a child whose maker wrote to pages of both");
	for (at = 0; at < ALONE; at++)
		if (*(volatile word *)(pages + at * PAGE) != (at % 3 ? at + 1000 : 1))
			must(-1, "a page that was a process's alone again lost what it held");
	call(CLOSE, pipe[0], 0, 0, 0, 0, 0);
	call(CLOSE, pipe[1], 0, 0, 0, 0, 0);
	must(call(MUNMAP, (long)pages, ALONE * PAGE, 0, 0, 0, 0), "munmap");
}

/*
 * A message of some pages, which the kernel copies in one go, is the same at the other end, whether
 * its pages were there or not, and one that a child has too keeps for the child what it held. With a
 * page gone in the middle the call fails, and the bytes before that page are there.
 */
#define MESSAGE 14000
static void check_copies(void)
{
	char *from = map(5, READ_WRITE), *to = map(5, READ_WRITE);
	half pair[2], pipe[2], status = 0;
	word at, turn_of;
	char byte = 0;
	long child;

	/* AF_UNIX, SOCK_DGRAM */
	must(call(SOCKETPAIR, 1, 2, 0, (long)pair, 0, 0), "socketpair");
	from += 100;
	to += 300;
	for (turn_of = 0; turn_of < 3; turn_of++) {
		for (at = 0; at < MESSAGE; at++)
			from[at] = (char)(at / 7 + turn_of);
		if (must(call(WRITE, pair[0], (long)from, MESSAGE, 0, 0, 0), "a message") != MESSAGE ||
		    must(call(READ, pair[1], (long)to, MESSAGE, 0, 0, 0), "a message") != MESSAGE)
			must(-1, "a message was cut short");
		for (at = 0; at < MESSAGE; at++)
			if (to[at] != (char)(at / 7 + turn_of))
				must(-1, "a message of some pages came with other bytes");
	}

	must(call(PIPE, (long)pipe, 0, 0, 0, 0, 0), "pipe2");
	child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
	if (!child) {
		must(call(READ, pipe[0], (long)&byte, 1, 0, 0, 0), "a byte of the maker's");
		for (at = 0; at < MESSAGE; at++)
			if (to[at] != (char)(at / 7 + 2))
				leave(1);
		leave(ANSWER);
	}
	for (at = 0; at < MESSAGE; at++)
		from[at] = (char)(at / 5);
	must(call(WRITE, pair[0], (long)from, MESSAGE, 0, 0, 0), "a message");
	must(call(READ, pair[1], (long)to, MESSAGE, 0, 0, 0), "a message");
	must(call(WRITE, pipe[1], (long)&byte, 1, 0, 0, 0), "a byte for the child");
	must(call(WAIT4, child, (long)&status, 0, 0, 0, 0), "wait4");
	ends_with(status, ANSWER << 8, "a child whose maker was sent a message into pages of both");
	for (at = 0; at < MESSAGE; at++)
		if (to[at] != (char)(at / 5))
			must(-1, "a message into pages that a child had came with other bytes");

	must(call(WRITE, pair[0], (long)from, MESSAGE, 0, 0, 0), "a message");
	for (at = 0; at < 2 * PAGE - 300; at++)
		to[at] = 0;
	must(call(MUNMAP, (long)(to - 300 + 2 * PAGE), PAGE, 0, 0, 0, 0), "munmap");
	if (call(READ, pair[1], (long)to, MESSAGE, 0, 0, 0) != -EFAULT)
		must(-1, "a message went into a page that is not there");
	for (at = 0; at < 2 * PAGE - 300; at++)
		if (to[at] != (char)(at / 5))
			must(-1, "the bytes before a page that is not there did not come");
	must(call(MUNMAP, (long)(from - 100 + 2 * PAGE), PAGE, 0, 0, 0, 0), "munmap");
	if (call(WRITE, pair[0], (long)from, MESSAGE, 0, 0, 0) != -EFAULT)
		must(-1, "a message was sent out of a page that is not there");
	for (at = 0; at < 2; at++) {
		call(CLOSE, pair[at], 0, 0, 0, 0, 0);
		call(CLOSE, pipe[at], 0, 0, 0, 0, 0);
	}
	must(call(MUNMAP, (long)(from - 100), 5 * PAGE, 0, 0, 0, 0), "munmap");
	must(call(MUNMAP, (long)(to - 300), 5 * PAGE, 0, 0, 0, 0), "munmap");
}

/* What byte `at` of the file is that check_runs() reads. */
static char of_run(word at)
{
	return (char)(at / 5 + at / PAGE);
}

/*
 * A read of many pages finds some of them there, others not, and others that a child has too. What it
 * brings is the file's, the bytes around it stay, the child keeps what it had, and the pages after a gone
 * one are not touched.
 */
#define RUN_AT 1000UL
#define RUN_LONG (36 * PAGE + 77)

static long runs_file;

static void check_run(const char *pages, word length, const char *what)
{
	word at;

	for (at = 0; at < length; at++)
		if (pages[RUN_AT + at] != of_run(at)) {
			put("cost: a read of many pages, ");
			put(what);
			put(", brought another byte at ");
			put_number(at, 0);
			say();
			must(-1, "a read of many pages came with other bytes");
		}
}

/* As check_runs(), while another thread reads the pages as they come. */
static void reads_beside_a_thread(void)
{
	char *pages = map(RUN_PAGES, READ_WRITE);
	word round;

	meanwhile = pages;
	turn = 4;
	must(start_thread((word)(stack + sizeof(stack))), "a thread");
	for (round = 0; round < 50; round++) {
		/* MADV_DONTNEED: they are not there again. */
		must(call(MADVISE, (long)pages, RUN_PAGES * PAGE, 4, 0, 0, 0), "madvise");
		if (must(call(PREAD, runs_file, (long)(pages + RUN_AT), RUN_LONG, 0, 0, 0), "pread") !=
		    RUN_LONG)
			must(-1, "a read of many pages was cut short");
		check_run(pages, RUN_LONG, "that another thread reads");
	}
	leave(ANSWER);
}

static void check_runs(void)
{
	char *pages = map(RUN_PAGES, READ_WRITE), byte = 0;
	half pipe[2], status = 0;
	word at;
	long file, child;

	for (at = 0; at < RUN_LONG; at++)
		pages[at] = of_run(at);
	file = must(call(MEMFD, (long)"runs", 0, 0, 0, 0, 0), "memfd_create");
	runs_file = file;
	if (must(call(WRITE, file, (long)pages, RUN_LONG, 0, 0, 0), "write") != RUN_LONG)
		must(-1, "a file took less than was written");
	must(call(MUNMAP, (long)pages, RUN_PAGES * PAGE, 0, 0, 0, 0), "munmap");

	pages = map(RUN_PAGES, READ_WRITE);
	for (at = 0; at < RUN_PAGES; at += 3)
		*(volatile word *)(pages + at * PAGE) = 7;
	if (must(call(PREAD, file, (long)(pages + RUN_AT), RUN_LONG, 0, 0, 0), "pread") != RUN_LONG)
		must(-1, "a read of many pages was cut short");
	check_run(pages, RUN_LONG, "with some there");
	if (*(volatile word *)pages != 7 || pages[RUN_AT - 1] || pages[RUN_AT + RUN_LONG])
		must(-1, "a read of many pages changed what is beside it");

	must(call(PIPE, (long)pipe, 0, 0, 0, 0, 0), "pipe2");
	child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
	if (!child) {
		must(call(READ, pipe[0], (long)&byte, 1, 0, 0, 0), "a byte of the maker's");
		check_run(pages, RUN_LONG, "that a child has");
		leave(ANSWER);
	}
	if (must(call(PREAD, file, (long)(pages + RUN_AT + 8), RUN_LONG - 8, 0, 0, 0), "pread") !=
	    RUN_LONG - 8)
		must(-1, "a read of many pages was cut short");
	must(call(WRITE, pipe[1], (long)&byte, 1, 0, 0, 0), "a byte for the child");
	must(call(WAIT4, child, (long)&status, 0, 0, 0, 0), "wait4");
	ends_with(status, ANSWER << 8, "a child whose maker read into pages of both");
	check_run(pages + 8, RUN_LONG - 8, "that a child had");

	must(call(MUNMAP, (long)pages, RUN_PAGES * PAGE, 0, 0, 0, 0), "munmap");
	pages = map(RUN_PAGES, READ_WRITE);
	must(call(MUNMAP, (long)(pages + 9 * PAGE), PAGE, 0, 0, 0, 0), "munmap");
	if (must(call(PREAD, file, (long)(pages + RUN_AT), RUN_LONG, 0, 0, 0), "pread") !=
	    (long)(9 * PAGE - RUN_AT))
		must(-1, "a read of many pages went on past one that is gone");
	check_run(pages, 9 * PAGE - RUN_AT, "with one gone");
	for (at = 10 * PAGE; at < RUN_PAGES * PAGE; at += PAGE)
		if (pages[at])
			must(-1, "a read wrote past a page that is gone");
	must(call(MUNMAP, (long)pages, RUN_PAGES * PAGE, 0, 0, 0, 0), "munmap");

	ends_with(child_that(reads_beside_a_thread), ANSWER << 8, "reads of many pages beside a thread");
	for (at = 0; at < 2; at++)
		call(CLOSE, pipe[at], 0, 0, 0, 0, 0);
	call(CLOSE, file, 0, 0, 0, 0, 0);
}

static void does_nothing(void)
{
	leave(ANSWER);
}

/*
 * nfr4_a_page_handed_out_as_zeros_is_zeros
 *
 * The same pages go around between programs that write them, the kernel that fills them with a file's
 * bytes, and copies that a fork makes, and whoever has one as new memory finds zeros in all of it.
 */
#define COPIED 64UL
static char *around;

static void writes_its_copies(void)
{
	word page;

	for (page = 0; page < COPIED; page++) {
		if (around[page * PAGE] != 1)
			leave(1);
		around[page * PAGE + 8] = 3;
	}
	leave(ANSWER);
}

static void check_zeros(void)
{
	word turn_of, at;
	char *pages;
	long file;

	for (turn_of = 0; turn_of < 16; turn_of++) {
		around = pages = map(COPIED, READ_WRITE);
		for (at = 0; at < COPIED * PAGE / sizeof(word); at++) {
			if (((word *)pages)[at])
				must(-1, "new memory holds what somebody wrote");
		}
		for (at = 0; at < COPIED; at++)
			pages[at * PAGE] = 1;
		file = must(call(MEMFD, (long)"around", 0, 0, 0, 0, 0), "memfd_create");
		if (must(call(WRITE, file, (long)pages, COPIED * PAGE, 0, 0, 0), "write") != COPIED * PAGE)
			must(-1, "a file took less than was written");
		ends_with(child_that(writes_its_copies), ANSWER << 8, "a program that writes copies");
		for (at = 0; at < COPIED; at++)
			if (pages[at * PAGE] != 1 || pages[at * PAGE + 8])
				must(-1, "a page has what another program wrote to its copy");
		must(call(MUNMAP, (long)pages, COPIED * PAGE, 0, 0, 0, 0), "munmap");
		call(CLOSE, file, 0, 0, 0, 0, 0);
	}
}

/*
 * nfr4_a_change_of_a_few_pages_is_told_whatever_the_host_knows
 *
 * What the host was told of a page before does not keep a later change from it: a page may be written
 * or not as the program asked last, whether the pages around it changed or not, and one that was moved
 * is where it was moved to and nowhere else.
 */
#define KNOWN 48UL
#define SIGSEGV 11
#define MOVED_THERE 3		/* MREMAP_MAYMOVE | MREMAP_FIXED */
/* The page that is written, or read, in vain. */
static word forbidden;

static void protect(char *pages, word count, long how)
{
	must(call(MPROTECT, (long)pages, count * PAGE, how, 0, 0, 0), "mprotect");
}

static char *known_pages(void)
{
	char *pages = map(KNOWN, READ_WRITE);
	word at, turn_of;

	for (turn_of = 0; turn_of < 3; turn_of++) {
		for (at = 0; at < KNOWN; at++)
			*(volatile word *)(pages + at * PAGE) = at + turn_of;
		protect(pages, KNOWN, READ_ONLY);
		for (at = 0; at < KNOWN; at++)
			if (*(volatile word *)(pages + at * PAGE) != at + turn_of)
				leave(2);
		protect(pages, KNOWN, READ_WRITE);
		/* A child is made and ends, and the pages are the program's alone again. */
		if (child_that(does_nothing) != ANSWER << 8)
			leave(3);
	}
	for (at = 0; at < KNOWN; at++)
		*(volatile word *)(pages + at * PAGE) = at;
	return pages;
}

static void writes_one_of_many(void)
{
	char *pages = known_pages();
	word at;

	protect(pages + forbidden * PAGE, 1, READ_ONLY);
	for (at = 0; at < KNOWN; at++)
		if (at != forbidden)
			*(volatile word *)(pages + at * PAGE) = at + 1;
	*(volatile word *)(pages + forbidden * PAGE) = 1;
	leave(1);
}

static void reads_where_it_was(void)
{
	char *pages = known_pages(), *to = map(KNOWN, READ_WRITE);
	word at;

	*(volatile word *)(to + forbidden * PAGE) = 1;
	must(call(MREMAP, (long)pages, KNOWN * PAGE, KNOWN * PAGE, MOVED_THERE, (long)to, 0), "mremap");
	for (at = 0; at < KNOWN; at++)
		if (*(volatile word *)(to + at * PAGE) != at)
			leave(1);
	leave(*(volatile word *)(pages + forbidden * PAGE) ? 4 : 5);
}

static void check_known(void)
{
	for (forbidden = 0; forbidden < KNOWN; forbidden += 11) {
		ends_with(child_that(writes_one_of_many) & 0x7f, SIGSEGV,
			  "a write to the one page that may not be written");
		ends_with(child_that(reads_where_it_was) & 0x7f, SIGSEGV,
			  "a read where moved pages were");
	}
}

/*
 * Much of a file read at once: to where the program's pages begin, and 32 bytes after, where each of
 * the file's pages is in two of the program's.
 */
static void time_much(const char *folder, word rounds)
{
	static const char *const what[2][3] = {
		{ "1 MiB read from a file in memory", "... to 32 bytes past where a page begins",
		  "... written to it" },
		{ "1 MiB read from a file of the folder", "... to 32 bytes past where a page begins",
		  "... written to it" },
	};
	char *pages = map(MIB / PAGE + 1, READ_WRITE);
	word at, turn_of, from;
	long file;

	for (at = 0; at < MIB; at++)
		pages[at] = of_run(at);
	file = folder ? must(call(OPENAT, AT_CWD, (long)folder, UNNAMED, 0600, 0, 0), folder) :
			must(call(MEMFD, (long)"much", 0, 0, 0, 0, 0), "memfd_create");
	if (must(call(WRITE, file, (long)pages, MIB, 0, 0, 0), "write") != MIB)
		must(-1, "a file took less than was written");
	for (turn_of = 0; turn_of < 2; turn_of++) {
		char *to = pages + turn_of * 32;

		for (at = 0; at < rounds; at++) {
			from = counter();
			if (must(call(PREAD, file, (long)to, MIB, 0, 0, 0), "pread") != MIB)
				must(-1, "a read of much was cut short");
			took[at] = counter() - from;
		}
		for (at = 0; at < MIB; at++)
			if (to[at] != of_run(at))
				must(-1, "a read of much came with other bytes");
		tell(what[!!folder][turn_of], rounds, 100000);
	}
	for (at = 0; at < MIB; at++)
		pages[at] = of_run(at + 1);
	for (at = 0; at < rounds; at++) {
		from = counter();
		if (must(call(PWRITE, file, (long)pages, MIB, 0, 0, 0), "pwrite") != MIB)
			must(-1, "a write of much was cut short");
		took[at] = counter() - from;
	}
	tell(what[!!folder][2], rounds, 100000);
	for (at = 0; at < MIB; at++)
		pages[at] = 0;
	if (must(call(PREAD, file, (long)pages, MIB, 0, 0, 0), "pread") != MIB)
		must(-1, "a read of much was cut short");
	for (at = 0; at < MIB; at++)
		if (pages[at] != of_run(at + 1))
			must(-1, "a write of much left other bytes");
	call(CLOSE, file, 0, 0, 0, 0, 0);
	must(call(MUNMAP, (long)pages, MIB + PAGE, 0, 0, 0, 0), "munmap");
}

/* The process's own time on a processor. */
static word own_time(void)
{
	word at[2];

	call(CLOCK, 2, (long)at, 0, 0, 0, 0);
	return at[0] * SECOND + at[1];
}

static void handle(int signal)
{
	struct { void (*handler)(int); word flags; void (*restorer)(void); word held; } action = {
		on_signal, 0x04000000, handled, 0,
	};

	signals = 0;
	must(call(SIGACTION, signal, (long)&action, 0, sizeof(action.held), 0, 0), "rt_sigaction");
}

/* `which` rings once `first` is over, and each `next` after, in microseconds. */
static void timer(long which, word first, word next)
{
	word setting[4] = { next / 1000000, next % 1000000, first / 1000000, first % 1000000 };

	must(call(SETITIMER, which, (long)setting, 0, 0, 0, 0), "setitimer");
}

static void rest(word milliseconds)
{
	word time[2] = { milliseconds / 1000, milliseconds % 1000 * 1000000 };

	call(NANOSLEEP, (long)time, 0, 0, 0, 0, 0);
}

static half ends[2];

/* The soft limit's signal finds a loop that asks the kernel for nothing, and the hard one ends it. */
static void loops_past_its_limit(void)
{
	word limits[2] = { 1, 2 }, ran;

	handle(SIGXCPU);
	must(call(PRLIMIT, 0, RLIMIT_CPU, (long)limits, 0, 0, 0), "prlimit");
	while (!signals)
		steps(1000);
	ran = own_time();
	if (ran < SECOND * 9 / 10 || ran > SECOND * 3 / 2)
		leave(2);
	must(call(WRITE, ends[1], (long)&ran, 1, 0, 0, 0), "a byte for the maker");
	for (;;)
		steps(1000);
}

static void loops_under_a_timer(void)
{
	word from, ran;

	handle(SIGPROF);
	from = own_time();
	timer(ITIMER_PROF, 20000, 20000);
	while (signals < 3)
		steps(1000);
	ran = own_time() - from;
	leave(ran < SECOND / 25 || ran > SECOND ? 2 : ANSWER);
}

/*
 * The time of a timer begins as it is set, whatever another thread, which asks the kernel for
 * nothing, ran before. That one runs as long as the clock does, so the timer takes as long too.
 */
static void waits_beside_a_loop(void)
{
	word from, took_all;

	turn = 3;
	must(start_thread((word)(stack + sizeof(stack))), "a thread");
	rest(300);
	handle(SIGPROF);
	from = clock_now();
	timer(ITIMER_PROF, 200000, 0);
	while (!signals)
		rest(10);
	took_all = clock_now() - from;
	leave(took_all < SECOND / 8 ? 2 : ANSWER);
}

/*
 * A process that runs for a fifth of a millisecond finds that its own time went on, however short
 * that is beside the kernel's tick.
 */
static void check_short_runs(void)
{
	word round, still = 0;

	for (round = 0; round < 64; round++) {
		word had = own_time(), from = clock_now();

		while (clock_now() - from < 200000)
			call(GETPPID, 0, 0, 0, 0, 0, 0);
		still += own_time() == had;
	}
	if (still > 8) {
		put("cost: the process's own time stood still in ");
		put_number(still, 0);
		put(" of 64 runs of 200 microseconds");
		say();
		must(-1, "the time of a short run was not counted");
	}
}

static void loops_without_a_limit(void)
{
	while (own_time() < SECOND / 10)
		steps(100000);
	leave(ANSWER);
}

/* How a child that does what `does` does ended. One that hears of no limit ends after a while. */
static half child_that(void (*does)(void))
{
	half status = 0;
	long child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");

	if (!child) {
		timer(ITIMER_REAL, 30000000, 0);
		does();
		leave(1);
	}
	must(call(WAIT4, child, (long)&status, 0, 0, 0, 0), "wait4");
	return status;
}

static void ends_with(half status, half wanted, const char *what)
{
	if (status == wanted)
		return;
	put("cost: ");
	put(what);
	put(": status ");
	put_number(status, 0);
	put(" where it should be ");
	put_number(wanted, 0);
	say();
	leave(1);
}

/* How often the kernel asked the host to ring for a limit (kernel/limits.c). */
static word rings_asked(void)
{
	char text[32];
	word number = 0;
	long file, length, at;

	file = must(call(OPENAT, AT_CWD, (long)"/sys/module/limits/parameters/armed", 0, 0, 0, 0),
		    "how often the host was asked to ring");
	length = must(call(READ, file, (long)text, sizeof(text), 0, 0, 0), "read");
	for (at = 0; at < length && text[at] >= '0' && text[at] <= '9'; at++)
		number = number * 10 + (word)(text[at] - '0');
	call(CLOSE, file, 0, 0, 0, 0, 0);
	return number;
}

/*
 * A process that computes and now and then asks the kernel for something, and one that sleeps for a
 * moment over and over, on the same processor. Where the host runs a guest's code by itself, the
 * processor does nothing for the first while that computes, and the other finds it at once. One late
 * by a tick waited for the scheduler to end the first one's turn.
 */
static void woken_beside_a_loop(void)
{
	word one[2] = { 1, 0 }, wait[2] = { 0, 300000 }, at, from;
	long loop;

	must(call(SETAFFINITY, 0, sizeof(one), (long)one, 0, 0, 0), "setaffinity");
	loop = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
	if (!loop) {
		timer(ITIMER_REAL, 30000000, 0);
		for (;;) {
			from = clock_now();
			while (clock_now() - from < 200000)
				steps(1000);
			call(GETPPID, 0, 0, 0, 0, 0, 0);
		}
	}
	rest(20);
	for (at = 0; at < 200; at++) {
		from = clock_now();
		call(NANOSLEEP, (long)wait, 0, 0, 0, 0, 0);
		took[at] = clock_now() - from - wait[1];
	}
	call(KILL, loop, SIGKILL, 0, 0, 0, 0);
	must(call(WAIT4, loop, 0, 0, 0, 0, 0), "wait4");
	sort(took, 200);
	put("cost: a sleeper beside a loop on its processor woke too late by (ns, median and 90th of 100)");
	put_number(took[100], 9);
	put_number(took[180], 9);
	say();
	leave(took[100] > 1000000 ? 2 : ANSWER);
}

/*
 * Limits on the time on a processor hold for a program that makes no calls, which a host may run
 * by itself. Where only the kernel's first program runs beside this, a process without a limit is
 * seen to ask nothing of the host; among an Android's processes others may have limits.
 */
static void check_limits(int alone)
{
	char byte;

	must(call(PIPE, (long)ends, 0, 0, 0, 0, 0), "pipe2");
	ends_with(child_that(loops_past_its_limit), SIGKILL, "a loop past its limit of time");
	/* It wrote as the soft limit's signal came. Nobody else can, so this does not wait. */
	call(CLOSE, ends[1], 0, 0, 0, 0, 0);
	if (call(READ, ends[0], (long)&byte, 1, 0, 0, 0) != 1)
		must(-1, "the soft limit's signal did not come before the hard limit");
	call(CLOSE, ends[0], 0, 0, 0, 0, 0);
	ends_with(child_that(loops_under_a_timer), ANSWER << 8, "a loop under a timer of its time");
	ends_with(child_that(waits_beside_a_loop), ANSWER << 8, "a timer of time beside a loop");
	if (alone) {
		word before;

		call(MKDIRAT, AT_CWD, (long)"/sys", 0700, 0, 0, 0);
		must(call(MOUNT, (long)"sysfs", (long)"/sys", (long)"sysfs", 0, 0, 0), "sysfs");
		before = rings_asked();
		ends_with(child_that(loops_without_a_limit), ANSWER << 8, "a loop without a limit");
		if (rings_asked() != before)
			must(-1, "the host was asked to ring for a process without a limit");
		/* Only a host that runs a guest's code by itself is ever asked. */
		if (before)
			ends_with(child_that(woken_beside_a_loop), ANSWER << 8,
				  "a sleeper beside a loop on its processor");
		must(call(UMOUNT, (long)"/sys", 0, 0, 0, 0, 0), "umount");
	}
}

/* Reads up to `room` bytes of the file `path`. How many, or NONE when it cannot be opened. */
static word read_file(const char *path, char *text, word room)
{
	long file = call(OPENAT, AT_CWD, (long)path, 0, 0, 0, 0), more;
	word length = 0;

	if (file < 0)
		return NONE;
	while (length < room &&
	       (more = must(call(READ, file, (long)text + (long)length, (long)(room - length), 0, 0, 0),
			    path)))
		length += (word)more;
	call(CLOSE, file, 0, 0, 0, 0, 0);
	return length;
}

static void write_file(const char *path, const char *text)
{
	long file = must(call(OPENAT, AT_CWD, (long)path, 1, 0, 0, 0), path);
	word length = 0;

	while (text[length])
		length++;
	must(call(WRITE, file, (long)text, (long)length, 0, 0, 0), path);
	call(CLOSE, file, 0, 0, 0, 0, 0);
}

static char text[16384];
static word text_length;

static int has_file(const char *path)
{
	text_length = read_file(path, text, sizeof(text));
	return text_length != NONE;
}

/* Where in the text of the last file `what` is over, or 0 when it is not in it after `from`. */
static word after(word from, const char *what)
{
	word at, same;

	for (at = from; at < text_length; at++) {
		for (same = 0; what[same] && at + same < text_length; same++)
			if (text[at + same] != what[same])
				break;
		if (!what[same])
			return at + same;
	}
	return 0;
}

/* The number that begins at or after `*at` there, which is after it then. */
static word number(word *at)
{
	word number = 0;

	while (*at < text_length && (text[*at] < '0' || text[*at] > '9'))
		++*at;
	for (; *at < text_length && text[*at] >= '0' && text[*at] <= '9'; ++*at)
		number = number * 10 + (word)(text[*at] - '0');
	return number;
}

/* The path of a file of the other thread's in /proc. */
static long other_thread;
static const char *of_thread(const char *name)
{
	static char path[64];
	const char *parts[] = { "/proc/self/task/", 0, "/", name };
	char digits[20];
	word length = 0, part, count = 0;
	long left = other_thread;

	for (part = 0; part < 4; part++) {
		const char *from = parts[part];

		if (from) {
			while (*from)
				path[length++] = *from++;
			continue;
		}
		do {
			digits[count++] = (char)('0' + left % 10);
			left /= 10;
		} while (left);
		while (count)
			path[length++] = digits[--count];
	}
	path[length] = 0;
	return path;
}

/* The time in a file `stat` of a thread or a process: the 14th and the 15th field. */
static word time_in_stat(const char *path)
{
	word at, field;

	if (!has_file(path))
		return NONE;
	/* The state follows the name, which is this program's, and then the numbers. */
	at = after(0, ") ");
	for (field = 4; field < 14; field++)
		number(&at);
	field = number(&at);
	return (field + number(&at)) * TICK;
}

static word read_getrusage(void)
{
	static word usage[18];

	must(call(GETRUSAGE, 0, (long)usage, 0, 0, 0, 0), "getrusage");
	return (usage[0] + usage[2]) * SECOND + (usage[1] + usage[3]) * 1000;
}

static word read_times(void)
{
	word times[4];

	must(call(TIMES, (long)times, 0, 0, 0, 0, 0), "times");
	return (times[0] + times[1]) * TICK;
}

static word read_clock_of_thread(void)
{
	word at[2];

	/* As the C library names the clock of a thread. */
	must(call(CLOCK, (int)(~(half)other_thread << 3 | 6), (long)at, 0, 0, 0, 0),
	     "the other thread's clock");
	return at[0] * SECOND + at[1];
}

static word read_stat_of_process(void)
{
	return time_in_stat("/proc/self/stat");
}

static word read_stat_of_thread(void)
{
	return time_in_stat(of_thread("stat"));
}

static word read_schedstat(void)
{
	word at = 0;

	return has_file(of_thread("schedstat")) ? number(&at) : NONE;
}

static word read_sched(void)
{
	word at, whole;

	if (!has_file(of_thread("sched")))
		return NONE;
	at = after(0, "se.sum_exec_runtime");
	/* Milliseconds, with six digits after the point. */
	whole = number(&at);
	return whole * 1000000 + number(&at);
}

/* The time that /proc/stat says all processors worked for programs, and what they were idle. */
static word processors, idle_time;
static word read_processors(void)
{
	word at = 0, busy, line;

	if (!has_file("/proc/stat"))
		return NONE;
	busy = number(&at);
	busy += number(&at);
	busy += number(&at);
	idle_time = number(&at);
	idle_time = (idle_time + number(&at)) * TICK;
	processors = 0;
	for (line = at; (line = after(line, "\ncpu")); )
		processors++;
	return busy * TICK;
}

/* What Android's figures of the battery are made of, for this program's user. */
static word read_user(void)
{
	word uid = (word)call(GETUID, 0, 0, 0, 0, 0, 0), at = 0, own, host;

	if (!has_file("/proc/uid_cputime/show_uid_stat"))
		return NONE;
	while (at < text_length) {
		word user = number(&at);

		own = number(&at);
		host = number(&at);
		if (user == uid)
			return (own + host) * 1000;
	}
	return NONE;
}

static word read_cgroup(void)
{
	word at;

	if (!has_file("/cg/a/cpu.stat"))
		return NONE;
	at = after(0, "usage_usec");
	return number(&at) * 1000;
}

static word read_cgroup_of_all(void)
{
	word at;

	if (!has_file("/cg/cpu.stat"))
		return NONE;
	at = after(0, "usage_usec");
	return number(&at) * 1000;
}

static word read_cpuacct(void)
{
	word at = 0;

	return has_file("/ca/a/cpuacct.usage") ? number(&at) : NONE;
}

static word read_cpuacct_stat(void)
{
	word at = 0, own;

	if (!has_file("/ca/a/cpuacct.stat"))
		return NONE;
	own = number(&at);
	return (own + number(&at)) * TICK;
}

/* A message to the kernel's own families of messages, with one attribute, and its answer. */
static struct {
	half length;
	unsigned short type, flags;
	half number, from;
	unsigned char command, version;
	unsigned short nothing;
	char attributes[4096];
} message;
#define HEADER 20UL

static word ask_family(word family, word command, word attribute, const void *value, word length)
{
	word address[2] = { 16, 0 };	/* sockaddr_nl of the kernel, with four bytes to spare */
	unsigned short *head = (unsigned short *)message.attributes;
	static long socket = -1;
	long got;

	if (socket < 0)
		socket = call(SOCKET, 16, 3, 16, 0, 0, 0);
	if (socket < 0)
		return 0;
	message.length = (half)(HEADER + 4 + ((length + 3) & ~3UL));
	message.type = (unsigned short)family;
	message.flags = 1;
	message.command = (unsigned char)command;
	message.version = 1;
	head[0] = (unsigned short)(4 + length);
	head[1] = (unsigned short)attribute;
	memcpy(message.attributes + 4, value, length);
	must(call(SENDTO, socket, (long)&message, message.length, 0, (long)address, 12), "sendto");
	got = must(call(RECVFROM, socket, (long)&message, sizeof(message), 0, 0, 0), "recvfrom");
	/* A refusal is a message of type 2. */
	return (word)got > HEADER && message.type != 2 ? (word)got - HEADER : 0;
}

/* The value of the first attribute `type` between `from` and `*to`, which is its end then. */
static char *attribute_in(char *from, char **to, word type)
{
	while (from + 4 <= *to) {
		unsigned short *head = (unsigned short *)from;

		if (head[0] < 4)
			break;
		if ((head[1] & 0x3fff) == type) {
			*to = from + head[0];
			return from + 4;
		}
		from += (head[0] + 3) & ~3;
	}
	return 0;
}

static word time_in_taskstats(word of, half pid)
{
	static word family;
	char *at, *end;

	if (!family) {
		end = message.attributes + ask_family(16, 3, 2, "TASKSTATS", 10);
		at = attribute_in(message.attributes, &end, 1);
		if (!at)
			return NONE;
		family = *(unsigned short *)at;
	}
	/* An ordinary user may not ask. The answer has the figures inside another attribute. */
	end = message.attributes + ask_family(family, 1, of, &pid, sizeof(pid));
	at = attribute_in(message.attributes, &end, of + 3);
	if (at)
		at = attribute_in(at, &end, 3);
	/* cpu_run_virtual_total */
	return at ? *(word *)__builtin_assume_aligned(at + 72, 4) : NONE;
}

static word read_taskstats_of_thread(void)
{
	return time_in_taskstats(1, (half)other_thread);
}

static word read_taskstats_of_process(void)
{
	return time_in_taskstats(2, (half)call(GETPID, 0, 0, 0, 0, 0, 0));
}

/* Timers say what is left. From the first of these on, the process has a limit that is far away. */
#define FAR 100000UL
static word read_getitimer(void)
{
	static int set;
	word left[4];

	if (!set)
		timer(ITIMER_PROF, FAR * 1000000, 0);
	set = 1;
	must(call(GETITIMER, ITIMER_PROF, (long)left, 0, 0, 0, 0), "getitimer");
	return FAR * SECOND - left[2] * SECOND - left[3] * 1000;
}

static word read_timer_gettime(void)
{
	/* It says nothing when its time comes: SIGEV_NONE after a value and a signal. */
	static half event[16] = { 0, 0, 0, 1 }, made;
	static int set;
	word left[4] = { 0, 0, FAR, 0 };

	if (!set) {
		must(call(TIMER_CREATE, 2, (long)event, (long)&made, 0, 0, 0), "timer_create");
		must(call(TIMER_SETTIME, made, 0, (long)left, 0, 0, 0), "timer_settime");
	}
	set = 1;
	must(call(TIMER_GETTIME, made, (long)left, 0, 0, 0, 0), "timer_gettime");
	return FAR * SECOND - left[2] * SECOND - left[3];
}

/* Whether only the kernel's first program runs beside this one. */
static int alone;

static const struct {
	const char *what;
	word (*read)(void);
	/* It counts others too. */
	int others;
} readers[] = {
	{ "getrusage", read_getrusage, 0 },
	{ "times", read_times, 0 },
	{ "the process's clock", own_time, 0 },
	{ "a thread's clock", read_clock_of_thread, 0 },
	{ "/proc/<pid>/stat", read_stat_of_process, 0 },
	{ "/proc/<pid>/task/<tid>/stat", read_stat_of_thread, 0 },
	{ "schedstat", read_schedstat, 0 },
	{ "sched", read_sched, 0 },
	{ "taskstats of a thread", read_taskstats_of_thread, 0 },
	{ "taskstats of a process", read_taskstats_of_process, 0 },
	{ "/proc/stat", read_processors, 1 },
	{ "/proc/uid_cputime/show_uid_stat", read_user, 1 },
	{ "cpu.stat of a cgroup", read_cgroup, 0 },
	{ "cpu.stat of all", read_cgroup_of_all, 1 },
	{ "cpuacct.usage", read_cpuacct, 0 },
	{ "cpuacct.stat", read_cpuacct_stat, 0 },
	{ "getitimer", read_getitimer, 0 },
	{ "timer_gettime", read_timer_gettime, 0 },
};

static void told_wrong(const char *what, word told, word passed)
{
	put("cost: ");
	put(what);
	put(" told ");
	put_number(told, 0);
	put(" ns while a thread computed for ");
	put_number(passed, 0);
	say();
	leave(2);
}

/*
 * A thread computes and asks the kernel for nothing. Whoever reads a time that it is part of finds
 * that it goes on, and as fast as the clock does; one that a busy host lets run less still gets a
 * quarter of a processor. Nothing is counted twice once the thread asks for something.
 */
static void reads_beside_a_loop(void)
{
	word began = clock_now(), had = own_time(), at, ran, lived;

	if (alone) {
		write_file("/ca/a/cgroup.procs", "0");
		write_file("/cg/a/cgroup.procs", "0");
	}
	turn = 3;
	other_thread = must(start_thread((word)(stack + sizeof(stack))), "a thread");
	rest(50);
	for (at = 0; at < sizeof(readers) / sizeof(readers[0]); at++) {
		word from = clock_now(), before = readers[at].read(), after, passed;

		if (before == NONE) {
			put("cost: not here to be read: ");
			put(readers[at].what);
			say();
			continue;
		}
		rest(100);
		after = readers[at].read();
		passed = clock_now() - from;
		if (after < before + passed / 4 ||
		    (after > before + passed * 3 / 2 + 3 * TICK && (alone || !readers[at].others)))
			told_wrong(readers[at].what, after - before, passed);
	}
	ran = own_time();
	pass_turn(2);
	rest(50);
	lived = clock_now() - began;
	at = own_time();
	if (at < ran || at - had > lived * 5 / 4 + 3 * TICK)
		told_wrong("the process's clock, once the thread had ended,", at - had, lived);
	leave(ANSWER);
}

/* What /proc/uptime says that the processors were idle. */
static word read_idle(void)
{
	word at = 0;

	if (!has_file("/proc/uptime"))
		return NONE;
	number(&at);
	number(&at);
	idle_time = number(&at) * SECOND;
	return idle_time += number(&at) * TICK;
}

/*
 * The processors are not idle for as long as a thread computes, wherever it does: what they were
 * idle and what it ran are together no more than the time that passed for all of them. What they
 * were idle only grows from one look to the next.
 */
static void idles_beside_a_loop(void)
{
	word (*const looks[])(void) = { read_processors, read_idle };
	word look, at;

	turn = 3;
	must(start_thread((word)(stack + sizeof(stack))), "a thread");
	rest(50);
	for (look = 0; look < 2; look++) {
		word from = clock_now(), ran = own_time(), before, passed;

		if (looks[look]() == NONE)
			continue;
		before = idle_time;
		for (at = 0; at < 20; at++) {
			word last = idle_time;

			rest(10);
			looks[look]();
			if (idle_time < last)
				must(-1, "the processors were idle for less than before");
		}
		ran = own_time() - ran;
		passed = clock_now() - from;
		/* Others that come and go beside this program are counted at their own times. */
		if (alone && idle_time - before + ran > processors * passed + passed / 4 + 3 * TICK)
			told_wrong(look ? "/proc/uptime, of idle processors," :
					  "/proc/stat, of idle processors,",
				   idle_time - before, passed);
	}
	leave(ANSWER);
}

/* The last task of a cgroup leaves it only once it runs no more, which may be after its maker heard. */
static void remove_cgroup(const char *path)
{
	word tries;
	long result = 0;

	for (tries = 0; tries < 500; tries++) {
		result = call(UNLINKAT, AT_CWD, (long)path, REMOVE_DIRECTORY, 0, 0, 0);
		if (result != -EBUSY)
			break;
		rest(10);
	}
	must(result, path);
}

/* One wait after another that the kernel counts as for memory, each a second (pressure_test.c). */
static void waits_for_memory(void)
{
	for (;;)
		write_file("/proc/hosted_stall", "1");
}

/*
 * The kernel's own pressure of memory over all of the guest. /proc/pressure/memory is the host's
 * (mm/pressure.c), which no program here can have rise.
 */
static const char pressure_of_all[] = "/cg/memory.pressure";

/* For how long everybody waited while nobody worked, as the file `path` says, in nanoseconds. */
static word everybody_waited(const char *path)
{
	word at;

	if (!has_file(path))
		return NONE;
	at = after(after(0, "full "), "total=");
	return number(&at) * 1000;
}

static word read_pressure(void)
{
	return everybody_waited("/proc/pressure/io");
}

/*
 * Whether a program that watches the pressure is told. The kernel begins to watch as a task begins
 * or ends to wait, which the one here does every second.
 */
static int watcher_is_told(void)
{
	struct { int file; short wanted, came; } watched = { 0, 2, 0 };
	static const char full[] = "full 700000 1000000";
	word until[2] = { 5, 0 };
	long told;

	watched.file = (int)must(call(OPENAT, AT_CWD, (long)pressure_of_all, 2, 0, 0, 0),
				 "the pressure's file");
	must(call(WRITE, watched.file, (long)full, sizeof(full), 0, 0, 0), "a watch of the pressure");
	told = must(call(PPOLL, (long)&watched, 1, (long)until, 0, 8, 0), "ppoll");
	call(CLOSE, watched.file, 0, 0, 0, 0, 0);
	return told == 1;
}

/*
 * One program waits for memory all the time. With nobody else, all of the guest stands still, and
 * whoever watches is told. Beside a thread that computes it does not, and nobody is.
 */
static void pressure_beside_a_loop(void)
{
	word from, before, waited, at;
	long waits, loops[2];

	waits = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
	if (!waits)
		waits_for_memory();
	rest(500);
	from = clock_now();
	before = everybody_waited(pressure_of_all);
	if (!watcher_is_told())
		must(-1, "nobody was told that all of the guest waits for memory");
	waited = everybody_waited(pressure_of_all) - before;
	if (waited < (clock_now() - from) / 2)
		told_wrong("/cg/memory.pressure, of a guest that waits,", waited, clock_now() - from);

	for (at = 0; at < 2; at++) {
		loops[at] = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
		while (!loops[at])
			steps(1000);
	}
	/* What was before is out of the watch's window then. */
	rest(1000);
	from = clock_now();
	before = everybody_waited(pressure_of_all);
	if (watcher_is_told())
		must(-1, "all of the guest is said to wait for memory beside a thread that computes");
	waited = everybody_waited(pressure_of_all) - before;
	if (waited > (clock_now() - from) * 13 / 20)
		told_wrong("/cg/memory.pressure, beside a thread that computes,", waited,
			   clock_now() - from);
	for (at = 0; at < 2; at++) {
		call(KILL, loops[at], SIGKILL, 0, 0, 0, 0);
		must(call(WAIT4, loops[at], 0, 0, 0, 0, 0), "wait4");
	}
	call(KILL, waits, SIGKILL, 0, 0, 0, 0);
	must(call(WAIT4, waits, 0, 0, 0, 0, 0), "wait4");
	leave(ANSWER);
}

static void loops_for_ever(void)
{
	for (;;)
		steps(1000);
}

/*
 * A loop that asks the kernel for nothing runs no more than the share its cgroup may have, a fifth
 * of a processor, whichever comes first: the share, the loop in the cgroup, or the loop.
 */
static void check_quotas(void)
{
	static const char *const orders[] = {
		"a loop in a cgroup with a share", "a loop whose cgroup gets a share",
		"a loop that comes to a cgroup with a share",
	};
	static const char share[] = "20000 100000", all[] = "max 100000";
	word order, at, had, ran, held;

	if (!has_file("/cg/cgroup.controllers") || !after(0, "cpu"))
		return;
	write_file("/cg/cgroup.subtree_control", "+cpu");
	must(call(MKDIRAT, AT_CWD, (long)"/cg/q", 0700, 0, 0, 0), "a cgroup with a share");
	for (order = 0; order < 3 && has_file("/cg/q/cpu.max"); order++) {
		long loop;

		write_file("/cg/q/cpu.max", order == 1 ? all : share);
		loop = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "fork");
		if (!loop) {
			timer(ITIMER_REAL, 30000000, 0);
			if (order < 2)
				write_file("/cg/q/cgroup.procs", "0");
			loops_for_ever();
		}
		rest(200);
		if (order == 1)
			write_file("/cg/q/cpu.max", share);
		if (order == 2) {
			char pid[21];
			word left = (word)loop;

			pid[at = 20] = 0;
			do {
				pid[--at] = (char)('0' + left % 10);
				left /= 10;
			} while (left);
			write_file("/cg/q/cgroup.procs", pid + at);
		}
		has_file("/cg/q/cpu.stat");
		at = after(0, "usage_usec");
		had = number(&at);
		at = after(0, "nr_throttled");
		held = number(&at);
		rest(2000);
		has_file("/cg/q/cpu.stat");
		at = after(0, "usage_usec");
		ran = number(&at) - had;
		at = after(0, "nr_throttled");
		held = number(&at) - held;
		call(KILL, loop, SIGKILL, 0, 0, 0, 0);
		must(call(WAIT4, loop, 0, 0, 0, 0, 0), "wait4");
		if (ran < 100000 || ran > 600000 || !held)
			told_wrong(orders[order], ran * 1000, 2 * SECOND);
	}
	remove_cgroup("/cg/q");
}

static void check_reads(void)
{
	if (alone) {
		char byte;

		if (read_file("/proc/self/stat", &byte, 1) == NONE) {
			call(MKDIRAT, AT_CWD, (long)"/proc", 0755, 0, 0, 0);
			must(call(MOUNT, (long)"proc", (long)"/proc", (long)"proc", 0, 0, 0), "proc");
		}
		call(MKDIRAT, AT_CWD, (long)"/ca", 0700, 0, 0, 0);
		call(MKDIRAT, AT_CWD, (long)"/cg", 0700, 0, 0, 0);
		must(call(MOUNT, (long)"cgroup", (long)"/ca", (long)"cgroup", 0, (long)"cpuacct", 0),
		     "cgroups of cpuacct");
		must(call(MOUNT, (long)"cgroup2", (long)"/cg", (long)"cgroup2", 0, 0, 0), "cgroups");
		must(call(MKDIRAT, AT_CWD, (long)"/ca/a", 0700, 0, 0, 0), "a cgroup of cpuacct");
		must(call(MKDIRAT, AT_CWD, (long)"/cg/a", 0700, 0, 0, 0), "a cgroup");
	}
	ends_with(child_that(reads_beside_a_loop), ANSWER << 8, "the time of a loop, as others read it");
	ends_with(child_that(idles_beside_a_loop), ANSWER << 8, "the processors' time beside a loop");
	if (alone) {
		/* All of the guest: nobody else is to work, and the first cgroup is there to ask. */
		ends_with(child_that(pressure_beside_a_loop), ANSWER << 8, "the pressure beside a loop");
		check_quotas();
		remove_cgroup("/ca/a");
		remove_cgroup("/cg/a");
		must(call(UMOUNT, (long)"/ca", 0, 0, 0, 0, 0), "umount");
		must(call(UMOUNT, (long)"/cg", 0, 0, 0, 0, 0), "umount");
	}
}

static word read_rounds;

static void time_read(const char *what, word (*read)(void))
{
	word at, from;

	if (read() == NONE)
		return;
	for (at = 0; at < read_rounds; at++) {
		from = counter();
		read();
		took[at] = counter() - from;
	}
	tell(what, read_rounds, 200000);
}

/* What it costs to read a time: of a process that waits, of one that computes, and of all. */
#define THREADS 4
static void time_reads_of_threads(void)
{
	word at;

	time_read("the process's own time read, of one thread", own_time);
	turn = 0;
	for (at = 1; at <= THREADS; at++)
		other_thread = must(start_thread((word)(stack + at * sizeof(stack) / THREADS)),
				    "a thread");
	rest(50);
	time_read("... with four more threads that wait", own_time);
	time_read("... /proc/<pid>/stat of it", read_stat_of_process);
	time_read("... /proc/stat beside it", read_processors);
	__atomic_store_n(&turn, 3, __ATOMIC_SEQ_CST);
	call(FUTEX, (long)&turn, FUTEX_WAKE_OWN, THREADS, 0, 0, 0);
	rest(50);
	time_read("... with four more threads that compute", own_time);
	time_read("... the time of one of them", read_clock_of_thread);
	time_read("... /proc/<pid>/stat of it", read_stat_of_process);
	time_read("... /proc/stat beside it", read_processors);
	time_read("... /proc/pressure/io beside it", read_pressure);
	leave(far_too_long ? 2 : ANSWER);
}

/*
 * x_fr33_threads_that_let_go_of_memory_at_once_find_none_of_it
 *
 * Threads let go of the same pages at the same time. Each finds only some of them still there to take, and
 * the rest taken by others that may not be done. When the call of one is over it reads zeros all the same,
 * whoever took the page and wherever that one is. So it is with madvise(), over the same pages and over
 * parts that overlap, and with memory that each unmaps beside the others and maps again.
 */
#define LET_GO 64UL
#define NOT_NEEDED 4		/* MADV_DONTNEED */
static char *let_go;
static word let_go_rounds;
static half members, arrived, passed;

/* Waits until every thread is here. */
static void all_here(void)
{
	half mine = __atomic_load_n(&passed, __ATOMIC_SEQ_CST);
	word at;

	if (__atomic_add_fetch(&arrived, 1, __ATOMIC_SEQ_CST) == THREADS) {
		__atomic_store_n(&arrived, 0, __ATOMIC_SEQ_CST);
		__atomic_add_fetch(&passed, 1, __ATOMIC_SEQ_CST);
		call(FUTEX, (long)&passed, FUTEX_WAKE_OWN, THREADS, 0, 0, 0);
		return;
	}
	/* Most are here soon, and go on together then. */
	for (at = 0; at < 100 && __atomic_load_n(&passed, __ATOMIC_SEQ_CST) == mine; at++)
		steps(100);
	while (__atomic_load_n(&passed, __ATOMIC_SEQ_CST) == mine)
		call(FUTEX, (long)&passed, FUTEX_WAIT_OWN, mine, 0, 0, 0);
}

static void let_go_beside(void)
{
	word member = __atomic_fetch_add(&members, 1, __ATOMIC_SEQ_CST);
	word part = LET_GO / THREADS, round, at;

	for (round = 0; round < let_go_rounds; round++) {
		word from = 0, count = LET_GO;

		/* Each writes pages all over them, so that every processor has some. */
		for (at = member; at < LET_GO; at += THREADS)
			*(volatile word *)(let_go + at * PAGE) = round + 1;
		all_here();
		if (round % 3 == 1) {
			from = member * part / 2;
			count = LET_GO / 2;
		} else if (round % 3 == 2) {
			from = member * part;
			count = part;
		}
		if (round % 3 == 2) {
			char *at_its_place = let_go + from * PAGE;

			must(call(MUNMAP, (long)at_its_place, (long)(count * PAGE), 0, 0, 0, 0),
			     "munmap beside others");
			must(call(MMAP, (long)at_its_place, (long)(count * PAGE), READ_WRITE,
				  MAP_JUST_THERE, -1, 0), "mmap beside others");
		} else {
			must(call(MADVISE, (long)(let_go + from * PAGE), (long)(count * PAGE),
				  NOT_NEEDED, 0, 0, 0), "madvise beside others");
		}
		for (at = from; at < from + count; at++)
			if (*(volatile word *)(let_go + at * PAGE))
				must(-1, "a thread found a page that it had let go of beside others");
		all_here();
	}
	all_here();
	leave(ANSWER);
}

static void lets_go_beside_others(void)
{
	word at;

	let_go = map(LET_GO, READ_WRITE);
	others_do = let_go_beside;
	for (at = 1; at < THREADS; at++)
		must(start_thread((word)(stack + at * sizeof(stack) / THREADS)), "a thread");
	let_go_beside();
}

/*
 * What each change of a program's memory takes, alone and while other threads of the program run: they have to
 * forget what went.
 */
#define CHANGED 256UL
#define MOVES_ONLY_PAGES 7	/* MREMAP_MAYMOVE | MREMAP_FIXED | MREMAP_DONTUNMAP */
static word change_rounds;
static half begun;

static void runs_beside(void)
{
	__atomic_add_fetch(&begun, 1, __ATOMIC_SEQ_CST);
	for (;;)
		steps(1000);
}

static void says_it_began(void)
{
	__atomic_add_fetch(&begun, 1, __ATOMIC_SEQ_CST);
	for (;;)
		call(EXIT, 0, 0, 0, 0, 0, 0);
}

static void touch(char *pages, word count)
{
	word at;

	for (at = 0; at < count; at++)
		*(volatile char *)(pages + at * PAGE) = 1;
}

static void unmap(char *pages, word count)
{
	must(call(MUNMAP, (long)pages, (long)(count * PAGE), 0, 0, 0, 0), "munmap");
}

static void not_needed(char *pages, word count)
{
	must(call(MADVISE, (long)pages, (long)(count * PAGE), NOT_NEEDED, 0, 0, 0), "madvise");
}

static void time_changes(const char *const *what)
{
	word at, from, rounds = change_rounds;
	char *pages, *second, *was;

	for (at = 0; at < rounds; at++) {
		pages = map(CHANGED, READ_WRITE);
		touch(pages + at * 37 % CHANGED * PAGE, 1);
		from = counter();
		touch(pages + (at * 37 + 91) % CHANGED * PAGE, 1);
		took[at] = counter() - from;
		unmap(pages, CHANGED);
	}
	tell(what[0], rounds, 10000);
	for (at = 0; at < rounds; at++) {
		pages = map(1, READ_WRITE);
		touch(pages, 1);
		from = counter();
		unmap(pages, 1);
		took[at] = counter() - from;
	}
	tell(what[1], rounds, 10000);
	pages = map(CHANGED, READ_WRITE);
	touch(pages, CHANGED);
	for (at = 0; at < rounds; at++) {
		from = counter();
		protect(pages, 1, READ_ONLY);
		protect(pages, 1, READ_WRITE);
		touch(pages, 1);
		took[at] = counter() - from;
	}
	tell(what[2], rounds, 10000);
	for (at = 0; at < rounds; at++) {
		touch(pages, 1);
		from = counter();
		not_needed(pages, 1);
		touch(pages, 1);
		took[at] = counter() - from;
	}
	tell(what[3], rounds, 10000);
	for (at = 0; at < rounds / 5; at++) {
		touch(pages, CHANGED);
		from = counter();
		not_needed(pages, CHANGED);
		took[at] = (counter() - from) / CHANGED;
	}
	tell(what[4], rounds / 5, 10000);
	second = map(CHANGED, READ_WRITE);
	for (at = 0; at < rounds / 5; at++) {
		touch(pages, CHANGED);
		from = counter();
		must(call(MREMAP, (long)pages, CHANGED * PAGE, CHANGED * PAGE, MOVES_ONLY_PAGES, (long)second, 0),
		     "mremap");
		took[at] = (counter() - from) / CHANGED;
		was = pages;
		pages = second;
		second = was;
	}
	tell(what[5], rounds / 5, 10000);
	unmap(pages, CHANGED);
	unmap(second, CHANGED);
}

#define UFFD_USER_ONLY 1
#define UFFDIO_API 0xc018aa3fUL
#define UFFDIO_REGISTER 0xc020aa00UL
#define UFFDIO_COPY 0xc028aa03UL
#define UFFDIO_MOVE 0xc028aa05UL
#define UFFD_FEATURE_MOVE (1UL << 16)
#define ENOSYS 38

/* Has new pages filled with others of the program's, `at_once` in a call, as a collector of garbage does. */
static void time_fills(const char *what, word at_once)
{
	char *to = map(CHANGED, READ_WRITE), *from_pages = map(CHANGED, READ_WRITE);
	word begin[3] = { 0xaa, 0, 0 }, range[4] = { (word)to, CHANGED * PAGE, 1, 0 };
	word round, at, page, from, rounds = change_rounds / 5;
	long file = call(USERFAULTFD, UFFD_USER_ONLY, 0, 0, 0, 0, 0);

	if (file == -ENOSYS)
		return;
	must(file, "userfaultfd");
	must(call(IOCTL, file, UFFDIO_API, (long)begin, 0, 0, 0), "UFFDIO_API");
	must(call(IOCTL, file, UFFDIO_REGISTER, (long)range, 0, 0, 0), "UFFDIO_REGISTER");
	for (round = 0; round < rounds; round++) {
		for (at = 0; at < CHANGED; at++)
			*(volatile word *)(from_pages + at * PAGE) = round * CHANGED + at + 1;
		from = counter();
		for (at = 0; at < CHANGED; at += at_once) {
			word copy[5] = { (word)(to + at * PAGE), (word)(from_pages + at * PAGE),
					 at_once * PAGE, 0, 0 };

			must(call(IOCTL, file, UFFDIO_COPY, (long)copy, 0, 0, 0), "UFFDIO_COPY");
			for (page = at; page < at + at_once; page++)
				if (*(volatile word *)(to + page * PAGE) != round * CHANGED + page + 1)
					must(-1, "a page that was filled has other bytes");
		}
		took[round] = (counter() - from) / CHANGED;
		not_needed(to, CHANGED);
	}
	tell(what, rounds, 10000);
	must(call(CLOSE, file, 0, 0, 0, 0, 0), "close");
	unmap(to, CHANGED);
	unmap(from_pages, CHANGED);
}

/*
 * As time_fills(), with the program's pages themselves moved to where the new ones are to be: nothing is
 * copied, and what was moved is not where it was. A collector of garbage may do either.
 */
static void time_moves(const char *what, word at_once)
{
	char *to = map(CHANGED, READ_WRITE), *from_pages = map(CHANGED, READ_WRITE);
	word begin[3] = { 0xaa, 0, 0 }, range[4] = { (word)to, CHANGED * PAGE, 1, 0 };
	word round, at, page, from, rounds = change_rounds / 5;
	long file = call(USERFAULTFD, UFFD_USER_ONLY, 0, 0, 0, 0, 0);

	if (file == -ENOSYS)
		return;
	must(file, "userfaultfd");
	must(call(IOCTL, file, UFFDIO_API, (long)begin, 0, 0, 0), "UFFDIO_API");
	/* The features that the kernel has. Linux moves pages from 6.8 on. */
	if (!(begin[1] & UFFD_FEATURE_MOVE)) {
		must(call(CLOSE, file, 0, 0, 0, 0, 0), "close");
		unmap(to, CHANGED);
		unmap(from_pages, CHANGED);
		return;
	}
	must(call(IOCTL, file, UFFDIO_REGISTER, (long)range, 0, 0, 0), "UFFDIO_REGISTER");
	for (round = 0; round < rounds; round++) {
		for (at = 0; at < CHANGED; at++)
			*(volatile word *)(from_pages + at * PAGE) = round * CHANGED + at + 1;
		from = counter();
		for (at = 0; at < CHANGED; at += at_once) {
			word move[5] = { (word)(to + at * PAGE), (word)(from_pages + at * PAGE),
					 at_once * PAGE, 0, 0 };

			must(call(IOCTL, file, UFFDIO_MOVE, (long)move, 0, 0, 0), "UFFDIO_MOVE");
			for (page = at; page < at + at_once; page++)
				if (*(volatile word *)(to + page * PAGE) != round * CHANGED + page + 1)
					must(-1, "a page that was moved has other bytes");
		}
		took[round] = (counter() - from) / CHANGED;
		for (at = 0; at < CHANGED; at++)
			if (*(volatile word *)(from_pages + at * PAGE))
				must(-1, "a page that was moved is still where it was");
		/* What is written where it was is another page's. */
		touch(from_pages, CHANGED);
		for (at = 0; at < CHANGED; at++)
			if (*(volatile word *)(to + at * PAGE) != round * CHANGED + at + 1)
				must(-1, "a page that was moved is written from where it was");
		not_needed(to, CHANGED);
		not_needed(from_pages, CHANGED);
	}
	tell(what, rounds, 10000);
	must(call(CLOSE, file, 0, 0, 0, 0, 0), "close");
	unmap(to, CHANGED);
	unmap(from_pages, CHANGED);
}

static void changes_memory(void)
{
	static const char *const alone_is[] = {
		"the first touch of one page alone",
		"munmap of a page that was touched",
		"mprotect to read, back, and a write",
		"DONTNEED of a page, and its touch",
		"DONTNEED of 1 MiB, for each page",
		"mremap DONTUNMAP of 1 MiB, for each page",
	};
	static const char *const beside_is[] = {
		"beside 3 that run: first touch of one page",
		"beside 3 that run: munmap of a page",
		"beside 3 that run: mprotect, back, a write",
		"beside 3 that run: DONTNEED of a page, a touch",
		"beside 3 that run: DONTNEED, for each page",
		"beside 3 that run: mremap, for each page",
	};
	word at, from;

	time_changes(alone_is);
	time_fills("UFFDIO_COPY of a page, and its touch", 1);
	time_fills("UFFDIO_COPY of 64 pages, for each page", 64);
	time_moves("UFFDIO_MOVE of a page, and its touch", 1);
	time_moves("UFFDIO_MOVE of 64 pages, for each page", 64);
	/* On the same stack each time: the one before is done with it once it only ends. */
	others_do = says_it_began;
	for (at = 0; at < change_rounds; at++) {
		half before = __atomic_load_n(&begun, __ATOMIC_SEQ_CST);

		from = counter();
		must(start_thread((word)(stack + (at % THREADS + 1) * sizeof(stack) / THREADS)), "a thread");
		while (__atomic_load_n(&begun, __ATOMIC_SEQ_CST) == before)
			;
		took[at] = counter() - from;
		steps(100000);
	}
	tell("a thread made, until it runs", change_rounds, 20000);
	begun = 0;
	others_do = runs_beside;
	for (at = 1; at < THREADS; at++)
		must(start_thread((word)(stack + at * sizeof(stack) / THREADS)), "a thread");
	while (__atomic_load_n(&begun, __ATOMIC_SEQ_CST) != THREADS - 1)
		steps(1000);
	time_changes(beside_is);
	time_fills("beside 3 that run: UFFDIO_COPY of a page", 1);
	time_moves("beside 3 that run: UFFDIO_MOVE of a page", 1);
	leave(ANSWER);
}

/*
 * x_fr33_a_page_that_was_taken_is_reached_by_no_thread
 *
 * Other threads write to pages all the time while this one lets go of them, by either call, and has others at
 * once, some of which are the same memory. Nothing that the others write is ever in those, and what comes back
 * where the pages were has nothing of what was there before.
 */
#define TAKEN 32UL
#define THEIRS 0x7e7e7e7e7e7e7e7eUL
static char *written;
static half stands, stood;

static void writes_all_the_time(void)
{
	word at;

	for (;;) {
		for (at = 0; at < TAKEN; at++)
			*(volatile word *)(written + at * PAGE) = THEIRS;
		if (__atomic_load_n(&stands, __ATOMIC_SEQ_CST)) {
			__atomic_add_fetch(&stood, 1, __ATOMIC_SEQ_CST);
			while (__atomic_load_n(&stands, __ATOMIC_SEQ_CST))
				steps(100);
			__atomic_sub_fetch(&stood, 1, __ATOMIC_SEQ_CST);
		}
	}
}

static void takes_what_others_write(void)
{
	word round, at, look;
	char *other_pages;

	written = map(TAKEN, READ_WRITE);
	others_do = writes_all_the_time;
	for (at = 1; at < THREADS; at++)
		must(start_thread((word)(stack + at * sizeof(stack) / THREADS)), "a thread");
	for (round = 1; round <= change_rounds; round++) {
		char *gone = map(TAKEN, READ_WRITE);

		touch(gone, TAKEN);
		/* Its pages may be those that the others wrote to, and theirs the ones that go here. */
		not_needed(written, TAKEN);
		unmap(gone, TAKEN);
		other_pages = map(TAKEN, READ_WRITE);
		for (at = 0; at < TAKEN; at++) {
			if (*(volatile word *)(other_pages + at * PAGE))
				must(-1, "a new page has what another thread wrote to one that was taken");
			*(volatile word *)(other_pages + at * PAGE) = round;
		}
		for (look = 0; look < 4; look++) {
			steps(500);
			for (at = 0; at < TAKEN; at++)
				if (*(volatile word *)(other_pages + at * PAGE) != round)
					must(-1, "a thread wrote to a page that was taken from it");
		}
		unmap(other_pages, TAKEN);
		if (round % 8)
			continue;
		/* With the others at rest nobody writes what is read here. */
		__atomic_store_n(&stands, 1, __ATOMIC_SEQ_CST);
		while (__atomic_load_n(&stood, __ATOMIC_SEQ_CST) != THREADS - 1)
			steps(100);
		not_needed(written, TAKEN);
		for (at = 0; at < TAKEN; at++)
			if (*(volatile word *)(written + at * PAGE))
				must(-1, "a page that was let go of has what it held");
		__atomic_store_n(&stands, 0, __ATOMIC_SEQ_CST);
		while (__atomic_load_n(&stood, __ATOMIC_SEQ_CST))
			steps(100);
	}
	leave(ANSWER);
}

/* An app's process has some thousands of pages of its own in a thousand maps or more. */
static void grow(void)
{
	char *pages = map(LARGE_PAGES, READ_WRITE);
	word at;

	for (at = 0; at < LARGE_PAGES; at++)
		*(volatile char *)(pages + at * PAGE) = 1;
	/* Every other page has another access, so that no two are one map. */
	for (at = 0; at < LARGE_MAPS; at += 2)
		must(call(MPROTECT, (long)(pages + at * PAGE), PAGE, READ_ONLY, 0, 0, 0), "mprotect");
}

/* How fast the processor is that the program's thread is on, in steps in a microsecond. */
static word speed(void)
{
	word from = counter();

	steps(200000);
	return 200000 * 1000 / (nanoseconds(counter() - from) + 1);
}

/* The kind of the host's processor the thread is on: 0x40 is Core, 0x20 is Atom, 0 is unknown. */
static half kind(void)
{
	return HAS_CPUID && cpuid(0) >= 0x1a ? cpuid(0x1a) >> 24 : 0;
}

/* A line for each processor of the guest's that the program may use. */
static void time_processors(word rounds)
{
	static word all[128], one[128];
	word at, number, from, count = 0;
	long length = must(call(GETAFFINITY, 0, sizeof(all), (long)all, 0, 0, 0), "getaffinity");

	put("cost: pinned to the guest's processor: a call's median (ns), its 90th of 100, cpuid's");
	say();
	put("cost: median, steps in a microsecond, and the calls made on the host's fast cores");
	say();
	for (number = 0; number < (word)length * 8 && count < 64; number++) {
		word fast = 0, looked = 0, median;

		if (!(all[number / 64] >> number % 64 & 1))
			continue;
		count++;
		one[number / 64] = 1UL << number % 64;
		must(call(SETAFFINITY, 0, sizeof(one), (long)one, 0, 0, 0), "setaffinity");
		one[number / 64] = 0;
		for (at = 0; at < rounds; at++) {
			from = counter();
			call(GETPPID, 0, 0, 0, 0, 0, 0);
			took[at] = counter() - from;
			if (at % 32 == 0) {
				looked++;
				fast += kind() == 0x40;
			}
		}
		sort(took, rounds);
		median = nanoseconds(took[rounds / 2]);
		put("cost: ");
		put_number(number, 4);
		put_number(median, 9);
		put_number(nanoseconds(took[rounds * 9 / 10]), 9);
		for (at = 0; at < rounds / 4; at++) {
			from = counter();
			cpuid(0);
			took[at] = counter() - from;
		}
		sort(took, rounds / 4);
		put_number(nanoseconds(took[rounds / 8]), 9);
		put_number(speed(), 7);
		put_number(fast * 100 / looked, 6);
		put("%");
		say();
	}
	must(call(SETAFFINITY, 0, length, (long)all, 0, 0, 0), "setaffinity");
}

static int same(const char *one, const char *two)
{
	while (*one && *one == *two)
		one++, two++;
	return *one == *two;
}

void begin(word *start);
void begin(word *start)
{
	word count = start[0], part = 1, from, at;
	char **arguments = (char **)(start + 1);
	char **environment = arguments + count + 1;

	/* The program that a process of time_processes() runs. */
	if (count > 1 && same(arguments[1], "="))
		leave(ANSWER);
	/* The one that a process of time_steps() runs, with the number of a pipe for when it began. */
	if (count > 2 && same(arguments[1], "+")) {
		word now = clock_now();

		call(WRITE, arguments[2][0] - '0', (long)&now, sizeof(now), 0, 0, 0);
		leave(ANSWER);
	}
	/* The one that runs_with_long() runs. */
	if (count > 2 && same(arguments[1], "~")) {
		for (at = 0; arguments[2][at] == '~'; at++)
			;
		leave(at == LONG_STRING && !arguments[2][at] ? ANSWER : 1);
	}
	if (count > 1 && same(arguments[1], "check"))
		part = 10;
	/* The pages of the results are there before the first is written. */
	for (at = 0; at < ROUNDS; at++)
		took[at] = 1;
	from = clock_now();
	at = counter();
	while (clock_now() - from < 20000000)
		steps(1000);
	rate = ((counter() - at) << 20) / (clock_now() - from);
	if (!rate)
		rate = 1;

	put("cost: nanoseconds                                 ");
	put("  10th/100     median   90th/100       mean  >20us");
	say();
	if (count > 2 && same(arguments[1], "write")) {
		time_file(0, ROUNDS);
		time_file(arguments[2], ROUNDS);
		time_much(arguments[2], 200);
		leave(far_too_long ? 2 : ANSWER);
	}
	if (count > 1 && same(arguments[1], "much")) {
		for (at = 0; at < 3; at++) {
			time_new(256 * MIB / PAGE, 1);
			time_new(64 * MIB / PAGE, 17);
		}
		time_new(2048 * MIB / PAGE, 1);
		leave(ANSWER);
	}
	time_work(ROUNDS / part, part == 1 ? 65536 : 512);
	time_calls(ROUNDS / part);
	time_signals(ROUNDS / part);
	check_signals();
	time_wakes(ROUNDS / 2 / part);
	time_threads(ROUNDS / 2 / part);
	time_pages(2000 / part);
	time_new((part == 1 ? 256 : 16) * MIB / PAGE, 1);
	time_new((part == 1 ? 64 : 4) * MIB / PAGE, 17);
	time_copies(arguments[0], 200 / part);
	time_file(0, ROUNDS / part);
	time_much(0, 200 / part);
	time_after_fork(512 / part);
	check_strings(arguments[0]);
	check_zeros();
	check_known();
	check_shared();
	check_neighbours();
	check_alone();
	check_copies();
	check_runs();
	check_short_runs();
	/* The kernel's first program made this one, or a shell did. */
	alone = call(GETPPID, 0, 0, 0, 0, 0, 0) == 1;
	check_limits(alone);
	check_reads();
	let_go_rounds = 3000 / part;
	ends_with(child_that(lets_go_beside_others), ANSWER << 8, "threads that let go of the same memory");
	change_rounds = 1000 / part;
	ends_with(child_that(takes_what_others_write), ANSWER << 8, "pages taken from threads that write to them");
	change_rounds = 300 / part;
	ends_with(child_that(changes_memory), ANSWER << 8, "the changes of a program's memory");
	read_rounds = 500 / part;
	ends_with(child_that(time_reads_of_threads), ANSWER << 8, "the reads of a time");
	time_processes(arguments[0], environment, part == 1 ? 20 : 4, "a process made, until its maker goes on",
		       "a process made, ended and waited for", "the same with a program run in it");
	/* Whether a processor is free for the maker differs from one to the next: four of them say little. */
	time_steps(arguments[0], environment, 20);
	grow();
	time_processes(arguments[0], environment, part == 1 ? 10 : 3, "as large as an app: made",
		       "as large as an app: ended and waited for",
		       "as large as an app: with a program run");
	time_processors(1000 / part);
	leave(far_too_long ? 2 : ANSWER);
}
