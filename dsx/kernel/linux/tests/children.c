// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Many children of one program, one after another, each find only what is their own, whatever process of
 * the host's runs them (arch/hosted/mm/leave.c): new memory is zeros, and the time a child ran begins at
 * its own beginning. Each tells its maker how it ended.
 *
 * It is the first program of a kernel of its own (rdinit=/children), which
 * .github/scripts/kernel/children.sh runs. The host gives the process of a child that ended to the next
 * one. Some children are ended by a signal and some become another user: theirs go to nobody. There are
 * four kinds in turn (HOWS): a copy of its maker, a copy that runs a program, one that shares its
 * maker's memory until it does, as most programs start others, and a copy that starts two programs itself, as a
 * shell does: a copy of its own, with which it shares pages for a while, and one that has its memory meanwhile and
 * so is a second thread in its process. Each kind says when it begins, so that
 * whoever reads what is said knows for which of them the host had a process.
 *
 * Before the children it runs itself again EXECS times. Each run is a new address space in the same process
 * of the host's, which has all that the last one was given, and reads its first page from a file.
 *
 * It uses no library (cost.c says how it is built). It powers off when all is as it should be, and ends
 * with status 1 otherwise, at which the kernel panics.
 */

typedef unsigned long word;

#define CHILDREN 14		/* of each kind */
#define EXECS 30
/* How long all of those may take. One takes a few milliseconds. */
#define EXECS_TAKE (20 * 1000 * MILLISECOND)
#define PAGES 16
#define PAGE 4096UL
#define PATTERN 0x5ec4e7da7a5ec4e7UL
#define READ_WRITE 3
#define MAP_OWN 0x22		/* MAP_PRIVATE | MAP_ANONYMOUS */
#define REAL_TIME 1		/* CLOCK_MONOTONIC */
#define PROCESS_TIME 2		/* CLOCK_PROCESS_CPUTIME_ID */
#define MILLISECOND 1000000L
/* How long each child runs, and before when it has to begin by its own clock. */
#define RUNS (50 * MILLISECOND)
#define BEGINS (40 * MILLISECOND)
#define SIGKILL 9
#define SIGCHLD 17
#define SHARES 0x4100		/* CLONE_VM | CLONE_VFORK */
#define OTHER_USER 10001

/* How a child comes to be. */
enum { COPY, COPY_RUNS, RUNS_ALONE, COPY_STARTS, HOWS };

#if defined(__x86_64__)

enum { WRITE = 1, MMAP = 9, GETPID = 39, CLONE = 56, EXECVE = 59, WAIT = 61, KILL = 62, SETRESUID = 117, REBOOT = 169,
       CLOCK_GETTIME = 228, EXIT_ALL = 231 };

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
"	movq %rsp, %rdi\n"
"	andq $-16, %rsp\n"
"	call begin\n"
"	ud2\n");

#elif defined(__aarch64__)

enum { WRITE = 64, EXIT_ALL = 94, CLOCK_GETTIME = 113, KILL = 129, REBOOT = 142, SETRESUID = 147,
       GETPID = 172, CLONE = 220, EXECVE = 221, MMAP = 222, WAIT = 260 };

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
"	mov x0, sp\n"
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

static void end(long status)
{
	for (;;)
		call(EXIT_ALL, status, 0, 0, 0, 0, 0);
}

static void fail(const char *what)
{
	say("children: failed: ");
	say(what);
	say("\n");
	end(1);
}

/* What `clock` says, in nanoseconds. */
static long reads(long clock)
{
	long now[2] = { 0, 0 };

	if (call(CLOCK_GETTIME, clock, (long)now, 0, 0, 0, 0))
		fail("a clock");
	return now[0] * 1000 * MILLISECOND + now[1];
}

/* How long this process ran, in nanoseconds. */
static long ran(void)
{
	return reads(PROCESS_TIME);
}

/*
 * The first argument of a run by this program is '+', which run it is, and when the first one began, in
 * digits that are letters from 'a' on, of four bits each, the lowest first.
 */
static void runs_again(const char *said)
{
	char text[2 + 2 * sizeof(long)], *arguments[2] = { text, 0 }, *none = 0;
	long run = 0, began = 0;
	word at;

	if (said && said[0] == '+') {
		run = said[1] - 'a';
		for (at = 0; said[2 + at]; at++)
			began |= (long)(said[2 + at] - 'a') << 4 * at;
	} else {
		began = reads(REAL_TIME);
	}
	if (run == EXECS) {
		if (reads(REAL_TIME) - began > EXECS_TAKE)
			fail("the runs one after another took too long");
		say("children: a program ran itself again and again\n");
		return;
	}
	text[0] = '+';
	text[1] = (char)('a' + run + 1);
	/* The last digit of a time is 0 for 36 years. */
	for (at = 0; at < sizeof(text) - 3; at++)
		text[2 + at] = (char)('a' + (began >> 4 * at & 15));
	text[sizeof(text) - 1] = 0;
	call(EXECVE, (long)"/children", (long)arguments, (long)&none, 0, 0, 0);
	fail("no run of itself");
}

/*
 * A child that runs `path` at once, made with `flags`. It may have the stack of its maker, which goes on
 * with it later, so nothing is written there: all of it is in registers.
 */
static long starts(long flags, const char *path, char **arguments, char **environment)
{
#if defined(__x86_64__)
	register long r10 __asm__("r10") = 0;
	register long r8 __asm__("r8") = 0;
	register const char *r12 __asm__("r12") = path;
	register char **r13 __asm__("r13") = arguments;
	register char **r14 __asm__("r14") = environment;
	long result = CLONE;

	__asm__ volatile("	syscall\n"
			 "	testq %%rax, %%rax\n"
			 "	jnz 1f\n"
			 "	movl %[execve], %%eax\n"
			 "	movq %%r12, %%rdi\n"
			 "	movq %%r13, %%rsi\n"
			 "	movq %%r14, %%rdx\n"
			 "	syscall\n"
			 "	movl %[exit], %%eax\n"
			 "	movl $127, %%edi\n"
			 "	syscall\n"
			 "	ud2\n"
			 "1:\n"
			 : "+a" (result)
			 : "D" (flags), "S" (0L), "d" (0L), "r" (r10), "r" (r8), "r" (r12), "r" (r13),
			   "r" (r14), [execve] "i" (EXECVE), [exit] "i" (EXIT_ALL)
			 : "rcx", "r11", "memory", "cc");
	return result;
#else
	register long x8 __asm__("x8") = CLONE;
	register long x0 __asm__("x0") = flags;
	register long x1 __asm__("x1") = 0;
	register long x2 __asm__("x2") = 0;
	register long x3 __asm__("x3") = 0;
	register long x4 __asm__("x4") = 0;
	register const char *x20 __asm__("x20") = path;
	register char **x21 __asm__("x21") = arguments;
	register char **x22 __asm__("x22") = environment;

	__asm__ volatile("	svc #0\n"
			 "	cbnz x0, 1f\n"
			 "	mov x0, x20\n"
			 "	mov x1, x21\n"
			 "	mov x2, x22\n"
			 "	mov x8, %[execve]\n"
			 "	svc #0\n"
			 "	mov x0, #127\n"
			 "	mov x8, %[exit]\n"
			 "	svc #0\n"
			 "	brk #1\n"
			 "1:\n"
			 : "+r" (x0), "+r" (x8)
			 : "r" (x1), "r" (x2), "r" (x3), "r" (x4), "r" (x20), "r" (x21), "r" (x22),
			   [execve] "i" (EXECVE), [exit] "i" (EXIT_ALL)
			 : "memory", "cc");
	return x0;
#endif
}

/* What a child does that starts others, once it looked at the time. */
static void starts_two(void)
{
	static char text[] = "=", *arguments[2] = { text, 0 }, *none = 0;
	volatile word mine = PATTERN;
	long made;
	int status = -1;

	made = call(CLONE, SIGCHLD, 0, 0, 0, 0, 0);
	if (made == 0)
		end(mine == PATTERN ? 0 : 1);
	mine = 0;
	if (made < 0 || call(WAIT, made, (long)&status, 0, 0, 0, 0) != made || status)
		fail("a child's own copy");
	status = -1;
	made = starts(SIGCHLD | SHARES, "/children", arguments, &none);
	if (made < 0 || call(WAIT, made, (long)&status, 0, 0, 0, 0) != made || status)
		fail("a child's own program");
}

/* What one child does. Its maker expects `number` as its status, or its end by a signal. */
static void child(long number, int starts)
{
	volatile word *memory;
	long result;
	word at;

	if (ran() >= BEGINS)
		fail("a child began with the time of another");
	if (starts)
		starts_two();
	result = call(MMAP, 0, PAGES * PAGE, READ_WRITE, MAP_OWN, -1, 0);
	if (result < 0)
		fail("no memory");
	memory = (volatile word *)result;
	for (at = 0; at < PAGES * PAGE / sizeof(word); at++) {
		if (memory[at])
			fail("a child found what another wrote");
		memory[at] = PATTERN + (word)number;
	}
	while (ran() < RUNS)
		;
	if (number % 8 == 0)
		call(KILL, call(GETPID, 0, 0, 0, 0, 0, 0), SIGKILL, 0, 0, 0, 0);
	if (number % 8 == 3 && call(SETRESUID, OTHER_USER, OTHER_USER, OTHER_USER, 0, 0, 0))
		fail("another user");
	end(number);
}

void begin(const word *stack);
void begin(const word *stack)
{
	/* How many arguments there are, and then where each is. */
	const char *said = stack[0] ? (const char *)stack[1] : 0;
	char text[3] = { '-', 0, 0 }, *arguments[2] = { text, 0 }, *none = 0;
	long number;

	/* The program that a child runs: which child it is. */
	if (said && said[0] == '-')
		child(said[1] - '0', 0);
	/* The program that such a child starts itself. */
	if (said && said[0] == '=')
		end(0);
	runs_again(said);
	for (number = 2; number < 2 + HOWS * CHILDREN; number++) {
		int status = -1;
		long how = (number - 2) / CHILDREN, made;

		if ((number - 2) % CHILDREN == 0)
			say(how == COPY	    ? "children: copies\n" :
			    how == COPY_RUNS ? "children: copies that run a program\n" :
			    how == RUNS_ALONE ? "children: programs without a copy\n" :
						"children: copies that start two programs\n");
		text[1] = (char)('0' + number);
		if (how == COPY || how == COPY_STARTS)
			made = call(CLONE, SIGCHLD, 0, 0, 0, 0, 0);
		else
			made = starts(how == COPY_RUNS ? SIGCHLD : SIGCHLD | SHARES, "/children",
				      arguments, &none);

		if (made == 0)
			child(number, how == COPY_STARTS);
		if (made < 0)
			fail("no child");
		if (call(WAIT, made, (long)&status, 0, 0, 0, 0) != made)
			fail("a child nobody heard of again");
		if (status != (number % 8 == 0 ? SIGKILL : (int)number << 8))
			fail("a child ended in another way");
	}
	say("children: each child had only what was its own\n");
	call(REBOOT, 0xfee1dead, 672274793, 0x4321fedc, 0, 0, 0);
	end(1);
}
