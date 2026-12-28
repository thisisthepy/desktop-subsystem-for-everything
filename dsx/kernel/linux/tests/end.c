// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What a program wrote and never synced is there after the host had the kernel write what it holds and end
 * (arch/hosted/kernel/end.c), and the kernel says what it leaves to be written.
 *
 * It is the first program of a kernel of its own (rdinit=/end), with /data mounted as the first program's
 * thirty-ninth check has it: an ext4, and hosted_data over it, whose files hold their bytes in files of
 * the host. .github/scripts/kernel/clean-end.sh runs it three times on one disk:
 *
 *  1. It writes a file, makes others and removes them, syncs nothing, says so and waits for ever, as a guest that
 *     hangs. The host has the kernel end.
 *  2. It finds the file as it was written. Given the word "mounted" it powers off with /data as it is.
 *  3. It finds the file again, unmounts /data and powers off, as a guest does that shuts itself down.
 *
 * It uses no library (cost.c says how it is built). It ends with status 1 when something is not as it
 * should be, at which the kernel panics.
 */

typedef unsigned long word;

#define AT_CWD (-100)
#define READ_WRITE 2
#define MADE 0100
#define ENOENT 2
#define EEXIST 17
#define DISK 0060600
#define DATA_DISK 0x10302	/* 259:2 */
#define KEPT "/data/never-synced"
#define LENGTH 10000
/* What of the files that go is let go of only once the ext4's disk has that they went. */
#define GONE "/data/gone"
#define TIMES 64

#if defined(__x86_64__)

enum { READ = 0, WRITE = 1, CLOSE = 3, NANOSLEEP = 35, MOUNT = 165, UMOUNT = 166, REBOOT = 169,
       EXIT_ALL = 231, OPENAT = 257, MKDIRAT = 258, MKNODAT = 259, UNLINKAT = 263 };

static long call(long number, long a, long b, long c, long d, long e)
{
	register long r10 __asm__("r10") = d;
	register long r8 __asm__("r8") = e;
	long result;

	__asm__ volatile("syscall" : "=a" (result)
			 : "a" (number), "D" (a), "S" (b), "d" (c), "r" (r10), "r" (r8)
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

enum { MKNODAT = 33, MKDIRAT = 34, UNLINKAT = 35, UMOUNT = 39, MOUNT = 40, OPENAT = 56, CLOSE = 57, READ = 63,
       WRITE = 64, EXIT_ALL = 94, NANOSLEEP = 101, REBOOT = 142 };

static long call(long number, long a, long b, long c, long d, long e)
{
	register long x8 __asm__("x8") = number;
	register long x0 __asm__("x0") = a;
	register long x1 __asm__("x1") = b;
	register long x2 __asm__("x2") = c;
	register long x3 __asm__("x3") = d;
	register long x4 __asm__("x4") = e;

	__asm__ volatile("svc #0" : "+r" (x0)
			 : "r" (x8), "r" (x1), "r" (x2), "r" (x3), "r" (x4) : "memory");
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
	call(WRITE, 1, (long)text, (long)length, 0, 0);
}

static long must(long result, const char *what)
{
	if (result >= 0)
		return result;
	say("end: failed: ");
	say(what);
	say("\n");
	for (;;)
		call(EXIT_ALL, 1, 0, 0, 0, 0);
}

static void folder(const char *path)
{
	long made = call(MKDIRAT, AT_CWD, (long)path, 0700, 0, 0);

	must(made == -EEXIST ? 0 : made, path);
}

static char bytes[LENGTH];

/* Byte `at` of the file, which no page of it has at the same place. */
static char written(word at)
{
	return (char)('a' + (at + at / 4096) % 26);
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
	char **arguments = (char **)(start + 1);
	long file;
	word at;

	folder("/meta_root");
	folder("/data");
	must(call(MKNODAT, AT_CWD, (long)"/dev/end-disk", DISK, DATA_DISK, 0), "the disk's node");
	must(call(MOUNT, (long)"/dev/end-disk", (long)"/meta_root", (long)"ext4", 0,
		  (long)"discard"), "the ext4");
	must(call(MOUNT, (long)"/meta_root", (long)"/data", (long)"hosted_data", 0,
		  (long)"contents=shared/contents"), "hosted_data");

	file = call(OPENAT, AT_CWD, (long)KEPT, READ_WRITE, 0, 0);
	if (file == -ENOENT) {
		file = must(call(OPENAT, AT_CWD, (long)KEPT, READ_WRITE | MADE, 0600, 0),
			    "the file to make");
		for (at = 0; at < LENGTH; at++)
			bytes[at] = written(at);
		must(call(WRITE, file, (long)bytes, LENGTH, 0, 0) == LENGTH ? 0 : -1, "the write");
		for (at = 0; at < TIMES; at++) {
			long gone = must(call(OPENAT, AT_CWD, (long)GONE, READ_WRITE | MADE, 0600, 0),
					 "a file that goes");

			must(call(WRITE, gone, (long)bytes, LENGTH, 0, 0) == LENGTH ? 0 : -1, "its write");
			must(call(UNLINKAT, AT_CWD, (long)GONE, 0, 0, 0), "its end");
			call(CLOSE, gone, 0, 0, 0, 0);
		}
		say("end: a file of /data was written and never synced\n");
		for (;;) {
			word hour[2] = { 3600, 0 };

			call(NANOSLEEP, (long)hour, 0, 0, 0, 0);
		}
	}
	must(file, "the file");
	must(call(READ, file, (long)bytes, LENGTH, 0, 0) == LENGTH ? 0 : -1, "the file's length");
	for (at = 0; at < LENGTH; at++)
		must(bytes[at] == written(at) ? 0 : -1, "what the file holds");
	must(call(READ, file, (long)bytes, 1, 0, 0) == 0 ? 0 : -1, "the file's end");
	call(CLOSE, file, 0, 0, 0, 0);
	say("end: what was never synced was there\n");

	if (start[0] < 2 || !same(arguments[1], "mounted")) {
		must(call(UMOUNT, (long)"/data", 0, 0, 0, 0), "/data, to unmount");
		must(call(UMOUNT, (long)"/meta_root", 0, 0, 0, 0), "the ext4, to unmount");
	}
	/* LINUX_REBOOT_CMD_POWER_OFF */
	must(call(REBOOT, 0xfee1dead, 672274793, 0x4321fedc, 0, 0), "powering off");
	must(-1, "the kernel went on");
}
