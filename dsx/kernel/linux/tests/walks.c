// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * New memory that a program writes from one end to the other comes in runs (arch/hosted/mm/walks.c), and is
 * all the same as if each page had come by itself: it is zeros, a fork, a change of what may be done with a
 * part, a part that goes and what the kernel reads or writes there do as they do with any page, and memory
 * that is touched here and there does not grow.
 *
 * /proc/self/pagemap says which pages are there, as the guest's tables have them. That is what the checks of how
 * much there is go by. mincore() is another matter: the kernel of a Linux host answers it by what it has.
 *
 * It is the first program of a kernel of its own (rdinit=/walks), which .github/scripts/kernel/walks.sh runs.
 * It uses no library (cost.c says how it is built). It powers off when all is as it should be, and ends with
 * status 1 otherwise, at which the kernel panics.
 */

typedef unsigned long word;

#define PAGE 4096UL
#define MIB (256 * PAGE)
#define READ_ONLY 1
#define READ_WRITE 3
#define MAP_OWN 0x22		/* MAP_PRIVATE | MAP_ANONYMOUS */
#define MAP_THERE 0x32		/* the same and MAP_FIXED */
#define NOT_NEEDED 4		/* MADV_DONTNEED */
#define EFAULT 14
#define SIGCHLD 17
#define AT_CWD (-100)
#define SECOND 1000000000UL

/* What a walk may bring that is not used: a quarter of what was written, and no more than this. */
#define MOST_UNUSED (512UL)
/* How long the kernel may take to have back what a program at rest did not use. */
#define REST_TAKES (10 * SECOND)

#if defined(__x86_64__)

enum { READ = 0, WRITE = 1, CLOSE = 3, MMAP = 9, MPROTECT = 10, MUNMAP = 11, PREAD = 17, PWRITE = 18, SCHED_YIELD = 24,
       MADVISE = 28, CLONE = 56, WAIT = 61, FTRUNCATE = 77, MOUNT = 165, REBOOT = 169,
       CLOCK_GETTIME = 228, EXIT_ALL = 231, OPENAT = 257, MEMFD = 319, IOCTL = 16, USERFAULTFD = 323 };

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

enum { MOUNT = 40, FTRUNCATE = 46, OPENAT = 56, CLOSE = 57, READ = 63, WRITE = 64, PREAD = 67, PWRITE = 68, EXIT_ALL = 94,
       CLOCK_GETTIME = 113, SCHED_YIELD = 124, REBOOT = 142, MUNMAP = 215, CLONE = 220, MMAP = 222,
       MPROTECT = 226, MADVISE = 233, WAIT = 260, MEMFD = 279, IOCTL = 29, USERFAULTFD = 282 };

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

static void say_number(word number)
{
	char digits[21];
	word at = sizeof(digits) - 1;

	digits[at] = 0;
	do {
		digits[--at] = (char)('0' + number % 10);
		number /= 10;
	} while (number);
	say(digits + at);
}

static void end(long status)
{
	for (;;)
		call(EXIT_ALL, status, 0, 0, 0, 0, 0);
}

static void fail(const char *what)
{
	say("walks: failed: ");
	say(what);
	say("\n");
	end(1);
}

static long must(long result, const char *what)
{
	if (result < 0 && result >= -4095)
		fail(what);
	return result;
}

static word now(void)
{
	word at[2] = { 0, 0 };

	must(call(CLOCK_GETTIME, 1, (long)at, 0, 0, 0, 0), "the clock");
	return at[0] * SECOND + at[1];
}

static char *map(word pages)
{
	return (char *)must(call(MMAP, 0, (long)(pages * PAGE), READ_WRITE, MAP_OWN, -1, 0), "no memory");
}

static void unmap(char *pages, word count)
{
	must(call(MUNMAP, (long)pages, (long)(count * PAGE), 0, 0, 0, 0), "munmap");
}

/* How many of the `count` pages from `pages` on are there. */
static word there(const char *pages, word count)
{
	static word is[2048];
	word most = sizeof(is) / sizeof(is[0]), at, page, sum = 0;
	/* Whoever opens it is told of its own memory, so a child opens it anew. */
	long map = must(call(OPENAT, AT_CWD, (long)"/proc/self/pagemap", 0, 0, 0, 0), "no /proc/self/pagemap");

	for (at = 0; at < count; at += most) {
		word some = count - at < most ? count - at : most;

		if (call(PREAD, map, (long)is, (long)(some * sizeof(is[0])),
			 (long)(((word)pages / PAGE + at) * sizeof(is[0])), 0, 0) != (long)(some * sizeof(is[0])))
			fail("/proc/self/pagemap ended early");
		/* The highest bit: the page is there. */
		for (page = 0; page < some; page++)
			sum += is[page] >> 63;
	}
	must(call(CLOSE, map, 0, 0, 0, 0, 0), "close");
	return sum;
}

/* What the page `at` has at its first and its last word once it was written. */
static word mark(word at)
{
	return 0x5ec4e700000000UL + at;
}

static void writes(char *pages, word from, word to)
{
	for (; from < to; from++) {
		((volatile word *)(pages + from * PAGE))[0] = mark(from);
		((volatile word *)(pages + from * PAGE))[PAGE / sizeof(word) - 1] = mark(from);
	}
}

static void has(const char *pages, word from, word to, int written, const char *what)
{
	for (; from < to; from++) {
		const volatile word *page = (const volatile word *)(pages + from * PAGE);
		word at, wants = written ? mark(from) : 0;

		if (page[0] != wants || page[PAGE / sizeof(word) - 1] != wants)
			fail(what);
		for (at = 1; at < PAGE / sizeof(word) - 1; at++)
			if (page[at])
				fail(what);
	}
}

static void in_order(void)
{
	word all = 32 * MIB / PAGE, written, unused = 0;
	char *pages = map(all);

	/* After each part, however far the walk has come. */
	for (written = 0; written < all / 2; written += 100) {
		word most = written / 4 < MOST_UNUSED ? written / 4 : MOST_UNUSED;
		word is = there(pages, all);

		if (is < written || is - written > most)
			fail("a walk brought more than it may");
		if (is - written > unused)
			unused = is - written;
		writes(pages, written, written + 100);
	}
	has(pages, 0, written, 1, "a walk's pages hold something else");
	has(pages, written, all, 0, "new memory is not zeros");
	unmap(pages, all);
	if (!unused)
		fail("a walk brought nothing");
	say("walks: of 16 MiB in order at most ");
	say_number(unused * 4);
	say(" KiB were there before they were used\n");
}

/* Pages that are not beside each other, forwards and backwards, and at each end of what a step may be. */
static void here_and_there(void)
{
	static const word apart[] = { 2, 16, 17, 64, 512 };
	word all = 64 * MIB / PAGE, which, at, touched;

	for (which = 0; which < sizeof(apart) / sizeof(apart[0]); which++) {
		char *pages = map(all);

		for (at = 0, touched = 0; at < all; at += apart[which], touched++)
			writes(pages, at, at + 1);
		if (there(pages, all) != touched)
			fail("memory that is touched here and there grew");
		unmap(pages, all);
	}
	{
		char *pages = map(all / 8);

		for (at = all / 8; at--;)
			if (at % 3)
				writes(pages, at, at + 1);
		if (there(pages, all / 8) != all / 8 - (all / 8 + 2) / 3)
			fail("memory that is written backwards grew");
		unmap(pages, all / 8);
	}
}

/*
 * Memory that is given back takes its walk with it. What is at the same addresses next is touched for the first
 * time, and one touch of it brings one page, also where the walk before would have gone on.
 */
static void starts_anew(void)
{
	word all = 32 * MIB / PAGE, used = all / 2, at, way;

	for (way = 0; way < 3; way++) {
		char *pages = map(all);
		word next;

		writes(pages, 0, used);
		/* The first page that is not there is where it goes on. */
		next = there(pages, all);
		if (way == 0) {
			unmap(pages, all);
			if (call(MMAP, (long)pages, (long)(all * PAGE), READ_WRITE, MAP_THERE, -1, 0) != (long)pages)
				fail("mmap where something was");
		} else if (way == 1) {
			must(call(MADVISE, (long)pages, (long)(all * PAGE), NOT_NEEDED, 0, 0, 0), "madvise");
		} else {
			/* Only its end: what is left of it does not reach there. */
			must(call(MADVISE, (long)(pages + (next - 100) * PAGE), 100 * PAGE, NOT_NEEDED, 0, 0, 0),
			     "madvise");
		}
		at = there(pages, all);
		writes(pages, next, next + 1);
		if (there(pages, all) != at + 1)
			fail("memory that went had more come in its place");
		has(pages, next + 1, all, 0, "memory in place of what went is not zeros");
		unmap(pages, all);
	}
}

/* Every word of the page but the first, which is the program's, is zero. */
static void rest_is_zeros(const char *pages, word count, const char *what)
{
	word at, in;

	for (at = 0; at < count; at++)
		for (in = 1; in < PAGE / sizeof(word); in++)
			if (((const word *)(pages + at * PAGE))[in])
				fail(what);
}

/*
 * The kernel had bytes of its own in memory that a program gets as new next. Whatever way a page goes to the
 * process, the program finds zeros there, as do the kernel when it reads it for the program, a child that
 * has it from its maker, and the next one that gets it as new.
 */
static void after_the_kernels(void)
{
	static const char what[] = "new memory held what the kernel had there before";
	static char half[PAGE] __attribute__((aligned(4096)));
	word count = 16 * MIB / PAGE, round, at, in;

	for (round = 0; round < 6; round++) {
		long file = must(call(MEMFD, (long)"had", 0, 0, 0, 0, 0), "memfd_create");
		char *pages;
		long child;
		int status = 0;

		for (in = 0; in < PAGE / sizeof(word); in++)
			((word *)half)[in] = 0xa5a5a5a5a5a5a5a5UL;
		for (at = 0; at < count; at++)
			if (call(PWRITE, file, (long)half, PAGE, (long)(at * PAGE), 0, 0) != (long)PAGE)
				fail("a file of memory took no page");
		must(call(CLOSE, file, 0, 0, 0, 0, 0), "close");

		pages = map(count);
		/* One by one from the end, so that no walk brings them, and then in order. */
		for (at = 0; at < count; at++)
			*(volatile word *)(pages + (round % 2 ? at : count - 1 - at) * PAGE) = at + 1;
		rest_is_zeros(pages, count, what);

		child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "clone");
		if (!child) {
			char *more = map(count / 4);

			rest_is_zeros(pages, count, what);
			for (at = 0; at < count / 4; at++)
				*(volatile word *)(more + at * PAGE) = 1;
			rest_is_zeros(more, count / 4, what);
			end(0);
		}
		if (call(WAIT, child, (long)&status, 0, 0, 0, 0) != child || status)
			fail(what);

		file = must(call(MEMFD, (long)"seen", 0, 0, 0, 0, 0), "memfd_create");
		for (at = 0; at < count; at += 61) {
			if (call(PWRITE, file, (long)(pages + at * PAGE), PAGE, 0, 0, 0) != (long)PAGE ||
			    call(PREAD, file, (long)half, PAGE, 0, 0, 0) != (long)PAGE)
				fail("a page did not go through a file");
			rest_is_zeros(half, 1, what);
		}
		must(call(CLOSE, file, 0, 0, 0, 0, 0), "close");
		unmap(pages, count);
	}
}

/*
 * What may be done with a program's own pages changes and changes back, between a fork and a write that
 * have the bytes elsewhere for a while. They are the same bytes each time.
 */
static void keeps_its_own(void)
{
	word count = 2 * MIB / PAGE, round, at;
	char *pages = map(count);

	for (at = 0; at < count; at++)
		*(volatile word *)(pages + at * PAGE) = at;
	for (round = 0; round < 64; round++) {
		must(call(MPROTECT, (long)pages, (long)(count * PAGE), READ_ONLY, 0, 0, 0), "mprotect");
		if (round % 8 == 3) {
			int status = 0;
			long child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "clone");

			if (!child) {
				for (at = 0; at < count; at++)
					if (*(volatile word *)(pages + at * PAGE) != at + round)
						end(1);
				end(0);
			}
			if (call(WAIT, child, (long)&status, 0, 0, 0, 0) != child || status)
				fail("a child had other bytes than its maker");
		}
		must(call(MPROTECT, (long)pages, (long)(count * PAGE), READ_WRITE, 0, 0, 0), "mprotect");
		for (at = 0; at < count; at++) {
			volatile word *one = (volatile word *)(pages + at * PAGE);

			if (*one != at + round)
				fail("a page lost its bytes as what may be done with it changed");
			*one = at + round + 1;
		}
	}
	rest_is_zeros(pages, count, "a page got bytes as what may be done with it changed");
	unmap(pages, count);
}

#define UFFD_USER_ONLY 1
#define UFFDIO_API 0xc018aa3fUL
#define UFFDIO_REGISTER 0xc020aa00UL
#define UFFDIO_COPY 0xc028aa03UL
#define ENOSYS 38

/*
 * A collector of garbage puts what it keeps together in one page and has the kernel fill new pages with that,
 * one after the other. Each has what was in the page as it was asked for, and not what came there next.
 */
static void fills_pages(void)
{
	word count = 2 * MIB / PAGE, at, in;
	char *pages = map(count), *one = map(1);
	word begin[3] = { 0xaa, 0, 0 }, range[4] = { (word)pages, count * PAGE, 1, 0 };
	long file = call(USERFAULTFD, UFFD_USER_ONLY, 0, 0, 0, 0, 0);

	if (file == -ENOSYS) {
		say("walks: this kernel fills no pages for its programs\n");
		return;
	}
	must(file, "userfaultfd");
	must(call(IOCTL, file, UFFDIO_API, (long)begin, 0, 0, 0), "UFFDIO_API");
	must(call(IOCTL, file, UFFDIO_REGISTER, (long)range, 0, 0, 0), "UFFDIO_REGISTER");
	for (at = 0; at < count; at++) {
		word copy[5] = { (word)(pages + at * PAGE), (word)one, PAGE, 0, 0 };

		for (in = 0; in < PAGE / sizeof(word); in++)
			((volatile word *)one)[in] = at * 1000 + in;
		must(call(IOCTL, file, UFFDIO_COPY, (long)copy, 0, 0, 0), "UFFDIO_COPY");
		if (copy[4] != PAGE)
			fail("UFFDIO_COPY did not fill the page");
		/* Some are read and written at once, and the others after all are there. */
		if (at % 3 == 0 && ((volatile word *)(pages + at * PAGE))[7] != at * 1000 + 7)
			fail("a page that was filled has other bytes");
	}
	for (at = 0; at < count; at++)
		for (in = 0; in < PAGE / sizeof(word); in++)
			if (((volatile word *)(pages + at * PAGE))[in] != at * 1000 + in)
				fail("a page that was filled has the bytes of another");
	must(call(CLOSE, file, 0, 0, 0, 0, 0), "close");
	unmap(pages, count);
	unmap(one, 1);
}

/* A child and its maker each write to pages that a walk brought, also to some that nobody used. */
static void forks(void)
{
	word all = 8 * MIB / PAGE, used = all / 2 + 3, at;
	char *pages = map(all);
	int status = -1;
	long made;

	writes(pages, 0, used);
	made = must(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0), "no child");
	if (!made) {
		has(pages, 0, used, 1, "a child has something else");
		for (at = 0; at < used; at += 3)
			*(volatile word *)(pages + at * PAGE) = 0;
		writes(pages, used, all);
		has(pages, used, all, 1, "a child's walk holds something else");
		for (at = 0; at < used; at++)
			if (*(volatile word *)(pages + at * PAGE) != (at % 3 ? mark(at) : 0))
				fail("a child's page is not what it wrote");
		end(0);
	}
	writes(pages, used, used + 40);
	if (call(WAIT, made, (long)&status, 0, 0, 0, 0) != made || status)
		fail("a child of a walk");
	has(pages, 0, used + 40, 1, "a child wrote to its maker's memory");
	has(pages, used + 40, all, 0, "a child's walk went to its maker");
	unmap(pages, all);
}

/* Parts of what came in one run go their own ways. */
static void parts(void)
{
	word all = 8 * MIB / PAGE, from = 1000, to = 1111;
	char *pages = map(all);
	long file = must(call(MEMFD, (long)"walks", 0, 0, 0, 0, 0), "memfd_create");

	writes(pages, 0, all / 2);
	/* The kernel may not write where the program may not, and may right beside it. */
	must(call(PWRITE, file, (long)pages, 2 * PAGE, 0, 0, 0), "pwrite");
	must(call(MPROTECT, (long)(pages + from * PAGE), (long)((to - from) * PAGE), READ_ONLY, 0, 0, 0), "mprotect");
	if (call(PREAD, file, (long)(pages + from * PAGE), PAGE, 0, 0, 0) != -EFAULT)
		fail("the kernel wrote where the program may not");
	must(call(PREAD, file, (long)(pages + (from - 1) * PAGE), PAGE, 0, 0, 0), "pread");
	*(volatile word *)(pages + (from - 1) * PAGE) = mark(from - 1);
	*(volatile word *)(pages + from * PAGE - sizeof(word)) = mark(from - 1);
	must(call(MPROTECT, (long)(pages + from * PAGE), (long)((to - from) * PAGE), READ_WRITE, 0, 0, 0), "mprotect");
	has(pages, 0, all / 2, 1, "a change of what may be done changed the memory");

	must(call(MADVISE, (long)(pages + from * PAGE), (long)((to - from) * PAGE), NOT_NEEDED, 0, 0, 0), "madvise");
	if (there(pages + from * PAGE, to - from))
		fail("pages are there that were let go of");
	has(pages, 0, from, 1, "the pages before those let go of");
	has(pages, to, all / 2, 1, "the pages behind those let go of");
	has(pages, from, to, 0, "a page that was let go of is not zeros");

	unmap(pages + from * PAGE, to - from);
	if (call(MMAP, (long)(pages + from * PAGE), (long)((to - from) * PAGE), READ_WRITE, MAP_THERE, -1, 0) !=
	    (long)(pages + from * PAGE))
		fail("mmap where something was");
	has(pages, from, to, 0, "a page in place of one that went is not zeros");
	has(pages, 0, from, 1, "the pages before those that went");
	has(pages, to, all / 2, 1, "the pages behind those that went");
	unmap(pages, all);
	call(FTRUNCATE, file, 0, 0, 0, 0, 0);
}

/* The kernel writes much for a call, in many small parts, and reads it again out of the runs. */
static void reads_a_file(void)
{
	word all = 16 * MIB / PAGE, half_of = all / 2, at;
	char *from = map(half_of), *to = map(all);
	long file = must(call(MEMFD, (long)"walks", 0, 0, 0, 0, 0), "memfd_create");

	writes(from, 0, half_of);
	for (at = 0; at < half_of * PAGE;)
		at += (word)must(call(PWRITE, file, (long)(from + at), (long)(half_of * PAGE - at), (long)at, 0, 0),
				 "pwrite");
	/* Of what a read gave memory to that the file had nothing for, no more than of any walk. */
	for (at = 0; at < half_of * PAGE;) {
		long some = must(call(PREAD, file, (long)(to + at), (long)(all * PAGE - at), (long)at, 0, 0), "pread");

		if (!some)
			fail("a file ended early");
		at += (word)some;
	}
	if (there(to, all) - half_of > MOST_UNUSED)
		fail("a read brought more than a walk may");
	has(to, 0, half_of, 1, "a file read into new memory");
	has(to, half_of, all, 0, "the memory behind a file's");
	unmap(from, half_of);
	unmap(to, all);
}

/* A process that is not in front any more has only what it used, and what it used stays. */
static void rests(void)
{
	word all = 32 * MIB / PAGE, used = all / 2 + 1, since;
	char *pages = map(all);
	long adjustment;

	writes(pages, 0, used);
	/* A run may end just there. */
	while (there(pages, all) == used)
		if (used++ < all / 2 + 100)
			writes(pages, used - 1, used);
		else
			fail("a walk brought nothing");
	/* One that the walk brought and that was written, with nothing in between. */
	writes(pages, used + 9, used + 10);
	adjustment = must(call(OPENAT, AT_CWD, (long)"/proc/self/oom_score_adj", 1, 0, 0, 0), "oom_score_adj");
	must(call(WRITE, adjustment, (long)"900", 3, 0, 0, 0), "oom_score_adj");
	for (since = now(); there(pages, all) != used + 1; call(SCHED_YIELD, 0, 0, 0, 0, 0, 0))
		if (now() - since > REST_TAKES) {
			say_number(there(pages, all) - used - 1);
			say(" pages are left\n");
			fail("a process at rest keeps what it did not use");
		}
	has(pages, 0, used, 1, "what a process at rest used");
	has(pages, used + 9, used + 10, 1, "what it used last");
	has(pages, used, used + 9, 0, "what went is not zeros");
	/* And it goes on. */
	writes(pages, used, all);
	has(pages, 0, all, 1, "a walk after a rest");
	unmap(pages, all);
}

void begin(void);
void begin(void)
{
	word since = now();

	must(call(MOUNT, (long)"proc", (long)"/proc", (long)"proc", 0, 0, 0), "no /proc");
	in_order();
	here_and_there();
	starts_anew();
	after_the_kernels();
	keeps_its_own();
	fills_pages();
	forks();
	parts();
	reads_a_file();
	rests();
	say("walks: memory that came in runs is as any other, after ");
	say_number((now() - since) / 1000000);
	say(" ms\n");
	call(REBOOT, 0xfee1dead, 672274793, 0x4321fedc, 0, 0, 0);
	end(1);
}
