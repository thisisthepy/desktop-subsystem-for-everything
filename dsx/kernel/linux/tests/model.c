// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What it takes a program to get a large file into its hands, as one does that loads a model:
 *
 *   read      read() of all of it into new memory
 *   map       the file mapped, and read in order
 *   threads   the file mapped, and read by several threads, each its own part in order
 *   copy      the file mapped, and copied 4 MiB at a time into memory that something holds, as a program does
 *             that gives its GPU a model from memory the GPU's driver has registered
 *
 * Here io_uring holds that memory (it registers it as a buffer), which any Linux has. Where a user may not do
 * that, it is memory that nobody holds, and the line says so.
 *
 * Each is done with a file that was not read since it was written, and then once more. It says how long that
 * took, the most memory the process had meanwhile (VmHWM), and what it had when it was done with the file and
 * had let go of it (VmRSS). To read is to add up every word: so each way does the same work, and all have to
 * find the same sum. What adding up alone takes is said too.
 *
 * It uses no library, so the same file runs in any Linux, as an ordinary user:
 *
 *   clang --target=x86_64-linux-gnu -O2 -ffreestanding -fno-stack-protector -nostdlib -static \
 *     -fuse-ld=lld -o model model.c
 *   model <folder>... [-m <MiB>]             makes its files in each folder, 4096 MiB if there is room
 *   model -f <file> read|map|threads|copy    does one way with a file that is there, and leaves it
 *
 * Give both systems the same -m to compare them: each knows only its own memory. The size is made smaller, and
 * that is said, where the disk or the memory has too little: a file and its copy in memory have to fit.
 *
 * Its own files are written past the cache (O_DIRECT) and synced, and a new one is made for each way. That
 * keeps them out of the cache of the system it runs in. Another system below may have them in its own all
 * the same, as Windows has the files of a guest whose files are Windows' own. So it reads a few pages here and
 * there first and says how long the middle one took: tens of microseconds and more are a disk's, and a few are
 * a cache's. For a file that Windows has not in its cache, have it copy one that way, with no rights needed:
 *
 *   robocopy <folder> <another folder> <file> /J
 *
 * Then `model -f` with the copy, once for each way and a new copy each time.
 */

typedef unsigned long word;
typedef unsigned int half;

#define PAGE 4096UL
#define MIB (256 * PAGE)
#define CHUNK (4 * MIB)
/* What stays free of the disk and of the memory. */
#define SPARE (512 * MIB)
#define LEAST (64 * MIB)
#define MOST_THREADS 8UL
#define STACK (64 * PAGE)
#define LOOKS 33UL

#define AT_CWD (-100)
#define READ_ONLY 1
#define READ_WRITE 3
#define MAP_PRIVATE 2
#define MAP_OWN 0x22		/* MAP_PRIVATE | MAP_ANONYMOUS */
#define NEW_FILE 0301		/* O_WRONLY | O_CREAT | O_EXCL */
#define RANDOM 1		/* POSIX_FADV_RANDOM */
#define NOT_NEEDED 4		/* POSIX_FADV_DONTNEED */
#define SIGCHLD 17
#define EINTR 4
#define EINVAL 22
/* CLONE_VM, FS, FILES, SIGHAND, THREAD, SYSVSEM and CHILD_CLEARTID */
#define THREAD 0x250f00

#if defined(__x86_64__)

#define PAST_CACHE 040000	/* O_DIRECT */
enum { READ = 0, WRITE = 1, CLOSE = 3, MMAP = 9, MUNMAP = 11, PREAD = 17, GETPID = 39, FORK = 56, WAIT = 61,
       FSYNC = 74, UNLINK = 263, STATFS = 137, FUTEX = 202, GETAFFINITY = 204, ADVISE = 221, CLOCK = 228,
       EXIT = 60, EXIT_ALL = 231, OPENAT = 257, RING_SETUP = 425, RING_REGISTER = 427 };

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

/* Begins a thread that runs part_runs() with the word on its stack: (flags, stack, where its number goes). */
__asm__(
"	.text\n"
"	.globl _start\n"
"_start:	xorl %ebp, %ebp\n"
"	movq %rsp, %rdi\n"
"	andq $-16, %rsp\n"
"	call begin\n"
"	ud2\n"
"	.globl thread\n"
"thread:	movq %rdx, %r10\n"
"	xorl %edx, %edx\n"
"	xorl %r8d, %r8d\n"
"	movl $56, %eax\n"
"	syscall\n"
"	testq %rax, %rax\n"
"	jnz 1f\n"
"	xorl %ebp, %ebp\n"
"	movq (%rsp), %rdi\n"
"	call part_runs\n"
"	ud2\n"
"1:	ret\n");

#elif defined(__aarch64__)

#define PAST_CACHE 0200000
enum { READ = 63, WRITE = 64, CLOSE = 57, MMAP = 222, MUNMAP = 215, PREAD = 67, GETPID = 172, FORK = 220,
       WAIT = 260, FSYNC = 82, UNLINK = 35, STATFS = 43, FUTEX = 98, GETAFFINITY = 123, ADVISE = 223,
       CLOCK = 113, EXIT = 93, EXIT_ALL = 94, OPENAT = 56, RING_SETUP = 425, RING_REGISTER = 427 };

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
"	brk #1\n"
"	.globl thread\n"
"thread:	mov x4, x2\n"
"	mov x2, #0\n"
"	mov x3, #0\n"
"	mov x8, #220\n"
"	svc #0\n"
"	cbnz x0, 1f\n"
"	mov x29, #0\n"
"	ldr x0, [sp]\n"
"	bl part_runs\n"
"	brk #1\n"
"1:	ret\n");

#else
#error "this processor has no calls here"
#endif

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

static char line[1024];
static word filled;

static void put(const char *text)
{
	while (*text && filled < sizeof(line))
		line[filled++] = *text++;
}

static void put_number(word number, word width)
{
	char digits[21];
	word at = sizeof(digits) - 1;

	digits[at] = 0;
	do {
		digits[--at] = (char)('0' + number % 10);
		number /= 10;
	} while (number);
	for (; width > sizeof(digits) - 1 - at; width--)
		put(" ");
	put(digits + at);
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

/* The file that goes when this fails, or NULL. */
static const char *made;

static long must(long result, const char *what)
{
	if (result >= 0 || result < -4095)
		return result;
	put("model: failed, error ");
	put_number((word)-result, 0);
	put(": ");
	put(what);
	say();
	if (made)
		call(UNLINK, AT_CWD, (long)made, 0, 0, 0, 0);
	leave(1);
	return result;
}

static word now(void)
{
	word at[2] = { 0, 0 };

	call(CLOCK, 1, (long)at, 0, 0, 0, 0);
	return at[0] * 1000000000 + at[1];
}

static int same(const char *one, const char *two)
{
	while (*one && *one == *two)
		one++, two++;
	return *one == *two;
}

/* What the line of `path` that begins with `name` says in KiB, in bytes. */
static word figure(const char *path, const char *name)
{
	static char text[8192];
	long file = must(call(OPENAT, AT_CWD, (long)path, 0, 0, 0, 0), path);
	long length = 0, some;
	word at = 0, number = 0;

	while ((some = call(READ, file, (long)(text + length), (long)sizeof(text) - 1 - length, 0, 0, 0)) > 0)
		length += some;
	call(CLOSE, file, 0, 0, 0, 0, 0);
	text[length] = 0;
	while (text[at]) {
		word is = 0;

		while (name[is] && text[at + is] == name[is])
			is++;
		if (!name[is]) {
			for (at += is; text[at] == ' ' || text[at] == '\t'; at++)
				;
			for (; text[at] >= '0' && text[at] <= '9'; at++)
				number = number * 10 + (word)(text[at] - '0');
			return number * 1024;
		}
		while (text[at] && text[at++] != '\n')
			;
	}
	return 0;
}

/* The sum of every word of the `length` bytes at `from`. */
static word sum_of(const char *from, word length)
{
	const word *at = (const word *)from, *end = (const word *)(from + length);
	word sum = 0;

	for (; at < end; at += 4)
		sum += at[0] + at[1] + at[2] + at[3];
	return sum;
}

static char *map(word length, long access, long how, long file)
{
	return (char *)must(call(MMAP, 0, (long)length, access, how, file, 0), "mmap");
}

/* -------- the file -------- */

static word seed = 0x9e3779b97f4a7c15UL;

static word any(void)
{
	seed ^= seed << 13;
	seed ^= seed >> 7;
	seed ^= seed << 17;
	return seed;
}

/* Makes the file, of words that no disk makes smaller, and returns their sum. */
static word make(const char *path, word length)
{
	char *chunk = map(CHUNK, READ_WRITE, MAP_OWN, -1);
	word done, at, sum = 0;
	int past = 1;
	long file;

	/* What an earlier run left. */
	call(UNLINK, AT_CWD, (long)path, 0, 0, 0, 0);
	file = call(OPENAT, AT_CWD, (long)path, NEW_FILE | PAST_CACHE, 0600, 0, 0);
	if (file == -EINVAL) {
		past = 0;
		file = call(OPENAT, AT_CWD, (long)path, NEW_FILE, 0600, 0, 0);
	}
	must(file, path);
	made = path;
	for (done = 0; done < length; done += CHUNK) {
		word some = 0;

		for (at = 0; at < CHUNK / sizeof(word); at++) {
			((word *)chunk)[at] = any();
			sum += ((word *)chunk)[at];
		}
		while (some < CHUNK)
			some += (word)must(call(WRITE, file, (long)(chunk + some), (long)(CHUNK - some), 0, 0, 0),
					   "writing the file");
	}
	must(call(FSYNC, file, 0, 0, 0, 0, 0), "fsync");
	/* Where it was not written past the cache, it is taken out of it as far as a user may ask for that. */
	call(ADVISE, file, 0, 0, NOT_NEEDED, 0, 0);
	call(CLOSE, file, 0, 0, 0, 0, 0);
	must(call(MUNMAP, (long)chunk, CHUNK, 0, 0, 0, 0), "munmap");
	if (!past) {
		put("model: this folder takes no writes past the cache, so \"first\" may be the cache's");
		say();
	}
	return sum;
}

static word length_of(const char *path)
{
	long file = must(call(OPENAT, AT_CWD, (long)path, 0, 0, 0, 0), path);
	word low = 0, high = 1UL << 40;
	char byte;

	/* So that it brings single pages into the cache. */
	call(ADVISE, file, 0, 0, RANDOM, 0, 0);
	/* No call for it that is the same on both processors: the last byte that can be read. */
	while (low < high) {
		word middle = low + (high - low) / 2;

		if (must(call(PREAD, file, (long)&byte, 1, (long)middle, 0, 0), "pread"))
			low = middle + 1;
		else
			high = middle;
	}
	call(CLOSE, file, 0, 0, 0, 0, 0);
	return low / CHUNK * CHUNK;
}

/* What a few pages here and there took, the one in the middle, in nanoseconds. */
static word looks(long file, word length)
{
	static char page[4096] __attribute__((aligned(4096)));
	word took[LOOKS], at, to;

	call(ADVISE, file, 0, 0, RANDOM, 0, 0);
	for (at = 0; at < LOOKS; at++) {
		word place = any() % (length / PAGE) * PAGE, from = now(), one;

		must(call(PREAD, file, (long)page, PAGE, (long)place, 0, 0), "pread");
		one = now() - from;
		for (to = at; to && took[to - 1] > one; to--)
			took[to] = took[to - 1];
		took[to] = one;
	}
	return took[LOOKS / 2];
}

/* -------- the ways -------- */

struct part {
	const char *from;
	word length, sum;
	half number;		/* the thread's, and 0 once it ended */
};

long thread(long flags, void *stack, half *number);
void part_runs(struct part *part);
void part_runs(struct part *part)
{
	part->sum = sum_of(part->from, part->length);
	for (;;)
		call(EXIT, 0, 0, 0, 0, 0, 0);
}

static word processors(void)
{
	static word mask[128];
	long bytes = call(GETAFFINITY, 0, sizeof(mask), (long)mask, 0, 0, 0);
	word at, count = 0;

	for (at = 0; bytes > 0 && at < (word)bytes / sizeof(word); at++)
		for (; mask[at]; mask[at] &= mask[at] - 1)
			count++;
	return count ? count : 1;
}

static word read_it(long file, word length, word *took)
{
	word from = now(), done = 0, sum;
	char *to = map(length, READ_WRITE, MAP_OWN, -1);

	while (done < length) {
		/* As much as one call may give at the most, and all of what is left. */
		long some = must(call(READ, file, (long)(to + done), (long)(length - done), 0, 0, 0), "read");

		if (!some)
			must(-EINVAL, "the file ended early");
		done += (word)some;
	}
	/* The others add up as they get at the bytes. */
	sum = sum_of(to, length);
	*took = now() - from;
	must(call(MUNMAP, (long)to, (long)length, 0, 0, 0, 0), "munmap");
	return sum;
}

static word map_it(long file, word length, word threads, word *took)
{
	static struct part parts[MOST_THREADS];
	char *stacks = map(MOST_THREADS * STACK, READ_WRITE, MAP_OWN, -1);
	word from = now(), at, sum = 0, each = length / CHUNK / threads * CHUNK;
	const char *there = map(length, READ_ONLY, MAP_PRIVATE, file);

	if (threads == 1) {
		sum = sum_of(there, length);
		threads = 0;
	}
	for (at = 0; at < threads; at++) {
		/* At its top is what the thread is to do, where its stack begins at a multiple of 16. */
		word *top = (word *)(stacks + (at + 1) * STACK - 64);

		parts[at] = (struct part){ .from = there + at * each, .number = 1,
					   .length = at + 1 < threads ? each : length - at * each };
		*top = (word)&parts[at];
		must(thread(THREAD, top, &parts[at].number), "clone");
	}
	for (at = 0; at < threads; at++) {
		half is;

		/* The kernel writes 0 there as the thread ends, and wakes who waits for it. */
		while ((is = __atomic_load_n(&parts[at].number, __ATOMIC_ACQUIRE)))
			call(FUTEX, (long)&parts[at].number, 0, is, 0, 0, 0);
		sum += parts[at].sum;
	}
	*took = now() - from;
	must(call(MUNMAP, (long)there, (long)length, 0, 0, 0, 0), "munmap");
	must(call(MUNMAP, (long)stacks, MOST_THREADS * STACK, 0, 0, 0, 0), "munmap");
	return sum;
}

/* Copies `length` bytes, a multiple of 64, as fast as a library does. The compiler would call memcpy() here. */
static void copy_words(char *to, const char *from, word length)
{
#if defined(__x86_64__)
	__asm__ volatile("rep movsb" : "+D" (to), "+S" (from), "+c" (length) : : "memory");
#else
	__asm__ volatile(
"1:	ldp	q0, q1, [%1], #32\n"
"	ldp	q2, q3, [%1], #32\n"
"	stp	q0, q1, [%0], #32\n"
"	stp	q2, q3, [%0], #32\n"
"	subs	%2, %2, #64\n"
"	b.ne	1b\n" : "+r" (to), "+r" (from), "+r" (length) : : "v0", "v1", "v2", "v3", "cc", "memory");
#endif
}

/* As the others, with what is held made ready before the clock starts: a driver's registered memory is used again. */
static word copy_it(long file, word length, word *took, int *held)
{
	/* struct io_uring_params, and what is registered: IORING_REGISTER_BUFFERS is 0. */
	word about[15] = { 0 }, buffer[2], from, at, sum = 0;
	char *to = map(CHUNK, READ_WRITE, MAP_OWN, -1);
	const char *there;
	long ring = call(RING_SETUP, 1, (long)about, 0, 0, 0, 0);

	buffer[0] = (word)to;
	buffer[1] = CHUNK;
	*held = ring >= 0 && !call(RING_REGISTER, ring, 0, (long)buffer, 1, 0, 0);
	/* Its pages are there in either case. */
	for (at = 0; at < CHUNK; at += PAGE)
		*(volatile char *)(to + at) = 1;
	from = now();
	there = map(length, READ_ONLY, MAP_PRIVATE, file);
	for (at = 0; at < length; at += CHUNK) {
		copy_words(to, there + at, CHUNK);
		sum += sum_of(to, CHUNK);
	}
	*took = now() - from;
	must(call(MUNMAP, (long)there, (long)length, 0, 0, 0, 0), "munmap");
	if (ring >= 0)
		call(CLOSE, ring, 0, 0, 0, 0, 0);
	must(call(MUNMAP, (long)to, CHUNK, 0, 0, 0, 0), "munmap");
	return sum;
}

#define WAYS 4UL
static const char *const ways[WAYS] = { "read", "map", "threads", "copy" };

/* One way in a process of its own, whose memory is its alone. Its line, and whether the sum is right. */
static void goes(const char *path, word length, word way, const char *when, const word *sum)
{
	int status = -1;
	long child = must(call(FORK, SIGCHLD, 0, 0, 0, 0, 0), "fork");

	if (!child) {
		word count = processors(), took = 0, look = 0, found, before, first = when[0] == 'f';
		long file;
		int held = 1;

		made = 0;
		if (count > MOST_THREADS)
			count = MOST_THREADS;
		if (first) {
			file = must(call(OPENAT, AT_CWD, (long)path, 0, 0, 0, 0), path);
			look = looks(file, length);
			call(CLOSE, file, 0, 0, 0, 0, 0);
		}
		file = must(call(OPENAT, AT_CWD, (long)path, 0, 0, 0, 0), path);
		before = figure("/proc/self/status", "VmRSS:");
		if (way == 0)
			found = read_it(file, length, &took);
		else if (way == 3)
			found = copy_it(file, length, &took, &held);
		else
			found = map_it(file, length, way == 1 ? 1 : count, &took);
		call(CLOSE, file, 0, 0, 0, 0, 0);
		put("model: ");
		put(ways[way]);
		if (way == 2) {
			put(" (");
			put_number(count, 0);
			put(")");
		}
		while (filled < 21)
			put(" ");
		put(when);
		put(": ms");
		put_number(took / 1000000, 8);
		put(", MiB/s");
		put_number(took ? length / MIB * 1000000000 / took : 0, 7);
		put(", ns for a page");
		put_number(took / (length / PAGE), 7);
		put(", MiB at most");
		put_number(figure("/proc/self/status", "VmHWM:") / MIB, 6);
		put(", and after");
		put_number(figure("/proc/self/status", "VmRSS:") / MIB, 4);
		put(" (before");
		put_number(before / MIB, 4);
		put(")");
		if (first) {
			put(", a page alone took ns");
			put_number(look, 8);
		}
		if (!held)
			put(", into memory that nobody holds");
		say();
		if (sum && found != *sum) {
			put("model: failed: the file came with other bytes");
			say();
			leave(1);
		}
		leave(0);
	}
	while (call(WAIT, child, (long)&status, 0, 0, 0, 0) == -EINTR)
		;
	if (status)
		must(-EINVAL, "one way did not end as it should");
}

/* What adding up takes of memory that is there: the least that any way can take. */
static void adding(void)
{
	word length = 16 * MIB, at, from, sum = 0;
	char *there = map(length, READ_WRITE, MAP_OWN, -1);

	for (at = 0; at < length / sizeof(word); at++)
		((word *)there)[at] = at;
	from = now();
	for (at = 0; at < 8; at++)
		sum += sum_of(there, length);
	from = now() - from;
	put("model: adding up memory that is there: ns for a page");
	put_number(from / (8 * length / PAGE), 7);
	/* Nobody takes the sum away as unused. */
	put(sum ? "" : ".");
	say();
	must(call(MUNMAP, (long)there, (long)length, 0, 0, 0, 0), "munmap");
}

/* How large the file may be: `wanted`, or half of that again and again until the disk and the memory have room. */
static word size_for(const char *folder, word wanted)
{
	/* struct statfs: the kind, the size of a block, blocks, those that are free, and those a user may have. */
	word about[32], disk, memory = figure("/proc/meminfo", "MemAvailable:"), length = wanted;

	must(call(STATFS, (long)folder, (long)about, 0, 0, 0, 0), folder);
	disk = about[4] * about[1];
	/* In the cache and in the program's memory at once. */
	while (length >= LEAST && (length + SPARE > disk || 2 * length + SPARE > memory))
		length = length / 2 / CHUNK * CHUNK;
	put("model: ");
	put(folder);
	put(": ");
	if (length < LEAST) {
		put("left out,");
		length = 0;
	} else {
		put_number(length / MIB, 0);
		put(" MiB");
		if (length != wanted) {
			put(" and not ");
			put_number(wanted / MIB, 0);
			put(",");
		}
	}
	if (length != wanted)
		put(" as there is too little room:");
	else
		put(";");
	put(" the disk has ");
	put_number(disk / MIB, 0);
	put(" MiB, and the memory ");
	put_number(memory / MIB, 0);
	say();
	return length;
}

static void in_folder(const char *folder, word wanted)
{
	static char path[4096];
	static const char name[] = "/dsx-model-test-";
	word at = 0, is, number = (word)call(GETPID, 0, 0, 0, 0, 0, 0), way, length = size_for(folder, wanted);

	if (!length)
		return;
	for (is = 0; folder[is] && at < sizeof(path) - 64; is++)
		path[at++] = folder[is];
	for (is = 0; name[is]; is++)
		path[at++] = name[is];
	do
		path[at++] = (char)('0' + number % 10);
	while (number /= 10);
	path[at] = 0;
	for (way = 0; way < WAYS; way++) {
		word sum = make(path, length);

		goes(path, length, way, "first", &sum);
		goes(path, length, way, "again", &sum);
		made = 0;
		must(call(UNLINK, AT_CWD, (long)path, 0, 0, 0, 0), "removing the file");
	}
}

static void usage(void)
{
	put("usage: model <folder>... [-m <MiB>] | model -f <file> read|map|threads|copy");
	say();
	leave(2);
}

void begin(word *start);
void begin(word *start)
{
	word count = start[0], at, wanted = 4096 * MIB, folders = 0;
	char **arguments = (char **)(start + 1);

	seed ^= now();
	if (count == 4 && same(arguments[1], "-f")) {
		word length;

		for (at = 0; at < WAYS && !same(arguments[3], ways[at]); at++)
			;
		if (at == WAYS)
			usage();
		length = length_of(arguments[2]);
		if (!length)
			must(-EINVAL, "the file has less than 4 MiB");
		adding();
		goes(arguments[2], length, at, "first", 0);
		goes(arguments[2], length, at, "again", 0);
		leave(0);
	}
	for (at = 1; at < count; at++) {
		const char *digits;

		if (!same(arguments[at], "-m")) {
			folders++;
			continue;
		}
		if (++at == count)
			usage();
		wanted = 0;
		for (digits = arguments[at]; *digits >= '0' && *digits <= '9'; digits++)
			wanted = wanted * 10 + (word)(*digits - '0');
		wanted = wanted * MIB / CHUNK * CHUNK;
		if (*digits || wanted < LEAST)
			usage();
	}
	if (!folders)
		usage();
	adding();
	for (at = 1; at < count; at++) {
		if (same(arguments[at], "-m"))
			at++;
		else
			in_folder(arguments[at], wanted);
	}
	leave(0);
}
