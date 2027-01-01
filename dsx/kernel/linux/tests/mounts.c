// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * An ext4 that nobody can write has no thread of its own (arch/hosted/fs/queue.c), and one that can be
 * written has it as ever.
 *
 * It is the first program of a kernel of its own (rdinit=/mounts). It mounts an ext4 of the test program's
 * disk (disk.sh) on several read-only loop devices, as Android mounts its APEXes, and the ext4 of the
 * guest's data to be written, and counts the threads that wait for ext4's writes. A mount that is gone
 * and made anew has none either, a file of it reads as it should, and the kernel refuses to have it
 * written.
 *
 * Then disks come and go while the kernel runs (arch/hosted/fs/disk.c, hosted_disk_later): one with files
 * that are the host's own pages, and one that is written, removed and there again with what it held. One
 * that is mounted or open is not removed, and a program in a PID namespace changes none.
 *
 * Then parts of a page are read and written past the kernel's cache, at the beginning, in the middle and at the
 * end of disks of each kind. One with sectors has them as they are, and what is beside them stays. One that
 * has whole pages alone, with a key or without one, refuses them, and takes them through the cache.
 *
 * It uses no library (cost.c says how it is built). It powers off when all is as it should be, and ends
 * with status 1 otherwise, at which the kernel panics.
 */

typedef unsigned long word;
typedef unsigned int half;

#define AT_CWD (-100)
#define READ_WRITE 2
#define EPERM 1
#define ENOENT 2
#define EACCES 13
#define EBUSY 16
#define EEXIST 17
#define EINVAL 22
#define DISK 0060600
#define DEVICE 0020600
#define SYSTEM_DISK 0x10300	/* 259:0 */
#define DATA_DISK 0x10302	/* 259:2 */
#define LOOPS 6
#define LOOP(number) (0x700 + (number))	/* 7:0 */
#define LOOP_CONTROL 0xaed	/* 10:237 */
#define LOOP_CONFIGURE 0x4c0a
#define LOOP_ADD 0x4c80
#define READ_ONLY 1
#define REMOUNT 32
#define PROCESSES 2000
#define NEW_PROCESSES 0x20000000	/* CLONE_NEWPID */
#define SIGCHLD 17
#define PAGE 4096
#define SECTOR 512

#if defined(__x86_64__)

#define DIRECT 040000

enum { READ = 0, WRITE = 1, CLOSE = 3, LSEEK = 8, IOCTL = 16, CLONE = 56, WAIT = 61, FSYNC = 74, MOUNT = 165, UMOUNT = 166, REBOOT = 169,
       EXIT_ALL = 231, OPENAT = 257, MKDIRAT = 258, MKNODAT = 259 };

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
"	andq $-16, %rsp\n"
"	call begin\n"
"	ud2\n");

#elif defined(__aarch64__)

#define DIRECT 0200000

enum { IOCTL = 29, MKNODAT = 33, MKDIRAT = 34, UMOUNT = 39, MOUNT = 40, OPENAT = 56, CLOSE = 57, LSEEK = 62,
       READ = 63, WRITE = 64, FSYNC = 82, EXIT_ALL = 94, REBOOT = 142, CLONE = 220, WAIT = 260 };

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
"	bl begin\n"
"	brk #1\n");

#else
#error "this processor has no calls here"
#endif

/* The compiler may make calls of these for loops and copies, library or not. */
void *memset(void *to, int value, word length);
void *memset(void *to, int value, word length)
{
	volatile char *at = to;

	while (length--)
		*at++ = (char)value;
	return to;
}

static void say(const char *text)
{
	word length = 0;

	while (text[length])
		length++;
	call(WRITE, 1, (long)text, (long)length, 0, 0);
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

static long must(long result, const char *what)
{
	if (result >= 0)
		return result;
	say("mounts: failed: ");
	say(what);
	say_number(", error ", (word)-result, "\n");
	for (;;)
		call(EXIT_ALL, 1, 0, 0, 0, 0);
}

static long open_file(const char *path, long flags)
{
	return call(OPENAT, AT_CWD, (long)path, flags, 0, 0);
}

/* "/loop0" and so on, in the memory of the caller. */
static const char *numbered(char *path, const char *name, word number)
{
	word at = 0;

	while (name[at])
		path[at] = name[at], at++;
	path[at++] = (char)('0' + number);
	path[at] = 0;
	return path;
}

/* struct loop_config */
static struct {
	half file, block_size;
	word device, inode, node, offset, limit;
	half number, encryption, key_size, flags;
	char names[128], key[32];
	word init[2], reserved[8];
} config;

static void mount_loop(word number)
{
	char device[24], folder[24];

	must(call(MOUNT, (long)numbered(device, "/dev/mounts-loop", number),
		  (long)numbered(folder, "/loop", number), (long)"ext4", READ_ONLY, 0),
	     "an ext4 of the disk");
}

static int begins(const char *text, const char *with)
{
	while (*with)
		if (*text++ != *with++)
			return 0;
	return 1;
}

/* How many threads wait for the writes of an ext4. */
static word count_threads(void)
{
	word process, found = 0;

	for (process = 1; process < PROCESSES; process++) {
		char path[32], name[64];
		word number = process, to = 0;
		const char *before = "/proc/";
		const char *after = "/comm";
		char digits[8];
		word count = 0;
		long file, length;

		do
			digits[count++] = (char)('0' + number % 10);
		while (number /= 10);
		while (*before)
			path[to++] = *before++;
		while (count)
			path[to++] = digits[--count];
		while (*after)
			path[to++] = *after++;
		path[to] = 0;
		file = open_file(path, 0);
		if (file < 0)
			continue;
		length = call(READ, file, (long)name, sizeof(name) - 1, 0, 0);
		call(CLOSE, file, 0, 0, 0, 0);
		if (length <= 0)
			continue;
		name[length] = 0;
		found += begins(name, "kworker/R-ext4-rsv");
	}
	return found;
}

static void expect(word threads, const char *when)
{
	word found = count_threads();

	if (found == threads)
		return;
	say("mounts: ");
	say(when);
	say_number(", ", found, " threads wait for the writes of an ext4\n");
	must(-1, "the threads");
}

/* Writes `text` to the file `path`, as a shell's echo does, and returns the answer. */
static long tell(const char *path, const char *text)
{
	long file = must(open_file(path, 1), path), answer;
	word length = 0;

	while (text[length])
		length++;
	answer = call(WRITE, file, (long)text, (long)length, 0, 0);
	call(CLOSE, file, 0, 0, 0, 0);
	return answer;
}

#define ADD "/sys/devices/platform/hosted/add"
#define REMOVE "/sys/devices/platform/hosted/remove"

/* Makes the node `path` of the disk whose number the file `number` of /sys has. */
static void node_of(const char *path, const char *number)
{
	long file = must(open_file(number, 0), number), length;
	word part[2] = {0, 0}, at, which = 0;
	char text[16];

	length = must(call(READ, file, (long)text, sizeof(text), 0, 0), number);
	call(CLOSE, file, 0, 0, 0, 0);
	for (at = 0; at < (word)length && text[at] != '\n'; at++) {
		if (text[at] == ':')
			which = 1;
		else
			part[which] = part[which] * 10 + (word)(text[at] - '0');
	}
	must(call(MKNODAT, AT_CWD, (long)path, DISK, (long)(part[0] << 8 | part[1]), 0), path);
}

/* The number that the file `path` of /sys has. */
static word number_in(const char *path)
{
	long file = must(open_file(path, 0), path), length;
	word number = 0, at;
	char text[16];

	length = must(call(READ, file, (long)text, sizeof(text), 0, 0), path);
	call(CLOSE, file, 0, 0, 0, 0);
	for (at = 0; at < (word)length && text[at] != '\n'; at++)
		number = number * 10 + (word)(text[at] - '0');
	return number;
}

static void disks_come_and_go(void)
{
	static char page[PAGE] __attribute__((aligned(PAGE)));
	long file, child;
	int ended = -1;
	word at;

	must(call(MKDIRAT, AT_CWD, (long)"/sys", 0700, 0, 0), "a folder");
	must(call(MKDIRAT, AT_CWD, (long)"/later", 0700, 0, 0), "a folder");
	must(call(MOUNT, (long)"sysfs", (long)"/sys", (long)"sysfs", 0, 0), "/sys");

	/* One that is read, whose files are the host's own pages. */
	must(tell(ADD, "read later=shared/disk.erofs\n"), "a disk to add");
	must(tell(ADD, "read later=shared/disk.erofs\n") == -EEXIST ? 0 : -1, "a name taken twice");
	node_of("/dev/mounts-later", "/sys/block/later/dev");
	must(call(MOUNT, (long)"/dev/mounts-later", (long)"/later", (long)"erofs", READ_ONLY,
		  (long)"dax"), "the disk that was added");
	file = must(open_file("/later/numbers.txt", 0), "a file of it");
	must(call(READ, file, (long)page, sizeof(page), 0, 0) == sizeof(page) ? 0 : -1, "the file");
	must(begins(page, "0000000\n") ? 0 : -1, "what the file holds");
	must(tell(REMOVE, "later\n") == -EBUSY ? 0 : -1, "a mounted disk that was not to go");
	call(CLOSE, file, 0, 0, 0, 0);
	must(call(UMOUNT, (long)"/later", 0, 0, 0, 0), "the disk, to unmount");
	must(tell(REMOVE, "later\n"), "the disk, to remove");
	must(tell(REMOVE, "later\n") == -ENOENT ? 0 : -1, "a disk that is gone");
	must(open_file("/dev/mounts-later", 0) < 0 ? 0 : -1, "the node of a disk that is gone");

	/* One that is written: what it held is in the host's file once it is gone. */
	must(tell(ADD, "grow kept=shared/later.img"), "a disk to write");
	node_of("/dev/mounts-kept", "/sys/block/kept/dev");
	file = must(open_file("/dev/mounts-kept", READ_WRITE), "the disk to write");
	for (at = 0; at < PAGE; at++)
		page[at] = (char)at;
	must(call(WRITE, file, (long)page, PAGE, 0, 0) == PAGE ? 0 : -1, "a page to write");
	must(tell(REMOVE, "kept") == -EBUSY ? 0 : -1, "an open disk that was not to go");
	call(CLOSE, file, 0, 0, 0, 0);
	must(tell(REMOVE, "kept"), "the written disk, to remove");
	must(tell(ADD, "write again=shared/later.img"), "the same file once more");
	node_of("/dev/mounts-again", "/sys/block/again/dev");
	file = must(open_file("/dev/mounts-again", 0), "the disk once more");
	memset(page, 0, PAGE);
	must(call(READ, file, (long)page, PAGE, 0, 0) == PAGE ? 0 : -1, "the page");
	for (at = 0; at < PAGE; at++)
		must(page[at] == (char)at ? 0 : -1, "what was written before the disk went");
	call(CLOSE, file, 0, 0, 0, 0);

	/* Somebody else's, which has sectors of 512 bytes, and is written and read in them. */
	must(tell(ADD, "attach other=shared/later.img"), "somebody else's disk");
	node_of("/dev/mounts-other", "/sys/block/other/dev");
	must(number_in("/sys/block/other/queue/logical_block_size") == SECTOR ? 0 : -1, "its sectors");
	file = must(open_file("/dev/mounts-other", READ_WRITE), "somebody else's disk to write");
	must(call(LSEEK, file, SECTOR, 0, 0, 0) == SECTOR ? 0 : -1, "its second sector");
	for (at = 0; at < SECTOR; at++)
		page[at] = (char)(at + 7);
	must(call(WRITE, file, (long)page, SECTOR, 0, 0) == SECTOR ? 0 : -1, "a sector to write");
	call(CLOSE, file, 0, 0, 0, 0);
	must(tell(REMOVE, "other"), "somebody else's disk, to remove");
	must(tell(ADD, "attach-read other=shared/later.img"), "the same to be read");
	node_of("/dev/mounts-read", "/sys/block/other/dev");
	file = must(open_file("/dev/mounts-read", 0), "somebody else's disk to read");
	must(call(READ, file, (long)page, PAGE, 0, 0) == PAGE ? 0 : -1, "its first sectors");
	for (at = 0; at < PAGE; at++) {
		char wanted = at / SECTOR == 1 ? (char)(at + 7) : (char)at;

		must(page[at] == wanted ? 0 : -1, "what is beside a sector that was written");
	}
	call(CLOSE, file, 0, 0, 0, 0);
	must(tell(REMOVE, "other"), "the disk that was read, to remove");
	say("mounts: a disk of somebody else's has its own sectors\n");

	/* The root of a system in the guest is no one to ask. */
	child = must(call(CLONE, NEW_PROCESSES | SIGCHLD, 0, 0, 0, 0), "a program in a PID namespace");
	if (!child) {
		long added = tell(ADD, "read other=shared/disk.erofs");
		long removed = tell(REMOVE, "again");

		for (;;)
			call(EXIT_ALL, added != -EPERM || removed != -EPERM, 0, 0, 0, 0);
	}
	must(call(WAIT, child, (long)&ended, 0, 0, 0), "the program in a PID namespace");
	must(ended ? -1 : 0, "a program in a PID namespace changed the disks");
	must(tell(REMOVE, "again"), "the last disk, to remove");
	say("mounts: disks come and go while the kernel runs\n");
}

#define WINDOW (3 * PAGE)
static char window[WINDOW] __attribute__((aligned(PAGE)));

/* What byte `at` of a disk is, before (0) and after (1) a part of it is written. */
static char byte_of(word at, int written)
{
	return (char)(at * 7 + (at >> 9) * 31 + (written ? 101 : 1));
}

static long move(long number, long file, word at, char *bytes, word length)
{
	must(call(LSEEK, file, (long)at, 0, 0, 0) == (long)at ? 0 : -1, "a place of a disk");
	return call(number, file, (long)bytes, (long)length, 0, 0);
}

static void fill(long file, word start)
{
	word at;

	for (at = 0; at < WINDOW; at++)
		window[at] = byte_of(start + at, 0);
	must(move(WRITE, file, start, window, WINDOW) == WINDOW ? 0 : -1, "pages to write");
}

/*
 * 512, 1024 and 3584 bytes at the beginning, over the end of a page in the middle, and at the end of the disk
 * `path`, past the kernel's cache. `sectors` says that its logical blocks are sectors, and not whole pages.
 */
static void small_parts(const char *path, int sectors, int writes)
{
	static const half lengths[] = {SECTOR, 2 * SECTOR, 7 * SECTOR};
	long cached = must(open_file(path, writes ? READ_WRITE : 0), path);
	long direct = must(open_file(path, (writes ? READ_WRITE : 0) | DIRECT), path);
	word size = (word)must(call(LSEEK, cached, 0, 2, 0, 0), "the end of a disk");
	word place, which, shift, at;

	for (place = 0; place < 3; place++) {
		word start = place == 0 ? 0 : place == 1 ? size / 2 / PAGE * PAGE : size - WINDOW;

		for (which = 0; which < 3; which++) {
			word length = lengths[which];
			word from = place == 0 ? 0 : place == 1 ? PAGE - SECTOR : WINDOW - length;

			if (writes)
				fill(cached, start);
			/* Into the beginning of a page, and into the middle of one. */
			for (shift = 0; shift <= SECTOR; shift += SECTOR) {
				long got;

				memset(window, 0x5a, WINDOW);
				got = move(READ, direct, start + from, window + shift, length);
				if (!sectors) {
					must(got == -EINVAL ? 0 : -1, "a part of a page, to be refused");
					continue;
				}
				must(got == (long)length ? 0 : -1, "a part of a page to read");
				for (at = 0; at < WINDOW; at++) {
					char wanted = at >= shift && at - shift < length ?
							      byte_of(start + from + at - shift, 0) : 0x5a;

					must(window[at] == wanted ? 0 : -1, "what a part of a page holds");
				}
			}
			if (!writes)
				continue;
			for (at = 0; at < length; at++)
				window[SECTOR + at] = byte_of(start + from + at, 1);
			if (!sectors)
				must(move(WRITE, direct, start + from, window + SECTOR, length) == -EINVAL ?
					     0 : -1, "a part of a page to write, to be refused");
			must(move(WRITE, sectors ? direct : cached, start + from, window + SECTOR, length) ==
				     (long)length ? 0 : -1, "a part of a page to write");
			must(call(FSYNC, cached, 0, 0, 0, 0), "what was written, on the disk");
			must(move(READ, direct, start, window, WINDOW) == WINDOW ? 0 : -1, "whole pages");
			for (at = 0; at < WINDOW; at++)
				must(window[at] == byte_of(start + at, at >= from && at - from < length) ?
					     0 : -1, "what is in and beside a part that was written");
		}
		if (writes)
			fill(cached, start);
	}
	call(CLOSE, direct, 0, 0, 0, 0);
	call(CLOSE, cached, 0, 0, 0, 0);
}

static void parts_of_pages(void)
{
	must(tell(ADD, "attach sectors=shared/later.img"), "a disk with sectors");
	node_of("/dev/mounts-sectors", "/sys/block/sectors/dev");
	small_parts("/dev/mounts-sectors", 1, 1);
	must(tell(REMOVE, "sectors"), "the disk with sectors, to remove");
	must(tell(ADD, "read only=shared/later.img"), "the same to be read, a disk of the guest's");
	node_of("/dev/mounts-only", "/sys/block/only/dev");
	small_parts("/dev/mounts-only", 1, 0);
	must(tell(REMOVE, "only"), "the disk that was read, to remove");
	must(tell(ADD, "write pages=shared/later.img"), "a disk of whole pages");
	node_of("/dev/mounts-pages", "/sys/block/pages/dev");
	small_parts("/dev/mounts-pages", 0, 1);
	must(tell(REMOVE, "pages"), "the disk of whole pages, to remove");
	/* This one has a key. Nobody needs its ext4 any more. */
	small_parts("/dev/mounts-data", 0, 1);
	say("mounts: parts of a page are read and written as they are\n");
}

void begin(void);
void begin(void)
{
	char path[32], line[8];
	long control, payload, file;
	word number;

	must(call(MKDIRAT, AT_CWD, (long)"/disk", 0700, 0, 0), "a folder");
	must(call(MKDIRAT, AT_CWD, (long)"/written", 0700, 0, 0), "a folder");
	must(call(MOUNT, (long)"proc", (long)"/proc", (long)"proc", 0, 0), "/proc");
	must(call(MKNODAT, AT_CWD, (long)"/dev/mounts-disk", DISK, SYSTEM_DISK, 0), "a node");
	must(call(MKNODAT, AT_CWD, (long)"/dev/mounts-data", DISK, DATA_DISK, 0), "a node");
	must(call(MOUNT, (long)"/dev/mounts-disk", (long)"/disk", (long)"erofs", READ_ONLY, 0),
	     "the disk");
	expect(0, "before any ext4 is mounted");

	must(call(MKNODAT, AT_CWD, (long)"/dev/mounts-control", DEVICE, LOOP_CONTROL, 0), "a node");
	control = must(open_file("/dev/mounts-control", READ_WRITE), "what makes loop devices");
	/* Opened to be read alone, as Android's apexd does it, which makes the device read-only. */
	payload = must(open_file("/disk/payload.img", 0), "the file with an ext4");
	for (number = 0; number < LOOPS; number++) {
		numbered(path, "/dev/mounts-loop", number);
		must(call(IOCTL, control, LOOP_ADD, (long)number, 0, 0), "a loop device to make");
		must(call(MKNODAT, AT_CWD, (long)path, DISK, (long)LOOP(number), 0), "a node");
		file = must(open_file(path, 0), "a loop device");
		config.file = (half)payload;
		config.offset = 4096;
		must(call(IOCTL, file, LOOP_CONFIGURE, (long)&config, 0, 0), "a loop device's file");
		call(CLOSE, file, 0, 0, 0, 0);
		must(call(MKDIRAT, AT_CWD, (long)numbered(path, "/loop", number), 0700, 0, 0),
		     "a folder");
		mount_loop(number);
	}
	expect(0, "with six that nobody can write");

	must(call(MOUNT, (long)"/dev/mounts-data", (long)"/written", (long)"ext4", 0, 0),
	     "the ext4 of the data");
	expect(1, "with one more, to be written");

	must(call(UMOUNT, (long)"/loop0", 0, 0, 0, 0), "an ext4 of the disk, to unmount");
	mount_loop(0);
	expect(1, "with one mounted anew");
	if (call(MOUNT, 0, (long)"/loop0", 0, REMOUNT, 0) != -EACCES)
		must(-1, "a read-only device was mounted to be written");
	file = must(open_file("/loop0/numbers.txt", 0), "a file of the ext4");
	must(call(READ, file, (long)line, sizeof(line), 0, 0) == sizeof(line) ? 0 : -1, "the file");
	must(begins(line, "0000000\n") ? 0 : -1, "what the file holds");
	call(CLOSE, file, 0, 0, 0, 0);

	must(call(UMOUNT, (long)"/written", 0, 0, 0, 0), "the ext4 of the data, to unmount");
	expect(0, "once the one that was written is gone");
	say("mounts: an ext4 that nobody can write has no thread of its own\n");
	disks_come_and_go();
	parts_of_pages();
	/* LINUX_REBOOT_CMD_POWER_OFF */
	must(call(REBOOT, 0xfee1dead, 672274793, 0x4321fedc, 0, 0), "powering off");
	must(-1, "the kernel went on");
}
