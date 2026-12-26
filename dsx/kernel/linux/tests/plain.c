// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * hosted_data with `plain` (arch/hosted/fs/plain.c): what files hold is in files of the host as it is.
 *
 * It is the first program of a kernel of its own (rdinit=/plain). It mounts the ext4 of the guest's data and
 * hosted_data over a folder of it, and does with files what programs do with those of an ext4: it writes and
 * reads them, has them in its memory, makes them longer and shorter, leaves holes in them and asks for
 * room, finds them by their handles and lays an overlayfs over them. What write() put into a file is in
 * the memory of whoever maps it at once, and the other way round. A file that is read in order in memory
 * comes in larger parts, and no other does.
 *
 * Then it makes more files than the small ext4 has places for: that has to grow. In the end it unmounts it all,
 * mounts it again and finds everything as it was, and once more with a limit to what the files take. plain.sh
 * looks at the host's files after that.
 *
 * It uses no library (cost.c says how it is built). It powers off when all is as it should be, and ends
 * with status 1 otherwise, at which the kernel panics.
 */

typedef unsigned long word;
typedef unsigned int half;

#define PAGE 4096L
#define PIECE 65536L
#define MIB (1L << 20)
#define AT_CWD (-100)
#define READ_WRITE 2
#define MADE 0100
#define EMPTIED 01000
#define ENOENT 2
#define ENODATA 61
#define ENXIO 6
#define ENOSPC 28
#define EOPNOTSUPP 95
#define DISK 0060600
#define DATA_DISK 0x10302	/* 259:2 */
#define KEEP_SIZE 1
#define PUNCH_HOLE 3		/* and FALLOC_FL_KEEP_SIZE */
#define ZERO_RANGE 16
#define COLLAPSE 8
#define SEEK_DATA 3
#define SEEK_HOLE 4
#define SHARED 1
#define PRIVATE 2
#define FILES 20000
/* MS_RDONLY, MS_REMOUNT and MNT_DETACH */
#define READ_ONLY 1
#define REMOUNTED 32
#define DETACHED 2
/* FS_IOC_ENABLE_VERITY and what goes with it. */
#define ENABLE_VERITY 0x40806685L
#define MEASURE_VERITY 0xc0046686L
#define READ_VERITY_METADATA 0xc0286687L

#if defined(__x86_64__)

#define PAST_CACHE 040000	/* O_DIRECT */

enum { READ = 0, WRITE = 1, CLOSE = 3, FSTAT = 5, LSEEK = 8, MMAP = 9, MUNMAP = 11, IOCTL = 16, PREAD = 17, PWRITE = 18,
       MINCORE = 27, NANOSLEEP = 35, FSYNC = 74, FTRUNCATE = 77, STATFS = 137, GETDENTS = 217, MOUNT = 165, UMOUNT = 166, REBOOT = 169,
       SETXATTR = 188, GETXATTR = 191, EXIT_ALL = 231, OPENAT = 257, MKDIRAT = 258, MKNODAT = 259,
       UNLINKAT = 263, RING_SETUP = 425, RING_REGISTER = 427, SPLICE = 275, TEE = 276, PIPE2 = 293, UTIMENSAT = 280, FALLOCATE = 285, NAME_TO_HANDLE = 303, OPEN_BY_HANDLE = 304, RENAMEAT = 316, SYNCFS = 306 };

/* struct stat */
struct about {
	word device, number, links;
	half mode, uid, gid, unused;
	word special;
	long size, block_size, blocks, read[2], written[2], changed[2], rest[3];
};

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

#define PAST_CACHE 0200000	/* O_DIRECT */

enum { IOCTL = 29, SETXATTR = 5, GETXATTR = 8, MKNODAT = 33, MKDIRAT = 34, UNLINKAT = 35, UMOUNT = 39, MOUNT = 40, STATFS = 43,
       NANOSLEEP = 101, FTRUNCATE = 46, FALLOCATE = 47, OPENAT = 56, CLOSE = 57, PIPE2 = 59, SPLICE = 76, TEE = 77, GETDENTS = 61, LSEEK = 62, READ = 63, WRITE = 64, PREAD = 67,
       PWRITE = 68, FSTAT = 80, FSYNC = 82, UTIMENSAT = 88, EXIT_ALL = 94, REBOOT = 142, MUNMAP = 215,
       MINCORE = 232, MMAP = 222, NAME_TO_HANDLE = 264, OPEN_BY_HANDLE = 265, RENAMEAT = 276, SYNCFS = 267, RING_SETUP = 425, RING_REGISTER = 427 };

struct about {
	word device, number;
	half mode, links, uid, gid;
	word special, unused;
	long size;
	int block_size, padding;
	long blocks, read[2], written[2], changed[2];
	half rest[2];
};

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

/* -------- what is said -------- */

static void say(const char *text)
{
	word length = 0;

	while (text[length])
		length++;
	call(WRITE, 1, (long)text, (long)length, 0, 0, 0);
}

static void say_number(const char *before, long number)
{
	char digits[24];
	word at = sizeof(digits), left = (word)(number < 0 ? -number : number);

	digits[--at] = 0;
	do
		digits[--at] = (char)('0' + left % 10);
	while (left /= 10);
	if (number < 0)
		digits[--at] = '-';
	say(before);
	say(digits + at);
}

static void gives(long result, long wanted, long line)
{
	if (result == wanted)
		return;
	say_number("plain: failed at line ", line);
	say_number(", which gave ", result);
	say_number(" and not ", wanted);
	say("\n");
	for (;;)
		call(EXIT_ALL, 1, 0, 0, 0, 0, 0);
}

#define GIVES(result, wanted) gives((long)(result), (long)(wanted), __LINE__)
#define CHECK(right) gives((right) ? 1 : 0, 1, __LINE__)

static long must(long result, long line)
{
	if (result < 0 && result >= -4095)
		gives(result, 0, line);
	return result;
}

#define MUST(result) must((long)(result), __LINE__)

/* -------- files -------- */

static long open_file(const char *path, long flags)
{
	return call(OPENAT, AT_CWD, (long)path, flags, 0644, 0, 0);
}

static void close_file(long file)
{
	call(CLOSE, file, 0, 0, 0, 0, 0);
}

static void make_folder(const char *path)
{
	MUST(call(MKDIRAT, AT_CWD, (long)path, 0755, 0, 0, 0));
}

static char bytes[2 * PIECE] __attribute__((aligned(4096)));

static void put(long file, long at, char value, long length)
{
	memset(bytes, value, (word)length);
	GIVES(call(PWRITE, file, (long)bytes, length, at, 0, 0), length);
}

/* Whether the `length` bytes at `at` of the file are all `value`. */
static int holds(long file, long at, char value, long length)
{
	while (length) {
		long one = length < (long)sizeof(bytes) ? length : (long)sizeof(bytes), place;

		if (call(PREAD, file, (long)bytes, one, at, 0, 0) != one)
			return 0;
		for (place = 0; place < one; place++)
			if (bytes[place] != value)
				return 0;
		at += one;
		length -= one;
	}
	return 1;
}

static struct about about(long file)
{
	struct about says;

	MUST(call(FSTAT, file, (long)&says, 0, 0, 0, 0));
	return says;
}

static char *map(long file, long length, long how)
{
	return (char *)MUST(call(MMAP, 0, length, 3, how, file, 0));
}

/* -------- what is checked -------- */

static void mount_with(const char *options)
{
	MUST(call(MOUNT, (long)"/dev/plain-data", (long)"/lower", (long)"ext4", 0, 0, 0));
	call(MKDIRAT, AT_CWD, (long)"/lower/files", 0755, 0, 0, 0);
	MUST(call(MOUNT, (long)"/lower/files", (long)"/data", (long)"hosted_data", 0,
		  (long)options, 0));
}

static void mount_it(void)
{
	mount_with("contents=shared/plain,plain");
}

static void unmount_it(void)
{
	MUST(call(UMOUNT, (long)"/data", 0, 0, 0, 0, 0));
	MUST(call(UMOUNT, (long)"/lower", 0, 0, 0, 0, 0));
}

/* How many of the `pages` pages from `at` on the program has. */
static long has_there(const char *at, long pages)
{
	static unsigned char is[4096];
	long page, sum = 0;

	CHECK(pages <= (long)sizeof(is));
	MUST(call(MINCORE, (long)at, pages * PAGE, (long)is, 0, 0, 0));
	for (page = 0; page < pages; page++)
		sum += is[page] & 1;
	return sum;
}

/*
 * A program that reads a file in its memory from one end to the other gets more of it at once, the longer it
 * does (arch/hosted/mm/walks.c). One that reads here and there, and one that runs a file, get the 64 KiB
 * around what they touch and no more. All find what the file holds.
 */
static void check_in_order(void)
{
	const long all = 16 * MIB, pieces = all / PIECE, each = PIECE / PAGE;
	long file = MUST(open_file("/data/long", READ_WRITE | MADE)), at, most = 0;
	char *shown;

	for (at = 0; at < pieces; at++) {
		long page;

		for (page = 0; page < each; page++)
			*(long *)(bytes + page * PAGE) = at * each + page + 1;
		GIVES(call(PWRITE, file, (long)bytes, PIECE, at * PIECE, 0, 0), PIECE);
	}

	shown = map(file, all, PRIVATE);
	for (at = 0; at < pieces; at += 3)
		GIVES(*(volatile long *)(shown + at * PIECE + 5 * PAGE), at * each + 6);
	GIVES(has_there(shown, all / PAGE), (pieces + 2) / 3 * each);
	MUST(call(MUNMAP, (long)shown, all, 0, 0, 0, 0));

	shown = (char *)MUST(call(MMAP, 0, all, 5, PRIVATE, file, 0));
	for (at = 0; at < pieces / 2; at++)
		GIVES(*(volatile long *)(shown + at * PIECE), at * each + 1);
	GIVES(has_there(shown, all / PAGE), pieces / 2 * each);
	MUST(call(MUNMAP, (long)shown, all, 0, 0, 0, 0));

	shown = map(file, all, PRIVATE);
	for (at = 0; at < all / PAGE; at++) {
		GIVES(*(volatile long *)(shown + at * PAGE), at + 1);
		if (at % each == 0 && at < all / PAGE / 2) {
			long more = has_there(shown, all / PAGE) - at - each;

			CHECK(more >= 0 && more <= at / 4 + each && more <= 2 * MIB / PAGE);
			most = more > most ? more : most;
		}
	}
	CHECK(most);
	say_number("plain: of a file that was read in order at most ", most * 4);
	say(" KiB came before they were read\n");
	MUST(call(MUNMAP, (long)shown, all, 0, 0, 0, 0));
	close_file(file);
	MUST(call(UNLINKAT, AT_CWD, (long)"/data/long", 0, 0, 0, 0));
}

/* write() and the pages of a program are the same bytes, and a file is as long as it says. */
static void check_one_copy(void)
{
	long file = MUST(open_file("/data/one", READ_WRITE | MADE)), at;
	char *shown, *own;

	put(file, 0, 'a', 3 * PAGE + 100);
	GIVES(about(file).size, 3 * PAGE + 100);
	GIVES(about(file).blocks, 4 * PAGE / 512);
	shown = map(file, 4 * PAGE, SHARED);
	CHECK(shown[0] == 'a' && shown[3 * PAGE + 99] == 'a' && !shown[3 * PAGE + 100]);
	put(file, PAGE + 20, 'b', 10);
	CHECK(shown[PAGE + 19] == 'a' && shown[PAGE + 20] == 'b' && shown[PAGE + 30] == 'a');
	shown[2 * PAGE + 5] = 'c';
	CHECK(holds(file, 2 * PAGE + 5, 'c', 1) && holds(file, 2 * PAGE + 6, 'a', 10));
	/* What a program wrote after the end is not the file's, also once the file is longer. */
	shown[3 * PAGE + 200] = 'x';
	put(file, 3 * PAGE + 300, 'd', 1);
	CHECK(holds(file, 3 * PAGE + 100, 0, 200) && holds(file, 3 * PAGE + 300, 'd', 1));
	/* A sync takes the pages away, and the next touch brings them back. */
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	CHECK(shown[2 * PAGE + 5] == 'c');
	shown[0] = 'e';
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	CHECK(holds(file, 0, 'e', 1));
	/* A copy of its own is not the file's. */
	own = map(file, PAGE, PRIVATE);
	own[0] = 'z';
	CHECK(shown[0] == 'e' && holds(file, 0, 'e', 1));
	MUST(call(MUNMAP, (long)own, PAGE, 0, 0, 0, 0));
	/* Cut while it is in memory, and longer again: what was cut off is gone. */
	MUST(call(FTRUNCATE, file, PAGE + 10, 0, 0, 0, 0));
	GIVES(about(file).size, PAGE + 10);
	CHECK(shown[PAGE + 9] == 'a' && !shown[PAGE + 10]);
	MUST(call(FTRUNCATE, file, 3 * PAGE, 0, 0, 0, 0));
	CHECK(holds(file, PAGE + 10, 0, 2 * PAGE - 10));
	for (at = PAGE + 10; at < 3 * PAGE; at++)
		CHECK(!shown[at]);
	MUST(call(MUNMAP, (long)shown, 4 * PAGE, 0, 0, 0, 0));
	close_file(file);
}

/* What hosted_data says of itself behind `name`, in what /proc has of the mounts. */
static long told(const char *name)
{
	static char text[4 * PAGE];
	long file = MUST(open_file("/proc/self/mountstats", 0)), length = 0, got, at, value = 0;
	word letters = 0;

	while ((got = MUST(call(PREAD, file, (long)text + length, (long)sizeof(text) - length, length, 0, 0))))
		length += got;
	close_file(file);
	while (name[letters])
		letters++;
	for (at = 0; at + (long)letters < length; at++) {
		word same = 0;

		while (same < letters && text[at + (long)same] == name[same])
			same++;
		if (same == letters)
			break;
	}
	CHECK(at + (long)letters < length);
	for (at += (long)letters; at < length && text[at] >= '0' && text[at] <= '9'; at++)
		value = value * 10 + text[at] - '0';
	return value;
}

#define LARGE MIB

/* Whether `at` holds the file check_large() made: its pieces have a letter each. */
static int is_large(const char *at, long length)
{
	long place;

	for (place = 0; place < length; place++)
		if (at[place] != 'A' + place / PIECE)
			return 0;
	return 1;
}

/*
 * Large reads: into memory that something holds in the kernel's they go straight, and past the host's cache
 * when that is asked for and the host's disk has all of the file. Whichever way it is, a read gives what the
 * file holds.
 */
static void check_large(void)
{
	struct { char *at; long length; } held;
	long file, past_cache, at, ring, straight, past;
	word about_ring[15] = { 0 };
	char *into, *shown;

	call(MKDIRAT, AT_CWD, (long)"/proc", 0755, 0, 0, 0);
	MUST(call(MOUNT, (long)"proc", (long)"/proc", (long)"proc", 0, 0, 0));
	file = MUST(open_file("/data/large", READ_WRITE | MADE));
	for (at = 0; at < LARGE; at += PIECE)
		put(file, at, (char)('A' + at / PIECE), PIECE);
	put(file, LARGE, 'x', 100);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	past_cache = MUST(open_file("/data/large", PAST_CACHE));
	into = (char *)MUST(call(MMAP, 0, 2 * LARGE, 3, PRIVATE | 0x20, -1, 0));
	straight = told(" straight ");
	past = told(" past ");
	/* Memory of the program's own. */
	GIVES(call(PREAD, past_cache, (long)into, 2 * LARGE, 0, 0, 0), LARGE + 100);
	CHECK(is_large(into, LARGE) && into[LARGE] == 'x' && into[LARGE + 99] == 'x' && !into[LARGE + 100]);
	CHECK(told(" past ") > past);
	GIVES(told(" straight "), straight);
	/* The ring holds it from here on. */
	ring = MUST(call(RING_SETUP, 1, (long)about_ring, 0, 0, 0, 0));
	held.at = into;
	held.length = 2 * LARGE;
	MUST(call(RING_REGISTER, ring, 0, (long)&held, 1, 0, 0));
	memset(into, 0, 2 * LARGE);
	past = told(" past ");
	GIVES(call(PREAD, file, (long)into, 2 * LARGE, 0, 0, 0), LARGE + 100);
	CHECK(is_large(into, LARGE) && into[LARGE] == 'x' && into[LARGE + 99] == 'x' && !into[LARGE + 100]);
	CHECK(told(" straight ") > straight);
	GIVES(told(" past "), past);
	/* From the middle of a page into the middle of one. */
	memset(into, 0, 2 * LARGE);
	GIVES(call(PREAD, file, (long)into + 10, LARGE - 3, 3, 0, 0), LARGE - 3);
	CHECK(!into[9] && into[10] == 'A' && into[10 + PIECE - 4] == 'A' && into[10 + PIECE - 3] == 'B' &&
	      into[LARGE + 6] == 'A' + LARGE / PIECE - 1 && !into[LARGE + 7]);
	memset(into, 0, 2 * LARGE);
	straight = told(" straight ");
	GIVES(call(PREAD, past_cache, (long)into, 2 * LARGE, 0, 0, 0), LARGE + 100);
	CHECK(is_large(into, LARGE) && into[LARGE] == 'x' && into[LARGE + 99] == 'x' && !into[LARGE + 100]);
	CHECK(told(" straight ") > straight && told(" past ") > past);
	/* What was only just written, in either way. */
	put(file, PIECE + 5, 'z', 1);
	GIVES(call(PREAD, past_cache, (long)into, LARGE, 0, 0, 0), LARGE);
	CHECK(into[PIECE + 4] == 'B' && into[PIECE + 5] == 'z' && into[PIECE + 6] == 'B');
	shown = map(file, LARGE, SHARED);
	shown[2 * PIECE + 5] = 'y';
	GIVES(call(PREAD, past_cache, (long)into, LARGE, 0, 0, 0), LARGE);
	CHECK(into[PIECE + 5] == 'z' && into[2 * PIECE + 5] == 'y' && into[2 * PIECE + 6] == 'C');
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	past = told(" past ");
	memset(into, 0, LARGE);
	GIVES(call(PREAD, past_cache, (long)into, LARGE, 0, 0, 0), LARGE);
	CHECK(into[PIECE + 5] == 'z' && into[2 * PIECE + 5] == 'y' && into[LARGE - 1] == 'P');
	CHECK(told(" past ") > past);
	MUST(call(MUNMAP, (long)shown, LARGE, 0, 0, 0, 0));
	/* A file that is cut after it was read so. */
	MUST(call(FTRUNCATE, file, PIECE, 0, 0, 0, 0));
	GIVES(call(PREAD, past_cache, (long)into, LARGE, 0, 0, 0), PIECE);
	close_file(ring);
	close_file(past_cache);
	close_file(file);
	MUST(call(MUNMAP, (long)into, 2 * LARGE, 0, 0, 0, 0));
	MUST(call(UNLINKAT, AT_CWD, (long)"/data/large", 0, 0, 0, 0));
	MUST(call(UMOUNT, (long)"/proc", 0, 0, 0, 0, 0));
}

/* struct hosted_link_file, and HOSTED_LINK_CONNECT and HOSTED_LINK_LEND_FILE. */
struct loan {
	word address, length, key[2], least, lent;
};
#define CONNECT 0x48d0L
#define LEND_FILE 0xc03048d3L

/* The number of the device `name` among the kernel's (/proc/misc), or -1. */
static long device_number(const char *name)
{
	static char text[PAGE];
	long file = MUST(open_file("/proc/misc", 0)), length = MUST(call(READ, file, (long)text, sizeof(text), 0, 0, 0));
	long at = 0;

	close_file(file);
	while (at < length) {
		long number = 0, same = 0;

		while (at < length && text[at] == ' ')
			at++;
		while (at < length && text[at] >= '0' && text[at] <= '9')
			number = number * 10 + text[at++] - '0';
		at++;
		while (at + same < length && name[same] && text[at + same] == name[same])
			same++;
		if (!name[same] && at + same < length && text[at + same] == '\n')
			return number;
		while (at < length && text[at++] != '\n')
			;
	}
	return -1;
}

static void hear(long link, void *to, long length)
{
	long got = 0;

	while (got < length) {
		long more = MUST(call(READ, link, (long)to + got, length - got, 0, 0, 0));

		CHECK(more);
		got += more;
	}
}

/*
 * Lends what is at `at`: `alike` bytes from there are alike, and the host's program reads just what is there if
 * they are `lent`.
 */
static void lends(long link, const char *at, long length, long least, long alike, int lent)
{
	struct loan loan = { (word)at, (word)length, { 11, 22 }, (word)least, 7 };
	word heard[3], sum = 0;
	long place;

	GIVES(call(IOCTL, link, LEND_FILE, (long)&loan, 0, 0, 0), 0);
	GIVES(loan.length, alike);
	GIVES(loan.lent, lent);
	if (!lent)
		return;
	hear(link, heard, sizeof(heard));
	GIVES(heard[0], alike);
	CHECK(heard[2] == (word)at);
	for (place = 0; place < alike; place++)
		sum += (word)(unsigned char)at[place] * (word)(place % 251 + 1);
	CHECK(heard[1] == sum);
}

/*
 * What a program has of a file in its memory is lent to the host as the file, up to where the program wrote or
 * the file ends (net/link_file.c). Only a host with a program that borrows files is asked (Windows).
 */
static void check_lent(void)
{
	static const word key[2] = { 11, 22 };
	struct loan loan = { 0 };
	long number, device, link, file, at;
	char *own, *shown, answer;

	MUST(call(MOUNT, (long)"proc", (long)"/proc", (long)"proc", 0, 0, 0));
	number = device_number("host-borrow");
	MUST(call(UMOUNT, (long)"/proc", 0, 0, 0, 0, 0));
	if (number < 0) {
		say("plain: no program of the host borrows files here\n");
		return;
	}
	MUST(call(MKNODAT, AT_CWD, (long)"/dev/host-borrow", 0020600, 10 << 8 | (number & 0xff) | (number & ~0xffL) << 12,
		  0, 0));
	device = MUST(open_file("/dev/host-borrow", READ_WRITE));
	link = MUST(call(IOCTL, device, CONNECT, 0, 0, 0, 0));
	GIVES(call(WRITE, link, (long)key, sizeof(key), 0, 0, 0), sizeof(key));
	hear(link, &answer, 1);
	file = MUST(open_file("/data/lent", READ_WRITE | MADE));
	for (at = 0; at < LARGE; at += PIECE)
		put(file, at, (char)('A' + at / PIECE), PIECE);
	put(file, LARGE, 'x', 100);
	/* Not on the disk yet, and then on it. */
	own = map(file, 2 * LARGE, PRIVATE);
	lends(link, own + 10, LARGE, 1, LARGE, 1);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	lends(link, own + 10, LARGE, 1, LARGE, 1);
	/* Up to the end of the file, and what is after it. */
	lends(link, own + PAGE - 1, LARGE + PAGE, 1, LARGE + 100 - PAGE + 1, 1);
	lends(link, own + LARGE + 100, 10, 1, 10, 0);
	/* A page that the program wrote is its own, and so are two of them. */
	own[5 * PAGE + 1] = 'z';
	lends(link, own, LARGE, 1, 5 * PAGE, 1);
	lends(link, own, LARGE, 6 * PAGE, 5 * PAGE, 0);
	lends(link, own + 5 * PAGE, LARGE, 1, PAGE, 0);
	own[6 * PAGE] = 'z';
	lends(link, own + 5 * PAGE + 7, LARGE, 1, 2 * PAGE - 7, 0);
	lends(link, own + 7 * PAGE, LARGE - 7 * PAGE, 1, LARGE - 7 * PAGE, 1);
	/* What a program writes to the file in its memory is lent with it. */
	shown = map(file, LARGE, SHARED);
	shown[9 * PAGE + 9] = 'y';
	CHECK(own[9 * PAGE + 9] == 'y');
	lends(link, shown, LARGE, 1, LARGE, 1);
	MUST(call(MUNMAP, (long)shown, LARGE, 0, 0, 0, 0));
	/* The memory is the file's still when nobody has it open and it has no name. */
	close_file(file);
	MUST(call(UNLINKAT, AT_CWD, (long)"/data/lent", 0, 0, 0, 0));
	lends(link, own + 8 * PAGE, LARGE / 2, 1, LARGE / 2, 1);
	MUST(call(MUNMAP, (long)own, 2 * LARGE, 0, 0, 0, 0));
	loan.address = (word)own;
	loan.length = PAGE;
	GIVES(call(IOCTL, link, LEND_FILE, (long)&loan, 0, 0, 0), -14);
	/* Memory of no file, and a file that may not be read there. */
	own = (char *)MUST(call(MMAP, 0, PIECE, 3, PRIVATE | 0x20, -1, 0));
	lends(link, own, PIECE, 1, PIECE, 0);
	MUST(call(MUNMAP, (long)own, PIECE, 0, 0, 0, 0));
	file = MUST(open_file("/data/lent", READ_WRITE | MADE));
	put(file, 0, 'a', PAGE);
	own = (char *)MUST(call(MMAP, 0, PAGE, 0, PRIVATE, file, 0));
	lends(link, own, PAGE, 1, PAGE, 0);
	MUST(call(MUNMAP, (long)own, PAGE, 0, 0, 0, 0));
	close_file(file);
	MUST(call(UNLINKAT, AT_CWD, (long)"/data/lent", 0, 0, 0, 0));
	close_file(link);
	close_file(device);
	say("plain: a program of the host read the files that were lent to it\n");
}

static void check_times(void)
{
	long file = MUST(open_file("/data/times", READ_WRITE | MADE)), times[4] = { 1000, 5, 2000, 7 };
	struct about before;

	put(file, 0, 't', 100);
	MUST(call(UTIMENSAT, file, 0, (long)times, 0, 0, 0));
	before = about(file);
	/* ext4 has the length only now, and that is no change of the file. */
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	GIVES(about(file).written[0], 2000);
	GIVES(about(file).written[1], 7);
	GIVES(about(file).changed[1], before.changed[1]);
	close_file(file);
}

static void check_holes(void)
{
	long file = MUST(open_file("/data/holes", READ_WRITE | MADE)), at;
	char *shown;

	put(file, 0, 'h', PAGE);
	put(file, 8 * MIB, 'i', PAGE);
	GIVES(about(file).size, 8 * MIB + PAGE);
	/* The host may count what is beside a hole in pieces of its own as no hole. */
	CHECK(about(file).blocks <= 4 * PIECE / 512);
	GIVES(call(LSEEK, file, 0, SEEK_DATA, 0, 0, 0), 0);
	at = call(LSEEK, file, 0, SEEK_HOLE, 0, 0, 0);
	CHECK(at >= PAGE && at <= PIECE);
	at = call(LSEEK, file, at, SEEK_DATA, 0, 0, 0);
	CHECK(at > 8 * MIB - PIECE && at <= 8 * MIB);
	GIVES(call(LSEEK, file, 8 * MIB, SEEK_HOLE, 0, 0, 0), 8 * MIB + PAGE);
	GIVES(call(LSEEK, file, 8 * MIB + PAGE, SEEK_DATA, 0, 0, 0), -ENXIO);
	/* Written, and looked for before any disk has it. */
	put(file, 4 * MIB + 10, 'j', 10);
	at = call(LSEEK, file, 4 * MIB, SEEK_DATA, 0, 0, 0);
	CHECK(at >= 4 * MIB && at <= 4 * MIB + 10);
	/* A program writes into the hole in its memory, beside what write() put there. */
	put(file, 6 * MIB + 10, 'j', 10);
	shown = map(file, 8 * MIB, SHARED);
	shown[6 * MIB + PAGE] = 'k';
	shown[2 * MIB] = 'l';
	CHECK(shown[6 * MIB + 10] == 'j' && !shown[6 * MIB + 9]);
	CHECK(holds(file, 6 * MIB + 10, 'j', 10) && holds(file, 6 * MIB + PAGE, 'k', 1));
	GIVES(call(LSEEK, file, 2 * MIB, SEEK_DATA, 0, 0, 0), 2 * MIB);
	CHECK(shown[2 * MIB] == 'l');
	/* A hole of any bytes, and what is around it stays. */
	put(file, MIB, 'm', 2 * PIECE);
	MUST(call(FALLOCATE, file, PUNCH_HOLE, MIB + 100, PIECE + PAGE, 0, 0));
	CHECK(holds(file, MIB, 'm', 100) && holds(file, MIB + 100, 0, PIECE + PAGE));
	CHECK(holds(file, MIB + 100 + PIECE + PAGE, 'm', PIECE - PAGE - 100));
	MUST(call(FALLOCATE, file, ZERO_RANGE | KEEP_SIZE, MIB + 10, 50, 0, 0));
	CHECK(holds(file, MIB, 'm', 10) && holds(file, MIB + 10, 0, 50) && holds(file, MIB + 60, 'm', 40));
	GIVES(call(FALLOCATE, file, COLLAPSE, 0, PAGE, 0, 0), -EOPNOTSUPP);
	MUST(call(MUNMAP, (long)shown, 8 * MIB, 0, 0, 0, 0));
	/* Longer without a byte written takes no room. */
	MUST(call(FTRUNCATE, file, 64 * MIB, 0, 0, 0, 0));
	CHECK(about(file).blocks <= 16 * PIECE / 512);
	CHECK(holds(file, 40 * MIB, 0, PAGE));
	close_file(file);
}

static void check_room(void)
{
	long file = MUST(open_file("/data/room", READ_WRITE | MADE));

	put(file, 0, 'r', 100);
	MUST(call(FALLOCATE, file, KEEP_SIZE, 0, 4 * MIB, 0, 0));
	GIVES(about(file).size, 100);
	CHECK(about(file).blocks >= 4 * MIB / 512);
	put(file, 100, 's', PAGE);
	GIVES(about(file).size, 100 + PAGE);
	CHECK(holds(file, 0, 'r', 100) && holds(file, 100, 's', PAGE));
	MUST(call(FALLOCATE, file, 0, 0, MIB, 0, 0));
	GIVES(about(file).size, MIB);
	CHECK(holds(file, 100, 's', PAGE) && holds(file, 100 + PAGE, 0, MIB - 100 - PAGE));
	/* A cut gives back what was kept past the end. */
	MUST(call(FTRUNCATE, file, 100, 0, 0, 0, 0));
	MUST(call(FTRUNCATE, file, MIB, 0, 0, 0, 0));
	CHECK(holds(file, 0, 'r', 100) && holds(file, 100, 0, MIB - 100));
	close_file(file);
}

/* struct statfs, of which the kernel fills 120 bytes. */
struct space {
	long kind, block, blocks, free, available, files, files_free, rest[9];
};

static struct space space_of(const char *path)
{
	struct space says;

	MUST(call(STATFS, (long)path, (long)&says, 0, 0, 0, 0));
	return says;
}

static void check_space(void)
{
	struct space data = space_of("/data"), lower = space_of("/lower");

	/* The host's volume is larger than the ext4, and all of what is free there is the files'. */
	CHECK(data.blocks > lower.blocks);
	GIVES(data.available, data.free);
	CHECK(data.files_free > lower.files_free);
	say_number("plain: the volume has ", data.blocks / 256);
	say_number(" MiB, of which are free ", data.free / 256);
	say("\n");
}

static void check_handles(void)
{
	static struct {
		half size;
		int kind;
		char bytes[128];
	} handle = { 128, 0, { 0 } };
	long folder = MUST(open_file("/data", 0)), file;
	int mount = 0;

	make_folder("/data/inner");
	file = MUST(open_file("/data/inner/handle", READ_WRITE | MADE));
	put(file, 0, 'q', 10);
	close_file(file);
	MUST(call(NAME_TO_HANDLE, AT_CWD, (long)"/data/inner/handle", (long)&handle, (long)&mount, 0, 0));
	file = MUST(call(OPEN_BY_HANDLE, folder, (long)&handle, READ_WRITE, 0, 0, 0));
	CHECK(holds(file, 0, 'q', 10));
	put(file, 10, 'q', 10);
	close_file(file);
	handle.size = 128;
	MUST(call(NAME_TO_HANDLE, AT_CWD, (long)"/data/inner", (long)&handle, (long)&mount, 0, 0));
	close_file(MUST(call(OPEN_BY_HANDLE, folder, (long)&handle, 0, 0, 0, 0)));
	close_file(folder);
	file = MUST(open_file("/data/inner/handle", READ_WRITE));
	GIVES(about(file).size, 20);
	close_file(file);
}

/* What the folder `path` says that the file `name` in it is, or -1 when it does not have it. */
static long listed(const char *path, const char *name)
{
	long folder = MUST(open_file(path, 0)), got, at, found = -1;

	while ((got = MUST(call(GETDENTS, folder, (long)bytes, sizeof(bytes), 0, 0, 0))) > 0)
		for (at = 0; at < got; at += *(unsigned short *)(bytes + at + 16)) {
			const char *own = bytes + at + 19;
			word same = 0;

			while (own[same] && own[same] == name[same])
				same++;
			if (own[same] == name[same])
				found = (unsigned char)bytes[at + 18];
		}
	close_file(folder);
	return found;
}

/* A file from below that is gone from `name` in the overlayfs: the device 0:0 has its name above. */
static void is_covered(const char *name, const char *over, const char *upper)
{
	long file;

	GIVES(open_file(over, 0), -ENOENT);
	GIVES(listed("/over", name), -1);
	GIVES(listed("/data/upper", name), 2);	/* DT_CHR */
	file = MUST(open_file(upper, 010000000));	/* O_PATH */
	CHECK((about(file).mode & 0170000) == 0020000 && about(file).special == 0);
	close_file(file);
}

/* As a container has its files: made, copied up from below, renamed and deleted. */
/*
 * There is no fs-verity: its tree would be in the host's file, which holds just what the guest's does. Who
 * asks for it, as containerd does each time it starts, hears that from an ext4 without it as well.
 */
static void check_verity(void)
{
	static half how[32] = { 1, 1, PAGE };	/* its version, SHA-256 and the size of a block */
	long file = MUST(open_file("/data/verity", READ_WRITE | MADE));

	put(file, 0, 'v', PAGE);
	close_file(file);
	file = MUST(open_file("/data/verity", 0));
	GIVES(call(IOCTL, file, ENABLE_VERITY, (long)how, 0, 0, 0), -EOPNOTSUPP);
	GIVES(call(IOCTL, file, MEASURE_VERITY, (long)how, 0, 0, 0), -EOPNOTSUPP);
	GIVES(call(IOCTL, file, READ_VERITY_METADATA, (long)how, 0, 0, 0), -EOPNOTSUPP);
	CHECK(holds(file, 0, 'v', PAGE));
	close_file(file);
	MUST(call(UNLINKAT, AT_CWD, (long)"/data/verity", 0, 0, 0, 0));
}

/*
 * What goes through pipes into a file without a program's memory (splice, tee) is in the file, as the tee of
 * newer distributions writes. `path` is given its text and is looked at again once it was closed.
 */
static void put_through_pipes(const char *path, long length)
{
	int from[2], once[2], again[2];
	long file = MUST(open_file(path, READ_WRITE | MADE | EMPTIED)), null = MUST(open_file("/null", READ_WRITE));

	MUST(call(PIPE2, (long)from, 02000000, 0, 0, 0, 0));
	MUST(call(PIPE2, (long)once, 02000000, 0, 0, 0, 0));
	MUST(call(PIPE2, (long)again, 02000000, 0, 0, 0, 0));
	memset(bytes, 's', (word)length);
	GIVES(call(WRITE, from[1], (long)bytes, length, 0, 0, 0), length);
	GIVES(call(SPLICE, from[0], 0, once[1], 0, MIB, 0), length);
	GIVES(call(TEE, once[0], again[1], length, 0, 0, 0), length);
	GIVES(call(SPLICE, again[0], 0, null, 0, length, 0), length);
	GIVES(call(SPLICE, once[0], 0, file, 0, length, 0), length);
	GIVES(about(file).size, length);
	CHECK(holds(file, 0, 's', length));
	close_file(file);
	close_file(null);
	file = MUST(open_file(path, 0));
	CHECK(about(file).size == length && holds(file, 0, 's', length));
	close_file(file);
	for (int at = 0; at < 2; at++) {
		close_file(from[at]);
		close_file(once[at]);
		close_file(again[at]);
	}
}

static void check_pipes(const char *path)
{
	put_through_pipes(path, 150);
	put_through_pipes(path, 2 * PAGE + 7);
	put_through_pipes(path, 150);
}

static void check_overlay(void)
{
	long file;
	char value[8];

	make_folder("/data/below");
	make_folder("/data/below/folder");
	close_file(MUST(open_file("/data/below/folder/inside", READ_WRITE | MADE)));
	close_file(MUST(open_file("/data/below/gone", READ_WRITE | MADE)));
	file = MUST(open_file("/data/below/moved", READ_WRITE | MADE));
	put(file, 0, 'm', 10);
	close_file(file);
	make_folder("/data/upper");
	make_folder("/data/work");
	file = MUST(open_file("/data/below/old", READ_WRITE | MADE));
	put(file, 0, 'o', 3 * PAGE + 1);
	close_file(file);
	MUST(call(MOUNT, (long)"overlay", (long)"/over", (long)"overlay", 0,
		  (long)"lowerdir=/data/below,upperdir=/data/upper,workdir=/data/work", 0));
	file = MUST(open_file("/over/old", READ_WRITE));
	put(file, PAGE, 'p', 1);
	CHECK(holds(file, 0, 'o', PAGE) && holds(file, PAGE, 'p', 1) && holds(file, PAGE + 1, 'o', 2 * PAGE));
	close_file(file);
	file = MUST(open_file("/over/new", READ_WRITE | MADE));
	put(file, 0, 'n', 10);
	close_file(file);
	MUST(call(SETXATTR, (long)"/over/new", (long)"user.word", (long)"yes", 3, 0, 0));
	MUST(call(RENAMEAT, AT_CWD, (long)"/over/new", AT_CWD, (long)"/over/old", 0, 0));
	GIVES(call(GETXATTR, (long)"/data/upper/old", (long)"user.word", (long)value, 8, 0, 0), 3);
	MUST(call(UNLINKAT, AT_CWD, (long)"/over/gone", 0, 0, 0, 0));
	is_covered("gone", "/over/gone", "/data/upper/gone");
	MUST(call(RENAMEAT, AT_CWD, (long)"/over/moved", AT_CWD, (long)"/over/there", 0, 0));
	is_covered("moved", "/over/moved", "/data/upper/moved");
	file = MUST(open_file("/over/there", 0));
	CHECK(about(file).size == 10 && holds(file, 0, 'm', 10));
	close_file(file);
	/* A folder in place of one from below does not show what that one has. */
	MUST(call(UNLINKAT, AT_CWD, (long)"/over/folder/inside", 0, 0, 0, 0));
	MUST(call(UNLINKAT, AT_CWD, (long)"/over/folder", 0x200, 0, 0, 0));	/* AT_REMOVEDIR */
	is_covered("folder", "/over/folder", "/data/upper/folder");
	make_folder("/over/folder");
	GIVES(open_file("/over/folder/inside", 0), -ENOENT);
	GIVES(call(GETXATTR, (long)"/data/upper/folder", (long)"trusted.overlay.opaque", (long)value, 8, 0, 0), 1);
	check_pipes("/over/through");
	MUST(call(UMOUNT, (long)"/over", 0, 0, 0, 0, 0));
	file = MUST(open_file("/data/upper/through", 0));
	CHECK(about(file).size == 150 && holds(file, 0, 's', 150));
	close_file(file);
	/* What is the file system's own is no program's. */
	GIVES(call(GETXATTR, (long)"/data/holes", (long)"trusted.dsx.room", (long)value, 8, 0, 0), -ENODATA);
}

/*
 * What the ext4 itself says of files that were written and closed, and that nobody synced: it is all that the
 * next mount has. The ext4 is looked at through its own mount.
 */
static long kept(const char *path)
{
	long file = MUST(open_file(path, 0)), size = about(file).size;

	close_file(file);
	return size;
}

static void write_word(const char *path, long flags, long length)
{
	long file = MUST(open_file(path, READ_WRITE | MADE | flags));

	memset(bytes, 'w', (word)length);
	GIVES(call(WRITE, file, (long)bytes, length, 0, 0, 0), length);
	close_file(file);
}

/*
 * The files of a distribution as it ends: an overlayfs over what is below and over plain files, whose ext4
 * nobody has mounted by itself any more. Somebody still has a folder there when it is all taken away.
 */
static void check_end(void)
{
	long folder, below;

	make_folder("/data/end");
	make_folder("/data/end-work");
	make_folder("/data/end-below");
	make_folder("/data/end-below/etc");
	write_word("/data/end-below/etc/there", 0, 1000);
	MUST(call(UMOUNT, (long)"/lower", DETACHED, 0, 0, 0, 0));
	MUST(call(MOUNT, (long)"overlay", (long)"/over", (long)"overlay", 0,
		  (long)"lowerdir=/data/end-below,upperdir=/data/end,workdir=/data/end-work", 0));
	/* A new file in a folder from below, one that is there below, and both through pipes. */
	write_word("/over/etc/new", EMPTIED, 150);
	write_word("/over/etc/there", EMPTIED, 160);
	put_through_pipes("/over/etc/piped", 170);
	write_word("/over/etc/again", EMPTIED, 5000);
	write_word("/over/etc/again", EMPTIED, 180);
	GIVES(kept("/over/etc/new"), 150);
	folder = MUST(open_file("/data", 0));
	below = MUST(open_file("/over/etc", 0));
	MUST(call(SYNCFS, folder, 0, 0, 0, 0, 0));
	MUST(call(UMOUNT, (long)"/over", DETACHED, 0, 0, 0, 0));
	MUST(call(UMOUNT, (long)"/data", DETACHED, 0, 0, 0, 0));
	/* The same ext4 is there still, for those who have the folders. */
	MUST(call(MOUNT, (long)"/dev/plain-data", (long)"/lower", (long)"ext4", 0, 0, 0));
	GIVES(kept("/lower/files/end/etc/new"), 150);
	GIVES(kept("/lower/files/end/etc/there"), 160);
	GIVES(kept("/lower/files/end/etc/piped"), 170);
	GIVES(kept("/lower/files/end/etc/again"), 180);
	close_file(below);
	close_file(folder);
	MUST(call(UMOUNT, (long)"/lower", 0, 0, 0, 0, 0));
	mount_it();
	GIVES(kept("/data/end/etc/new"), 150);
	GIVES(kept("/data/end/etc/piped"), 170);
}

/*
 * The kernel lets go of names that nobody uses when memory is short, and when nobody looks at the guest. What
 * was written to a file before is still the file's: ext4 has its length after a sync, with no name of it left.
 */
static void check_forgotten(void)
{
	long file, folder;

	MUST(call(MKDIRAT, AT_CWD, (long)"/names", 0755, 0, 0, 0));
	MUST(call(MOUNT, (long)"proc", (long)"/names", (long)"proc", 0, 0, 0));
	write_word("/data/forgotten", EMPTIED, 200);
	write_word("/data/forgotten-far", EMPTIED, 2 * PAGE + 5);
	file = MUST(open_file("/names/sys/vm/drop_caches", 1));
	GIVES(call(WRITE, file, (long)"2", 1, 0, 0, 0), 1);
	close_file(file);
	folder = MUST(open_file("/data", 0));
	GIVES(call(SYNCFS, folder, 0, 0, 0, 0, 0), 0);
	close_file(folder);
	GIVES(kept("/lower/files/forgotten"), 200);
	GIVES(kept("/lower/files/forgotten-far"), 2 * PAGE + 5);
	MUST(call(UMOUNT, (long)"/names", 0, 0, 0, 0, 0));
}

/* A file system that is made one to read alone has all that was written before on its disk. */
static void check_read_only(void)
{
	long file;

	write_word("/data/read-only", EMPTIED, 190);
	MUST(call(MOUNT, 0, (long)"/data", 0, REMOUNTED | READ_ONLY, 0, 0));
	GIVES(kept("/lower/files/read-only"), 190);
	unmount_it();
	mount_it();
	file = MUST(open_file("/data/read-only", 0));
	CHECK(about(file).size == 190 && holds(file, 0, 'w', 190));
	close_file(file);
}

static void name_number(char *path, long number)
{
	word at;

	for (at = 5; at--; number /= 10)
		path[at] = (char)('0' + number % 10);
}

/* More files than the ext4 has places for. */
static void check_growth(void)
{
	static char path[] = "/data/many/00000";
	long before = space_of("/lower").files, number;

	make_folder("/data/many");
	CHECK(before < FILES);
	for (number = 0; number < FILES; number++) {
		name_number(path + 11, number);
		close_file(MUST(open_file(path, READ_WRITE | MADE)));
	}
	CHECK(space_of("/lower").files > before);
	say_number("plain: the ext4 had places for ", before);
	say_number(" files and has for ", space_of("/lower").files);
	say("\n");
}

static void check_again(void)
{
	long file = MUST(open_file("/data/one", READ_WRITE));

	GIVES(about(file).size, 3 * PAGE);
	CHECK(holds(file, 0, 'e', 1) && holds(file, 1, 'a', PAGE - 1) && holds(file, PAGE + 10, 0, 2 * PAGE - 10));
	close_file(file);
	file = MUST(open_file("/data/holes", READ_WRITE));
	GIVES(about(file).size, 64 * MIB);
	CHECK(about(file).blocks <= 16 * PIECE / 512);
	CHECK(holds(file, 4 * MIB + 10, 'j', 10) && holds(file, 6 * MIB + PAGE, 'k', 1) &&
	      holds(file, 2 * MIB, 'l', 1) && holds(file, 8 * MIB, 'i', PAGE));
	close_file(file);
	file = MUST(open_file("/data/upper/old", READ_WRITE));
	CHECK(about(file).size == 10 && holds(file, 0, 'n', 10));
	close_file(file);
	close_file(MUST(open_file("/data/many/19999", READ_WRITE)));
}

/* How many pages the limit still leaves. */
static long left(void)
{
	return space_of("/data").free;
}

/* Mounted with 8 MiB, of which 2 are said to be used. */
static void check_limit(void)
{
	long first, second, sparse, before, at;
	int i;

	GIVES(space_of("/data").blocks, 8 * MIB / PAGE);
	GIVES(left(), 6 * MIB / PAGE);
	first = MUST(open_file("/data/first", READ_WRITE | MADE));
	for (at = 0; at < 4 * MIB; at += 2 * PIECE)
		put(first, at, 'r', 2 * PIECE);
	GIVES(left(), 2 * MIB / PAGE);
	second = MUST(open_file("/data/second", READ_WRITE | MADE));
	GIVES(call(FALLOCATE, second, 0, 0, 3 * MIB, 0, 0), -ENOSPC);
	GIVES(about(second).size, 0);
	GIVES(left(), 2 * MIB / PAGE);
	MUST(call(FALLOCATE, second, 0, 0, 2 * MIB, 0, 0));
	GIVES(left(), 0);
	GIVES(call(PWRITE, second, (long)bytes, 1, 2 * MIB, 0, 0), -ENOSPC);
	/* What has its room is written still, and every byte that is given back is there at once. */
	put(second, MIB, 's', PAGE);
	MUST(call(FTRUNCATE, first, MIB + 1, 0, 0, 0, 0));
	GIVES(left(), 3 * MIB / PAGE - 1);
	MUST(call(UNLINKAT, AT_CWD, (long)"/data/first", 0, 0, 0, 0));
	GIVES(left(), 3 * MIB / PAGE - 1);
	close_file(first);
	GIVES(left(), 4 * MIB / PAGE);
	/*
	 * A cut just before that has a work item hold what is left of the file, once the host's disk has the cut.
	 * That is a while later, so the file goes after another time in each turn: with its name first, or with
	 * whoever has it open.
	 */
	for (i = 0; i < 1000; i++) {
		long time[2] = { 0, i * 10000L };

		first = MUST(open_file("/data/first", READ_WRITE | MADE));
		put(first, 0, 'r', 2 * PIECE);
		MUST(call(FTRUNCATE, first, PAGE + 1, 0, 0, 0, 0));
		MUST(call(NANOSLEEP, (long)time, 0, 0, 0, 0, 0));
		if (i & 1)
			close_file(first);
		MUST(call(UNLINKAT, AT_CWD, (long)"/data/first", 0, 0, 0, 0));
		if (!(i & 1))
			close_file(first);
		GIVES(left(), 4 * MIB / PAGE);
	}
	/* A hole does not count, and what is written into one does. */
	sparse = MUST(open_file("/data/sparse", READ_WRITE | MADE));
	MUST(call(FTRUNCATE, sparse, 1024 * MIB, 0, 0, 0, 0));
	GIVES(left(), 4 * MIB / PAGE);
	put(sparse, 512 * MIB, 't', PIECE);
	put(sparse, 512 * MIB + 5, 't', 1);
	GIVES(left(), (4 * MIB - PIECE) / PAGE);
	for (at = 0; at < PIECE; at += PAGE)
		MUST(call(FALLOCATE, sparse, PUNCH_HOLE, 512 * MIB + at, PAGE, 0, 0));
	GIVES(left(), 4 * MIB / PAGE);
	GIVES(call(FALLOCATE, sparse, KEEP_SIZE, 0, 5 * MIB, 0, 0), -ENOSPC);
	put(sparse, 700 * MIB, 'u', PAGE);
	close_file(sparse);
	MUST(call(UNLINKAT, AT_CWD, (long)"/data/sparse", 0, 0, 0, 0));
	GIVES(left(), 4 * MIB / PAGE);
	/* One with holes that was there before: what it has room for is said by the host. */
	before = left();
	MUST(call(UNLINKAT, AT_CWD, (long)"/data/holes", 0, 0, 0, 0));
	CHECK(left() > before && left() <= before + 16 * PIECE / PAGE);
	close_file(second);
}

void begin(void);
void begin(void)
{
	long file;

	make_folder("/lower");
	make_folder("/data");
	make_folder("/over");
	MUST(call(MKNODAT, AT_CWD, (long)"/dev/plain-data", DISK, DATA_DISK, 0, 0));
	mount_it();
	check_one_copy();
	check_large();
	check_lent();
	check_in_order();
	check_times();
	check_holes();
	check_room();
	check_space();
	check_handles();
	check_verity();
	MUST(call(MKNODAT, AT_CWD, (long)"/null", 0020666, 0x103, 0, 0));
	check_pipes("/data/through");
	check_overlay();
	check_end();
	check_forgotten();
	check_read_only();
	check_growth();
	/* For plain.sh, which looks for it among the host's files. */
	file = MUST(open_file("/data/word", READ_WRITE | MADE));
	GIVES(call(WRITE, file, (long)"what a plain file holds is the host's to read\n", 46, 0, 0, 0), 46);
	close_file(file);
	unmount_it();
	mount_it();
	file = MUST(open_file("/data/upper/through", 0));
	CHECK(about(file).size == 150 && holds(file, 0, 's', 150));
	close_file(file);
	check_again();
	unmount_it();
	mount_with("contents=shared/plain,plain,limit=8388608,used=2097152");
	check_limit();
	unmount_it();
	say("plain: files of the host held what plain files do\n");
	call(REBOOT, (long)0xfee1dead, 672274793, 0x4321fedc, 0, 0, 0);
	GIVES(0, 1);
}
