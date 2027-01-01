// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Programs whose calls go through many filters, while others have their processors interrupted all the time. A
 * filter is code that the kernel made (arch/hosted/net/bpf_jit.c), and a thread that is interrupted there goes on
 * in the kernel's process, at any of its instructions.
 *
 * It is the first program of a kernel of its own (rdinit=/filters), which .github/scripts/kernel/filters.sh runs
 * once for each way that such code has to return.
 *
 * It uses no library (cost.c says how it is built). It powers off when all is as it should be, and ends with
 * status 1 otherwise, at which the kernel panics.
 */

typedef unsigned long word;

#define FILTERS 64
#define CALLERS 12
#define SLEEPERS 12
#define SECONDS 10
#define SECOND 1000000000L
#define SIGCHLD 17
#define REFUSED 0x5e4e7da7L	/* the first argument that the filters refuse */
#define EPERM 1

struct step {
	unsigned short code;
	unsigned char yes, no;
	unsigned int value;
};

#if defined(__x86_64__)

enum { GETPID = 39, WRITE = 1, NANOSLEEP = 35, CLONE = 56, WAIT = 61, REBOOT = 169, CLOCK_GETTIME = 228,
       EXIT_ALL = 231, SECCOMP = 317 };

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
"	ud2\n");

#elif defined(__aarch64__)

enum { WRITE = 64, EXIT_ALL = 94, NANOSLEEP = 101, CLOCK_GETTIME = 113, REBOOT = 142, GETPID = 172, CLONE = 220,
       WAIT = 260, SECCOMP = 277 };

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
"	brk #1\n");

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

static void fail(const char *what)
{
	say("filters: failed: ");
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

/*
 * What it says depends on an argument, so that the kernel runs it at each call: it does not run one that lets a
 * call through whatever comes with it.
 */
static void filter(void)
{
	static const struct step steps[] = {
		{ 0x20, 0, 0, 16 },			/* the lower half of the first argument */
		{ 0x15, 0, 1, REFUSED },		/* is it this one? */
		{ 0x06, 0, 0, 0x00050000 | EPERM },	/* SECCOMP_RET_ERRNO */
		{ 0x06, 0, 0, 0x7fff0000 },		/* SECCOMP_RET_ALLOW */
	};
	struct {
		unsigned short count;
		const struct step *steps;
	} given = { sizeof(steps) / sizeof(steps[0]), steps };

	/* SECCOMP_SET_MODE_FILTER */
	if (call(SECCOMP, 1, 0, (long)&given, 0, 0, 0))
		fail("a filter");
}

static long child(void)
{
	long made = call(CLONE, SIGCHLD, 0, 0, 0, 0, 0);

	if (made < 0)
		fail("no program");
	return made;
}

static void calls_until(long end)
{
	long own = call(GETPID, 0, 0, 0, 0, 0, 0);
	int round;

	while (now() < end) {
		for (round = 0; round < 64; round++) {
			if (call(GETPID, round, 0, 0, 0, 0, 0) != own)
				fail("a call that the filters let through has another answer");
			if (call(GETPID, REFUSED, 0, 0, 0, 0, 0) != -EPERM)
				fail("a call that the filters refuse was made");
		}
	}
	call(EXIT_ALL, 0, 0, 0, 0, 0, 0);
}

/* Each time that it wakes, a processor has to leave what it does. */
static void sleeps_until(long end)
{
	long time[2] = { 0, 50000 };

	while (now() < end)
		if (call(NANOSLEEP, (long)time, 0, 0, 0, 0, 0))
			fail("a sleep");
	call(EXIT_ALL, 0, 0, 0, 0, 0, 0);
}

void begin(void);
void begin(void)
{
	int one, status;
	long end;

	for (one = 0; one < FILTERS; one++)
		filter();
	end = now() + SECONDS * SECOND;
	for (one = 0; one < CALLERS; one++)
		if (!child())
			calls_until(end);
	for (one = 0; one < SLEEPERS; one++)
		if (!child())
			sleeps_until(end);
	for (one = 0; one < CALLERS + SLEEPERS; one++)
		if (call(WAIT, -1, (long)&status, 0, 0, 0, 0) <= 0 || status)
			fail("a program did not end as it should");
	say("filters: every call had its answer\n");
	call(REBOOT, 0xfee1dead, 672274793, 0x4321fedc, 0, 0, 0);
	fail("the end");
}
