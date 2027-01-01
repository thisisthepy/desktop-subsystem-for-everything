// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Threads that sleep and wake each other in every order there is, each with the registers it had: a thread that
 * sleeps in its compartment sleeps in its processor's place (arch/hosted/kernel/carries.c), and goes on there,
 * or in the kernel's process, by who wakes it and where.
 *
 * It is the first program of a kernel of its own (rdinit=/wakes), which .github/scripts/kernel/wakes.sh runs. It
 * says how long a wake and its answer take, with nobody else at work.
 *
 * - Two threads hand a word to and fro, each on a processor of its own, and both on one.
 * - One is made another processor's while it sleeps, and then woken.
 * - One is woken by its time, and not by anybody.
 * - One is looked at by another while it sleeps (/proc/<pid>/syscall).
 * - A program is killed while all of its threads sleep, and another one goes on.
 * - Two threads hand a word to and fro while many programs sleep and wake on the processor of one of them: no wake
 *   goes to another program's thread that slept there before.
 *
 * It uses no library (cost.c says how it is built). It powers off when all is as it should be, and ends with
 * status 1 otherwise, at which the kernel panics.
 */

typedef unsigned long word;

#define ROUNDS 5000
#define MOVES 400
#define TIMES 100
#define LOOKS 100
#define KILLS 20
#define SLEEPERS 4
#define STRANGERS 24
#define STIRRED 3000
#define SECOND 1000000000L
#define MILLISECOND 1000000L
#define STACK 65536
#define SIGKILL 9
#define SIGCHLD 17
#define SHARED 0x01		/* MAP_SHARED */
#define OWN 0x02		/* MAP_PRIVATE */
#define ANONYMOUS 0x20
#define READ_WRITE 3
/* CLONE_VM, FS, FILES, SIGHAND, THREAD and SYSVSEM. */
#define THREAD (0x100 | 0x200 | 0x400 | 0x800 | 0x10000 | 0x40000)
#define FUTEX_WAIT 0
#define FUTEX_WAKE 1
#define ALL 0x7fffffff
#define HERE -100		/* AT_FDCWD */

/*
 * long starts(long flags, word *stack): a thread, or with the maker's stack NULL a copy of the process. A
 * thread calls what is on top of its stack, with the word behind it.
 *
 * long kept(long number, const long *arguments, word value, word *wrong): a call of four arguments, with a value of
 * its own in registers that no call changes. `wrong` is not 0 when one has another after it.
 */
long starts(long flags, word *stack);
long kept(long number, const long *arguments, word value, word *wrong);

#if defined(__x86_64__)

enum { READ = 0, WRITE = 1, CLOSE = 3, MMAP = 9, YIELD = 24, GETPID = 39, EXIT = 60, WAIT = 61, KILL = 62, MOUNT = 165,
       REBOOT = 169, GETTID = 186, FUTEX = 202, SETAFFINITY = 203, CLOCK_GETTIME = 228, EXIT_ALL = 231, OPENAT = 257 };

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

__asm__(
"	.text\n"
"	.globl _start\n"
"_start:	xorl %ebp, %ebp\n"
"	andq $-16, %rsp\n"
"	call begin\n"
"	ud2\n"
"	.globl starts\n"
"starts:	xorl %edx, %edx\n"
"	xorl %r10d, %r10d\n"
"	xorl %r8d, %r8d\n"
"	movl $56, %eax\n"
"	syscall\n"
"	testq %rax, %rax\n"
"	jnz 1f\n"
"	testq %rsi, %rsi\n"
"	jz 1f\n"
"	popq %rax\n"
"	popq %rdi\n"
"	call *%rax\n"
"	ud2\n"
"1:	ret\n"
"	.globl kept\n"
"kept:	pushq %rbx\n"
"	pushq %rbp\n"
"	pushq %r12\n"
"	pushq %r13\n"
"	pushq %r14\n"
"	pushq %r15\n"
"	pushq %rcx\n"
"	pushq %rdx\n"
"	movq %rdx, %rbx\n"
"	leaq 1(%rbx), %rbp\n"
"	leaq 2(%rbx), %r12\n"
"	leaq 3(%rbx), %r13\n"
"	leaq 4(%rbx), %r14\n"
"	leaq 5(%rbx), %r15\n"
"	movq %rbx, %xmm6\n"
"	movq %rbp, %xmm15\n"
"	movq %rdi, %rax\n"
"	movq 0(%rsi), %rdi\n"
"	movq 16(%rsi), %rdx\n"
"	movq 24(%rsi), %r10\n"
"	movq 8(%rsi), %rsi\n"
"	xorl %r8d, %r8d\n"
"	xorl %r9d, %r9d\n"
"	syscall\n"
"	popq %rdx\n"
"	popq %rcx\n"
"	movq %xmm6, %r8\n"
"	xorq %rdx, %r8\n"
"	movq %xmm15, %r9\n"
"	xorq %rbp, %r9\n"
"	orq %r9, %r8\n"
"	xorq %rdx, %rbx\n"
"	orq %rbx, %r8\n"
"	subq %rdx, %rbp\n"
"	xorq $1, %rbp\n"
"	orq %rbp, %r8\n"
"	subq %rdx, %r12\n"
"	xorq $2, %r12\n"
"	orq %r12, %r8\n"
"	subq %rdx, %r13\n"
"	xorq $3, %r13\n"
"	orq %r13, %r8\n"
"	subq %rdx, %r14\n"
"	xorq $4, %r14\n"
"	orq %r14, %r8\n"
"	subq %rdx, %r15\n"
"	xorq $5, %r15\n"
"	orq %r15, %r8\n"
"	movq %r8, (%rcx)\n"
"	popq %r15\n"
"	popq %r14\n"
"	popq %r13\n"
"	popq %r12\n"
"	popq %rbp\n"
"	popq %rbx\n"
"	ret\n");

#elif defined(__aarch64__)

enum { MOUNT = 40, OPENAT = 56, CLOSE = 57, READ = 63, WRITE = 64, EXIT = 93, EXIT_ALL = 94, FUTEX = 98,
       CLOCK_GETTIME = 113, SETAFFINITY = 122, YIELD = 124, KILL = 129, REBOOT = 142, GETPID = 172, GETTID = 178,
       MMAP = 222, WAIT = 260 };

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

__asm__(
"	.text\n"
"	.globl _start\n"
"_start:	mov x29, #0\n"
"	bl begin\n"
"	brk #1\n"
"	.globl starts\n"
"starts:	mov x9, x1\n"
"	mov x2, #0\n"
"	mov x3, #0\n"
"	mov x4, #0\n"
"	mov x8, #220\n"
"	svc #0\n"
"	cbnz x0, 1f\n"
"	cbz x9, 1f\n"
"	ldp x9, x0, [sp], #16\n"
"	blr x9\n"
"	brk #1\n"
"1:	ret\n"
"	.globl kept\n"
"kept:	stp x19, x20, [sp, #-48]!\n"
"	stp x21, x22, [sp, #16]\n"
"	stp x2, x3, [sp, #32]\n"
"	mov x19, x2\n"
"	add x20, x2, #1\n"
"	add x21, x2, #2\n"
"	add x22, x2, #3\n"
"	fmov d16, x19\n"
"	fmov d31, x20\n"
"	mov x8, x0\n"
"	ldp x0, x9, [x1]\n"
"	ldp x2, x3, [x1, #16]\n"
"	mov x1, x9\n"
"	mov x4, #0\n"
"	mov x5, #0\n"
"	svc #0\n"
"	ldp x2, x3, [sp, #32]\n"
"	fmov x9, d16\n"
"	eor x9, x9, x2\n"
"	fmov x10, d31\n"
"	eor x10, x10, x20\n"
"	orr x9, x9, x10\n"
"	eor x10, x19, x2\n"
"	orr x9, x9, x10\n"
"	sub x10, x20, x2\n"
"	eor x10, x10, #1\n"
"	orr x9, x9, x10\n"
"	sub x10, x21, x2\n"
"	eor x10, x10, #2\n"
"	orr x9, x9, x10\n"
"	sub x10, x22, x2\n"
"	eor x10, x10, #3\n"
"	orr x9, x9, x10\n"
"	str x9, [x3]\n"
"	ldp x21, x22, [sp, #16]\n"
"	ldp x19, x20, [sp], #48\n"
"	ret\n");

#else
#error "this processor has no calls here"
#endif

static void say(const char *text)
{
	word length = 0;

	while (text[length])
		length++;
	call(WRITE, 1, (long)text, (long)length, 0, 0, 0);
}

static void say_number(const char *before, long number, const char *behind)
{
	char digits[24];
	word at = sizeof(digits) - 1;

	digits[at] = 0;
	do
		digits[--at] = (char)('0' + number % 10);
	while (number /= 10);
	say(before);
	say(digits + at);
	say(behind);
}

static void fail(const char *what)
{
	say("wakes: failed: ");
	say(what);
	say("\n");
	for (;;)
		call(EXIT_ALL, 1, 0, 0, 0, 0, 0);
}

static long now(void)
{
	long time[2] = { 0, 0 };

	if (call(CLOCK_GETTIME, 1, (long)time, 0, 0, 0, 0))
		fail("the clock");
	return time[0] * SECOND + time[1];
}

/* Sleeps until `at` is not `value`, or for `most` nanoseconds. Whether the time ended it. */
static int sleeps(volatile int *at, int value, long most)
{
	long time[2] = { most / SECOND, most % SECOND }, result;
	long arguments[4] = { (long)at, FUTEX_WAIT, value, most ? (long)time : 0 };
	static volatile word values;
	word wrong;

	result = kept(FUTEX, arguments, 0x5e4e7da700000000UL + __atomic_add_fetch(&values, 16, __ATOMIC_RELAXED),
		      &wrong);
	if (wrong)
		fail("a thread that slept has another's registers");
	/* ETIMEDOUT, EAGAIN and EINTR. */
	if (result && result != -110 && result != -11 && result != -4)
		fail("a sleep");
	return result == -110;
}

static void until(volatile int *at, int value)
{
	int is;

	while ((is = __atomic_load_n(at, __ATOMIC_SEQ_CST)) != value)
		sleeps(at, is, 0);
}

static void says(volatile int *at, int value)
{
	__atomic_store_n(at, value, __ATOMIC_SEQ_CST);
	if (call(FUTEX, (long)at, FUTEX_WAKE, ALL, 0, 0, 0) < 0)
		fail("a wake");
}

/* `thread`, 0 for the calling one, runs on the processors of `mask` alone. */
static void runs_on(long thread, word mask)
{
	if (call(SETAFFINITY, thread, sizeof(mask), (long)&mask, 0, 0, 0) < 0)
		fail("a processor for a thread");
}

static void *memory(long length, long flags)
{
	long at = call(MMAP, 0, length, READ_WRITE, flags | ANONYMOUS, -1, 0);

	if (at < 0 && at > -4096)
		fail("no memory");
	return (void *)at;
}

static long thread(void (*code)(long), long argument)
{
	word *stack = (word *)((char *)memory(STACK, OWN) + STACK) - 2;
	long made;

	stack[0] = (word)code;
	stack[1] = (word)argument;
	made = starts(THREAD, stack);
	if (made <= 0)
		fail("no thread");
	return made;
}

static void ends(void)
{
	for (;;)
		call(EXIT, 0, 0, 0, 0, 0, 0);
}

/* The word that goes to and fro: odd for the other thread, even for the first. Below 0 the other one ends. */
static volatile int ball;
static volatile int gone;

static void answers(long mask)
{
	int is;

	if (mask)
		runs_on(0, (word)mask);
	for (;;) {
		is = __atomic_load_n(&ball, __ATOMIC_SEQ_CST);
		if (is < 0)
			break;
		if (is & 1)
			says(&ball, is + 1);
		else
			sleeps(&ball, is, 0);
	}
	says(&gone, 1);
	ends();
}

static void over(void)
{
	says(&ball, -1);
	until(&gone, 1);
	gone = 0;
	ball = 0;
}

/* How long one round takes, in nanoseconds. */
static long rounds(int count)
{
	long began = now();
	int round;

	for (round = 0; round < count; round++) {
		says(&ball, 2 * round + 1);
		until(&ball, 2 * round + 2);
	}
	return (now() - began) / count;
}

static void to_and_fro(void)
{
	runs_on(0, 1);
	thread(answers, 2);
	rounds(100);
	ball = 0;
	say_number("wakes: a round between two processors takes ", rounds(ROUNDS), " ns\n");
	over();
	thread(answers, 1);
	rounds(100);
	ball = 0;
	say_number("wakes: a round on one processor takes ", rounds(ROUNDS), " ns\n");
	over();
}

/* The other thread is another processor's each time, and mostly sleeps as it is moved. */
static void moved(void)
{
	long other = thread(answers, 0);
	int round;

	for (round = 0; round < MOVES; round++) {
		runs_on(other, 1UL << (round % 2 + 1));
		if (round % 3 == 0)
			call(YIELD, 0, 0, 0, 0, 0, 0);
		says(&ball, 2 * round + 1);
		until(&ball, 2 * round + 2);
	}
	over();
	say("wakes: a thread that sleeps is woken on another processor\n");
}

static void times_out(void)
{
	static volatile int nobody;
	long began, took;
	int time;

	runs_on(0, ~0UL);
	began = now();
	for (time = 0; time < TIMES; time++)
		if (!sleeps(&nobody, 0, MILLISECOND))
			fail("a time that ended nothing");
	took = now() - began;
	if (took < TIMES * MILLISECOND)
		fail("a time that was over too early");
	say_number("wakes: a sleep of 1 ms takes ", took / TIMES, " ns\n");
}

/* What the kernel says of a thread that sleeps: its call and where its stack is. */
static void looked_at(void)
{
	char path[] = "/proc/0000000000/syscall", text[256];
	long other = thread(answers, 0), digits = other, file, read;
	int at, look;

	for (at = 15; at > 5; at--, digits /= 10)
		path[at] = (char)('0' + digits % 10);
	/* No number there begins with a zero. */
	for (at = 6; path[at] == '0'; at++)
		;
	for (look = 6; path[at - 1]; at++, look++)
		path[look] = path[at];
	for (look = 0; look < LOOKS; look++) {
		file = call(OPENAT, HERE, (long)path, 0, 0, 0, 0);
		if (file < 0)
			fail("no such file as of a thread's call");
		read = call(READ, file, (long)text, sizeof(text), 0, 0, 0);
		if (read <= 0)
			fail("nothing is said of a thread's call");
		call(CLOSE, file, 0, 0, 0, 0, 0);
		says(&ball, 2 * look + 1);
		until(&ball, 2 * look + 2);
	}
	over();
	say("wakes: a thread that sleeps is looked at\n");
}

/* The threads of a program that is killed, and whoever kills it, who shares this. */
struct shared {
	volatile int asleep, never;
};

struct stirred {
	volatile int turn, over;
};

/* A program whose thread sleeps on the second processor, each time after others did. */
static void stranger(struct stirred *stirred)
{
	int turn;

	runs_on(0, 2);
	for (;;) {
		turn = __atomic_load_n(&stirred->turn, __ATOMIC_SEQ_CST);
		if (__atomic_load_n(&stirred->over, __ATOMIC_SEQ_CST))
			break;
		sleeps(&stirred->turn, turn, 0);
	}
	call(EXIT_ALL, 0, 0, 0, 0, 0, 0);
}

/* Wakes them all, again and again. */
static void stirs(long at)
{
	struct stirred *stirred = (struct stirred *)at;

	runs_on(0, 4);
	while (!__atomic_load_n(&stirred->over, __ATOMIC_SEQ_CST)) {
		says(&stirred->turn, stirred->turn + 1);
		sleeps(&stirred->over, 0, MILLISECOND / 2);
	}
	says(&stirred->turn, stirred->turn + 1);
	says(&gone, 1);
	ends();
}

static void among_strangers(void)
{
	struct stirred *stirred = memory(4096, SHARED);
	long children[STRANGERS], began, took, longest = 0, all = 0;
	int one, round;

	for (one = 0; one < STRANGERS; one++) {
		children[one] = starts(SIGCHLD, 0);
		if (children[one] < 0)
			fail("no program");
		if (!children[one])
			stranger(stirred);
	}
	runs_on(0, 1);
	thread(stirs, (long)stirred);
	thread(answers, 2);
	for (round = 0; round < STIRRED; round++) {
		began = now();
		says(&ball, 2 * round + 1);
		until(&ball, 2 * round + 2);
		took = now() - began;
		all += took;
		if (took > longest)
			longest = took;
	}
	over();
	says(&stirred->over, 1);
	until(&gone, 1);
	gone = 0;
	for (one = 0; one < STRANGERS; one++)
		if (call(WAIT, children[one], 0, 0, 0, 0, 0) != children[one])
			fail("a program did not end");
	say_number("wakes: a round among programs that sleep takes ", all / STIRRED, " ns");
	say_number(", and the longest one ", longest / 1000, " us\n");
	/* A wake that nobody has is found by chance, and by nobody if nothing else goes on. */
	if (longest > SECOND)
		fail("a wake went to another thread");
}

static void sleeps_for_good(long at)
{
	struct shared *shared = (struct shared *)at;

	__atomic_add_fetch(&shared->asleep, 1, __ATOMIC_SEQ_CST);
	call(FUTEX, (long)&shared->asleep, FUTEX_WAKE, ALL, 0, 0, 0);
	for (;;)
		sleeps(&shared->never, 0, 0);
}

static void killed(void)
{
	struct shared *shared = memory(4096, SHARED);
	int time, status, at;
	long made;

	for (time = 0; time < KILLS; time++) {
		shared->asleep = 0;
		made = starts(SIGCHLD, 0);
		if (made < 0)
			fail("no child");
		if (!made) {
			for (at = 1; at < SLEEPERS; at++)
				thread(sleeps_for_good, (long)shared);
			sleeps_for_good((long)shared);
		}
		until(&shared->asleep, SLEEPERS);
		/* Some of the times they are only about to sleep. */
		if (time % 2)
			sleeps(&shared->never, 0, 2 * MILLISECOND);
		call(KILL, made, SIGKILL, 0, 0, 0, 0);
		if (call(WAIT, made, (long)&status, 0, 0, 0, 0) != made || status != SIGKILL)
			fail("a program that was killed did not end so");
	}
	say("wakes: a program whose threads sleep is killed, and the others go on\n");
}

void begin(void);
void begin(void)
{
	call(MOUNT, (long)"proc", (long)"/proc", (long)"proc", 0, 0, 0);
	to_and_fro();
	moved();
	times_out();
	looked_at();
	among_strangers();
	killed();
	/* The same once more: what the ones before left does not count. */
	to_and_fro();
	say("wakes: every thread went on where it was\n");
	call(REBOOT, 0xfee1dead, 672274793, 0x4321fedc, 0, 0, 0);
	fail("the end");
}
