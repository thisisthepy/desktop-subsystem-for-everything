// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Programs that compute without a pause, while the share of the processors that they may have is changed again and
 * again, as `docker update --cpus` changes it for a container that runs. The kernel takes them from their
 * processors by the tick and by a timer, and gives them back by interrupts from one processor to another.
 *
 * It is the first program of a kernel of its own (rdinit=/shares), which .github/scripts/kernel/shares.sh runs.
 *
 * - With a share of all processors or less, they have no more than that, and with none they go on.
 * - Programs in the same cgroup start and end meanwhile, with threads that are ended while they run.
 * - Somebody looks from each processor whether the changes go on. If they do not for a while, that one has the
 *   kernel say what each processor and its thread of the host are at, and each task that waits.
 *
 * It uses no library (cost.c says how it is built). It powers off when all is as it should be, and ends with
 * status 1 otherwise, at which the kernel panics.
 */

typedef unsigned long word;

#define CHANGES 3000
#define THREADS 3		/* of each program that computes */
#define MOST 64			/* processors that are looked from */
#define SECOND 1000000000L
#define MILLISECOND 1000000L
#define LATE (5 * SECOND)	/* one change takes some microseconds */
#define STACK 65536
#define SIGCHLD 17
#define SHARED 0x01		/* MAP_SHARED */
#define OWN 0x02		/* MAP_PRIVATE */
#define ANONYMOUS 0x20
#define READ_WRITE 3
/* CLONE_VM, FS, FILES, SIGHAND, THREAD and SYSVSEM. */
#define THREAD (0x100 | 0x200 | 0x400 | 0x800 | 0x10000 | 0x40000)
#define FUTEX_WAIT 0
#define HERE -100		/* AT_FDCWD */

long starts(long flags, word *stack);

#if defined(__x86_64__)

enum { WRITE = 1, CLOSE = 3, MMAP = 9, EXIT = 60, WAIT = 61, KILL = 62, MOUNT = 165, REBOOT = 169, FUTEX = 202,
       SETAFFINITY = 203, GETAFFINITY = 204, CLOCK_GETTIME = 228, EXIT_ALL = 231, OPENAT = 257, MKDIRAT = 258,
       READ = 0 };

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
"1:	ret\n");

#elif defined(__aarch64__)

enum { MKDIRAT = 34, MOUNT = 40, OPENAT = 56, CLOSE = 57, READ = 63, WRITE = 64, EXIT = 93, EXIT_ALL = 94,
       FUTEX = 98, CLOCK_GETTIME = 113, SETAFFINITY = 122, GETAFFINITY = 123, KILL = 129, REBOOT = 142,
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
"1:	ret\n");

#else
#error "this processor has no calls here"
#endif

/* What all of these programs share. */
struct shared {
	volatile long changed;		/* when the last change was over */
	volatile int over, told, never, begun;
	volatile word turns[MOST][8];	/* of each program that computes, on a line of its own */
};

static struct shared *shared;

static word length_of(const char *text)
{
	word length = 0;

	while (text[length])
		length++;
	return length;
}

static void say(const char *text)
{
	call(WRITE, 1, (long)text, (long)length_of(text), 0, 0, 0);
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
	say("shares: failed: ");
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

static void sleeps(long time)
{
	long most[2] = { time / SECOND, time % SECOND };

	call(FUTEX, (long)&shared->never, FUTEX_WAIT, 0, (long)most, 0, 0);
}

static int writes(const char *path, const char *text)
{
	long file = call(OPENAT, HERE, (long)path, 1, 0, 0, 0), done;

	if (file < 0)
		return 0;
	done = call(WRITE, file, (long)text, (long)length_of(text), 0, 0, 0);
	call(CLOSE, file, 0, 0, 0, 0, 0);
	return done == (long)length_of(text);
}

static void must_write(const char *path, const char *text)
{
	if (!writes(path, text))
		fail(path);
}

static void *memory(long length, long flags)
{
	long at = call(MMAP, 0, length, READ_WRITE, flags | ANONYMOUS, -1, 0);

	if (at < 0 && at > -4096)
		fail("no memory");
	return (void *)at;
}

static void thread(void (*code)(long), long argument)
{
	word *stack = (word *)((char *)memory(STACK, OWN) + STACK) - 2;

	stack[0] = (word)code;
	stack[1] = (word)argument;
	if (starts(THREAD, stack) <= 0)
		fail("no thread");
}

static long child(void)
{
	long made = starts(SIGCHLD, 0);

	if (made < 0)
		fail("no program");
	return made;
}

/* A program of the container's: it asks the kernel for nothing. */
static void computes(long which)
{
	for (;;)
		__atomic_add_fetch(&shared->turns[which][0], 1, __ATOMIC_RELAXED);
}

/* Another one: it starts programs whose threads run as their process ends. */
static void comes_and_goes(void)
{
	long made;

	while (!shared->over) {
		made = child();
		if (!made) {
			thread(computes, MOST - 1);
			thread(computes, MOST - 1);
			call(EXIT_ALL, 0, 0, 0, 0, 0, 0);
		}
		call(WAIT, made, 0, 0, 0, 0, 0);
	}
	call(EXIT_ALL, 0, 0, 0, 0, 0, 0);
}

/* On `processor` alone: whether the changes go on. The first one that finds they do not has the kernel tell. */
static void looks(int processor)
{
	word mask = 1UL << processor;

	call(SETAFFINITY, 0, sizeof(mask), (long)&mask, 0, 0, 0);
	while (!shared->over) {
		sleeps(500 * MILLISECOND);
		if (shared->over || now() - shared->changed < LATE)
			continue;
		if (__atomic_exchange_n(&shared->told, 1, __ATOMIC_SEQ_CST))
			break;
		say_number("shares: no change for long, as seen from processor ", processor, "\n");
		/* All processors, twice: what stands still is at the same both times. Then what waits, and all. */
		writes("/proc/sysrq-trigger", "l");
		sleeps(SECOND);
		writes("/proc/sysrq-trigger", "l");
		writes("/proc/sysrq-trigger", "w");
		writes("/proc/sysrq-trigger", "t");
		sleeps(SECOND);
		say("shares: failed: a change of the share did not end\n");
		/* Not by the end of the first program, which may never hear of it. */
		writes("/proc/sysrq-trigger", "c");
		break;
	}
	call(EXIT_ALL, 0, 0, 0, 0, 0, 0);
}

static int bits(word mask)
{
	int count = 0;

	for (; mask; mask &= mask - 1)
		count++;
	return count;
}

static word turns_of(int programs)
{
	word all = 0;
	int which;

	for (which = 0; which < programs; which++)
		all += shared->turns[which][0];
	return all;
}

void begin(void);
void begin(void)
{
	/* Half a processor, as in Docker's test; a period that ends all the time; and one with hardly a share. */
	static const char *const shares[] = {
		"50000 100000", "max 100000", "2000 5000", "max 100000", "1000 100000", "150000 100000",
	};
	long made[MOST], begun, longest = 0, took;
	int processors, programs, which, at;
	word mask = 0, before;

	shared = memory(sizeof(struct shared), SHARED);
	call(MOUNT, (long)"proc", (long)"/proc", (long)"proc", 0, 0, 0);
	if (call(MOUNT, (long)"cgroup2", (long)"/host", (long)"cgroup2", 0, 0, 0))
		fail("no cgroups");
	must_write("/host/cgroup.subtree_control", "+cpu");
	if (call(MKDIRAT, HERE, (long)"/host/a", 0755, 0, 0, 0))
		fail("no cgroup of its own");
	call(GETAFFINITY, 0, sizeof(mask), (long)&mask, 0, 0, 0);
	processors = bits(mask);
	say_number("shares: ", processors, " processors\n");
	shared->changed = now();
	for (which = 0; which < processors && which < MOST; which++)
		if (!child())
			looks(which);
	/* More of them than processors, so that each of those has one to take away and to give back. */
	programs = processors < MOST / 2 ? processors : MOST / 2;
	for (which = 0; which < programs; which++) {
		made[which] = child();
		if (!made[which]) {
			must_write("/host/a/cgroup.procs", "0");
			for (at = 1; at < THREADS; at++)
				thread(computes, which);
			__atomic_add_fetch(&shared->begun, 1, __ATOMIC_SEQ_CST);
			computes(which);
		}
	}
	if (!child()) {
		must_write("/host/a/cgroup.procs", "0");
		comes_and_goes();
	}
	while (shared->begun < programs)
		sleeps(MILLISECOND);
	for (at = 0; at < CHANGES; at++) {
		begun = now();
		must_write("/host/a/cpu.max", shares[at % (sizeof(shares) / sizeof(*shares))]);
		took = now() - begun;
		if (took > longest)
			longest = took;
		shared->changed = now();
		/* Some follow at once, and some let a period or two end. */
		if (at % 4 == 3)
			sleeps((at % 16 == 15 ? 20 : 3) * MILLISECOND);
	}
	/* All go on when nothing holds them any more. */
	must_write("/host/a/cpu.max", "max 100000");
	for (which = 0; which < programs; which++) {
		before = shared->turns[which][0];
		for (at = 0; at < 2000 && shared->turns[which][0] == before; at++)
			sleeps(MILLISECOND);
		if (shared->turns[which][0] == before)
			fail("a program did not go on once it had its share");
		shared->changed = now();
	}
	/* And with a share of half a processor they have little of what they had. */
	before = turns_of(programs);
	sleeps(SECOND);
	took = (long)(turns_of(programs) - before);
	must_write("/host/a/cpu.max", "50000 100000");
	shared->changed = now();
	sleeps(SECOND / 2);
	before = turns_of(programs);
	sleeps(SECOND);
	before = turns_of(programs) - before;
	shared->changed = now();
	say_number("shares: the longest change took ", longest / 1000, " us\n");
	say_number("shares: with half a processor they had ", (long)(before * 100 / (word)(took ? took : 1)),
		   " percent of what they had with all\n");
	if (processors > 1 && before * 4 > (word)took * 3)
		fail("the share held nobody");
	shared->over = 1;
	for (which = 0; which < programs; which++)
		call(KILL, made[which], 9, 0, 0, 0, 0);
	say("shares: every change ended, and every program went on\n");
	call(REBOOT, 0xfee1dead, 672274793, 0x4321fedc, 0, 0, 0);
	fail("the end");
}
