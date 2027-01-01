// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Programs that map much of a file, write to some of it, move memory, fork and end, while the kernel is told again
 * and again that the host's memory is short (hosted_shortage_again=, arch/hosted/mm/shortage.c) and drops the
 * pages of files that they have mapped.
 *
 * It is the first program of a kernel of its own (rdinit=/shortage), which .github/scripts/kernel/shortage.sh runs.
 * It makes a file on the ext4 of the guest's data, whose every page says which one it is. Each of WORKERS processes
 * has the file mapped for as long as it lives, and THREADS threads that read it here and there. Meanwhile its first
 * thread goes round:
 *
 * - it maps a part of the file for itself, reads all of it, and writes to every seventh page;
 * - it fills new memory and moves it to other addresses, as a collector of garbage does;
 * - it forks a child that finds all of that as it was, writes to it and ends;
 * - it finds its own as it was, and unmaps it.
 *
 * A page that is not as it was says so, with where it is. After ROUNDS rounds a worker ends and another begins, so
 * that whole address spaces go too. The run is TIME long.
 *
 * It uses no library (cost.c says how it is built). It powers off when all was as it should be, and ends with
 * status 1 otherwise, at which the kernel panics.
 */

typedef unsigned long word;

#define AT_CWD (-100)
#define DISK 0060600
#define DATA_DISK 0x10302	/* 259:2 */
#define PAGE 4096UL
#define WORDS (PAGE / sizeof(word))
#define FILE_PAGES 12288UL	/* 48 MiB */
#define PART_PAGES 2048UL
#define NEW_PAGES 512UL
#define WORKERS 24
#define THREADS 2
#define ROUNDS 12
#define SECOND 1000000000L
#define TIME (300 * SECOND)

#define READ_ONLY 1
#define READ_WRITE 3
#define MAP_PRIVATE 2
#define MAP_OWN 0x22		/* MAP_PRIVATE | MAP_ANONYMOUS */
#define MAY_MOVE 1
#define OPEN_NEW 0102		/* O_CREAT | O_RDWR */
#define REAL_TIME 1		/* CLOCK_MONOTONIC */
#define SIGCHLD 17
#define ENDS 7
/* CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD | CLONE_SYSVSEM */
#define THREAD 0x50f00

#if defined(__x86_64__)

enum { WRITE = 1, MMAP = 9, MUNMAP = 11, MREMAP = 25, CLONE = 56, WAIT = 61, FSYNC = 74, MOUNT = 165, REBOOT = 169,
       CLOCK_GETTIME = 228, EXIT_ALL = 231, OPENAT = 257, MKDIRAT = 258, MKNODAT = 259 };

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

/* A new thread calls `runs`, which never returns, on the stack that ends at `stack`. */
static long thread(void (*runs)(void), word stack)
{
	register long r10 __asm__("r10") = 0;
	register long r8 __asm__("r8") = 0;
	long result;

	__asm__ volatile("syscall\n"
			 "	testq %%rax, %%rax\n"
			 "	jnz 1f\n"
			 "	xorl %%ebp, %%ebp\n"
			 "	callq *%[runs]\n"
			 "	ud2\n"
			 "1:"
			 : "=a" (result)
			 : "a" ((long)CLONE), "D" ((long)THREAD), "S" (stack), "d" (0L), "r" (r10), "r" (r8),
			   [runs] "b" (runs)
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

enum { MKNODAT = 33, MKDIRAT = 34, MOUNT = 40, OPENAT = 56, WRITE = 64, FSYNC = 82, EXIT_ALL = 94, CLOCK_GETTIME = 113,
       REBOOT = 142, MUNMAP = 215, MREMAP = 216, CLONE = 220, MMAP = 222, WAIT = 260 };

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

/* As above. */
static long thread(void (*runs)(void), word stack)
{
	register long x8 __asm__("x8") = CLONE;
	register long x0 __asm__("x0") = THREAD;
	register long x1 __asm__("x1") = (long)stack;
	register long x2 __asm__("x2") = 0;
	register long x3 __asm__("x3") = 0;
	register long x4 __asm__("x4") = 0;
	register long x19 __asm__("x19") = (long)runs;

	__asm__ volatile("svc #0\n"
			 "	cbnz x0, 1f\n"
			 "	mov x29, #0\n"
			 "	blr x19\n"
			 "	brk #1\n"
			 "1:"
			 : "+r" (x0)
			 : "r" (x8), "r" (x1), "r" (x2), "r" (x3), "r" (x4), "r" (x19) : "memory");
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

static void say_number(const char *before, word number, const char *after)
{
	char digits[24];
	word at = sizeof(digits);

	digits[--at] = 0;
	do
		digits[--at] = (char)('0' + number % 10);
	while (number /= 10);
	say(before);
	say(digits + at);
	say(after);
}

static void end(long status)
{
	for (;;)
		call(EXIT_ALL, status, 0, 0, 0, 0, 0);
}

static long must(long result, const char *what)
{
	/* An address of a mapping is no error, and an error is a small number below 0. */
	if ((word)result < (word)-4095)
		return result;
	say("shortage: failed: ");
	say(what);
	say_number(", error ", (word)-result, "\n");
	end(1);
	return 0;
}

static long now(void)
{
	long time[2] = { 0, 0 };

	must(call(CLOCK_GETTIME, REAL_TIME, (long)time, 0, 0, 0, 0), "a clock");
	return time[0] * SECOND + time[1];
}

/* What the first and the last word of page `page` of the file have. */
static word of_file(word page)
{
	return page * 0x9e3779b97f4a7c15UL | 1;
}

/* And of a page that is a worker's own. */
static word of_own(word page, word round)
{
	return (page + 1) * 0xc2b2ae3d27d4eb4fUL ^ round << 1;
}

static void put(volatile word *page, word value)
{
	page[0] = value;
	page[WORDS - 1] = value;
}

static void expect(const volatile word *page, word value, const char *what, word number)
{
	word first = page[0], last = page[WORDS - 1];

	if (first == value && last == value)
		return;
	say("shortage: failed: ");
	say(what);
	say_number(": page ", number, "");
	say_number(" at ", (word)page, "");
	say_number(" has ", first, "");
	say_number(" and ", last, "");
	say_number(" in place of ", value, "\n");
	end(1);
}

/* The file as all threads of the process have it mapped. */
static const word *whole;
static word numbers;

/* A thread that reads the file here and there for as long as its process lives. */
static __attribute__((noreturn)) void reads(void)
{
	word next = __atomic_add_fetch(&numbers, 1, __ATOMIC_RELAXED) * 0x2545f4914f6cdd1dUL;

	for (;;) {
		word page;

		next = next * 6364136223846793005UL + 1442695040888963407UL;
		page = (next >> 33) % FILE_PAGES;
		expect(whole + page * WORDS, of_file(page), "a page of the file that a thread reads", page);
	}
}

static long wait_for(long child)
{
	int status = 0;

	must(call(WAIT, child, (long)&status, 0, 0, 0, 0), "a child, to wait for");
	return status;
}

/* What a worker has mapped for itself in a round. */
struct own {
	word *part, *moved;
	word from, round;
};

static void look(const struct own *own, const char *part, const char *moved)
{
	word page;

	for (page = 0; page < PART_PAGES; page++)
		expect(own->part + page * WORDS,
		       page % 7 ? of_file(own->from + page) : of_own(page, own->round), part, own->from + page);
	for (page = 0; page < NEW_PAGES; page++)
		expect(own->moved + page * WORDS, of_own(page, own->round), moved, page);
}

static __attribute__((noreturn)) void works(long file, word worker)
{
	word round, page, at;

	whole = (const word *)must(call(MMAP, 0, FILE_PAGES * PAGE, READ_ONLY, MAP_PRIVATE, file, 0), "the file");
	for (at = 0; at < THREADS; at++) {
		word stack = (word)must(call(MMAP, 0, 4 * PAGE, READ_WRITE, MAP_OWN, -1, 0), "a stack");

		must(thread(reads, stack + 4 * PAGE), "a thread");
	}
	for (round = 0; round < ROUNDS; round++) {
		struct own own = { .round = worker * ROUNDS + round };
		word *made;
		long child;

		own.from = own.round * 1021 % (FILE_PAGES - PART_PAGES);
		own.part = (word *)must(call(MMAP, 0, PART_PAGES * PAGE, READ_WRITE, MAP_PRIVATE, file,
					     (long)(own.from * PAGE)), "a part of the file");
		for (page = 0; page < PART_PAGES; page++) {
			expect(own.part + page * WORDS, of_file(own.from + page), "a page of the file",
			       own.from + page);
			if (page % 7 == 0)
				put(own.part + page * WORDS, of_own(page, own.round));
		}
		made = (word *)must(call(MMAP, 0, NEW_PAGES * PAGE, READ_WRITE, MAP_OWN, -1, 0), "new memory");
		for (page = 0; page < NEW_PAGES; page++)
			put(made + page * WORDS, of_own(page, own.round));
		/* A part first, so that it is moved by its entries, and to where nothing is. */
		own.moved = (word *)must(call(MMAP, 0, NEW_PAGES * PAGE, READ_WRITE, MAP_OWN, -1, 0), "a place");
		for (page = 0; page < NEW_PAGES; page += NEW_PAGES / 8)
			must(call(MREMAP, (long)(made + page * WORDS), NEW_PAGES / 8 * PAGE, NEW_PAGES / 8 * PAGE,
				  MAY_MOVE | 2, (long)(own.moved + page * WORDS), 0), "memory, to move");
		child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "a child");
		if (!child) {
			look(&own, "a page of the file in a child", "a page that moved, in a child");
			for (page = 0; page < PART_PAGES; page += 3)
				put(own.part + page * WORDS, ~0UL);
			for (page = 0; page < NEW_PAGES; page += 3)
				put(own.moved + page * WORDS, ~0UL);
			end(ENDS);
		}
		look(&own, "a page of the file beside a child", "a page that moved, beside a child");
		if (wait_for(child) != ENDS << 8)
			must(-1, "a child did not end as it should");
		look(&own, "a page of the file after a child", "a page that moved, after a child");
		must(call(MUNMAP, (long)own.part, PART_PAGES * PAGE, 0, 0, 0, 0), "to unmap");
		must(call(MUNMAP, (long)own.moved, NEW_PAGES * PAGE, 0, 0, 0, 0), "to unmap");
	}
	end(ENDS);
	__builtin_unreachable();
}

static void make(long file)
{
	static word pages[16 * WORDS];
	word page, at;

	for (page = 0; page < FILE_PAGES; page += 16) {
		for (at = 0; at < 16; at++)
			put(pages + at * WORDS, of_file(page + at));
		if (must(call(WRITE, file, (long)pages, sizeof(pages), 0, 0, 0), "the file, to write") !=
		    sizeof(pages))
			must(-1, "the file was not written whole");
	}
	must(call(FSYNC, file, 0, 0, 0, 0, 0), "the file, to sync");
}

__attribute__((used)) void begin(void)
{
	word begun = 0, ended = 0;
	long file, began;

	must(call(MKDIRAT, AT_CWD, (long)"/data", 0700, 0, 0, 0), "a folder");
	must(call(MKNODAT, AT_CWD, (long)"/dev/shortage-data", DISK, DATA_DISK, 0, 0), "a node");
	must(call(MOUNT, (long)"/dev/shortage-data", (long)"/data", (long)"ext4", 0, 0, 0), "the ext4 of the data");
	file = must(call(OPENAT, AT_CWD, (long)"/data/pages", OPEN_NEW, 0600, 0, 0), "a file");
	make(file);
	say("shortage: begins\n");
	began = now();
	for (;;) {
		int more = now() - began < TIME;

		while (more && begun - ended < WORKERS) {
			long worker = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "a worker");

			if (!worker)
				works(file, begun);
			begun++;
		}
		if (begun == ended)
			break;
		if (wait_for(-1) != ENDS << 8)
			must(-1, "a worker did not end as it should");
		if (++ended % WORKERS == 0)
			say_number("shortage: ", ended, " workers are through\n");
	}
	say_number("shortage: every page was as it should be, in ", ended, " workers\n");
	call(REBOOT, 0xfee1dead, 672274793, 0x4321fedc, 0, 0, 0);
	end(1);
}
