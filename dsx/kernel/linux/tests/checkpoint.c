// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Android's checkpoint of /data after an update, as the first program's thirty-ninth check has it: the
 * ext4 of /data on dm-bow, and hosted_data over it, whose files hold their bytes in files of the host.
 *
 * init.S runs it with /data mounted, and finds it mounted again after. It makes files, lays dm-bow under
 * the ext4 as Android's fs_mgr does, and has it begin as vold does. Then it changes what files hold in
 * each way there is: pages written whole and in part, also at the end of a file; a page written in memory;
 * a hole and a range of zeros; a file cut and longer again; room asked for; a file removed; one another
 * file is renamed onto; and files made since. Each is as it is written while the checkpoint lasts.
 *
 *  1. The start fails: the ext4 gets back what dm-bow kept, as vold gives it back, and every file holds
 *     what it held before.
 *  2. The same, as the kernel ended while it kept something: a part of an entry is at the end.
 *  3. The same, as the kernel ended while things went back: what was kept is there, and what the files
 *     hold is something else. A second time gives the same files.
 *  4. The update is committed: the files hold what was written, and nothing is kept any more.
 *  5. The same, as the kernel ended before it was told: what was kept is there, and the ext4 has the
 *     checkpoint's mark.
 *
 * First a file's pages are made zeros while the ext4 takes no change, so that has to wait. Who reads the
 * file, or changes what the ext4 has no part in, does not wait with it. The same of the first change after a
 * checkpoint began, which waits until the ext4 has the checkpoint's mark.
 *
 * Given a word after its own name, it is on a volume of the host that has little left for the guest, and
 * first checks that what a file lets go of can be written again at once, though the host has it back only
 * once the ext4's disk has that: a large file is removed and another one written, again and again, and
 * the same with files that are cut while another process writes to one of them. No write is refused, none
 * waits for ever, and what was written is there. Before that, a file that was never synced is cut: it
 * counts for no more than what is left of it, and what it is given later is counted anew.
 *
 * What a file was given is still its own after the file system is mounted again, and after it went back to
 * what it was before a checkpoint. The first time it runs there it says that files were given room, and waits
 * for the host to end the kernel. The next time it finds these files, and that their room is theirs.
 *
 * Then it takes all of it while the checkpoint lasts. A change of what a file holds is told that there is
 * no room then, and is not made; a file is removed all the same, and everything goes back.
 *
 * A part of a page that is written waits in the kernel's memory for the rest. So before all that a file is
 * written a line at a time, and what that cost the host is counted. Whoever reads the file sees what waits,
 * few pages wait at once, and what else happens to such a page finds it as it was written.
 *
 * Given a word that begins with a "k", it leaves files with pages that are in the kernel's memory alone, in
 * a process that stays until the host ends the kernel, and is done. As it runs the next time, it finds them:
 * each is as long as it says and holds what was written, wherever it was asked for, and never zeros in its
 * middle or nothing at all. It also removes files, and cuts some, and has the kernel end after the ext4's disk
 * has that and before the host's files let go of anything. .github/scripts/kernel/first-program.sh looks at
 * these: they are full then, and hold nothing any more once the kernel ran again.
 *
 * What a file lets go of is free at once for who asks, and the host's once the ext4's journal wrote it out by
 * itself, a few seconds later. So a hundred files that are removed cost a few commits, which are counted. On a
 * full volume all who wait for room have it by one commit.
 *
 * Without such a word, it first has a FUSE file system pass on a file of /data, as Android's media
 * provider does with each file of the shared storage.
 *
 * It uses no library (cost.c says how it is built). It ends with status 7, or says the line of this file
 * that failed and ends with 1. A kernel without dm-bow has nothing to check: it says nothing then.
 */

typedef unsigned long word;
typedef unsigned int half;

#define PAGE 4096UL
#define ANSWER 7
#define AT_CWD (-100)
#define READ_WRITE 2
#define ONLY_WHERE 0x200000	/* O_PATH */
#define MADE 0100
#define EMPTIED 01000
#define AT_ONCE 04010000	/* O_SYNC */
#define ENOENT 2
#define EIO 5
#define EFAULT 14
#define EBUSY 16
#define EINVAL 22
#define ENOSPC 28
#define ENOKEY 126
#define DISK 0060600
#define DEVICE 0020600
#define DATA_DISK 0x10302	/* 259:2 */
#define DM_CONTROL 0xaec	/* 10:236 */
#define FUSE_DEVICE 0xae5	/* 10:229 */
#define PUNCH_HOLE 3		/* and FALLOC_FL_KEEP_SIZE */
#define ZERO_RANGE 17		/* the same */
#define REMOUNT 32
#define BLKGETSIZE64 0x80081272
#define FITRIM 0xc0185879
#define FIFREEZE 0xc0045877
#define FITHAW 0xc0045878
#define DM_DEV_CREATE 0xc138fd03
#define DM_DEV_REMOVE 0xc138fd04
#define DM_DEV_RESUME 0xc138fd06	/* DM_DEV_SUSPEND, without the flag to suspend */
#define DM_TABLE_LOAD 0xc138fd09
#define FUSE_DEV_IOC_BACKING_OPEN 0x4010e501
#define FUSE_DEV_IOC_BACKING_CLOSE 0x4004e502
#define BOW_MAGIC 0x00574f42
#define WAIT_FOR 128		/* FUTEX_WAIT, of this process alone */
#define WAKE_OP 133		/* FUTEX_WAKE_OP, the same */
#define SET_TO_1 0x1000		/* FUTEX_OP_SET of 1, and FUTEX_OP_CMP_EQ with 0 */
#define ONCE_TOUCHED 1		/* MLOCK_ONFAULT */
#define SIGBUS 7
#define SIGKILL 9
#define SIGSTOP 19
/* wait4() also tells of a child that stopped. */
#define STOPPED_TOO 2
#define SIGCHLD 17

#if defined(__x86_64__)

enum { READ = 0, WRITE = 1, CLOSE = 3, LSEEK = 8, MMAP = 9, MUNMAP = 11, IOCTL = 16, PREAD = 17,
       PWRITE = 18, MSYNC = 26, FSYNC = 74, FTRUNCATE = 77, FSTAT = 5, SYNC = 162, MOUNT = 165, UMOUNT = 166,
       EXIT_ALL = 231, OPENAT = 257, MKDIRAT = 258, MKNODAT = 259, UNLINKAT = 263, FALLOCATE = 285,
       RENAMEAT = 316, STATFS = 137, CLONE = 56, WAIT = 61, KILL = 62, SETRESUID = 117, CLOCK_GETTIME = 228,
       YIELD = 24, NANOSLEEP = 35, PIPE = 293, GETDENTS = 217, SENDFILE = 40, CACHESTAT = 451, MEMFD = 319,
       GETRUSAGE = 98, GETPID = 39, READ_OTHER = 310 /* process_vm_readv */,
       FUTEX = 202, MADVISE = 28, MLOCK2 = 325, SETAFFINITY = 203 };
#define PAST_CACHE 040000	/* O_DIRECT */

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

enum { MKNODAT = 33, MKDIRAT = 34, UNLINKAT = 35, IOCTL = 29, UMOUNT = 39, MOUNT = 40, FTRUNCATE = 46,
       FALLOCATE = 47, OPENAT = 56, CLOSE = 57, LSEEK = 62, READ = 63, WRITE = 64, PREAD = 67,
       PWRITE = 68, SYNC = 81, FSYNC = 82, FSTAT = 80, EXIT_ALL = 94, MUNMAP = 215, MMAP = 222, MSYNC = 227,
       RENAMEAT = 276, STATFS = 43, CLONE = 220, WAIT = 260, KILL = 129,
       SETRESUID = 147, CLOCK_GETTIME = 113, YIELD = 124, NANOSLEEP = 101, PIPE = 59, GETDENTS = 61, SENDFILE = 71, CACHESTAT = 451, MEMFD = 279,
       GETRUSAGE = 165, GETPID = 172, READ_OTHER = 270 /* process_vm_readv */,
       FUTEX = 98, MADVISE = 233, MLOCK2 = 284, SETAFFINITY = 122 };
#define PAST_CACHE 0200000	/* O_DIRECT */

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

static void leave(long status)
{
	for (;;)
		call(EXIT_ALL, status, 0, 0, 0, 0, 0);
}

static void say(const char *text)
{
	word length = 0;

	while (text[length])
		length++;
	call(WRITE, 1, (long)text, (long)length, 0, 0, 0);
}

static void put_number(char *to, word number)
{
	char digits[20];
	word count = 0;

	do
		digits[count++] = (char)('0' + number % 10);
	while (number /= 10);
	while (count)
		*to++ = digits[--count];
	*to = 0;
}

static void say_number(const char *before, word number)
{
	char digits[24];

	put_number(digits, number);
	say(before);
	say(digits);
}

static long must(long result, long line)
{
	char number[24];

	if (result >= 0 || result < -4095)
		return result;
	say("checkpoint: failed at line ");
	put_number(number, (word)line);
	say(number);
	say(", error ");
	put_number(number, (word)-result);
	say(number);
	say("\n");
	leave(1);
	return result;
}

#define MUST(result) must((long)(result), __LINE__)
#define CHECK(right) must((right) ? 0 : -1, __LINE__)

/* As CHECK(), for a call that is to give `wanted`: it says what came instead. */
static void gives(long result, long wanted, long line)
{
	if (result == wanted)
		return;
	say_number("checkpoint: failed at line ", (word)line);
	say_number(result < 0 ? ", which gave -" : ", which gave ", (word)(result < 0 ? -result : result));
	say_number(wanted < 0 ? " and not -" : " and not ", (word)(wanted < 0 ? -wanted : wanted));
	say("\n");
	leave(1);
}

#define GIVES(result, wanted) gives((long)(result), (long)(wanted), __LINE__)

/* -------- files -------- */

/* The name each file that is open was opened by, for what is said of it. */
#define OPENED 32
static const char *opened[OPENED];

static long open_file(const char *path, long flags)
{
	long file = call(OPENAT, AT_CWD, (long)path, flags, 0600, 0, 0);

	if (file >= 0 && file < OPENED)
		opened[file] = path;
	return file;
}

static void close_file(long file)
{
	call(CLOSE, file, 0, 0, 0, 0, 0);
}

static long remove(const char *path)
{
	return call(UNLINKAT, AT_CWD, (long)path, 0, 0, 0, 0);
}

/* What a kernel that carries this program has to count its calls to the host with, open. */
#define CALLS "/proc/hosted_data_calls"
static long open_calls(void)
{
	long calls = open_file(CALLS, READ_WRITE);

	if (calls == -ENOENT)
		say("init: the kernel has no " CALLS ": it was built without CONFIG_HOSTED_TEST_DATA_CALLS\n");
	return MUST(calls);
}

/* One letter or digit that says what they do from here on. */
static void tell_calls(long calls, const char *what)
{
	CHECK(call(WRITE, calls, (long)what, 1, 0, 0, 0) == 1);
}

/* It is not opened: to open a name of the kind that .dsx-given has waits for another who does. */
static int there(const char *path)
{
	long file = open_file(path, ONLY_WHERE);

	if (file == -ENOENT)
		return 0;
	close_file(MUST(file));
	return 1;
}

/* The files that are there before the checkpoint, and how long each is then. */
enum { WHOLE, PART, MAPPED, HOLE, CUT, ADDED, ROOM, SPARSE, GONE, UNDER, FILES };

static const char *const names[FILES] = {
	"/data/cp-whole", "/data/cp-part", "/data/cp-mapped", "/data/cp-hole", "/data/cp-cut",
	"/data/cp-added", "/data/cp-room", "/data/cp-sparse", "/data/cp-gone", "/data/cp-under",
};
static const word lengths[FILES] = {
	40 * PAGE, 3 * PAGE, 4 * PAGE, 20 * PAGE, 10 * PAGE, PAGE + 904, 2 * PAGE, 10 * PAGE, 8 * PAGE,
	9 * PAGE,
};

/* Files that are made during it: one stays, one is removed again, one takes a name another file has. */
#define NEW "/data/cp-new"
#define SHORT "/data/cp-short"
#define FILL "/data/cp-fill"
#define KEPT "/host/contents/checkpoint"
/* More than the host's volume has left for the guest, where there is little. */
#define FILL_MOST (256UL << 20)

static char bytes[40 * PAGE] __attribute__((aligned(4096)));
/* What was kept, to have it there again. */
static char kept[1024 * PAGE] __attribute__((aligned(4096)));
static word kept_length;

/* What byte `at` of the file `of` is before the checkpoint, never 0, and what a change makes of one. */
static char before(word of, word at)
{
	return of == SPARSE ? 0 : (char)(1 + (of * 31 + at * 7 + at / PAGE * 13) % 120);
}
#define CHANGED ((char)0xc5)

/* Writes all of it, or says what was done of it, where, and in which file. */
static void write_at(long file, word at, word length)
{
	long put = call(PWRITE, file, (long)bytes, (long)length, (long)at, 0, 0);

	if (put == (long)length)
		return;
	say("checkpoint: a write to ");
	say(file >= 0 && file < OPENED && opened[file] ? opened[file] : "a file that is not open");
	say_number(" at byte ", at);
	say_number(" of bytes ", length);
	say_number(put < 0 ? " had the error " : " did only ", (word)(put < 0 ? -put : put));
	say("\n");
	CHECK(0);
}

static void write_changed(long file, word at, word length)
{
	memset(bytes, CHANGED, length);
	write_at(file, at, length);
}

/* Closes `file` once it is on the disk. */
static void done_with(long file)
{
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	close_file(file);
}

static void make_files(void)
{
	word of, at;

	for (of = 0; of < FILES; of++) {
		long file = MUST(open_file(names[of], READ_WRITE | MADE | EMPTIED));

		if (of == SPARSE) {
			MUST(call(FTRUNCATE, file, (long)lengths[of], 0, 0, 0, 0));
		} else {
			for (at = 0; at < lengths[of]; at++)
				bytes[at] = before(of, at);
			write_at(file, 0, lengths[of]);
		}
		done_with(file);
	}
}

/* Whether the file `of` holds what it held before the checkpoint, and nothing else. */
static int as_before(word of)
{
	long file = MUST(open_file(names[of], 0));
	word at, length = (word)MUST(call(PREAD, file, (long)bytes, sizeof(bytes), 0, 0, 0));
	int right = length == lengths[of] &&
		    call(LSEEK, file, 0, 2, 0, 0, 0) == (long)lengths[of];

	for (at = 0; right && at < length; at++)
		right = bytes[at] == before(of, at);
	close_file(file);
	return right;
}

/* Whether the bytes from `from` up to `to` of the file `of` are changed, zeros, or as before. */
enum { TO_CHANGED, TO_ZEROS, TO_BEFORE };
static int are(word of, word from, word to, int what)
{
	long file = MUST(open_file(names[of], 0));
	int right = call(PREAD, file, (long)bytes, (long)(to - from), (long)from, 0, 0) ==
		    (long)(to - from);
	word at;

	for (at = from; right && at < to; at++)
		right = bytes[at - from] == (what == TO_CHANGED ? CHANGED :
					     what == TO_ZEROS ? 0 : before(of, at));
	close_file(file);
	return right;
}

/* Every way in which what a file holds changes. */
static void change_files(void)
{
	char *page;
	long file;

	file = MUST(open_file(names[WHOLE], READ_WRITE));
	write_changed(file, 3 * PAGE, 18 * PAGE);
	/* Once more, and beside it: what was is not what it is now. */
	write_changed(file, 2 * PAGE, 4 * PAGE);
	done_with(file);
	file = MUST(open_file(names[PART], READ_WRITE));
	write_changed(file, PAGE + 904, 10);
	done_with(file);
	file = MUST(open_file(names[MAPPED], READ_WRITE));
	page = (char *)MUST(call(MMAP, 0, PAGE, 3, 1, file, 2 * PAGE));
	memset(page, CHANGED, 100);
	MUST(call(MSYNC, (long)page, PAGE, 4, 0, 0, 0));
	MUST(call(MUNMAP, (long)page, PAGE, 0, 0, 0, 0));
	done_with(file);
	file = MUST(open_file(names[HOLE], READ_WRITE));
	MUST(call(FALLOCATE, file, PUNCH_HOLE, PAGE + 100, 9 * PAGE, 0, 0));
	MUST(call(FALLOCATE, file, ZERO_RANGE, 14 * PAGE, 2 * PAGE, 0, 0));
	done_with(file);
	file = MUST(open_file(names[CUT], READ_WRITE));
	MUST(call(FTRUNCATE, file, PAGE + 200, 0, 0, 0, 0));
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	/* The host's file is let go of in the background, once the ext4's disk has the length. */
	call(SYNC, 0, 0, 0, 0, 0, 0);
	write_changed(file, 8 * PAGE, PAGE);
	done_with(file);
	file = MUST(open_file(names[ADDED], READ_WRITE));
	write_changed(file, lengths[ADDED], 3 * PAGE);
	done_with(file);
	file = MUST(open_file(names[ROOM], READ_WRITE));
	MUST(call(FALLOCATE, file, 0, 0, 10 * PAGE, 0, 0));
	write_changed(file, 5 * PAGE, PAGE);
	done_with(file);
	file = MUST(open_file(names[SPARSE], READ_WRITE));
	write_changed(file, 5 * PAGE, PAGE);
	done_with(file);

	MUST(remove(names[GONE]));
	call(SYNC, 0, 0, 0, 0, 0, 0);
	file = MUST(open_file(SHORT, READ_WRITE | MADE | EMPTIED));
	write_changed(file, 0, 6 * PAGE);
	done_with(file);
	MUST(remove(SHORT));
	call(SYNC, 0, 0, 0, 0, 0, 0);
	/* It may have the number of the one before, whose number that of a file before it. */
	file = MUST(open_file(NEW, READ_WRITE | MADE | EMPTIED));
	write_changed(file, 0, 10 * PAGE);
	done_with(file);
	file = MUST(open_file("/data/cp-over", READ_WRITE | MADE | EMPTIED));
	write_changed(file, 0, 2 * PAGE);
	done_with(file);
	MUST(call(RENAMEAT, AT_CWD, (long)"/data/cp-over", AT_CWD, (long)names[UNDER], 0, 0));
	call(SYNC, 0, 0, 0, 0, 0, 0);
}

static void check_changed(void)
{
	CHECK(are(WHOLE, 0, 2 * PAGE, TO_BEFORE));
	CHECK(are(WHOLE, 2 * PAGE, 21 * PAGE, TO_CHANGED));
	CHECK(are(WHOLE, 21 * PAGE, 40 * PAGE, TO_BEFORE));
	CHECK(are(PART, 0, PAGE + 904, TO_BEFORE));
	CHECK(are(PART, PAGE + 904, PAGE + 914, TO_CHANGED));
	CHECK(are(PART, PAGE + 914, 3 * PAGE, TO_BEFORE));
	CHECK(are(MAPPED, 2 * PAGE, 2 * PAGE + 100, TO_CHANGED));
	CHECK(are(MAPPED, 2 * PAGE + 100, 4 * PAGE, TO_BEFORE));
	CHECK(are(HOLE, 0, PAGE + 100, TO_BEFORE));
	CHECK(are(HOLE, PAGE + 100, 10 * PAGE + 100, TO_ZEROS));
	CHECK(are(HOLE, 10 * PAGE + 100, 14 * PAGE, TO_BEFORE));
	CHECK(are(HOLE, 14 * PAGE, 16 * PAGE, TO_ZEROS));
	CHECK(are(CUT, 0, PAGE + 200, TO_BEFORE));
	CHECK(are(CUT, PAGE + 200, 8 * PAGE, TO_ZEROS));
	CHECK(are(CUT, 8 * PAGE, 9 * PAGE, TO_CHANGED));
	CHECK(are(ADDED, 0, lengths[ADDED], TO_BEFORE));
	CHECK(are(ADDED, lengths[ADDED], lengths[ADDED] + 3 * PAGE, TO_CHANGED));
	CHECK(are(ROOM, 0, 2 * PAGE, TO_BEFORE));
	CHECK(are(ROOM, 2 * PAGE, 5 * PAGE, TO_ZEROS));
	CHECK(are(ROOM, 5 * PAGE, 6 * PAGE, TO_CHANGED));
	CHECK(are(SPARSE, 0, 5 * PAGE, TO_ZEROS));
	CHECK(are(SPARSE, 5 * PAGE, 6 * PAGE, TO_CHANGED));
	CHECK(are(UNDER, 0, 2 * PAGE, TO_CHANGED));
	CHECK(!there(names[GONE]) && !there(SHORT) && there(NEW));
}

static void check_before(void)
{
	word of;

	for (of = 0; of < FILES; of++)
		CHECK(as_before(of));
	CHECK(!there(NEW) && !there(SHORT) && !there("/data/cp-over"));
}

/* -------- mounts and disks -------- */

static long mount_data(void)
{
	return call(MOUNT, (long)"/meta_root", (long)"/data", (long)"hosted_data", 0,
		    (long)"contents=shared/contents", 0);
}

/*
 * As Android mounts it. Without noinit_itable the ext4 makes the inode tables of its groups zeros at a time of
 * its own, up to seconds after the mount. dm-bow has no call for zeros, so they would be written, and
 * what was there kept: 16 MiB of the host's volume for each group, which no file of /data has.
 */
static void mount_both(const char *disk)
{
	MUST(call(MOUNT, (long)disk, (long)"/meta_root", (long)"ext4", 0,
		  (long)"discard,noinit_itable", 0));
	MUST(mount_data());
}

static void unmount_both(void)
{
	MUST(call(UMOUNT, (long)"/data", 0, 0, 0, 0, 0));
	MUST(call(UMOUNT, (long)"/meta_root", 0, 0, 0, 0, 0));
}

static long commit(void)
{
	return call(MOUNT, (long)"/meta_root", (long)"/data", (long)"hosted_data", REMOUNT,
		    (long)"checkpoint=commit", 0);
}

/* struct dm_ioctl, and struct dm_target_spec with what the target is told after it. */
static struct {
	half version[3], size, start, targets, opens, flags, event, unused;
	word device;
	char name[128];
	char rest[136];
	struct {
		word start, length;
		half status, next;
		char type[16];
		char told[32];
	} target;
} mapper;

static long control;

static long map(word what, half targets)
{
	mapper.version[0] = 4;
	mapper.version[1] = mapper.version[2] = 0;
	mapper.size = sizeof(mapper);
	mapper.start = 312;
	mapper.targets = targets;
	mapper.flags = mapper.event = 0;
	/* It is named, and by nothing else. */
	mapper.device = 0;
	memset(mapper.rest, 0, sizeof(mapper.rest));
	memcpy(mapper.name, "dsx-bow", 8);
	return call(IOCTL, control, (long)what, (long)&mapper, 0, 0, 0);
}

static char state_path[48];

/* Lays dm-bow over the disk of /data, as fs_mgr does: 0 in a kernel that has none. */
static int lay_bow(void)
{
	long disk = MUST(open_file("/cp-disk", 0));
	word bytes_long, minor;
	char *to = state_path;
	const char *from;

	MUST(call(IOCTL, disk, BLKGETSIZE64, (long)&bytes_long, 0, 0, 0));
	close_file(disk);
	MUST(map(DM_DEV_CREATE, 0));
	mapper.target.start = 0;
	mapper.target.length = bytes_long / 512;
	memcpy(mapper.target.type, "bow", 4);
	memcpy(mapper.target.told, "259:2 1 block_size:4096", 24);
	if (map(DM_TABLE_LOAD, 1) == -EINVAL) {
		MUST(map(DM_DEV_REMOVE, 0));
		return 0;
	}
	MUST(map(DM_DEV_RESUME, 0));
	minor = (mapper.device & 0xff) | (mapper.device >> 12 & 0xfff00);
	remove("/cp-bow");
	MUST(call(MKNODAT, AT_CWD, (long)"/cp-bow", DISK, (long)mapper.device, 0, 0));
	for (from = "/cp-sys/block/dm-"; *from;)
		*to++ = *from++;
	put_number(to, minor);
	while (*to)
		to++;
	memcpy(to, "/bow/state", 11);
	return 1;
}

static void tell_bow(const char *state)
{
	long file = MUST(open_file(state_path, 1));

	CHECK(call(WRITE, file, (long)state, 1, 0, 0, 0) == 1);
	close_file(file);
}

/* As vold does before anything of /data is used after an update: dm-bow learns what is free, and then begins. */
static void lay_checkpoint(void)
{
	word range[3] = { 0, ~0UL, 0 };
	long root;

	unmount_both();
	CHECK(lay_bow());
	mount_both("/cp-bow");
	root = MUST(open_file("/meta_root", 0));
	MUST(call(IOCTL, root, FITRIM, (long)range, 0, 0, 0));
	close_file(root);
}

static void begin_checkpoint(void)
{
	lay_checkpoint();
	tell_bow("1");
}

static void lift_bow(void)
{
	unmount_both();
	MUST(map(DM_DEV_REMOVE, 0));
}

/*
 * The disk of /data gets back what dm-bow kept, as vold does it: the entries of the log at the start of
 * the disk from the last to the first. The first of each log has the log before it, and at last what the
 * disk began with.
 */
static void give_back(void)
{
	struct { half magic; unsigned short version, header; half block, count, sequence; }
		__attribute__((packed)) *log = (void *)kept;
	struct entry { word source, dest; half size, sum; } __attribute__((packed)) *entries;
	long disk = MUST(open_file("/cp-disk", READ_WRITE));
	word logs = 0;

	for (;; logs++) {
		word at;

		CHECK(call(PREAD, disk, (long)kept, PAGE, 0, 0, 0) == (long)PAGE);
		if (log->magic != BOW_MAGIC)
			break;
		CHECK(log->block == PAGE && log->count);
		entries = (void *)(kept + log->header);
		for (at = log->count; at--;) {
			word done, one;

			for (done = 0; done < entries[at].size; done += one) {
				one = entries[at].size - done;
				if (one > sizeof(bytes))
					one = sizeof(bytes);
				CHECK(call(PREAD, disk, (long)bytes, (long)one,
					   (long)(entries[at].dest * 512 + done), 0, 0) == (long)one);
				write_at(disk, entries[at].source * 512 + done, one);
			}
		}
	}
	CHECK(logs);
	done_with(disk);
}

/* What was kept so far, to put it there again. */
static void take_kept(void)
{
	long file = MUST(open_file(KEPT, 0)), got;

	kept_length = 0;
	while ((got = MUST(call(READ, file, (long)kept + (long)kept_length,
				(long)(sizeof(kept) - kept_length), 0, 0, 0))) > 0)
		kept_length += (word)got;
	CHECK(kept_length > PAGE && kept_length < sizeof(kept));
	close_file(file);
}

static void put_kept(void)
{
	long file = MUST(open_file(KEPT, READ_WRITE | MADE | EMPTIED));
	word at = 0;

	while (at < kept_length)
		at += (word)MUST(call(WRITE, file, (long)kept + (long)at, (long)(kept_length - at), 0, 0, 0));
	done_with(file);
}

/* -------- the runs -------- */

static void write_all(long file, word at, word end)
{
	memset(bytes, CHANGED, sizeof(bytes));
	while (at < end) {
		word one = end - at < sizeof(bytes) ? end - at : sizeof(bytes);

		write_at(file, at, one);
		at += one;
	}
}

/* Whether what `file` holds from `at` on is all as it was written. */
static int all_changed(long file, word at)
{
	long got;

	while ((got = MUST(call(PREAD, file, (long)bytes, sizeof(bytes), (long)at, 0, 0))) > 0) {
		word i;

		for (i = 0; i < (word)got; i++)
			if (bytes[i] != CHANGED)
				return 0;
		at += (word)got;
	}
	return 1;
}

/* -------- what waits for the ext4 -------- */

#define HELD "/data/cp-held"
#define HELD_SIZE (16 * PAGE)

/* Whether the process `process` waits in the kernel for something that no signal ends. */
static int waits(long process)
{
	char path[32] = "/proc/", *end = path + 6;
	char stat[128];
	long file, length;

	put_number(end, (word)process);
	while (*end)
		end++;
	memcpy(end, "/stat", 6);
	file = MUST(open_file(path, 0));
	length = MUST(call(READ, file, (long)stat, sizeof(stat), 0, 0, 0));
	close_file(file);
	/* Its number, its name in brackets, and then this. */
	while (length > 0 && stat[length - 1] != ')')
		length--;
	/* It did not end: then it waited for nothing. */
	CHECK(length > 0 && stat[length + 1] != 'Z');
	return stat[length + 1] == 'D';
}

/*
 * The ext4 is frozen, and another process changes `file` in the way `mode` says. That has to wait for the
 * ext4 before anything of the file is changed. What the file holds is read meanwhile. If it were locked for as
 * long, this process would wait for it, and never let the ext4 go on.
 */
static long change_frozen(long ext4, long file, long mode, word at, word length)
{
	long other;

	MUST(call(IOCTL, ext4, FIFREEZE, 0, 0, 0, 0));
	other = MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0));
	if (!other) {
		MUST(call(FALLOCATE, file, mode, (long)at, (long)length, 0, 0));
		leave(0);
	}
	while (!waits(other))
		call(YIELD, 0, 0, 0, 0, 0, 0);
	CHECK(all_changed(file, 0));
	return other;
}

/* The ext4 goes on, and so does the process `other`, to its end. */
static void thaw(long ext4, long other)
{
	int status = 0;

	MUST(call(IOCTL, ext4, FITHAW, 0, 0, 0, 0));
	CHECK(call(WAIT, other, (long)&status, 0, 0, 0, 0) == other && status == 0);
}

/* Whether the page at `at` has zeros in its first `zeros` bytes, and then what was written. */
static int starts_zero(long file, word at, word zeros)
{
	word i;

	CHECK(call(PREAD, file, (long)bytes, PAGE, (long)at, 0, 0) == (long)PAGE);
	for (i = 0; i < PAGE; i++)
		if (bytes[i] != (i < zeros ? 0 : CHANGED))
			return 0;
	return 1;
}

static void run(void)
{
	long file, ext4, other;

	make_files();
	file = MUST(open_file(HELD, READ_WRITE | MADE | EMPTIED));
	write_all(file, 0, HELD_SIZE);
	done_with(file);

	/* 1. */
	begin_checkpoint();
	CHECK(!there(KEPT));
	/* The first change has the ext4 marked before it. */
	file = MUST(open_file(HELD, READ_WRITE));
	ext4 = MUST(open_file("/meta_root", 0));
	other = change_frozen(ext4, file, PUNCH_HOLE, PAGE, 100);
	thaw(ext4, other);
	CHECK(starts_zero(file, PAGE, 100));
	close_file(ext4);
	done_with(file);
	CHECK(there(KEPT));
	change_files();
	check_changed();
	CHECK(there(KEPT));
	/* What the ext4 may still go back from is not committed, and not mounted a second time. */
	CHECK(commit() == -EBUSY);
	MUST(call(UMOUNT, (long)"/data", 0, 0, 0, 0, 0));
	CHECK(mount_data() == -EBUSY);
	MUST(call(UMOUNT, (long)"/meta_root", 0, 0, 0, 0, 0));
	MUST(map(DM_DEV_REMOVE, 0));
	give_back();
	mount_both("/cp-disk");
	check_before();
	CHECK(!there(KEPT));
	file = MUST(open_file(HELD, READ_WRITE));
	CHECK(all_changed(file, 0));
	done_with(file);
	MUST(remove(HELD));

	/* 2. */
	begin_checkpoint();
	change_files();
	take_kept();
	lift_bow();
	file = MUST(open_file(KEPT, READ_WRITE));
	MUST(call(LSEEK, file, 0, 2, 0, 0, 0));
	/* An entry for this place that is not what its sum says. */
	*(word *)(kept + PAGE + 16) = kept_length;
	CHECK(call(WRITE, file, (long)kept + PAGE, PAGE, 0, 0, 0) == (long)PAGE);
	done_with(file);
	give_back();
	mount_both("/cp-disk");
	check_before();
	CHECK(!there(KEPT));

	/* 3. */
	begin_checkpoint();
	change_files();
	lift_bow();
	give_back();
	take_kept();
	mount_both("/cp-disk");
	check_before();
	file = MUST(open_file(names[WHOLE], READ_WRITE));
	write_changed(file, 4 * PAGE, 3 * PAGE);
	done_with(file);
	file = MUST(open_file(names[HOLE], READ_WRITE));
	MUST(call(FALLOCATE, file, PUNCH_HOLE, 2 * PAGE, 4 * PAGE, 0, 0));
	done_with(file);
	unmount_both();
	put_kept();
	mount_both("/cp-disk");
	check_before();
	CHECK(!there(KEPT));

	/* 4. */
	begin_checkpoint();
	change_files();
	take_kept();
	tell_bow("2");
	MUST(commit());
	CHECK(!there(KEPT));
	check_changed();
	/* After it, a change is only a change. */
	file = MUST(open_file(names[WHOLE], READ_WRITE));
	write_changed(file, 2 * PAGE, PAGE);
	done_with(file);
	CHECK(!there(KEPT));
	lift_bow();

	/* 5. */
	put_kept();
	mount_both("/cp-disk");
	check_changed();
	CHECK(!there(KEPT));
}

/* -------- a file of /data that FUSE passes on -------- */

#define PASSED "/data/cp-passed"

/* What the kernel asks a file system's program first, and the start of any answer. */
struct fuse_in {
	half length, opcode;
	word unique, node;
	half uid, gid, pid, more;
	half major, minor;
};
struct fuse_init {
	half length;
	int error;
	word unique;
	half major, minor, readahead, flags;
	unsigned short background, congested;
	half write_most, time_step;
	unsigned short pages_most, map_alignment;
	half flags2, stack_depth, unused[6];
};

/*
 * The media provider tells the kernel that its file system lies on no more than one other, and then has
 * it take each file that an app opens under /sdcard: its reads and writes go to the file of /data
 * without the media provider. A file system that lies on others itself may not be what is passed on.
 */
static void run_under_fuse(void)
{
	static char options[64] = "rootmode=40000,user_id=0,group_id=0,fd=";
	struct { int file; half flags; word padding; } passed = { 0, 0, 0 };
	struct fuse_in *asked = (void *)bytes;
	struct fuse_init answer;
	word end = 0;
	long device, file, id;
	half number;

	MUST(call(MKNODAT, AT_CWD, (long)"/cp-fuse", DEVICE, FUSE_DEVICE, 0, 0));
	MUST(call(MKDIRAT, AT_CWD, (long)"/cp-sdcard", 0755, 0, 0, 0));
	device = MUST(open_file("/cp-fuse", READ_WRITE));
	while (options[end])
		end++;
	put_number(options + end, (word)device);
	MUST(call(MOUNT, (long)"cp-fuse", (long)"/cp-sdcard", (long)"fuse", 0, (long)options, 0));

	/* FUSE_INIT is the first thing it is asked. */
	CHECK(call(READ, device, (long)bytes, sizeof(bytes), 0, 0, 0) >= (long)sizeof(*asked));
	CHECK(asked->opcode == 26 && asked->major == 7);
	memset(&answer, 0, sizeof(answer));
	answer.length = sizeof(answer);
	answer.unique = asked->unique;
	answer.major = 7;
	answer.minor = asked->minor;
	answer.flags = 1U << 30;	/* FUSE_INIT_EXT: there is more in flags2 */
	answer.write_most = PAGE;
	answer.time_step = 1;
	answer.flags2 = 1U << 5;	/* FUSE_PASSTHROUGH */
	answer.stack_depth = 1;
	CHECK(call(WRITE, device, (long)&answer, sizeof(answer), 0, 0, 0) == (long)sizeof(answer));

	file = MUST(open_file(PASSED, READ_WRITE | MADE | EMPTIED));
	passed.file = (int)file;
	id = MUST(call(IOCTL, device, FUSE_DEV_IOC_BACKING_OPEN, (long)&passed, 0, 0, 0));
	CHECK(id > 0);
	number = (half)id;
	MUST(call(IOCTL, device, FUSE_DEV_IOC_BACKING_CLOSE, (long)&number, 0, 0, 0));
	close_file(file);
	MUST(remove(PASSED));

	close_file(device);
	MUST(call(UMOUNT, (long)"/cp-sdcard", 0, 0, 0, 0, 0));
	MUST(call(UNLINKAT, AT_CWD, (long)"/cp-sdcard", 0x200, 0, 0, 0));	/* AT_REMOVEDIR */
	MUST(remove("/cp-fuse"));
	say("init: a file of /data can be passed on by FUSE, as those of the shared storage are\n");
}

/* How many pages are free where `path` is: of /data what the guest may take, of /host all there is. */
static word free_at(const char *path)
{
	word about[32];

	MUST(call(STATFS, (long)path, (long)about, 0, 0, 0, 0));
	return about[3];
}

/* How many pages the host's volume has for /data. */
static word free_pages(void)
{
	return free_at("/data");
}

/* -------- room that is let go of and asked for at once -------- */

#define AGAIN "/data/cp-again"
#define SHARED "/data/cp-shared"
#define AGAIN_RUNS 8
/* What the ext4 and the host write beside the files meanwhile, and what the other process has. */
#define SLACK (3UL << 20)
#define OTHERS (16 * PAGE)
/* What a host may give and take back at once. */
#define PIECE (16 * PAGE)

/* Writes the bytes from `at` up to `end` of `file`, each write of which has to do all it is asked. */
/* The other process: it writes the start of the file that is cut, until it is ended. */
static void write_shared(void)
{
	long file = MUST(open_file(SHARED, READ_WRITE)), put;

	memset(bytes, CHANGED, OTHERS);
	for (;;) {
		put = call(PWRITE, file, (long)bytes, OTHERS, 0, 0, 0);
		CHECK(put > 0 || put == -ENOSPC);
	}
}

/* The part of the host's volume that no file of the guest takes. */
#define KEEPS (512UL << 20)

/* The word `at` of what the kernel says of `file`: 1 is its number, 6 its length, 8 its blocks of 512 bytes. */
static word about_file(long file, word at)
{
	word about[32];

	MUST(call(FSTAT, file, (long)about, 0, 0, 0, 0));
	return about[at];
}

/* How many bytes the ext4 has blocks for that are the file's. */
static word blocks_of(long file)
{
	return about_file(file, 8) * 512;
}

/* Returns where the digits end. */
static char *put_hexadecimal(char *to, word number)
{
	word digits = 1, at;

	while (digits < 16 && number >> 4 * digits)
		digits++;
	to[digits] = 0;
	for (at = digits; at--; number >>= 4)
		to[at] = "0123456789abcdef"[number & 15];
	return to + digits;
}

/* The number of the file at `path`. */
static word number_of(const char *path)
{
	long file = MUST(open_file(path, 0));
	word number = about_file(file, 1);

	close_file(file);
	return number;
}

/* How long the host's file is of the file with the number `number`. */
static word host_length(word number)
{
	static const char folder[] = "/host/contents/";
	char path[64], *end;
	long file;
	word length;

	memcpy(path, folder, sizeof(folder) - 1);
	end = put_hexadecimal(path + sizeof(folder) - 1, number >> 12);
	*end++ = '/';
	put_hexadecimal(end, number);
	file = MUST(open_file(path, ONLY_WHERE));
	length = about_file(file, 6);
	close_file(file);
	return length;
}

/* A file that is written anew and takes the name of the one before. */
#define RENAMED "/data/cp-renamed"
#define RENAMING "/data/cp-renaming"
#define OLD_SIZE (2 * PAGE)
#define NEW_SIZE (3 * PAGE + 100)

static int is_changed(const char *path, word length);

/* Writes `file` from its start until there is no room for a page more, or `most` bytes are there. */
static word write_most(long file, word most)
{
	word at = 0, length = sizeof(bytes);

	memset(bytes, CHANGED, sizeof(bytes));
	while (at < most) {
		word one = most - at < length ? most - at : length;
		long put = call(PWRITE, file, (long)bytes, (long)one, (long)at, 0, 0);

		if (put == -ENOSPC && one > PAGE) {
			length = PAGE;
			continue;
		}
		if (put == -ENOSPC)
			break;
		at += (word)MUST(put);
	}
	return at;
}

/*
 * A file that was written and never synced has blocks, and no length in the ext4 yet. When it is cut it
 * lets go of all that it was cut off, each once.
 */
static void run_unsynced(void)
{
	word had, none, length, left;
	long file, other;

	call(SYNC, 0, 0, 0, 0, 0, 0);
	had = free_pages() * PAGE;
	length = had / 2 & ~(PAGE - 1);
	CHECK(length > 2 * SLACK && length < FILL_MOST);

	/* Cut where the ext4 has no length at all, within a page and at its start, and to the same length. */
	file = MUST(open_file(AGAIN, READ_WRITE | MADE | EMPTIED));
	none = blocks_of(file);
	write_all(file, 0, 40 * PAGE);
	CHECK(blocks_of(file) >= none + 40 * PAGE);
	MUST(call(FTRUNCATE, file, 20 * PAGE + 5, 0, 0, 0, 0));
	CHECK(blocks_of(file) == none + 21 * PAGE);
	CHECK(all_changed(file, 0));
	MUST(call(FALLOCATE, file, 1, 0, 40 * PAGE, 0, 0));
	CHECK(blocks_of(file) == none + 40 * PAGE);
	MUST(call(FTRUNCATE, file, 20 * PAGE + 5, 0, 0, 0, 0));
	CHECK(blocks_of(file) == none + 21 * PAGE);
	CHECK(all_changed(file, 0));
	MUST(call(FTRUNCATE, file, 0, 0, 0, 0, 0));
	CHECK(blocks_of(file) == none);

	write_all(file, 0, length);
	MUST(call(FTRUNCATE, file, 0, 0, 0, 0, 0));
	CHECK(blocks_of(file) == none);

	/* Another file takes all there is, with what the first one let go of. */
	other = MUST(open_file(SHARED, READ_WRITE | MADE | EMPTIED));
	CHECK(write_most(other, FILL_MOST) + SLACK > had);
	CHECK(free_pages() * PAGE < SLACK);
	left = free_at("/host") * PAGE;
	CHECK(left + 2 * SLACK > KEEPS);
	/* So the first is refused what it had once, and the host keeps its part. */
	CHECK(write_most(file, length) < SLACK);
	CHECK(free_at("/host") * PAGE + SLACK > left);

	/* What the other lets go of is the first one's to take. */
	MUST(call(FTRUNCATE, other, 0, 0, 0, 0, 0));
	write_all(file, 0, length);
	CHECK(all_changed(file, 0));
	close_file(other);
	close_file(file);
	MUST(remove(SHARED));
	MUST(remove(AGAIN));
	call(SYNC, 0, 0, 0, 0, 0, 0);
	/* No more is free than there was, and no less. */
	left = free_pages() * PAGE;
	CHECK(left < had + SLACK && had < left + SLACK);
	say("init: what a file of /data was cut off before it was synced counts for it no more\n");
}

static void run_again(void)
{
	long file, shared, other, put = 0;
	word length, runs;
	int status = 0;

	/* All that there is, less what is written beside it. */
	file = MUST(open_file(AGAIN, READ_WRITE | MADE | EMPTIED));
	memset(bytes, CHANGED, sizeof(bytes));
	for (length = 0; length < FILL_MOST; length += (word)put) {
		put = call(PWRITE, file, (long)bytes, sizeof(bytes), (long)length, 0, 0);
		if (put < 0)
			break;
	}
	CHECK(put == -ENOSPC && length > 2 * SLACK);
	length = (length - SLACK) & ~(PAGE - 1);

	for (runs = 0; runs < AGAIN_RUNS; runs++) {
		close_file(file);
		MUST(remove(AGAIN));
		file = MUST(open_file(AGAIN, READ_WRITE | MADE | EMPTIED));
		write_all(file, 0, length);
		CHECK(all_changed(file, 0));
	}

	shared = MUST(open_file(SHARED, READ_WRITE | MADE | EMPTIED));
	other = MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0));
	if (!other)
		write_shared();
	for (runs = 0; runs < AGAIN_RUNS; runs++) {
		MUST(call(FTRUNCATE, file, 0, 0, 0, 0, 0));
		write_all(shared, OTHERS, length);
		CHECK(all_changed(shared, OTHERS));
		/* From here on the file has what the other process writes, and nothing else. */
		MUST(call(FTRUNCATE, shared, 0, 0, 0, 0, 0));
		write_all(file, 0, length);
		CHECK(all_changed(file, 0));
		CHECK(all_changed(shared, 0));
	}
	/* It did not end by itself, which it does when a write fails otherwise. */
	MUST(call(KILL, other, SIGKILL, 0, 0, 0, 0));
	CHECK(call(WAIT, other, (long)&status, 0, 0, 0, 0) == other && status == SIGKILL);
	close_file(shared);
	close_file(file);
	MUST(remove(SHARED));
	MUST(remove(AGAIN));
	say("init: what files of /data let go of was written again at once on a full volume\n");
}

/* A user that is not the system. */
#define USER 2000

/*
 * What the ext4 keeps for the system is not a user's, who is told of so much less. And what a file was
 * given and has not written yet is no other file's: the host's volume has it free all the while.
 */
static void run_given(void)
{
	word about[32], had, user, length, host;
	int status = 0;
	long file, other, child;

	call(SYNC, 0, 0, 0, 0, 0, 0);
	MUST(call(STATFS, (long)"/data", (long)about, 0, 0, 0, 0));
	had = about[3] * PAGE;
	user = about[4] * PAGE;
	CHECK(user < had && had / 2 > 4 * SLACK && had < FILL_MOST);
	file = MUST(open_file(AGAIN, READ_WRITE | MADE | EMPTIED));
	other = MUST(open_file(SHARED, READ_WRITE | MADE | EMPTIED));

	child = MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0));
	if (!child) {
		MUST(call(SETRESUID, USER, USER, USER, 0, 0, 0));
		/* Into what is kept, and not past what is free. */
		length = (user + (had - user) / 2) & ~(PAGE - 1);
		CHECK(call(FALLOCATE, file, 0, 0, (long)length, 0, 0) == -ENOSPC);
		CHECK(write_most(file, length) < user + SLACK);
		if (user > 2 * SLACK) {
			MUST(call(FTRUNCATE, file, 0, 0, 0, 0, 0));
			MUST(call(FALLOCATE, file, 0, 0, (long)(user - SLACK), 0, 0));
		}
		leave(ANSWER);
	}
	CHECK(call(WAIT, child, (long)&status, 0, 0, 0, 0) == child && status == ANSWER << 8);
	MUST(call(FTRUNCATE, file, 0, 0, 0, 0, 0));
	call(SYNC, 0, 0, 0, 0, 0, 0);

	/* The system is given nearly all there is, which the host's volume still has. */
	host = free_at("/host") * PAGE;
	length = (had - SLACK) & ~(PAGE - 1);
	MUST(call(FALLOCATE, file, 0, 0, (long)length, 0, 0));
	CHECK(free_at("/host") * PAGE + SLACK > host);
	CHECK(free_pages() * PAGE < 2 * SLACK);
	/* So nobody is given it again, and the file is refused none of it. */
	CHECK(call(FALLOCATE, other, 0, 0, (long)(had / 2), 0, 0) == -ENOSPC);
	CHECK(write_most(other, had / 2) < 2 * SLACK);
	write_all(file, 0, length);
	CHECK(all_changed(file, 0));
	CHECK(free_at("/host") * PAGE + 2 * SLACK > KEEPS);
	MUST(call(FTRUNCATE, other, 0, 0, 0, 0, 0));
	call(SYNC, 0, 0, 0, 0, 0, 0);

	/* What is made zeros is still the file's. The part that is let go of is not. */
	MUST(call(FALLOCATE, file, ZERO_RANGE, 0, (long)length, 0, 0));
	CHECK(call(FALLOCATE, other, 0, 0, (long)(had / 2), 0, 0) == -ENOSPC);
	MUST(call(FALLOCATE, file, PUNCH_HOLE, 0, (long)(had / 2 & ~(PAGE - 1)), 0, 0));
	MUST(call(FALLOCATE, other, 0, 0, (long)(had / 2 - 2 * SLACK), 0, 0));
	/* So is what was given past the end of a file, once it is cut there. */
	MUST(call(FTRUNCATE, file, 0, 0, 0, 0, 0));
	MUST(call(FTRUNCATE, other, 0, 0, 0, 0, 0));
	MUST(call(FALLOCATE, file, 1, 0, (long)length, 0, 0));
	CHECK(call(FALLOCATE, other, 0, 0, (long)(had / 2), 0, 0) == -ENOSPC);
	MUST(call(FTRUNCATE, file, 0, 0, 0, 0, 0));
	MUST(call(FALLOCATE, other, 0, 0, (long)length, 0, 0));
	/* A file that is removed takes what it was given along. */
	close_file(other);
	close_file(file);
	CHECK(free_pages() * PAGE < 2 * SLACK);
	MUST(remove(SHARED));
	MUST(remove(AGAIN));
	call(SYNC, 0, 0, 0, 0, 0, 0);
	length = free_pages() * PAGE;
	CHECK(length < had + SLACK && had < length + SLACK);
	say("init: what a file of /data was given room for was its own, and what is kept was the system's\n");
}

/* -------- a file that is cut and written again -------- */

/* What programs do with their settings and logs, so often and with so many bytes here. */
#define REWRITES 300
#define REWRITTEN PIECE

static word microseconds(void)
{
	word now[2];

	MUST(call(CLOCK_GETTIME, 1, (long)now, 0, 0, 0, 0));
	return now[0] * 1000000 + now[1] / 1000;
}


/* Whether a line of `text` has `what` after `after`. */
static int has_word(const char *text, const char *after, const char *what)
{
	const char *next = after;

	for (; *text; text++) {
		word i;

		if (*text == '\n')
			next = after;
		for (i = 0; next[i] && text[i] == next[i]; i++)
			;
		if (!next[i] && next == what)
			return 1;
		if (!next[i])
			next = what;
	}
	return 0;
}

/* Does it for the part `part` of what the kernel counts, if it does, and says how long it took. */
static word rewrite(long calls, word part, word most)
{
	char digit = (char)('0' + part);
	word began, times, took;
	long file;

	MUST(call(WRITE, calls, (long)&digit, 1, 0, 0, 0));
	began = microseconds();
	for (times = 0; times < most; times++) {
		file = MUST(open_file(AGAIN, READ_WRITE | MADE | EMPTIED));
		write_all(file, 0, REWRITTEN);
		if (part % 2)
			MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
		close_file(file);
	}
	took = microseconds() - began;
	/* What is still under way is this part's. */
	call(SYNC, 0, 0, 0, 0, 0, 0);
	MUST(call(WRITE, calls, (long)"-", 1, 0, 0, 0));
	return took;
}

/*
 * Says how long it takes, and how long when each is on the disk before the next. The first is to wait for
 * no disk, so on one that takes long to have things it is much the shorter.
 *
 * A kernel that counts what it costs the host can also have each wait for ext4's journal after the cut, as
 * all once did. It is done in both ways in turn then, on the same disk, and what each cost is said.
 */
static void run_rewrites(void)
{
	/* Whichever way comes first in one turn is the second in the next. */
	static const word ways[] = { 0, 1, 1, 0, 0, 1 };
	word took[4] = {}, turn, turns = sizeof(ways) / sizeof(*ways), synced;
	long calls = open_calls(), file, length;

	/* What earlier files let go of is done with. */
	call(SYNC, 0, 0, 0, 0, 0, 0);
	for (turn = 0; turn < turns; turn++) {
		word way = ways[turn] * 2;

		for (synced = 0; synced < 2; synced++)
			took[way + synced] += rewrite(calls, way + synced, REWRITES * 2 / turns);
	}
	file = MUST(open_file(AGAIN, READ_WRITE));
	CHECK(all_changed(file, 0));
	close_file(file);
	MUST(remove(AGAIN));
	call(SYNC, 0, 0, 0, 0, 0, 0);
	say_number("init: a file of /data was cut and written again, times: ", REWRITES);
	say_number(", microseconds: ", took[0]);
	say_number(", and with each on the disk: ", took[1]);
	say("\n");
	say_number("init: the same with a wait for the journal after each cut, microseconds: ", took[2]);
	say_number(", and with each on the disk: ", took[3]);
	say("\ninit: what that cost the host, 0 and 1 without that wait, 2 and 3 with it, 1 and 3 on the disk:\n");
	while ((length = MUST(call(READ, calls, (long)bytes, sizeof(bytes) - 1, 0, 0, 0))) > 0) {
		MUST(call(WRITE, 1, (long)bytes, length, 0, 0, 0));
		bytes[length] = 0;
		/* The host's files are cut with these: a write to what was cleared waits on some computers. */
		CHECK(!has_word((char *)bytes, "files:", " clear "));
	}
	close_file(calls);
}

/* -------- what was given, when the kernel starts again -------- */

/*
 * A file that was given room. One of which each host's piece has a page of data, and zeros after it, which
 * were written. One whose pages were written in memory, and never got to the host. And one that is cut and
 * grows again, over and over, so the end comes at times while the ext4's disk has its blocks from before
 * the cut, and the host has let go of what they held.
 */
#define LEFT "/data/cp-left"
#define SPOTS "/data/cp-spots"
#define BEHIND "/data/cp-behind"
#define REWRITE "/data/cp-rewrite"
#define LEFT_SIZE (6UL << 20)
#define SPOTS_SIZE (5UL << 20)
#define BEHIND_SIZE (4UL << 20)
#define REWRITE_SIZE (4UL << 20)
static void leave_given(void)
{
	word had, at, times = 0;
	char *pages;
	long file, other;

	call(SYNC, 0, 0, 0, 0, 0, 0);
	CHECK(free_pages() * PAGE > LEFT_SIZE + SPOTS_SIZE + BEHIND_SIZE + REWRITE_SIZE + SLACK);
	file = MUST(open_file(SPOTS, READ_WRITE | MADE | EMPTIED));
	memset(bytes, 0, PIECE);
	memset(bytes, CHANGED, PAGE);
	for (at = 0; at < SPOTS_SIZE; at += PIECE)
		write_at(file, at, PIECE);
	done_with(file);
	file = MUST(open_file(LEFT, READ_WRITE | MADE | EMPTIED));
	MUST(call(FALLOCATE, file, 0, 0, LEFT_SIZE, 0, 0));
	done_with(file);
	call(SYNC, 0, 0, 0, 0, 0, 0);

	file = MUST(open_file(BEHIND, READ_WRITE | MADE | EMPTIED));
	MUST(call(FTRUNCATE, file, BEHIND_SIZE, 0, 0, 0, 0));
	pages = (char *)MUST(call(MMAP, 0, BEHIND_SIZE, 3, 1, file, 0));
	for (at = 0; at < BEHIND_SIZE; at += PAGE)
		*(volatile char *)(pages + at) = CHANGED;

	/* The host may let go of the zeros beside each page that goes. They are the file's still. */
	had = free_pages() * PAGE;
	file = MUST(open_file(SPOTS, READ_WRITE));
	for (at = 0; at < SPOTS_SIZE; at += PIECE)
		MUST(call(FALLOCATE, file, PUNCH_HOLE, (long)at, PAGE, 0, 0));
	CHECK(free_pages() * PAGE < had + SPOTS_SIZE / 16 + SLACK);
	file = MUST(open_file(REWRITE, READ_WRITE | MADE | EMPTIED));
	/* The host may end the kernel before the first sync below, and the file is looked for after that. */
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	say("init: files of /data were given room, and the host ends the kernel\n");
	for (;;) {
		write_all(file, 0, REWRITE_SIZE);
		MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
		MUST(call(FTRUNCATE, file, 0, 0, 0, 0, 0));
		write_all(file, REWRITE_SIZE - PAGE, REWRITE_SIZE);
		/* A file that is on the disk gives its place to another, or goes, every other time. */
		if (times++ % 2 && there(RENAMED))
			MUST(remove(RENAMED));
		other = MUST(open_file(RENAMING, READ_WRITE | MADE | EMPTIED));
		write_changed(other, 0, NEW_SIZE);
		done_with(other);
		MUST(call(RENAMEAT, AT_CWD, (long)RENAMING, AT_CWD, (long)RENAMED, 0, 0));
	}
}

/* The files are there since a kernel that was ended. */
static void run_left(void)
{
	long left, spots, behind, rewrite, other, put;
	char *pages;
	word at, had;

	had = free_pages() * PAGE;
	other = MUST(open_file(SHARED, READ_WRITE | MADE | EMPTIED));
	CHECK(call(FALLOCATE, other, 0, 0, (long)(had + LEFT_SIZE / 2), 0, 0) == -ENOSPC);
	/* Another file takes all it is let have. Those that were given room before are refused none of it. */
	CHECK(write_most(other, FILL_MOST) < had + SLACK);
	left = MUST(open_file(LEFT, READ_WRITE));
	write_all(left, 0, LEFT_SIZE);
	CHECK(all_changed(left, 0));
	spots = MUST(open_file(SPOTS, READ_WRITE));
	for (at = 0; at < SPOTS_SIZE; at += PIECE)
		write_all(spots, at + PAGE, at + PIECE);
	/*
	 * Nobody was given room for the last file. A page of it is written, or whoever writes it is told that
	 * there is no room, which a call that writes there says.
	 */
	behind = MUST(open_file(BEHIND, READ_WRITE));
	pages = (char *)MUST(call(MMAP, 0, BEHIND_SIZE, 3, 1, behind, 0));
	for (at = 0; at < BEHIND_SIZE; at += PAGE) {
		put = call(PREAD, left, (long)pages + (long)at, 1, 0, 0, 0);
		CHECK(put == 1 || put == -EFAULT);
	}
	MUST(call(MSYNC, (long)pages, BEHIND_SIZE, 4, 0, 0, 0));
	MUST(call(MUNMAP, (long)pages, BEHIND_SIZE, 0, 0, 0, 0));
	/*
	 * So it is for the one that was cut: it is written where it has room, and is told where it has none. It
	 * holds what was written or zeros, and nothing else.
	 */
	/*
	 * nfr9_a_file_is_never_emptied_whose_removal_is_not_on_the_disk: one that is there is whole. The one that
	 * was to take its name may be any part of itself.
	 */
	if (there(RENAMED)) {
		CHECK(is_changed(RENAMED, NEW_SIZE));
		MUST(remove(RENAMED));
	}
	if (there(RENAMING))
		MUST(remove(RENAMING));
	rewrite = MUST(open_file(REWRITE, READ_WRITE));
	for (at = 0; (put = MUST(call(PREAD, rewrite, (long)bytes, PAGE, (long)at, 0, 0))) > 0; at += PAGE) {
		word i;

		for (i = 0; i < (word)put; i++)
			CHECK(bytes[i] == CHANGED || !bytes[i]);
	}
	memset(bytes, CHANGED, PAGE);
	for (at = 0; at < REWRITE_SIZE; at += PAGE) {
		put = call(PWRITE, rewrite, (long)bytes, PAGE, (long)at, 0, 0);
		CHECK(put == (long)PAGE || put == -ENOSPC);
	}
	call(SYNC, 0, 0, 0, 0, 0, 0);
	/* All of it is on the host's volume now, and the host has its part. */
	CHECK(free_at("/host") * PAGE + SLACK > KEEPS);
	close_file(left);
	close_file(spots);
	close_file(behind);
	close_file(rewrite);
	close_file(other);
	MUST(remove(LEFT));
	MUST(remove(SPOTS));
	MUST(remove(BEHIND));
	MUST(remove(REWRITE));
	MUST(remove(SHARED));
	call(SYNC, 0, 0, 0, 0, 0, 0);
	say("init: what files of /data were given was theirs after the host ended the kernel\n");
}

/* The name that the ext4 has for `file` while it has room it did not write to. */
static void name_of(long file, char *name)
{
	static const char folder[] = "/meta_root/.dsx-given/";

	memcpy(name, folder, sizeof(folder) - 1);
	put_hexadecimal(name + sizeof(folder) - 1, about_file(file, 1));
}

/* No other file is given the half that `AGAIN` was. */
static void check_given(word had)
{
	long other = MUST(open_file(SHARED, READ_WRITE | MADE | EMPTIED));

	CHECK(call(FALLOCATE, other, 0, 0, (long)(had / 4 * 3 & ~(PAGE - 1)), 0, 0) == -ENOSPC);
	close_file(other);
}

static void run_given_after(void)
{
	word had, length;
	long file, other;
	char name[64];

	call(SYNC, 0, 0, 0, 0, 0, 0);
	had = free_pages() * PAGE;
	length = had / 2 & ~(PAGE - 1);
	CHECK(length / 2 > SLACK && had < FILL_MOST);
	file = MUST(open_file(AGAIN, READ_WRITE | MADE | EMPTIED));
	name_of(file, name);
	CHECK(!there(name));
	MUST(call(FALLOCATE, file, 0, 0, (long)length, 0, 0));
	CHECK(there(name));
	/* No program sees that folder in /data, or makes one. */
	CHECK(!there("/data/.dsx-given"));
	CHECK(call(MKDIRAT, AT_CWD, (long)"/data/.dsx-given", 0700, 0, 0, 0) < 0);
	close_file(file);
	unmount_both();
	mount_both("/cp-disk");
	CHECK(there(name));
	check_given(had);

	/* A checkpoint in which the file is written, and removed, and which is gone back from. */
	begin_checkpoint();
	file = MUST(open_file(AGAIN, READ_WRITE));
	write_all(file, 0, length / 2);
	done_with(file);
	MUST(remove(AGAIN));
	call(SYNC, 0, 0, 0, 0, 0, 0);
	lift_bow();
	give_back();
	mount_both("/cp-disk");
	check_given(had);
	other = MUST(open_file(SHARED, READ_WRITE));
	write_most(other, FILL_MOST);
	file = MUST(open_file(AGAIN, READ_WRITE));
	write_all(file, 0, length);
	CHECK(all_changed(file, 0));
	CHECK(free_at("/host") * PAGE + 2 * SLACK > KEEPS);
	close_file(other);
	done_with(file);
	/* Once all of it is written there is nothing to remember. */
	unmount_both();
	mount_both("/cp-disk");
	CHECK(!there(name));
	MUST(remove(SHARED));
	MUST(remove(AGAIN));
	call(SYNC, 0, 0, 0, 0, 0, 0);
	say("init: what a file of /data was given was its own after a mount and a checkpoint\n");
}

static void run_full(void)
{
	long file, filled = 0;
	word length, at, had, taken, left;
	char *page;

	make_files();
	call(SYNC, 0, 0, 0, 0, 0, 0);
	had = free_pages();
	begin_checkpoint();
	/* All that is left, at last a page at a time. */
	file = MUST(open_file(FILL, READ_WRITE | MADE | EMPTIED));
	memset(bytes, CHANGED, sizeof(bytes));
	for (length = sizeof(bytes), at = 0; at < FILL_MOST; at += (word)filled) {
		filled = call(PWRITE, file, (long)bytes, (long)length, (long)at, 0, 0);
		if (filled == -ENOSPC && length > PAGE) {
			length = PAGE;
			filled = 0;
		} else if (filled < 0) {
			break;
		}
	}
	CHECK(filled == -ENOSPC && at);
	taken = at / PAGE;

	/* What was has to be kept, for which there is no room soon: that page is what it was. */
	file = MUST(open_file(names[WHOLE], READ_WRITE));
	for (at = 0; at < lengths[WHOLE]; at += PAGE) {
		filled = call(PWRITE, file, (long)bytes, PAGE, (long)at, 0, 0);
		if (filled < 0)
			break;
		CHECK(filled == (long)PAGE);
	}
	CHECK(filled == -ENOSPC && at < lengths[WHOLE]);
	CHECK(are(WHOLE, at, lengths[WHOLE], TO_BEFORE));
	/* So it is for a page in memory, which the kernel says to a call that writes there. */
	file = MUST(open_file(names[MAPPED], READ_WRITE));
	page = (char *)MUST(call(MMAP, 0, PAGE, 3, 1, file, PAGE));
	file = MUST(open_file(names[PART], 0));
	CHECK(call(PREAD, file, (long)page, 1, 0, 0, 0) == -EFAULT);
	MUST(call(MUNMAP, (long)page, PAGE, 0, 0, 0, 0));
	/* What only lets go of something needs none, and nothing waits for the end. */
	MUST(remove(names[GONE]));
	call(SYNC, 0, 0, 0, 0, 0, 0);
	/* The files that are open here are closed as this ends, and are to be before /data is unmounted. */
	for (file = 3; file < 32; file++)
		if (file != control)
			close_file(file);

	lift_bow();
	give_back();
	mount_both("/cp-disk");
	check_before();
	CHECK(!there(FILL) && !there(KEPT));
	/* The file that took the room is gone, and its room with it. */
	left = free_pages();
	if (left + taken / 2 < had) {
		say_number("checkpoint: pages that were free: ", had);
		say_number(", that a file took: ", taken);
		say_number(", that are free without it: ", left);
		say("\n");
	}
	CHECK(left + taken / 2 >= had);
}

/* -------- a hole that waits for the ext4 -------- */

/* Before the host lets go of pages, the ext4 has to have the file's name on its disk. */
static void run_held(void)
{
	long file, ext4 = MUST(open_file("/meta_root", 0)), other, olds[8];
	word count = 0, at;
	char name[64];

	/* A file with a number that an earlier one had may find that one's name still there: then another. */
	for (;;) {
		call(UNLINKAT, AT_CWD, (long)HELD, 0, 0, 0, 0);
		file = MUST(open_file(HELD, READ_WRITE | MADE));
		name_of(file, name);
		if (!there(name))
			break;
		CHECK(count < 8);
		olds[count++] = file;
	}
	while (count)
		close_file(olds[--count]);
	write_all(file, 0, HELD_SIZE);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	other = change_frozen(ext4, file, ZERO_RANGE, 0, HELD_SIZE);
	/* A part of a page: the ext4 keeps its block, and is told nothing. */
	MUST(call(FALLOCATE, file, PUNCH_HOLE, PAGE, 100, 0, 0));
	CHECK(starts_zero(file, PAGE, 100));
	thaw(ext4, other);
	for (at = 0; at < HELD_SIZE; at += PAGE)
		CHECK(starts_zero(file, at, PAGE));
	close_file(ext4);
	close_file(file);
	MUST(remove(HELD));
}

/* -------- a file that takes the name of another -------- */

static void make_old(const char *path)
{
	long file = MUST(open_file(path, READ_WRITE | MADE | EMPTIED));

	memset(bytes, CHANGED + 1, OLD_SIZE);
	write_at(file, 0, OLD_SIZE);
	done_with(file);
}

/* Whether the file at `path` is `length` bytes that were written. */
static int is_changed(const char *path, word length)
{
	long file = MUST(open_file(path, 0));
	int right = call(LSEEK, file, 0, 2, 0, 0, 0) == (long)length && all_changed(file, 0);

	close_file(file);
	return right;
}

static void rename_over(void)
{
	long file = MUST(open_file(RENAMING, READ_WRITE | MADE | EMPTIED));

	write_changed(file, 0, NEW_SIZE);
	close_file(file);
	MUST(call(RENAMEAT, AT_CWD, (long)RENAMING, AT_CWD, (long)RENAMED, 0, 0));
}

/* The number after `after` in what the kernel says of /data. */
static word said_of_data(const char *after)
{
	long file = MUST(open_file("/proc/self/mountstats", 0)), got;
	word length = 0, at, number = 0;

	while ((got = MUST(call(READ, file, (long)bytes + (long)length, (long)(sizeof(bytes) - length), 0, 0,
				0))) > 0)
		length += (word)got;
	close_file(file);
	for (at = 0; at < length; at++) {
		word i;

		for (i = 0; after[i] && at + i < length && bytes[at + i] == after[i]; i++)
			;
		if (after[i])
			continue;
		for (at += i; at < length && bytes[at] >= '0' && bytes[at] <= '9'; at++)
			number = number * 10 + (word)(bytes[at] - '0');
		return number;
	}
	CHECK(0);
	return 0;
}

/*
 * The number that the counted calls have after the words `after`, one after the other in a line of them. The
 * first line is that of the part 0. 0 when there is none.
 */
static word counted(long calls, const char *const *after)
{
	long length = MUST(call(PREAD, calls, (long)bytes, sizeof(bytes) - 1, 0, 0, 0));
	const char *const *next = after;
	const char *at;

	bytes[length] = 0;
	for (at = bytes; *at; at++) {
		word i, number = 0;

		if (*at == '\n')
			next = after;
		for (i = 0; (*next)[i] && at[i] == (*next)[i]; i++)
			;
		if ((*next)[i])
			continue;
		at += i - 1;
		if (*++next)
			continue;
		for (at++; *at >= '0' && *at <= '9'; at++)
			number = number * 10 + (word)(*at - '0');
		return number;
	}
	return 0;
}

/* The line of the counted calls that begins with `part`. */
static void say_counted(long calls, const char *part)
{
	long length = MUST(call(PREAD, calls, (long)bytes, sizeof(bytes) - 1, 0, 0, 0)), at, end;

	bytes[length] = 0;
	for (at = 0; at < length; at = end + 1) {
		for (end = at; end < length && bytes[end] != '\n'; end++)
			;
		bytes[end] = 0;
		if (bytes[at] != part[0] || bytes[at + 1] != part[1])
			continue;
		say("init: what that cost the host, ");
		say((char *)bytes + at);
		say("\n");
	}
}

/* Files that ext4's journal waited for. */
static word ordered(void)
{
	return said_of_data(" ordered ");
}

/* Pages of which a part was written, in the kernel's memory until the rest is or the file is synced. */
static word waiting(void)
{
	return said_of_data(" waiting ");
}

#define CHECK_WAITS(least, most) check_waits(least, most, __LINE__)
static void check_waits(word least, word most, long line)
{
	word pages = waiting();

	if (pages < least || pages > most) {
		say_number("checkpoint: pages of /data that wait: ", pages);
		say_number(", and there should be ", least);
		say_number(" to ", most);
		say("\n");
		must(-1, line);
	}
}

/*
 * What a file costs that is written anew and takes the name of the one before, as programs do with their
 * settings: how long the program is at it, and how many of the files the host's disk was waited for, by the
 * thread of the ext4's journal. That is once at most for each, and less when one transaction has several.
 *
 * nfr9_removed_files_wait_for_the_journals_own_commit: the journal has a transaction every few seconds, and
 * no file that goes asks for one.
 */
#define RENAMES 100
static void run_renames(void)
{
	enum { MAKES, WRITES, CLOSES, TAKES, STEPS };
	static const char *const steps[STEPS] = {
		", microseconds to make it: ", ", to write it: ", ", to close it: ", ", for the rename: ",
	};
	static const char *const written[] = { "4: ", "files:", " write ", 0 };
	static const char *const cached[] = { "4: ", "files:", " cached ", 0 };
	static const char *const over_commits[] = { "4: ", "commits ", 0 };
	static const char *const new_commits[] = { "5: ", "commits ", 0 };
	word took[STEPS], longest[STEPS], at[STEPS + 1], over, times, waited, step, writes, ends;
	long calls = open_calls(), file;

	/* Over a file, and over nothing, where no order is asked for. */
	for (over = 2; over-- > 0;) {
		memset(took, 0, sizeof(took));
		memset(longest, 0, sizeof(longest));
		if (over)
			make_old(RENAMED);
		call(SYNC, 0, 0, 0, 0, 0, 0);
		waited = ordered();
		tell_calls(calls, over ? "4" : "5");
		for (times = 0; times < RENAMES; times++) {
			if (!over && times)
				MUST(remove(RENAMED));
			at[MAKES] = microseconds();
			file = MUST(open_file(RENAMING, READ_WRITE | MADE | EMPTIED));
			at[WRITES] = microseconds();
			write_changed(file, 0, NEW_SIZE);
			at[CLOSES] = microseconds();
			close_file(file);
			writes = counted(calls, written);
			ends = counted(calls, cached);
			at[TAKES] = microseconds();
			MUST(call(RENAMEAT, AT_CWD, (long)RENAMING, AT_CWD, (long)RENAMED, 0, 0));
			at[STEPS] = microseconds();
			/* The part of the last page is written here, and waits for no disk. */
			if (over)
				CHECK(counted(calls, written) == writes && counted(calls, cached) == ends + 1);
			for (step = 0; step < STEPS; step++) {
				word one = at[step + 1] - at[step];

				took[step] += one;
				longest[step] = one > longest[step] ? one : longest[step];
			}
		}
		tell_calls(calls, "-");
		CHECK(counted(calls, over ? over_commits : new_commits) * 10 <= RENAMES);
		call(SYNC, 0, 0, 0, 0, 0, 0);
		waited = ordered() - waited;
		CHECK(is_changed(RENAMED, NEW_SIZE));
		CHECK(waited <= RENAMES);
		MUST(remove(RENAMED));
		call(SYNC, 0, 0, 0, 0, 0, 0);
		say_number(over ? "init: a file of /data took the name of another, times: " :
				  "init: a file of /data took a name that no other had, times: ", RENAMES);
		for (step = 0; step < STEPS; step++) {
			say_number(steps[step], took[step]);
			say_number(" (longest ", longest[step]);
			say(")");
		}
		say_number(", files the journal waited for: ", waited);
		say("\n");
	}
	say_counted(calls, "4: ");
	say_counted(calls, "5: ");
	close_file(calls);
}

/* -------- a file with a hole that is written -------- */

/*
 * nfr4_a_write_to_blocks_that_a_file_with_holes_has_asks_the_ext4_for_none: the ext4 keeps room for what is
 * written first, and once.
 */
#define HOLED "/data/cp-holed"
#define PAST_HOLE 64UL
#define EACH_ONCE 16UL
static void run_holed(void)
{
	static const char *const asked[] = { "7: ", "ext4:", " kept ", 0 };
	long calls = open_calls(), file = MUST(open_file(HOLED, READ_WRITE | MADE | EMPTIED));
	word at;

	/* The pages before these are a hole. */
	write_all(file, PAST_HOLE * PAGE, (PAST_HOLE + EACH_ONCE) * PAGE);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	tell_calls(calls, "7");
	for (at = 0; at < EACH_ONCE; at++)
		write_changed(file, (PAST_HOLE + at) * PAGE, PAGE);
	tell_calls(calls, "-");
	CHECK(counted(calls, asked) == 0);
	tell_calls(calls, "7");
	for (at = 0; at < EACH_ONCE; at++)
		write_changed(file, at * PAGE, PAGE);
	tell_calls(calls, "-");
	CHECK(counted(calls, asked) == EACH_ONCE);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	CHECK(starts_zero(file, EACH_ONCE * PAGE, PAGE));
	CHECK(call(PREAD, file, (long)bytes, EACH_ONCE * PAGE, 0, 0, 0) == (long)(EACH_ONCE * PAGE));
	for (at = 0; at < EACH_ONCE * PAGE; at++)
		CHECK(bytes[at] == CHANGED);
	CHECK(call(PREAD, file, (long)bytes, EACH_ONCE * PAGE, PAST_HOLE * PAGE, 0, 0) == (long)(EACH_ONCE * PAGE));
	for (at = 0; at < EACH_ONCE * PAGE; at++)
		CHECK(bytes[at] == CHANGED);
	close_file(file);
	MUST(remove(HOLED));
	close_file(calls);
}

/* -------- what waits for the journal -------- */

/* How many commits the kernel counted since it was told of the sixth part first. */
static word commits(long calls)
{
	static const char *const after[] = { "6: ", "commits ", 0 };

	return counted(calls, after);
}

/*
 * Whether ext4's disk was asked for `kind`, a word between two spaces, since the seventh part began. What the
 * files of /data were asked for comes after it in the same line.
 */
static int asked_of_disk(long calls, const char *kind)
{
	long length = MUST(call(PREAD, calls, (long)bytes, sizeof(bytes) - 1, 0, 0, 0));
	const char *at = bytes;
	word i;

	bytes[length] = 0;
	while (*at && !(at[0] == '7' && at[1] == ':' && (at == bytes || at[-1] == '\n')))
		at++;
	while (*at && !(at[0] == 'd' && at[1] == 'i' && at[2] == 's' && at[3] == 'k' && at[4] == ':'))
		at++;
	for (; *at && *at != ','; at++) {
		for (i = 0; kind[i] && at[i] == kind[i]; i++)
			;
		if (!kind[i])
			return 1;
	}
	return 0;
}

/*
 * nfr4_what_ext4s_disk_never_had_is_not_cleared_there: the bytes of a file of /data are in a file of the host's.
 * ext4 lets go of the blocks it kept for them on its own disk, where mostly nothing was ever written, so the
 * host is asked whether there is anything, and what has nothing is not cleared.
 *
 * Some of the blocks may be ones that ext4 wrote before for something else. Those are to be cleared, which gives
 * their room back: on most hosts block by block, and on one that gives it back only in whole pieces of 64 KiB
 * (NTFS) once a clearing has such a piece in it. There a part of a piece gets zeros by a write, and a clearing of
 * less would be in vain. The kernel looks at each clearing itself, just before the host does it.
 *
 * Every second of the files goes, so ext4 lets go of what each had apart, and most of that is new.
 */
#define NEVER_THERE "/data/cp-never-00"
#define NEVER_FILES 32UL
#define NEVER_SIZE (16 * PAGE)
#define DISCARDS_TIME 15000000UL
static const char *never_there(word one)
{
	static char name[] = NEVER_THERE;

	name[sizeof(name) - 3] = (char)('0' + one / 10);
	name[sizeof(name) - 2] = (char)('0' + one % 10);
	return name;
}

static void run_never_there(const char *disk)
{
	static const word short_time[2] = { 0, 50000000 };
	static const char *const nothing[] = { "7: ", "disk:", ", nothing: ", 0 };
	static const char *const empty[] = { "7: ", "disk:", ", cleared:", " empty ", 0 };
	static const char *const vain[] = { "7: ", "disk:", ", cleared:", " vain ", 0 };
	long calls = open_calls(), file;
	word began, one;

	for (one = 0; one < NEVER_FILES; one++) {
		file = MUST(open_file(never_there(one), READ_WRITE | MADE | EMPTIED));
		write_all(file, 0, NEVER_SIZE);
		done_with(file);
	}
	call(SYNC, 0, 0, 0, 0, 0, 0);
	tell_calls(calls, "7");
	for (one = 0; one < NEVER_FILES; one += 2)
		MUST(remove(never_there(one)));
	call(SYNC, 0, 0, 0, 0, 0, 0);
	/*
	 * ext4 lets go of them some time after its journal has the removal, and tells nobody. What it began is
	 * over, with all that the host was asked for it, once the file system is gone.
	 */
	began = microseconds();
	while (!counted(calls, nothing) && microseconds() - began < DISCARDS_TIME)
		call(NANOSLEEP, (long)short_time, 0, 0, 0, 0, 0);
	unmount_both();
	tell_calls(calls, "-");
	mount_both(disk);
	if (asked_of_disk(calls, " clear "))
		say_counted(calls, "7: ");
	CHECK(counted(calls, nothing));
	CHECK(!asked_of_disk(calls, " clear ") || (!counted(calls, empty) && !counted(calls, vain)));
	for (one = 1; one < NEVER_FILES; one += 2)
		MUST(remove(never_there(one)));
	close_file(calls);
	say("init: what ext4's disk never had of a file of /data was not cleared there\n");
}

/*
 * nfr4_a_transaction_is_not_written_block_by_block: each write to ext4's disk waits for the host's. The blocks of
 * a transaction of the journal follow each other there, and the host has them in far fewer writes.
 */
#define TOGETHER "/data/cp-together"
#define TOGETHER_MADE 64UL
static void run_together(void)
{
	static const char *const of_blocks[] = { "7: ", " of ", 0 };
	static const char *const of_writes[] = { "7: ", "disk:", " write ", 0 };
	static char name[] = "/data/cp-together-00";
	word i, blocks, writes;
	long calls = open_calls(), file;

	call(SYNC, 0, 0, 0, 0, 0, 0);
	tell_calls(calls, "7");
	/* Each folder has a block of its own. */
	for (i = 0; i < TOGETHER_MADE; i++) {
		name[sizeof(name) - 3] = (char)('0' + i / 10);
		name[sizeof(name) - 2] = (char)('0' + i % 10);
		MUST(call(MKDIRAT, AT_CWD, (long)name, 0755, 0, 0, 0));
	}
	file = MUST(open_file(TOGETHER, READ_WRITE | MADE | EMPTIED));
	done_with(file);
	tell_calls(calls, "-");
	blocks = counted(calls, of_blocks);
	writes = counted(calls, of_writes);
	say_number("init: blocks the journal of /data wrote: ", blocks);
	say_number(", with writes: ", writes);
	say("\n");
	CHECK(blocks >= TOGETHER_MADE && writes && writes < blocks / 2);
	for (i = 0; i < TOGETHER_MADE; i++) {
		name[sizeof(name) - 3] = (char)('0' + i / 10);
		name[sizeof(name) - 2] = (char)('0' + i % 10);
		MUST(call(UNLINKAT, AT_CWD, (long)name, 0x200 /* AT_REMOVEDIR */, 0, 0, 0));
	}
	MUST(remove(TOGETHER));
	close_file(calls);
}

/*
 * nfr9_what_waits_for_the_journal_is_let_go_of_by_a_sync_and_as_the_file_system_goes: a host's file is as long
 * as it was until the ext4's disk has that its file was removed or cut, and holds nothing after. When nobody
 * asks for anything, the journal's own time comes: that is 5 seconds after the first change.
 */
enum { BY_A_SYNC, AS_IT_GOES, BY_ITSELF, WAYS };
#define JOURNALS_TIME 5000000UL
static void run_waiting(void)
{
	static const word short_time[2] = { 0, 50000000 };
	long calls = open_calls();
	word goes, gone, cut, before, began, took = 0;
	int full;

	for (goes = 0; goes < WAYS; goes++) {
		make_old(RENAMED);
		make_old(AGAIN);
		gone = number_of(RENAMED);
		cut = number_of(AGAIN);
		call(SYNC, 0, 0, 0, 0, 0, 0);
		CHECK(host_length(gone) == OLD_SIZE && host_length(cut) == OLD_SIZE);
		before = commits(calls);
		tell_calls(calls, "6");
		began = microseconds();
		MUST(remove(RENAMED));
		close_file(MUST(open_file(AGAIN, READ_WRITE | EMPTIED)));
		full = host_length(gone) == OLD_SIZE && host_length(cut) == OLD_SIZE;
		/* The journal may have had its time just then. */
		CHECK(full || commits(calls) > before);
		tell_calls(calls, "-");
		if (goes == AS_IT_GOES) {
			unmount_both();
			mount_both("/cp-disk");
		} else if (goes == BY_A_SYNC) {
			call(SYNC, 0, 0, 0, 0, 0, 0);
		} else {
			while ((host_length(gone) || host_length(cut)) && took < 3 * JOURNALS_TIME) {
				call(NANOSLEEP, (long)short_time, 0, 0, 0, 0, 0);
				took = microseconds() - began;
			}
		}
		CHECK(!host_length(gone) && !host_length(cut));
		MUST(remove(AGAIN));
	}
	close_file(calls);
	say("init: what files of /data let go of was the host's after a sync, and after they were unmounted\n");
	say_number("init: and when nobody asked for it, after microseconds: ", took);
	say("\n");
}

/* Whether `one` and `other` are the same number of bytes, but for what is written beside the files. */
static int is_near(word one, word other)
{
	return one < other + SLACK && other < one + SLACK;
}

/*
 * nfr9_what_a_file_let_go_of_is_free_at_once: who asks how much is free is told so though the host does not have
 * it back yet, and it counts once when the host has, however it got it.
 */
static void run_coming(void)
{
	long calls = open_calls(), file;
	word had, length, host, before, now, cuts;

	call(SYNC, 0, 0, 0, 0, 0, 0);
	had = free_pages() * PAGE;
	length = had / 2 & ~(PAGE - 1);
	CHECK(length > 2 * SLACK && length < FILL_MOST);
	for (cuts = 0; cuts < 4; cuts++) {
		file = MUST(open_file(AGAIN, READ_WRITE | MADE | EMPTIED));
		write_all(file, 0, length);
		call(SYNC, 0, 0, 0, 0, 0, 0);
		CHECK(is_near(free_pages() * PAGE + length, had));
		host = free_at("/host") * PAGE;
		before = commits(calls);
		tell_calls(calls, "6");
		/* The last one is cut in part, and removed right after. */
		if (cuts)
			MUST(call(FTRUNCATE, file, cuts == 3 ? length / 2 & ~(PAGE - 1) : 0, 0, 0, 0, 0));
		close_file(file);
		if (cuts % 3 == 0)
			MUST(remove(AGAIN));
		CHECK(is_near(free_pages() * PAGE, had));
		now = free_at("/host") * PAGE;
		CHECK(is_near(now, host) || commits(calls) > before);
		tell_calls(calls, "-");
		if (cuts == 2) {
			/* The host's file is cut now, as it grows again. */
			file = MUST(open_file(AGAIN, READ_WRITE));
			write_all(file, 0, PAGE);
			CHECK(is_near(free_pages() * PAGE, had));
			close_file(file);
		}
		call(SYNC, 0, 0, 0, 0, 0, 0);
		CHECK(is_near(free_pages() * PAGE, had));
		CHECK(is_near(free_at("/host") * PAGE, host + length));
		if (cuts % 3)
			MUST(remove(AGAIN));
	}
	close_file(calls);
	say("init: what files of /data let go of was free at once, and the host's a while later\n");
}

/*
 * nfr9_all_who_wait_for_room_wait_for_one_commit: a file has all there is, and is removed. Many processes write
 * at once then. The first that finds no room has the journal write out, for all of them.
 */
#define WRITERS 8
static void run_writers(void)
{
	static char paths[WRITERS][32];
	long calls = open_calls(), files[WRITERS], writers[WRITERS], file;
	word i, length, before;
	int status;

	for (i = 0; i < WRITERS; i++) {
		memcpy(paths[i], "/data/cp-writer-0", 18);
		paths[i][16] = (char)('0' + i);
		files[i] = MUST(open_file(paths[i], READ_WRITE | MADE | EMPTIED));
	}
	file = MUST(open_file(AGAIN, READ_WRITE | MADE | EMPTIED));
	length = write_most(file, FILL_MOST);
	CHECK(length > 4 * SLACK && length < FILL_MOST);
	done_with(file);
	call(SYNC, 0, 0, 0, 0, 0, 0);
	before = commits(calls);
	tell_calls(calls, "6");
	MUST(remove(AGAIN));
	for (i = 0; i < WRITERS; i++) {
		writers[i] = MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0));
		if (!writers[i]) {
			write_all(files[i], 0, length / 2 / WRITERS & ~(PAGE - 1));
			leave(ANSWER);
		}
	}
	for (i = 0; i < WRITERS; i++) {
		status = 0;
		CHECK(call(WAIT, writers[i], (long)&status, 0, 0, 0, 0) == writers[i] && status == ANSWER << 8);
	}
	tell_calls(calls, "-");
	before = commits(calls) - before;
	say_number("init: processes that found a full volume had the room of a removed file, as many as ", WRITERS);
	say_number(", with commits: ", before);
	say("\n");
	/* One, and what the journal has by itself every few seconds. */
	CHECK(before && before < WRITERS / 2);
	for (i = 0; i < WRITERS; i++) {
		CHECK(all_changed(files[i], 0));
		close_file(files[i]);
		MUST(remove(paths[i]));
	}
	call(SYNC, 0, 0, 0, 0, 0, 0);
	close_file(calls);
}

/* `length` bytes of `file` in memory, the first of which was read there. */
static char *map_file(long file, word length)
{
	char *pages = (char *)MUST(call(MMAP, 0, (long)length, 3, 1, file, 0));

	(void)*(volatile char *)pages;
	return pages;
}

/* -------- a page that finds no room on the host's volume -------- */


/*
 * nfr9_a_page_that_found_no_room_is_written_when_there_is: what a program wrote in memory while the host's
 * volume had room is to be written when it has none. A sync says so, and nothing is lost: it is written
 * once there is room again, also when the program had the file in memory no more by then.
 */
static void run_no_room(void)
{
	long calls = open_calls(), file;
	word unmapped;
	char *pages;

	for (unmapped = 0; unmapped < 2; unmapped++) {
		make_old(AGAIN);
		file = MUST(open_file(AGAIN, READ_WRITE));
		pages = map_file(file, OLD_SIZE);
		memset(pages, CHANGED, OLD_SIZE);
		tell_calls(calls, "n");
		if (unmapped)
			MUST(call(MUNMAP, (long)pages, OLD_SIZE, 0, 0, 0, 0));
		CHECK(call(FSYNC, file, 0, 0, 0, 0, 0) == -ENOSPC);
		CHECK(all_changed(file, 0));
		tell_calls(calls, "-");
		MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
		if (!unmapped)
			MUST(call(MUNMAP, (long)pages, OLD_SIZE, 0, 0, 0, 0));
		close_file(file);
		CHECK(is_changed(AGAIN, OLD_SIZE));
		MUST(remove(AGAIN));
	}
	/* What cannot be written is no reason to keep a file as long as it is. */
	make_old(AGAIN);
	file = MUST(open_file(AGAIN, READ_WRITE));
	pages = map_file(file, OLD_SIZE);
	memset(pages + PAGE, CHANGED, PAGE);
	tell_calls(calls, "n");
	MUST(call(FTRUNCATE, file, PAGE, 0, 0, 0, 0));
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	tell_calls(calls, "-");
	MUST(call(MUNMAP, (long)pages, OLD_SIZE, 0, 0, 0, 0));
	CHECK(call(LSEEK, file, 0, 2, 0, 0, 0) == (long)PAGE);
	close_file(file);
	MUST(remove(AGAIN));
	close_file(calls);
	say("init: what found no room on the host's volume was written once there was some\n");
}

/* -------- parts of pages -------- */

#define PARTS "/data/cp-parts"
#define PARTS_TOO "/data/cp-parts-too"
#define LINE 80
#define LINES 10000
#define MOST_PARTS 16
#define ENABLE_VERITY 0x40806685	/* FS_IOC_ENABLE_VERITY */

/* `length` bytes of lines at `at`: each byte says where it is. */
static void write_lines(long file, word at, word length)
{
	word i;

	for (i = 0; i < length; i++)
		bytes[i] = before(PART, at + i);
	write_at(file, at, length);
}

/*
 * The file `path` with `length` bytes of lines, on the disk, and open. The first who closes a file that was cut
 * to nothing has what waits of it written, whoever that is, so it is closed once before anything waits.
 */
static long make_lines(const char *path, word length)
{
	long file = MUST(open_file(path, READ_WRITE | MADE | EMPTIED));

	write_lines(file, 0, length);
	done_with(file);
	return MUST(open_file(path, READ_WRITE));
}

/* Whether the bytes `from` to `to` of the file are lines, or changed ones, or zeros. */
enum { LINES_THERE, CHANGED_THERE, ZEROS_THERE };
static int is_there(long file, word from, word to, int what)
{
	while (from < to) {
		word one = to - from < sizeof(bytes) ? to - from : sizeof(bytes), i;

		if (call(PREAD, file, (long)bytes, (long)one, (long)from, 0, 0) != (long)one)
			return 0;
		for (i = 0; i < one; i++)
			if (bytes[i] != (what == LINES_THERE ? before(PART, from + i) :
					 what == CHANGED_THERE ? CHANGED : 0))
				return 0;
		from += one;
	}
	return 1;
}

static int is_long(long file, word length)
{
	return call(LSEEK, file, 0, 2, 0, 0, 0) == (long)length;
}

static word cached(long file)
{
	word range[2] = { 0, 0 }, pages[5];

	MUST(call(CACHESTAT, file, (long)range, (long)pages, 0, 0, 0));
	return pages[0];
}

/* How many times the host was asked for `kind` of the files of /data, in the part that is counted first. */
static word asked(long calls, const char *kind)
{
	const char *const after[] = { "0: ", "files:", kind, 0 };

	return counted(calls, after);
}

/*
 * nfr9_a_line_at_a_time_costs_the_host_a_write_for_each_page: a program that adds a line at a time to a file, as
 * those do that write a log. The host is asked to read nothing, and to write each page once, and ext4 to keep room
 * once for each.
 */
static void run_lines(long calls)
{
	static const char *const writing[] = { "0: ", "files:", " write ", "KiB ", 0 };
	static const char *const keeping[] = { "0: ", "ext4:", " kept ", 0 };
	word reads, writes, times, took, host, memory, pages = (LINE * LINES + PAGE - 1) / PAGE, room;
	long file;

	/* The same into memory alone: the calls, and what a write takes from its program. */
	file = MUST(call(MEMFD, (long)"lines", 0, 0, 0, 0, 0));
	memory = microseconds();
	for (times = 0; times < LINES; times++)
		write_lines(file, times * LINE, LINE);
	memory = microseconds() - memory;
	MUST(call(CLOSE, file, 0, 0, 0, 0, 0));

	call(SYNC, 0, 0, 0, 0, 0, 0);
	CHECK_WAITS(0, 0);
	file = MUST(open_file(PARTS, READ_WRITE | MADE | EMPTIED));
	tell_calls(calls, "0");
	reads = asked(calls, " read ");
	writes = asked(calls, " write ");
	host = counted(calls, writing);
	room = counted(calls, keeping);
	took = microseconds();
	for (times = 0; times < LINES; times++)
		write_lines(file, times * LINE, LINE);
	took = microseconds() - took;
	host = counted(calls, writing) - host;
	room = counted(calls, keeping) - room;
	CHECK_WAITS(0, 1);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	reads = asked(calls, " read ") - reads;
	writes = asked(calls, " write ") - writes;
	tell_calls(calls, "-");
	say_number("init: a line was added to a file of /data, times: ", LINES);
	say_number(", microseconds: ", took);
	say_number(", of which the host wrote for ", host);
	say_number(", and into memory alone: ", memory);
	say_number(", pages: ", pages);
	say_number(", reads of the host's file: ", reads);
	say_number(", writes: ", writes);
	say_number(", times ext4 kept room: ", room);
	say("\n");
	CHECK(reads == 0 && writes <= pages + 1);
	CHECK(room && room <= pages + 1);
	CHECK_WAITS(0, 0);
	CHECK(cached(file) == 0);
	CHECK(is_long(file, LINE * LINES) && is_there(file, 0, LINE * LINES, LINES_THERE));
	close_file(file);
}

/* Whether page 1 of the file is lines with 100 changed bytes from 904 on. */
static int part_there(long file)
{
	return is_there(file, 0, PAGE + 904, LINES_THERE) &&
	       is_there(file, PAGE + 904, PAGE + 1004, CHANGED_THERE) &&
	       is_there(file, PAGE + 1004, 3 * PAGE, LINES_THERE);
}

/* fr51_whoever_reads_a_file_sees_what_waits_in_memory */
static void run_readers(void)
{
	long file = make_lines(PARTS, 3 * PAGE), other, child;
	char *pages, *own;
	int status = 0;
	word at;

	write_changed(file, PAGE + 904, 100);
	CHECK_WAITS(1, 1);
	CHECK(part_there(file));
	child = MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0));
	if (!child)
		leave(part_there(MUST(open_file(PARTS, 0))) ? ANSWER : 1);
	CHECK(call(WAIT, child, (long)&status, 0, 0, 0, 0) == child && status == ANSWER << 8);
	other = MUST(open_file(PARTS_TOO, READ_WRITE | MADE | EMPTIED));
	CHECK(call(LSEEK, file, 0, 0, 0, 0, 0) == 0);
	for (at = 0; at < 3 * PAGE;)
		at += (word)MUST(call(SENDFILE, other, file, 0, (long)(3 * PAGE - at), 0, 0));
	CHECK(is_long(other, 3 * PAGE) && part_there(other));
	close_file(other);
	MUST(remove(PARTS_TOO));
	CHECK_WAITS(1, 1);

	/* In memory, of its own and shared. Then it is a page as any other that a program maps. */
	own = (char *)MUST(call(MMAP, 0, 3 * PAGE, 3, 2, file, 0));
	CHECK(own[PAGE + 903] == before(PART, PAGE + 903) && own[PAGE + 904] == CHANGED);
	pages = map_file(file, 3 * PAGE);
	CHECK(pages[PAGE + 1003] == CHANGED && pages[PAGE + 1004] == before(PART, PAGE + 1004));
	write_changed(file, PAGE + 2000, 10);
	CHECK(pages[PAGE + 2000] == CHANGED);
	memset(pages + PAGE + 3000, CHANGED, 10);
	CHECK(is_there(file, PAGE + 2000, PAGE + 2010, CHANGED_THERE));
	CHECK(is_there(file, PAGE + 3000, PAGE + 3010, CHANGED_THERE));
	MUST(call(MUNMAP, (long)own, 3 * PAGE, 0, 0, 0, 0));
	MUST(call(MUNMAP, (long)pages, 3 * PAGE, 0, 0, 0, 0));
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	CHECK_WAITS(0, 0);
	CHECK(cached(file) == 0);
	CHECK(is_there(file, PAGE + 904, PAGE + 1004, CHANGED_THERE));
	CHECK(is_there(file, PAGE + 2000, PAGE + 2010, CHANGED_THERE));
	CHECK(is_there(file, PAGE + 3000, PAGE + 3010, CHANGED_THERE));
	CHECK(is_there(file, PAGE + 3010, 3 * PAGE, LINES_THERE));
	close_file(file);
}

/* nfr9_few_pages_wait_in_memory: no more than 16 of a file, and of all no more than there may be. */
static void run_bounds(long calls)
{
	static const char *const paths[] = {
		"/data/cp-parts-0", "/data/cp-parts-1", "/data/cp-parts-2", "/data/cp-parts-3", "/data/cp-parts-4",
	};
	long file = make_lines(PARTS, 40 * PAGE), files[5];
	word page, of;

	for (page = 0; page < 40; page++) {
		write_changed(file, page * PAGE + 100, 10);
		CHECK_WAITS(0, MOST_PARTS);
	}
	CHECK_WAITS(1, MOST_PARTS);
	for (of = 0; of < 2; of++) {
		for (page = 0; page < 40; page++) {
			CHECK(is_there(file, page * PAGE, page * PAGE + 100, LINES_THERE));
			CHECK(is_there(file, page * PAGE + 100, page * PAGE + 110, CHANGED_THERE));
			CHECK(is_there(file, page * PAGE + 110, page * PAGE + PAGE, LINES_THERE));
		}
		MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
		CHECK_WAITS(0, 0);
		CHECK(cached(file) == 0);
	}
	close_file(file);
	/* The kernel lets no more than 40 wait for this. */
	tell_calls(calls, "m");
	for (of = 0; of < 5; of++) {
		files[of] = make_lines(paths[of], 12 * PAGE);
		for (page = 0; page < 12; page++) {
			write_changed(files[of], page * PAGE + 100, 10);
			CHECK_WAITS(0, 40);
		}
	}
	CHECK_WAITS(40, 40);
	call(SYNC, 0, 0, 0, 0, 0, 0);
	CHECK_WAITS(0, 0);
	for (of = 0; of < 5; of++) {
		CHECK(cached(files[of]) == 0);
		for (page = 0; page < 12; page++)
			CHECK(is_there(files[of], page * PAGE + 100, page * PAGE + 110, CHANGED_THERE) &&
			      is_there(files[of], page * PAGE + 110, page * PAGE + PAGE, LINES_THERE));
		close_file(files[of]);
		MUST(remove(paths[of]));
	}
	tell_calls(calls, "-");
}

/* What else happens to a page while it waits. */
static void run_over_parts(long calls)
{
	half verity[32] = { 1, 1, PAGE };
	long file = make_lines(PARTS, 3 * PAGE), past;

	/* The whole page is written, or it is written past the cache, in part and as a whole. */
	write_changed(file, PAGE + 904, 10);
	write_lines(file, PAGE, PAGE);
	CHECK_WAITS(0, 0);
	CHECK(is_there(file, 0, 3 * PAGE, LINES_THERE));
	past = MUST(open_file(PARTS, READ_WRITE | PAST_CACHE));
	write_changed(file, PAGE + 904, 10);
	write_changed(past, PAGE + 914, 10);
	CHECK_WAITS(0, 0);
	CHECK(is_there(file, PAGE + 904, PAGE + 924, CHANGED_THERE));
	write_changed(file, 2 * PAGE + 904, 10);
	write_lines(past, PAGE, 2 * PAGE);
	CHECK_WAITS(0, 0);
	CHECK(cached(file) == 0 && is_there(file, 0, 3 * PAGE, LINES_THERE));
	close_file(past);

	/* The first close after the file was cut to nothing writes it, also when another program's is that. */
	close_file(file);
	file = MUST(open_file(PARTS, READ_WRITE | EMPTIED));
	write_lines(file, 0, 100);
	CHECK_WAITS(1, 1);
	close_file(MUST(open_file(PARTS, 0)));
	CHECK_WAITS(0, 0);
	write_lines(file, 100, 100);
	close_file(MUST(open_file(PARTS, 0)));
	CHECK_WAITS(1, 1);
	CHECK(is_long(file, 200) && is_there(file, 0, 200, LINES_THERE));
	close_file(file);
	file = make_lines(PARTS, 3 * PAGE);

	/* A hole is made there, and zeros in a part of it. */
	write_changed(file, PAGE + 904, 10);
	write_changed(file, 100, 20);
	MUST(call(FALLOCATE, file, PUNCH_HOLE, PAGE, PAGE, 0, 0));
	MUST(call(FALLOCATE, file, ZERO_RANGE, 110, 10, 0, 0));
	CHECK(is_there(file, 100, 110, CHANGED_THERE) && is_there(file, 110, 120, ZEROS_THERE));
	CHECK(is_there(file, 120, PAGE, LINES_THERE) && is_there(file, PAGE, 2 * PAGE, ZEROS_THERE));

	/* The file is cut in it, and is longer again. */
	write_changed(file, 2 * PAGE + 50, 100);
	MUST(call(FTRUNCATE, file, 2 * PAGE + 100, 0, 0, 0, 0));
	MUST(call(FTRUNCATE, file, 3 * PAGE, 0, 0, 0, 0));
	CHECK(is_there(file, 2 * PAGE + 50, 2 * PAGE + 100, CHANGED_THERE));
	CHECK(is_there(file, 2 * PAGE + 100, 3 * PAGE, ZEROS_THERE));
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	CHECK(is_there(file, 2 * PAGE + 100, 3 * PAGE, ZEROS_THERE));
	close_file(file);

	/* The host's volume is full: a cut lets go of what cannot be written, and needs no room. */
	file = make_lines(PARTS, 2 * PAGE);
	write_lines(file, 2 * PAGE, 100);
	tell_calls(calls, "n");
	CHECK(call(FSYNC, file, 0, 0, 0, 0, 0) == -ENOSPC);
	CHECK(is_long(file, 2 * PAGE + 100) && is_there(file, 0, 2 * PAGE + 100, LINES_THERE));
	MUST(call(FTRUNCATE, file, 2 * PAGE, 0, 0, 0, 0));
	CHECK_WAITS(0, 0);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	tell_calls(calls, "-");
	CHECK(is_long(file, 2 * PAGE) && is_there(file, 0, 2 * PAGE, LINES_THERE));
	close_file(file);

	/* fs-verity reads the whole file, just after it was added to. */
	file = make_lines(PARTS_TOO, PAGE);
	write_lines(file, PAGE, 100);
	close_file(file);
	file = MUST(open_file(PARTS_TOO, 0));
	MUST(call(IOCTL, file, ENABLE_VERITY, (long)verity, 0, 0, 0));
	CHECK_WAITS(0, 0);
	CHECK(is_long(file, PAGE + 100) && is_there(file, 0, PAGE + 100, LINES_THERE));
	close_file(file);
	MUST(remove(PARTS_TOO));
}

static void run_parts(void)
{
	long calls = open_calls();

	run_lines(calls);
	run_readers();
	run_bounds(calls);
	run_over_parts(calls);
	MUST(remove(PARTS));
	close_file(calls);
	say("init: parts of pages of /data were read, bounded and written as they should be\n");
}

/*
 * fr51_a_checkpoint_keeps_what_waited_as_it_began: one page waits as the checkpoint begins and one is written
 * while it lasts. After it went back the second is what it was, and the first is old or new, but not both.
 */
static void run_parts_kept(void)
{
	word commits;
	long file;

	for (commits = 0; commits < 2; commits++) {
		close_file(make_lines(PARTS, 3 * PAGE));
		lay_checkpoint();
		file = MUST(open_file(PARTS, READ_WRITE));
		write_changed(file, PAGE + 904, 10);
		CHECK_WAITS(1, 1);
		tell_bow("1");
		write_changed(file, 2 * PAGE + 904, 10);
		call(SYNC, 0, 0, 0, 0, 0, 0);
		CHECK_WAITS(0, 0);
		CHECK(is_there(file, PAGE + 904, PAGE + 914, CHANGED_THERE));
		CHECK(is_there(file, 2 * PAGE + 904, 2 * PAGE + 914, CHANGED_THERE));
		close_file(file);
		if (commits) {
			tell_bow("2");
			MUST(commit());
		}
		lift_bow();
		if (!commits)
			give_back();
		mount_both("/cp-disk");
		file = MUST(open_file(PARTS, READ_WRITE));
		CHECK(is_long(file, 3 * PAGE) && is_there(file, 0, PAGE + 904, LINES_THERE));
		CHECK(is_there(file, PAGE + 904, PAGE + 914, CHANGED_THERE) ||
		      (!commits && is_there(file, PAGE + 904, PAGE + 914, LINES_THERE)));
		CHECK(is_there(file, PAGE + 914, 2 * PAGE + 904, LINES_THERE));
		CHECK(is_there(file, 2 * PAGE + 904, 2 * PAGE + 914, commits ? CHANGED_THERE : LINES_THERE));
		CHECK(is_there(file, 2 * PAGE + 914, 3 * PAGE, LINES_THERE));
		close_file(file);
	}
	MUST(remove(PARTS));
}

/* -------- files whose key goes -------- */

/* A folder with a key of its own, and a file in it. */
#define LOCKED "/data/cp-locked"
#define LOCKED_FILE "/data/cp-locked/file"
#define ADD_KEY 0xc0506617	/* FS_IOC_ADD_ENCRYPTION_KEY */
#define REMOVE_KEY 0xc0406618	/* FS_IOC_REMOVE_ENCRYPTION_KEY */
#define SET_POLICY 0x800c6613	/* FS_IOC_SET_ENCRYPTION_POLICY */
#define ONLY_FOLDERS 0x200	/* AT_REMOVEDIR */
#define FILES_BUSY 1		/* FSCRYPT_KEY_REMOVAL_STATUS_FLAG_FILES_BUSY */

/* How the kernel names a key: by what it makes of its bytes, 16 of the 32 here. */
struct key_name {
	half kind, unused;
	char identifier[32];
};

/* The folder, open, after its key was added. */
static long unlock(struct key_name *name)
{
	static const char raw[65] = "the key of a folder that is locked while a file of it is mapped.";
	struct { struct key_name name; half length, more[9]; char raw[64]; } key;
	long folder = MUST(open_file(LOCKED, 0));

	memset(&key, 0, sizeof(key));
	key.name.kind = 2;
	key.length = 64;
	memcpy(key.raw, raw, 64);
	MUST(call(IOCTL, folder, ADD_KEY, (long)&key, 0, 0, 0));
	memcpy(name, &key.name, sizeof(*name));
	return folder;
}

/* Makes the folder and its key, and leaves the folder open. */
static long make_locked(struct key_name *name)
{
	struct { unsigned char of[8]; char identifier[16]; } policy = { { 2, 1, 4 }, { 0 } };
	long folder;

	MUST(call(MKDIRAT, AT_CWD, (long)LOCKED, 0700, 0, 0, 0));
	folder = unlock(name);
	memcpy(policy.identifier, name->identifier, sizeof(policy.identifier));
	MUST(call(IOCTL, folder, SET_POLICY, (long)&policy, 0, 0, 0));
	return folder;
}

/* Removes the key, asked for on the folder /data as Android does. What the kernel says is in `status`. */
static long lock(const struct key_name *name, half *status)
{
	struct { struct key_name name; half status, unused[5]; } gone;
	long data = MUST(open_file("/data", 0)), answer;

	memset(&gone, 0, sizeof(gone));
	memcpy(&gone.name, name, sizeof(*name));
	answer = call(IOCTL, data, REMOVE_KEY, (long)&gone, 0, 0, 0);
	close_file(data);
	*status = gone.status;
	return answer;
}

#define OTHER_FILE LOCKED "/other"
#define INNER LOCKED "/inner"
#define INNER_FILE INNER "/file"

/*
 * What the folder of the key has while it is locked: names that are not the files' own, and no file that can
 * be opened by one.
 */
static void check_encoded(void)
{
	long folder = MUST(open_file(LOCKED, 0)), got, at;
	word names = 0;

	while ((got = MUST(call(GETDENTS, folder, (long)bytes, 4 * PAGE, 0, 0, 0))) > 0)
		for (at = 0; at < got; at += *(unsigned short *)(bytes + at + 16)) {
			const char *name = bytes + at + 19;
			char path[300] = LOCKED "/";
			word length = 0;

			if (name[0] == '.')
				continue;
			for (; name[length]; length++)
				path[sizeof(LOCKED) + length] = name[length];
			/* Sixteen bytes of cipher at least, in letters. */
			CHECK(length > 20);
			if (bytes[at + 18] == 8)	/* a regular file */
				CHECK(open_file(path, 0) == -ENOKEY);
			names++;
		}
	CHECK(names == 3);
	close_file(folder);
	CHECK(open_file(LOCKED_FILE, 0) == -ENOENT);
}

/*
 * fr51_files_are_locked_as_their_key_goes: files that were read and that nobody has open any more are locked
 * when the call that removes the key returns, and it says that none is in use. One that somebody has open
 * stays readable to them, and the call says so. Once it is closed, the next call ends it.
 */
static void run_locked(void)
{
	struct key_name name;
	long folder = make_locked(&name), file;
	half status;
	char *pages;

	/* Nothing of an earlier check waits. */
	call(SYNC, 0, 0, 0, 0, 0, 0);
	make_old(LOCKED_FILE);
	make_old(OTHER_FILE);
	MUST(call(MKDIRAT, AT_CWD, (long)INNER, 0700, 0, 0, 0));
	make_old(INNER_FILE);
	/* A part of a page of it waits in memory. */
	file = MUST(open_file(OTHER_FILE, READ_WRITE));
	write_changed(file, PAGE + 904, 10);
	CHECK_WAITS(1, 1);
	close_file(file);
	close_file(folder);
	file = MUST(open_file(LOCKED_FILE, READ_WRITE));
	pages = map_file(file, OLD_SIZE);
	memset(pages, CHANGED, OLD_SIZE);
	CHECK(all_changed(file, 0));

	CHECK(lock(&name, &status) == 0 && status == FILES_BUSY);
	CHECK(all_changed(file, 0) && pages[PAGE] == CHANGED);
	CHECK(open_file(OTHER_FILE, 0) == -ENOKEY);
	CHECK_WAITS(0, 0);
	MUST(call(MUNMAP, (long)pages, OLD_SIZE, 0, 0, 0, 0));
	close_file(file);
	CHECK(lock(&name, &status) == 0 && status == 0);
	check_encoded();
	CHECK(lock(&name, &status) == -ENOKEY);

	close_file(unlock(&name));
	CHECK(is_changed(LOCKED_FILE, OLD_SIZE));
	file = MUST(open_file(OTHER_FILE, 0));
	CHECK(is_there(file, PAGE + 904, PAGE + 914, CHANGED_THERE));
	close_file(file);
	close_file(MUST(open_file(INNER_FILE, 0)));
	/* The host's file is to be cut, and is not yet: that is no use of it. */
	close_file(MUST(open_file(INNER_FILE, READ_WRITE | EMPTIED)));
	/* As a user's storage is locked: everything was used, and nothing is any more. */
	CHECK(lock(&name, &status) == 0 && status == 0);
	check_encoded();

	close_file(unlock(&name));
	MUST(remove(LOCKED_FILE));
	MUST(remove(OTHER_FILE));
	MUST(remove(INNER_FILE));
	MUST(call(UNLINKAT, AT_CWD, (long)INNER, ONLY_FOLDERS, 0, 0, 0));
	MUST(call(UNLINKAT, AT_CWD, (long)LOCKED, ONLY_FOLDERS, 0, 0, 0));
	CHECK(lock(&name, &status) == 0 && status == 0);
	say("init: files of /data were locked as their key was removed\n");
}

/* -------- what the cipher costs -------- */

#define CIPHER_PAGES 1024UL

/* Says what `pages` pages cost, and how much of that was the cipher's and the host's. */
static void say_cost(const char *what, word microseconds_all, word host, word cipher)
{
	word each = microseconds_all * 1000 / CIPHER_PAGES;

	say(what);
	say_number("", each);
	say_number(" ns a page, the host's read ", host * 1000 / CIPHER_PAGES);
	say_number(" ns, the cipher ", cipher);
	say_number(" ns, which is of a hundred parts ", each ? cipher * 100 / each : 0);
	say("\n");
}

/* What a program that touches its memory has the kernel ask of the host, as calls_test.c names it. */
enum { FAULTS, READS, READ_TIME, COPIES, COPY_TIME, SHOWS, SHOWN_KIB, SHOW_TIME, HIDES, BRINGS, BRING_TIME, RESTS,
       SETTLES, DROPS, WANTED, FETCHED, ELSEWHERE, ABSENT, AROUND, LEAVES, LEAVE_TIME, HANDLED, HANDLE_TIME, TOUCHES };

static void touch_counts(long calls, word *to)
{
	static const char *const after[TOUCHES][5] = {
		[READS] = { "0: ", "files:", " read ", 0 },
		[READ_TIME] = { "0: ", "files:", " read ", "KiB ", 0 },
		[COPIES] = { "0: ", "memory:", " copied ", 0 },
		[COPY_TIME] = { "0: ", "memory:", " copied ", "KiB ", 0 },
		[SHOWS] = { "0: ", "memory:", " shown ", 0 },
		[SHOWN_KIB] = { "0: ", "memory:", " shown ", " of ", 0 },
		[SHOW_TIME] = { "0: ", "memory:", " shown ", "KiB ", 0 },
		[HIDES] = { "0: ", "memory:", " hidden ", 0 },
		[BRINGS] = { "0: ", "memory:", " brought ", 0 },
		[BRING_TIME] = { "0: ", "memory:", " brought ", "KiB ", 0 },
		[RESTS] = { "0: ", "memory:", " rested ", 0 },
		[SETTLES] = { "0: ", "memory:", " settled ", 0 },
		[DROPS] = { "0: ", "memory:", " dropped ", 0 },
		[WANTED] = { "0: ", "faults:", " wanted ", 0 },
		[FETCHED] = { "0: ", "faults:", " fetched ", 0 },
		[ELSEWHERE] = { "0: ", "faults:", " elsewhere ", 0 },
		[ABSENT] = { "0: ", "faults:", " absent ", 0 },
		[AROUND] = { "0: ", "faults:", " around ", 0 },
		[LEAVES] = { "0: ", "program:", " left ", 0 },
		[LEAVE_TIME] = { "0: ", "program:", " left ", " ", 0 },
		[HANDLED] = { "0: ", "program:", " handled ", 0 },
		[HANDLE_TIME] = { "0: ", "program:", " handled ", " ", 0 },
	};
	word what;

	for (what = READS; what < TOUCHES; what++)
		to[what] = counted(calls, after[what]);
}

/* How many faults this program has had. */
static word faults(void)
{
	word used[18];

	MUST(call(GETRUSAGE, 0, (long)used, 0, 0, 0, 0));
	return used[8] + used[9];
}

/*
 * nfr4_a_mapped_file_is_there_with_a_fault_for_many_pages: `pages` pages in memory, of `file` or of nothing, each
 * touched once in order, as a program reads the files it maps when it starts. Says what each asks of the
 * kernel and of the host, which is to show the program each page once, and with `together` many at once. With
 * BY_ANOTHER another program has the pages in its own memory: those around a page that is touched are brought from
 * there with it. That is once for a page, whoever maps it after that. With WRITTEN the program reads a word
 * of each page and writes it, as the linker does with what a library has relocations in: it gets a page of its own
 * for each, and the file's page is copied where it is. The kernel has none of them in its memory for that.
 */
#define BY_ANOTHER 2
#define WRITTEN 3
#define IMAGE_WRITTEN 4
static void touch(long calls, const char *what, long file, word pages, int together)
{
	static const char *const said[TOUCHES] = {
		", faults: ", ", reads of the host's file: ", ", microseconds of them: ",
		", pages copied into the program's memory: ", ", microseconds of them: ",
		", times pages were shown to it: ", ", KiB of them: ", ", microseconds of them: ",
		", times pages were hidden: ", ", brought: ", ", microseconds of them: ", ", rested: ",
		", settled: ", ", let go of in the host's cache: ", ", faults that read: ", ", that fetched a page: ",
		", looks around that found a page elsewhere: ", ", that did not find the page: ",
		", that mapped it: ", ", times the program ran to a fault: ", ", microseconds of them: ",
		", faults handled: ", ", microseconds of them: ",
	};
	word before[TOUCHES], after[TOUCHES], took, at, sum = 0;
	/* MAP_PRIVATE as for a library, or memory of the program's own. */
	char *memory = (char *)MUST(call(MMAP, 0, (long)(pages * PAGE), file < 0 || together >= WRITTEN ? 3 : 1,
					 file < 0 ? 0x22 : 2, file, 0));

	tell_calls(calls, "0");
	touch_counts(calls, before);
	before[FAULTS] = faults();
	took = microseconds();
	for (at = 0; at < pages * PAGE; at += PAGE) {
		if (file < 0)
			*(volatile char *)(memory + at) = 1;
		else
			sum += *(volatile unsigned char *)(memory + at);
		if (together >= WRITTEN)
			*(volatile char *)(memory + at) = CHANGED;
	}
	took = microseconds() - took;
	after[FAULTS] = faults();
	tell_calls(calls, "-");
	touch_counts(calls, after);
	MUST(call(MUNMAP, (long)memory, (long)(pages * PAGE), 0, 0, 0, 0));
	say("init: touched in memory in order, ");
	say(what);
	say_number(", pages: ", pages);
	say_number(", nanoseconds a page: ", took * 1000 / pages);
	for (at = 0; at < TOUCHES; at++)
		say_number(said[at], after[at] - before[at]);
	say("\n");
	if (file < 0)
		return;
	CHECK(sum);
	if (together == BY_ANOTHER) {
		CHECK(after[FAULTS] - before[FAULTS] <= pages / 8 + 4);
		return;
	}
	if (together >= WRITTEN) {
		CHECK(after[BRINGS] == before[BRINGS]);
		CHECK(after[COPIES] - before[COPIES] >= pages);
		/* A page of the image is in the host's cache, and the kernel has it only as it copies. */
		if (together == IMAGE_WRITTEN)
			CHECK(after[DROPS] - before[DROPS] >= pages);
		return;
	}
	/* One for the first page of 32 and one for each 16, which may lie across the 16 that are read together. */
	CHECK(after[FAULTS] - before[FAULTS] <= pages / 8 + 4);
	CHECK(after[BRINGS] == before[BRINGS]);
	/* The program's own few pages may be among them. */
	CHECK(after[SHOWN_KIB] - before[SHOWN_KIB] <= pages * 4 + 64);
	if (together)
		CHECK(after[SHOWS] - before[SHOWS] <= pages / 4);
}

#define PLAIN_FILE "/data/cp-plain"
#define IMAGE_FILE "/image/numbers.txt"
#define IMAGE_PAGES 80UL

/* What a system call is from when the program runs until the kernel has it: no page changes meanwhile. */
static void say_asked(long calls)
{
	static const char *const times[] = { "0: ", "program:", " asked ", 0 };
	static const char *const took[] = { "0: ", "program:", " asked ", " ", 0 };
	word used[18], count, time, i;

	tell_calls(calls, "0");
	count = counted(calls, times);
	time = counted(calls, took);
	for (i = 0; i < CIPHER_PAGES; i++)
		MUST(call(GETRUSAGE, 0, (long)used, 0, 0, 0, 0));
	tell_calls(calls, "-");
	say_number("init: the program ran to a system call, times: ", counted(calls, times) - count);
	say_number(", microseconds of them: ", counted(calls, took) - time);
	say("\n");
}

/*
 * An encrypted file, which `locked` is, beside one that is not, one in memory alone, one of the system's image and
 * no file.
 */
static void run_touched(long calls, long locked)
{
	long file, second;
	char *first;
	word at;
	int status = 0;

	touch(calls, "an encrypted file of /data", locked, CIPHER_PAGES, 1);
	/* As a library or a dex file of /data is, that several programs map. */
	first = (char *)MUST(call(MMAP, 0, CIPHER_PAGES * PAGE, 1, 2, locked, 0));
	for (at = 0; at < CIPHER_PAGES * PAGE; at += PAGE)
		(void)*(volatile char *)(first + at);
	second = MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0));
	if (!second) {
		touch(calls, "a file of /data that another program has in its memory", locked, CIPHER_PAGES,
		      BY_ANOTHER);
		touch(calls, "the same file once more", locked, CIPHER_PAGES, 1);
		leave(ANSWER);
	}
	CHECK(call(WAIT, second, (long)&status, 0, 0, 0, 0) == second && status == ANSWER << 8);
	MUST(call(MUNMAP, (long)first, CIPHER_PAGES * PAGE, 0, 0, 0, 0));
	file = MUST(open_file(PLAIN_FILE, READ_WRITE | MADE | EMPTIED));
	write_all(file, 0, CIPHER_PAGES * PAGE);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	touch(calls, "a file of /data", file, CIPHER_PAGES, 1);
	touch(calls, "a file of /data that is written as a library is", file, CIPHER_PAGES, WRITTEN);
	close_file(file);
	MUST(remove(PLAIN_FILE));
	/* Its pages were written one by one, and lie anywhere. */
	file = MUST(call(MEMFD, (long)"touched", 0, 0, 0, 0, 0));
	write_all(file, 0, CIPHER_PAGES * PAGE);
	touch(calls, "a file in memory", file, CIPHER_PAGES, 0);
	close_file(file);
	file = MUST(open_file(IMAGE_FILE, 0));
	touch(calls, "a file of the system's image", file, IMAGE_PAGES, 0);
	touch(calls, "a file of the system's image that is written as a library is", file, IMAGE_PAGES,
	      IMAGE_WRITTEN);
	close_file(file);
	touch(calls, "memory of its own", -1, CIPHER_PAGES, 0);
	say_asked(calls);
}

#define BOTH_FILE "/data/cp-both"
#define BOTH_PAGES 40UL
#define BOTH_BY_OTHER (5 * PAGE + 7)
#define BOTH_BY_CALL (9 * PAGE)

/* Whether `pages` holds what the file was written with, but for what was changed since. */
static int is_both(const char *pages, int by_other, int by_call)
{
	word at;

	for (at = 0; at < BOTH_PAGES * PAGE; at++) {
		int changed = (by_other && at == BOTH_BY_OTHER) ||
			      (by_call && at >= BOTH_BY_CALL && at < BOTH_BY_CALL + PAGE);

		if (((const volatile char *)pages)[at] != (changed ? CHANGED : before(MAPPED, at)))
			return 0;
	}
	return 1;
}

static const char *map_both(long file, long access)
{
	return (const char *)MUST(call(MMAP, 0, BOTH_PAGES * PAGE, access, 2, file, 0));
}

/*
 * fr51_programs_that_map_a_file_have_the_same_bytes: the first that touches a page has it in its own memory. A
 * second one maps it and has the same, whichever writes and however. So does a mapping to run it as code, which
 * is there from the start with `code`.
 */
static void run_both(int code)
{
	long file = MUST(open_file(BOTH_FILE, READ_WRITE | MADE | EMPTIED)), other;
	const char *alone, *run = 0;
	int status = 0;
	char *pages;
	word at;

	for (at = 0; at < BOTH_PAGES * PAGE; at++)
		bytes[at] = before(MAPPED, at);
	write_at(file, 0, BOTH_PAGES * PAGE);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	pages = (char *)MUST(call(MMAP, 0, BOTH_PAGES * PAGE, 3, 1, file, 0));
	CHECK(is_both(pages, 0, 0));
	alone = map_both(file, 1);
	CHECK(is_both(alone, 0, 0));
	if (code) {
		run = map_both(file, 5);
		CHECK(is_both(run, 0, 0));
	}
	other = MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0));
	if (!other) {
		CHECK(is_both(pages, 0, 0) && is_both(alone, 0, 0));
		CHECK(is_both(map_both(file, 1), 0, 0));
		pages[BOTH_BY_OTHER] = CHANGED;
		leave(0);
	}
	CHECK(call(WAIT, other, (long)&status, 0, 0, 0, 0) == other && status == 0);
	CHECK(is_both(pages, 1, 0) && is_both(alone, 1, 0));
	write_changed(file, BOTH_BY_CALL, PAGE);
	CHECK(is_both(pages, 1, 1) && is_both(alone, 1, 1));
	if (!code)
		run = map_both(file, 5);
	CHECK(is_both(run, 1, 1));
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	CHECK(call(PREAD, file, (long)bytes, BOTH_PAGES * PAGE, 0, 0, 0) == (long)(BOTH_PAGES * PAGE));
	CHECK(is_both(bytes, 1, 1));
	/* A mapping that stays would keep /data from being unmounted. */
	MUST(call(MUNMAP, (long)pages, BOTH_PAGES * PAGE, 0, 0, 0, 0));
	MUST(call(MUNMAP, (long)alone, BOTH_PAGES * PAGE, 0, 0, 0, 0));
	MUST(call(MUNMAP, (long)run, BOTH_PAGES * PAGE, 0, 0, 0, 0));
	close_file(file);
	MUST(remove(BOTH_FILE));
}

/* A file with what is_both() looks for, on the host's disk and in nobody's memory. */
static long make_both(void)
{
	long file = MUST(open_file(BOTH_FILE, READ_WRITE | MADE | EMPTIED));
	word at;

	for (at = 0; at < BOTH_PAGES * PAGE; at++)
		bytes[at] = before(MAPPED, at);
	write_at(file, 0, BOTH_PAGES * PAGE);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	return file;
}

/* A program's own page of what it maps privately. */
#define OWN_PAGE 20UL

/* Whether `pages` holds what the file was written with, but for the page OWN_PAGE, which is not looked at. */
static int is_inherited(const char *pages)
{
	word at;

	for (at = 0; at < BOTH_PAGES * PAGE; at++)
		if (at / PAGE != OWN_PAGE && ((const volatile char *)pages)[at] != before(MAPPED, at))
			return 0;
	return 1;
}

/* How a program comes to pages of a file that went with another one. */
enum { BY_READ, BY_SEND, BY_MAP, BY_PART, BY_PRIVATE_WRITE, BY_SHARED_WRITE, INHERITED, INHERITED_CALL, COMES };

/* Where the first program's stack begins. */
static word *stack_top;

/*
 * The child of the program that is ended, which has that one's pages of the file `file` in its tables, at
 * `pages`. It touches them once `go` says that the other one is gone, and says so to `ready`.
 */
static void inherit(long file, char *pages, int go, int ready, int by_call)
{
	char word_of = 0;
	volatile char *at = (char *)(((word)&word_of & ~(PAGE - 1)) - PAGE);
	long copy;

	/* Its stack is its own from here on. What it shares with the other one goes too, and is in no file. */
	for (; at <= (volatile char *)stack_top; at += PAGE)
		*at = *at;
	CHECK(call(WRITE, ready, (long)&word_of, 1, 0, 0, 0) == 1);
	CHECK(call(READ, go, (long)&word_of, 1, 0, 0, 0) == 1);
	if (by_call) {
		/* The kernel is the first that comes to them. */
		copy = MUST(call(MEMFD, (long)"copy", 0, 0, 0, 0, 0));
		CHECK(call(PWRITE, copy, (long)pages, OWN_PAGE * PAGE, 0, 0, 0) == (long)(OWN_PAGE * PAGE));
		CHECK(call(PWRITE, copy, (long)(pages + (OWN_PAGE + 1) * PAGE), (BOTH_PAGES - OWN_PAGE - 1) * PAGE,
			   (OWN_PAGE + 1) * PAGE, 0, 0) == (long)((BOTH_PAGES - OWN_PAGE - 1) * PAGE));
		CHECK(is_inherited(map_both(copy, 1)));
	}
	CHECK(is_inherited(pages));
	/* Nothing of /data is this one's when it says that it is done. */
	MUST(call(MUNMAP, (long)pages, BOTH_PAGES * PAGE, 0, 0, 0, 0));
	close_file(file);
	CHECK(call(WRITE, ready, (long)&word_of, 1, 0, 0, 0) == 1);
	leave(0);
}

/*
 * The program does nothing from here on but wait for its end, in the kernel. It stops itself, and does not sleep in
 * a call: whoever made it hears of a stop, and not of when a sleep begins.
 */
static void stay_stopped(void)
{
	for (;;)
		MUST(call(KILL, MUST(call(GETPID, 0, 0, 0, 0, 0, 0)), SIGSTOP, 0, 0, 0, 0));
}

/*
 * Maps `file` and touches all of it, so that it is in this program's memory, and never comes back. The pages are
 * locked there: the kernel may let go of a page of a file that nobody wrote when it is short of memory, and whoever
 * comes to that one reads it as any page that is not in the cache. It went with no program.
 */
static void have_all(long file, int go, int ready, int how)
{
	char *pages = (char *)MUST(call(MMAP, 0, BOTH_PAGES * PAGE, 3, 2, file, 0));
	char done = 0;

	/* Each as it is touched: to have them all now would write to them, and each would be a copy. */
	MUST(call(MLOCK2, (long)pages, BOTH_PAGES * PAGE, ONCE_TOUCHED, 0, 0, 0));
	CHECK(is_both(pages, 0, 0));
	if (how >= INHERITED) {
		/* With a page of its own there, a child has what is in the tables. */
		pages[OWN_PAGE * PAGE] = CHANGED;
		if (!MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0)))
			inherit(file, pages, go, ready, how == INHERITED_CALL);
	}
	CHECK(call(WRITE, ready, (long)&done, 1, 0, 0, 0) == 1);
	/* The child alone has it from here, so whoever waits for the child hears when it failed. */
	close_file(ready);
	stay_stopped();
}

/*
 * Has the host end `process`, a child that is at stay_stopped(). Nothing in the kernel is told: see calls_test.c.
 * One whose code still ran would have the kernel find that its process is gone, and what it had would go with it.
 */
static void end_on_host(long calls, long process)
{
	char what[24] = "e";
	word length = 1;
	int status;

	CHECK(call(WAIT, process, (long)&status, STOPPED_TOO, 0, 0, 0) == process &&
	      status == (SIGSTOP << 8 | 0x7f));
	put_number(what + 1, (word)process);
	while (what[length])
		length++;
	CHECK(call(WRITE, calls, (long)what, (long)length, 0, 0, 0) == (long)length);
}

/*
 * fr51_a_file_has_its_bytes_after_a_program_that_mapped_it_was_killed: a program has all pages of a file in its
 * own memory, and the host ends its process before the kernel hears of it. Whoever comes to the file next, in
 * whatever way, has its bytes, and not zeros.
 */
static void run_ended(void)
{
	static const char *const again[] = { "0: ", "faults:", " again ", 0 };
	long calls = open_calls(), file, first, copy, sent;
	word how, count, all;
	int ready[2], go[2], status;
	char *pages, done;

	for (how = 0; how < COMES; how++) {
		file = make_both();
		MUST(call(PIPE, (long)ready, 0, 0, 0, 0, 0));
		MUST(call(PIPE, (long)go, 0, 0, 0, 0, 0));
		first = MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0));
		if (!first)
			have_all(file, go[0], ready[1], (int)how);
		close_file(ready[1]);
		CHECK(call(READ, ready[0], (long)&done, 1, 0, 0, 0) == 1);
		if (how >= INHERITED)
			CHECK(call(READ, ready[0], (long)&done, 1, 0, 0, 0) == 1);
		tell_calls(calls, "0");
		count = counted(calls, again);
		/* None has left the cache, but for the one that the program has a copy of its own of. */
		CHECK(cached(file) >= BOTH_PAGES - (how >= INHERITED));
		end_on_host(calls, first);
		switch (how) {
		case BY_READ:
			CHECK(call(PREAD, file, (long)bytes, BOTH_PAGES * PAGE, 0, 0, 0) ==
			      (long)(BOTH_PAGES * PAGE));
			CHECK(is_both(bytes, 0, 0));
			break;
		case BY_SEND:
			copy = MUST(call(MEMFD, (long)"copy", 0, 0, 0, 0, 0));
			CHECK(call(LSEEK, file, 0, 0, 0, 0, 0) == 0);
			for (all = 0; all < BOTH_PAGES * PAGE; all += (word)sent) {
				sent = call(SENDFILE, copy, file, 0, (long)(BOTH_PAGES * PAGE - all), 0, 0);
				CHECK(sent > 0);
			}
			pages = (char *)map_both(copy, 1);
			CHECK(is_both(pages, 0, 0));
			MUST(call(MUNMAP, (long)pages, BOTH_PAGES * PAGE, 0, 0, 0, 0));
			close_file(copy);
			break;
		case BY_PART:
			bytes[0] = CHANGED;
			write_at(file, BOTH_BY_OTHER, 1);
			break;
		case BY_MAP:
		case BY_PRIVATE_WRITE:
		case BY_SHARED_WRITE:
			pages = (char *)MUST(call(MMAP, 0, BOTH_PAGES * PAGE, 3, how == BY_SHARED_WRITE ? 1 : 2,
						  file, 0));
			if (how != BY_MAP)
				pages[BOTH_BY_OTHER] = CHANGED;
			CHECK(is_both(pages, how != BY_MAP, 0));
			MUST(call(MUNMAP, (long)pages, BOTH_PAGES * PAGE, 0, 0, 0, 0));
			break;
		default:
			CHECK(call(WRITE, go[1], (long)&done, 1, 0, 0, 0) == 1);
			CHECK(call(READ, ready[0], (long)&done, 1, 0, 0, 0) == 1);
		}
		/* What was written is there, with what was beside it. */
		MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
		CHECK(call(PREAD, file, (long)bytes, BOTH_PAGES * PAGE, 0, 0, 0) == (long)(BOTH_PAGES * PAGE));
		CHECK(is_both(bytes, how == BY_PART || how == BY_SHARED_WRITE, 0));
		tell_calls(calls, "-");
		count = counted(calls, again) - count;
		say_number("init: a program that mapped a file of /data was ended by the host, way ", how);
		say_number(" to its pages, read again: ", count);
		say("\n");
		/* It had them, and nobody else did. When not, this says how else they came. */
		if (count < BOTH_PAGES - 1)
			say_counted(calls, "0:");
		CHECK(count >= BOTH_PAGES - 1);
		MUST(call(KILL, first, SIGKILL, 0, 0, 0, 0));
		CHECK(call(WAIT, first, (long)&status, 0, 0, 0, 0) == first);
		close_file(ready[0]);
		close_file(go[0]);
		close_file(go[1]);
		close_file(file);
		MUST(remove(BOTH_FILE));
	}
	close_file(calls);
	say("init: a file of /data has its bytes after the host ended a program that mapped it\n");
}

/*
 * The pages that a program shares with its child, by who comes to them first. The child writes to the last one
 * while the other program is there. With a page that it touches, a program is given those it has within the same
 * 64 KiB, which are in the kernel's memory from then on, as two programs have them. So that one is farther away.
 */
enum { LOST_READ, LOST_WRITTEN, LOST_BY_CALL, LOST_BY_OTHER, LOST_BY_FILE, LOST_BY_FUTEX, LOST_ONES,
       NOT_LOST = LOST_ONES + 16, LOST_PAGES };

/* The signal that ends a program which comes to the page at `at`, or 0. */
static int ended_by(char *at, int write)
{
	int status = 0;
	long toucher = MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0));

	if (!toucher) {
		if (write)
			*(volatile char *)at = CHANGED;
		else
			(void)*(volatile char *)at;
		leave(ANSWER);
	}
	CHECK(call(WAIT, toucher, (long)&status, 0, 0, 0, 0) == toucher);
	return status & 0x7f;
}

/* The child of the program that is ended. What it has of that one's at `pages` is lost. */
static void miss(char *pages, int go, int ready)
{
	char word_of = 0;
	volatile char *at = (char *)(((word)&word_of & ~(PAGE - 1)) - PAGE);
	word here[2] = { (word)kept, PAGE }, there[2] = { (word)(pages + LOST_BY_OTHER * PAGE), PAGE }, page;
	long copy, all;
	char *others;

	/* Its stack is its own from here on, and a page of these is. */
	for (; at <= (volatile char *)stack_top; at += PAGE)
		*at = *at;
	pages[NOT_LOST * PAGE] = CHANGED;
	copy = MUST(call(MEMFD, (long)"copy", 0, 0, 0, 0, 0));
	kept[0] = CHANGED;
	CHECK(call(WRITE, ready, (long)&word_of, 1, 0, 0, 0) == 1);
	CHECK(call(READ, go, (long)&word_of, 1, 0, 0, 0) == 1);

	/* A system call that reads it, and the two ways to read another program's memory. */
	GIVES(call(PWRITE, copy, (long)(pages + LOST_BY_CALL * PAGE), PAGE, 0, 0, 0), -EFAULT);
	GIVES(call(READ_OTHER, call(GETPID, 0, 0, 0, 0, 0, 0), (long)here, 1, (long)there, 1, 0), -EFAULT);
	CHECK(kept[0] == CHANGED);
	all = MUST(open_file("/proc/self/mem", 0));
	GIVES(call(PREAD, all, (long)kept, PAGE, (long)(pages + LOST_BY_FILE * PAGE), 0, 0), -EIO);
	CHECK(kept[0] == CHANGED);
	close_file(all);
	/* The kernel changes a word of it, for one that it wakes others by, and does not try for ever. */
	GIVES(call(FUTEX, (long)(pages + NOT_LOST * PAGE), WAKE_OP, 1, 1, (long)(pages + LOST_BY_FUTEX * PAGE), SET_TO_1),
	      -EFAULT);
	GIVES(call(FUTEX, (long)(pages + LOST_BY_FUTEX * PAGE), WAIT_FOR, 0, 0, 0, 0), -EFAULT);
	/* The kernel puts free memory together, and may move them. */
	all = open_file("/proc/sys/vm/compact_memory", 1);
	if (all >= 0) {
		CHECK(call(WRITE, all, (long)"1", 1, 0, 0, 0) == 1);
		close_file(all);
	}
	for (page = 0; page < LOST_ONES; page++)
		GIVES(ended_by(pages + page * PAGE, page == LOST_WRITTEN), SIGBUS);
	/* As it would be with the page touched once already. */
	GIVES(ended_by(pages, 0), SIGBUS);
	GIVES(ended_by(pages, 1), SIGBUS);
	GIVES(call(PWRITE, copy, (long)pages, PAGE, 0, 0, 0), -EFAULT);
	/* Its own is there, and nobody else is told of anything. */
	CHECK(pages[NOT_LOST * PAGE] == CHANGED && pages[NOT_LOST * PAGE + 1] == before(MAPPED, NOT_LOST * PAGE + 1));

	/* The pages are free then, and new ones are zeros and hold what is written there. */
	MUST(call(MUNMAP, (long)pages, LOST_PAGES * PAGE, 0, 0, 0, 0));
	others = (char *)MUST(call(MMAP, 0, 4 * LOST_PAGES * PAGE, 3, 0x22, -1, 0));
	for (page = 0; page < 4 * LOST_PAGES; page++) {
		CHECK(!others[page * PAGE]);
		others[page * PAGE] = CHANGED;
	}
	GIVES(call(PWRITE, copy, (long)others, 4 * LOST_PAGES * PAGE, 0, 0, 0), 4 * LOST_PAGES * PAGE);
	for (page = 0; page < 4 * LOST_PAGES; page++)
		CHECK(others[page * PAGE] == CHANGED);
	CHECK(call(WRITE, ready, (long)&word_of, 1, 0, 0, 0) == 1);
	leave(0);
}

/* Has pages of its own in its memory, which a child shares, and never comes back. */
static void have_own(int go, int ready)
{
	char *pages = (char *)MUST(call(MMAP, 0, LOST_PAGES * PAGE, 3, 0x22, -1, 0));
	char done = 0;
	word at;

	for (at = 0; at < LOST_PAGES * PAGE; at++)
		pages[at] = before(MAPPED, at);
	if (!MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0)))
		miss(pages, go, ready);
	CHECK(call(WRITE, ready, (long)&done, 1, 0, 0, 0) == 1);
	/* As in have_all(). */
	close_file(ready);
	stay_stopped();
}

/*
 * nfr5_what_a_program_shared_with_one_that_was_ended_is_never_zeros: the host ends the process of a program that has
 * a child. What the child had not copied went with it. The child does not go on with zeros for that: SIGBUS ends
 * whoever touches it, and a system call that reads it fails.
 */
static void run_ended_parent(void)
{
	long calls = open_calls(), first;
	int ready[2], go[2], status;
	char done = 0;

	MUST(call(PIPE, (long)ready, 0, 0, 0, 0, 0));
	MUST(call(PIPE, (long)go, 0, 0, 0, 0, 0));
	first = MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0));
	if (!first)
		have_own(go[0], ready[1]);
	close_file(ready[1]);
	CHECK(call(READ, ready[0], (long)&done, 1, 0, 0, 0) == 1);
	CHECK(call(READ, ready[0], (long)&done, 1, 0, 0, 0) == 1);
	end_on_host(calls, first);
	CHECK(call(WRITE, go[1], (long)&done, 1, 0, 0, 0) == 1);
	CHECK(call(READ, ready[0], (long)&done, 1, 0, 0, 0) == 1);
	MUST(call(KILL, first, SIGKILL, 0, 0, 0, 0));
	CHECK(call(WAIT, first, (long)&status, 0, 0, 0, 0) == first);
	close_file(ready[0]);
	close_file(go[0]);
	close_file(go[1]);
	close_file(calls);
	say("init: a program is told of memory that went with the one that shared it\n");
}

/* A huge page, as Linux has a program's memory in, and the pages of one that are let go of. */
#define HUGE (2UL << 20)
#define HUGE_PAGES (HUGE / PAGE)
#define HUGE_TRIED 3UL
#define HUGE_GONE 100UL
#define HUGE_GONE_END 200UL
/* One that is never written to. */
#define HUGE_ZEROS 300UL
#define HUGE_SETTING "/cp-sys/kernel/mm/transparent_hugepage/hugepages-2048kB/"

static void tell_file(const char *path, const char *text)
{
	long file = MUST(open_file(path, 1));
	word length = 0;

	while (text[length])
		length++;
	GIVES(call(WRITE, file, (long)text, (long)length, 0, 0, 0), length);
	close_file(file);
}

static word number_in(const char *path)
{
	char text[24];
	long file = MUST(open_file(path, 0)), got = MUST(call(READ, file, (long)text, sizeof(text), 0, 0, 0)), at;
	word number = 0;

	for (at = 0; at < got && text[at] >= '0' && text[at] <= '9'; at++)
		number = number * 10 + (word)(text[at] - '0');
	close_file(file);
	return number;
}

/*
 * nfr5_a_huge_page_that_is_split_has_the_bytes_that_are_in_its_program: a program has a huge page in its own
 * memory and lets go of a part. The kernel splits what is left as it looks for memory, and may have the one page
 * of zeros in place of each page that is zeros. The kernel's own memory for them is, and the program's is not.
 */
static void run_split(void)
{
	char *area = (char *)MUST(call(MMAP, 0, (HUGE_TRIED + 1) * HUGE, 3, 0x22, -1, 0));
	char *huge = (char *)(((word)area + HUGE - 1) & ~(HUGE - 1));
	word page, made = number_in(HUGE_SETTING "stats/anon_fault_alloc"), split;

	tell_file(HUGE_SETTING "enabled", "madvise");
	MUST(call(MADVISE, (long)huge, HUGE_TRIED * HUGE, 14, 0, 0, 0));	/* MADV_HUGEPAGE */
	for (page = 0; page < HUGE_TRIED * HUGE_PAGES; page++)
		if (page % HUGE_PAGES != HUGE_ZEROS)
			*(volatile word *)(huge + page * PAGE + 8) = page + 1;
	/* As it was. Nothing puts small pages together again from here on. */
	tell_file(HUGE_SETTING "enabled", "inherit");
	made = number_in(HUGE_SETTING "stats/anon_fault_alloc") - made;
	split = number_in(HUGE_SETTING "stats/split");
	for (page = 0; page < HUGE_TRIED * HUGE_PAGES; page += HUGE_PAGES)
		MUST(call(MADVISE, (long)(huge + (page + HUGE_GONE) * PAGE), (HUGE_GONE_END - HUGE_GONE) * PAGE, 4,
			  0, 0, 0));	/* MADV_DONTNEED */
	tell_file("/proc/sys/vm/drop_caches", "2");
	split = number_in(HUGE_SETTING "stats/split") - split;
	say_number("init: huge pages a program had: ", made);
	say_number(", split: ", split);
	say("\n");
	CHECK(made && split);
	for (page = 0; page < HUGE_TRIED * HUGE_PAGES; page++) {
		word of = page % HUGE_PAGES;

		GIVES(*(volatile word *)(huge + page * PAGE + 8),
		      of == HUGE_ZEROS || (of >= HUGE_GONE && of < HUGE_GONE_END) ? 0 : page + 1);
	}
	MUST(call(MUNMAP, (long)area, (HUGE_TRIED + 1) * HUGE, 0, 0, 0, 0));
	say("init: a huge page that was split has the bytes its program had in it\n");
}

/* Whether `pages` has zeros from `from` to `to`, and what the file was written with elsewhere. */
static int has_hole(const char *pages, word from, word to)
{
	word at;

	for (at = 0; at < BOTH_PAGES * PAGE; at++)
		if (((const volatile char *)pages)[at] != (at >= from && at < to ? 0 : before(MAPPED, at)))
			return 0;
	return 1;
}

/*
 * fr51_a_part_of_a_mapped_page_that_was_let_go_of_is_zeros: the pages of a file are in the memory of the
 * program that maps it. A hole, or a cut, begins or ends within one: there are zeros in that part, for the
 * program and for who reads the file, and the rest is as it was.
 */
static void run_edges(void)
{
	const word all = BOTH_PAGES * PAGE, from[] = { 3 * PAGE + 100, 30 * PAGE + 50 }, to[] = { 7 * PAGE + 9, all };
	const char *pages;
	word cut;
	long file;

	for (cut = 0; cut < 2; cut++) {
		file = make_both();
		pages = (const char *)MUST(call(MMAP, 0, (long)all, 1, 1, file, 0));
		CHECK(is_both(pages, 0, 0));
		if (cut) {
			MUST(call(FTRUNCATE, file, (long)from[cut], 0, 0, 0, 0));
			MUST(call(FTRUNCATE, file, (long)all, 0, 0, 0, 0));
		} else {
			MUST(call(FALLOCATE, file, PUNCH_HOLE, (long)from[cut], (long)(to[cut] - from[cut]), 0, 0));
		}
		CHECK(has_hole(pages, from[cut], to[cut]));
		CHECK(call(PREAD, file, (long)bytes, (long)all, 0, 0, 0) == (long)all);
		CHECK(has_hole(bytes, from[cut], to[cut]));
		MUST(call(MUNMAP, (long)pages, (long)all, 0, 0, 0, 0));
		close_file(file);
		MUST(remove(BOTH_FILE));
	}
	say("init: a part of a mapped page of /data that was let go of is zeros\n");
}

/*
 * Says what the cipher alone costs for a page, and what part that is of a page of an encrypted file that is
 * read: with read(), 64 KiB and one page at a time, and as a program touches it in memory. Nothing of it is in
 * the kernel's cache.
 */
static void run_cipher(void)
{
	static const char *const alone[] = { "cipher ", ", decrypted ", 0 };
	static const char *const reading[] = { "0: ", "files:", " read ", "KiB ", 0 };
	long calls = open_calls(), file;
	word cipher, at, way, took, host;
	struct key_name name;
	half status;
	char *pages;

	tell_calls(calls, "c");
	cipher = counted(calls, alone);
	CHECK(cipher);
	for (at = 0; bytes[at]; at++)
		if (bytes[at] == 'c' && at && bytes[at - 1] == '\n')
			break;
	say("init: ");
	say(bytes + at);
	close_file(make_locked(&name));
	file = MUST(open_file(LOCKED_FILE, READ_WRITE | MADE | EMPTIED));
	write_all(file, 0, CIPHER_PAGES * PAGE);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	for (way = 0; way < 3; way++) {
		word one = way ? PAGE : 16 * PAGE, sum = 0;

		tell_calls(calls, "0");
		host = counted(calls, reading);
		took = microseconds();
		if (way < 2) {
			for (at = 0; at < CIPHER_PAGES * PAGE; at += one)
				CHECK(call(PREAD, file, (long)bytes, (long)one, (long)at, 0, 0) == (long)one);
		} else {
			pages = (char *)MUST(call(MMAP, 0, CIPHER_PAGES * PAGE, 3, 1, file, 0));
			for (at = 0; at < CIPHER_PAGES * PAGE; at += PAGE)
				sum += *(volatile unsigned char *)(pages + at);
			CHECK(sum == CIPHER_PAGES * (unsigned char)CHANGED);
		}
		took = microseconds() - took;
		tell_calls(calls, "-");
		host = counted(calls, reading) - host;
		say_cost(way == 0 ? "init: an encrypted file of /data read 64 KiB at a time: " :
			 way == 1 ? "init: an encrypted file of /data read a page at a time: " :
				    "init: an encrypted file of /data touched in memory in order: ",
			 took, host, cipher);
		if (way == 2)
			MUST(call(MUNMAP, (long)pages, CIPHER_PAGES * PAGE, 0, 0, 0, 0));
	}
	run_touched(calls, file);
	close_file(file);
	MUST(remove(LOCKED_FILE));
	MUST(call(UNLINKAT, AT_CWD, (long)LOCKED, ONLY_FOLDERS, 0, 0, 0));
	CHECK(lock(&name, &status) == 0 && status == 0);
	close_file(calls);
}

/* -------- what the program has in its vector registers -------- */

/* The room of one register in what is given and found: the longest that is looked at. */
#define VECTOR 32UL
#if defined(__x86_64__)
#define VECTORS 16UL
#define EACH_VECTOR ".irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15\n"

/* Whether the processor and the system have AVX, whose registers are twice as long. */
static int has_avx(void)
{
	half a = 1, b, c = 0, d;

	__asm__ volatile("cpuid" : "+a" (a), "=b" (b), "+c" (c), "=d" (d));
	/* OSXSAVE and AVX, and then that both parts of the registers are kept. */
	if ((c >> 27 & 3) != 3)
		return 0;
	__asm__ volatile("xgetbv" : "=a" (a), "=d" (d) : "c" (0));
	return (a & 6) == 6;
}

/* Makes the call with `given` in the vector registers, and says in `found` what is in them right after it. */
static long call_with(const unsigned char *given, unsigned char *found, word *each, long number, long a, long b,
		      long c)
{
	register const unsigned char *r12 __asm__("r12") = given;
	register unsigned char *r13 __asm__("r13") = found;
	long result;

	*each = has_avx() ? 32 : 16;
	if (*each == 32)
		__asm__ volatile(EACH_VECTOR "	vmovdqu \\n * 32(%%r12), %%ymm\\n\n .endr\n"
				 "	syscall\n"
				 EACH_VECTOR "	vmovdqu %%ymm\\n, \\n * 32(%%r13)\n .endr\n"
				 "	vzeroupper\n"
				 : "=a" (result)
				 : "a" (number), "D" (a), "S" (b), "d" (c), "r" (r12), "r" (r13)
				 : "rcx", "r11", "memory", "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6",
				   "xmm7", "xmm8", "xmm9", "xmm10", "xmm11", "xmm12", "xmm13", "xmm14", "xmm15");
	else
		__asm__ volatile(EACH_VECTOR "	movdqu \\n * 32(%%r12), %%xmm\\n\n .endr\n"
				 "	syscall\n"
				 EACH_VECTOR "	movdqu %%xmm\\n, \\n * 32(%%r13)\n .endr\n"
				 : "=a" (result)
				 : "a" (number), "D" (a), "S" (b), "d" (c), "r" (r12), "r" (r13)
				 : "rcx", "r11", "memory", "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6",
				   "xmm7", "xmm8", "xmm9", "xmm10", "xmm11", "xmm12", "xmm13", "xmm14", "xmm15");
	return result;
}
#else
#define VECTORS 32UL
#define EACH_VECTOR ".irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, " \
		    "23, 24, 25, 26, 27, 28, 29, 30, 31\n"

static long call_with(const unsigned char *given, unsigned char *found, word *each, long number, long a, long b,
		      long c)
{
	register const unsigned char *x20 __asm__("x20") = given;
	register unsigned char *x21 __asm__("x21") = found;
	register long x8 __asm__("x8") = number;
	register long x0 __asm__("x0") = a;
	register long x1 __asm__("x1") = b;
	register long x2 __asm__("x2") = c;

	*each = 16;
	__asm__ volatile(EACH_VECTOR "	ldr q\\n, [x20, #(\\n * 32)]\n .endr\n"
			 "	svc #0\n"
			 EACH_VECTOR "	str q\\n, [x21, #(\\n * 32)]\n .endr\n"
			 : "+r" (x0) : "r" (x8), "r" (x1), "r" (x2), "r" (x20), "r" (x21)
			 : "memory", "v0", "v1", "v2", "v3", "v4", "v5", "v6", "v7", "v8", "v9", "v10", "v11", "v12",
			   "v13", "v14", "v15", "v16", "v17", "v18", "v19", "v20", "v21", "v22", "v23", "v24",
			   "v25", "v26", "v27", "v28", "v29", "v30", "v31");
	return x0;
}
#endif

/* The same call again and again, each with other bytes in the registers. Whether they were there after it. */
static int keeps_vectors(word seed, word times, long number, long a, long b, long c)
{
	static unsigned char given[VECTORS * VECTOR], found[VECTORS * VECTOR];
	word each, time, at;

	for (time = 0; time < times; time++) {
		for (at = 0; at < sizeof(given); at++) {
			given[at] = (unsigned char)(at * 37 + time * 11 + seed);
			found[at] = 0;
		}
		MUST(call_with(given, found, &each, number, a, b, c));
		for (at = 0; at < sizeof(given); at++)
			if (at % VECTOR < each && given[at] != found[at])
				return 0;
	}
	return 1;
}

/*
 * nfr4_a_program_has_its_vector_registers_after_the_kernel_used_them
 *
 * The kernel encrypts thousands of pages in one call, with the processor's vector registers where it has
 * instructions for that. A program on the same processor goes on in between, with other bytes in its own.
 */
static void run_vectors(void)
{
	long calls = open_calls(), other, mask = 1;
	half status = 1;

	MUST(call(SETAFFINITY, 0, sizeof(mask), (long)&mask, 0, 0, 0));
	other = MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0));
	if (!other)
		leave(!keeps_vectors(101, 3000, YIELD, 0, 0, 0));
	CHECK(keeps_vectors(3, 5, WRITE, calls, (long)"c", 1));
	CHECK(call(WAIT, other, (long)&status, 0, 0, 0, 0) == other && status == 0);
	mask = -1;
	MUST(call(SETAFFINITY, 0, sizeof(mask), (long)&mask, 0, 0, 0));
	close_file(calls);
	say("init: the vector registers are the program's own\n");
}

#define DRAINED "/data/cp-drained"

/*
 * nfr4_the_end_of_a_mapping_waits_for_no_other_processor
 *
 * A program maps a file, reads some of it on one processor and the rest on another, and lets go of it, as
 * each program that runs from a file of /data does with that. No page of it stays in the kernel's cache,
 * and no processor had to be woken to let go of one.
 */
static void run_drained(void)
{
	static const char *const drained[] = { "0: ", "faults:", " drained ", 0 };
	static const char *const read[] = { "0: ", "faults:", " wanted ", 0 };
	const word length = 64 * PAGE;
	long calls = open_calls(), file = MUST(open_file(DRAINED, READ_WRITE | MADE | EMPTIED)), mask = 2;
	word at, times, before, reads;

	if (call(SETAFFINITY, 0, sizeof(mask), (long)&mask, 0, 0, 0) < 0) {
		say("init: a mapping of a file of /data has no second processor to end on\n");
		close_file(calls);
		done_with(file);
		MUST(remove(DRAINED));
		return;
	}
	CHECK(write_most(file, length) == length);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	tell_calls(calls, "0");
	before = counted(calls, drained);
	reads = counted(calls, read);
	for (times = 0; times < 8; times++) {
		volatile char *pages;

		tell_calls(calls, "0");
		pages = (volatile char *)MUST(call(MMAP, 0, (long)length, 1, 2, file, 0));
		for (at = 0; at < length; at += PAGE) {
			if (at % (length / 4) == 0) {
				mask ^= 3;
				MUST(call(SETAFFINITY, 0, sizeof(mask), (long)&mask, 0, 0, 0));
			}
			CHECK(pages[at] == CHANGED);
		}
		MUST(call(MUNMAP, (long)pages, (long)length, 0, 0, 0, 0));
		tell_calls(calls, "-");
	}
	/* Each time they were read again: none stayed. */
	reads = counted(calls, read) - reads;
	say_number("init: a mapping of a file of /data was read in parts: ", reads);
	say_number(", and at its end every processor was asked for its list, times: ", counted(calls, drained) - before);
	say("\n");
	CHECK(reads >= 8 * (length / PAGE / 16));
	CHECK(counted(calls, drained) == before);
	mask = -1;
	MUST(call(SETAFFINITY, 0, sizeof(mask), (long)&mask, 0, 0, 0));
	close_file(calls);
	done_with(file);
	MUST(remove(DRAINED));
	say("init: a mapping of a file of /data ended with no other processor\n");
}

/* -------- what the kernel still had as the host ended it -------- */

/*
 * A file whose first page is in memory with bytes that the host does not have, and that is longer: by a page
 * that is synced alone, or that is written with O_SYNC, or as its length or its room is asked for.
 */
enum { BY_MSYNC, BY_SYNC, BY_LENGTH, BY_ROOM, LONGER };
static const char *const longer[LONGER] = {
	"/data/cp-longer-msync", "/data/cp-longer-sync", "/data/cp-longer-length", "/data/cp-longer-room",
};
#define LONGER_FIRST 100

static void leave_longer(word how)
{
	long file = MUST(open_file(longer[how], READ_WRITE | MADE | EMPTIED)), other;
	char *pages;

	write_changed(file, 0, LONGER_FIRST);
	MUST(call(FSYNC, file, 0, 0, 0, 0, 0));
	pages = map_file(file, 2 * PAGE);
	write_changed(file, LONGER_FIRST, PAGE - LONGER_FIRST);
	switch (how) {
	case BY_MSYNC:
		write_changed(file, PAGE, PAGE);
		MUST(call(MSYNC, (long)pages + PAGE, PAGE, 4, 0, 0, 0));
		break;
	case BY_SYNC:
		other = MUST(open_file(longer[how], READ_WRITE | AT_ONCE));
		write_changed(other, PAGE, PAGE);
		break;
	case BY_LENGTH:
		MUST(call(FTRUNCATE, file, 2 * PAGE, 0, 0, 0, 0));
		break;
	default:
		MUST(call(FALLOCATE, file, 0, 0, 2 * PAGE, 0, 0));
	}
}

/* fr51_a_length_that_ext4_has_covers_only_what_the_host_has */
static void check_longer(word how)
{
	long file = MUST(open_file(longer[how], READ_WRITE));
	word at;

	CHECK(call(PREAD, file, (long)bytes, 3 * PAGE, 0, 0, 0) == 2 * (long)PAGE);
	for (at = 0; at < 2 * PAGE; at++)
		CHECK(bytes[at] == (at < PAGE || how < BY_LENGTH ? CHANGED : 0));
	close_file(file);
	MUST(remove(longer[how]));
}

/* A file that is emptied, written anew and closed, with nothing synced of it. */
#define CLEARED "/data/cp-cleared"

static void leave_cleared(void)
{
	long file;

	make_old(CLEARED);
	file = MUST(open_file(CLEARED, READ_WRITE | EMPTIED));
	write_changed(file, 0, NEW_SIZE);
	close_file(file);
}

/* The file is written in memory just before the key goes. */
static void leave_locked(void)
{
	struct key_name name;
	half status;
	long file;

	make_locked(&name);
	make_old(LOCKED_FILE);
	file = MUST(open_file(LOCKED_FILE, READ_WRITE));
	memset(map_file(file, OLD_SIZE), CHANGED, OLD_SIZE);
	MUST(lock(&name, &status));
}

/* fr51_what_was_written_before_a_key_goes_is_there_when_it_is_added_again */
static void check_locked(void)
{
	struct key_name name;

	close_file(unlock(&name));
	CHECK(is_changed(LOCKED_FILE, OLD_SIZE));
	MUST(remove(LOCKED_FILE));
	MUST(call(UNLINKAT, AT_CWD, (long)LOCKED, ONLY_FOLDERS, 0, 0, 0));
}

/* A file that was added to, and one of which parts were written over, both on the disk before that. */
#define ADDED_TO "/data/cp-added-to"
#define WRITTEN_OVER "/data/cp-written-over"

static void leave_parts(void)
{
	long file = make_lines(ADDED_TO, 2 * PAGE + 100);
	word times;

	for (times = 0; times < 50; times++)
		write_lines(file, 2 * PAGE + 100 + times * LINE, LINE);
	close_file(file);
	file = make_lines(WRITTEN_OVER, 3 * PAGE);
	write_changed(file, PAGE - 100, 200);
	write_changed(file, 2 * PAGE + 904, 100);
	close_file(file);
}

/*
 * fr51_what_was_not_synced_is_there_or_not_and_nothing_else_is: a file that was added to is what it was and as
 * much of the rest as it is long, with no zeros. Each page that was written over is the old or the new one.
 */
static void check_parts(void)
{
	static const word changed[3][2] = {
		{ PAGE - 100, PAGE }, { PAGE, PAGE + 100 }, { 2 * PAGE + 904, 2 * PAGE + 1004 },
	};
	long file = MUST(open_file(ADDED_TO, READ_WRITE)), length = MUST(call(LSEEK, file, 0, 2, 0, 0, 0));
	word i, at = 0;

	CHECK(length >= 2 * (long)PAGE + 100 && length <= 2 * (long)PAGE + 100 + 50 * LINE);
	CHECK(is_there(file, 0, (word)length, LINES_THERE));
	close_file(file);
	MUST(remove(ADDED_TO));
	file = MUST(open_file(WRITTEN_OVER, READ_WRITE));
	CHECK(is_long(file, 3 * PAGE));
	for (i = 0; i < 3; i++) {
		CHECK(is_there(file, at, changed[i][0], LINES_THERE));
		at = changed[i][1];
		CHECK(is_there(file, changed[i][0], at, LINES_THERE) ||
		      is_there(file, changed[i][0], at, CHANGED_THERE));
	}
	CHECK(is_there(file, at, 3 * PAGE, LINES_THERE));
	close_file(file);
	MUST(remove(WRITTEN_OVER));
}

/*
 * Files whose host files are as long as no other is, for who looks at those: one is removed, one gives its name
 * to another, one is cut, and one is cut to what the ext4 had as its length all along.
 */
enum { TAKEN_AWAY, REPLACED, CUT_OFF, NEVER_SYNCED, LET_GO };
static const char *const let_go[LET_GO] = {
	"/data/cp-taken-away", "/data/cp-replaced", "/data/cp-cut-off", "/data/cp-never-synced",
};
#define LET_GO_SIZE (13 * PAGE)

/* The host's files keep what they have from here on, as if the kernel ended just before their turn. */
static void leave_let_go(void)
{
	long calls = open_calls(), files[LET_GO];
	word i;

	for (i = 0; i < LET_GO; i++) {
		files[i] = MUST(open_file(let_go[i], READ_WRITE | MADE | EMPTIED));
		write_changed(files[i], 0, i == NEVER_SYNCED ? PAGE : LET_GO_SIZE);
		MUST(call(FSYNC, files[i], 0, 0, 0, 0, 0));
	}
	write_changed(files[NEVER_SYNCED], PAGE, LET_GO_SIZE - PAGE);
	tell_calls(calls, "k");
	MUST(call(FTRUNCATE, files[CUT_OFF], PAGE, 0, 0, 0, 0));
	MUST(call(FTRUNCATE, files[NEVER_SYNCED], PAGE, 0, 0, 0, 0));
	for (i = 0; i < LET_GO; i++)
		close_file(files[i]);
	MUST(remove(let_go[TAKEN_AWAY]));
	files[0] = MUST(open_file(RENAMING, READ_WRITE | MADE | EMPTIED));
	write_changed(files[0], 0, NEW_SIZE);
	close_file(files[0]);
	MUST(call(RENAMEAT, AT_CWD, (long)RENAMING, AT_CWD, (long)let_go[REPLACED], 0, 0));
}

/* nfr9_what_waited_for_the_journal_as_the_kernel_ended_is_let_go_of_by_the_next_mount: the files are right. */
static void check_let_go(void)
{
	CHECK(!there(let_go[TAKEN_AWAY]));
	CHECK(is_changed(let_go[REPLACED], NEW_SIZE));
	CHECK(is_changed(let_go[CUT_OFF], PAGE));
	CHECK(is_changed(let_go[NEVER_SYNCED], PAGE));
	MUST(remove(let_go[REPLACED]));
	MUST(remove(let_go[CUT_OFF]));
	MUST(remove(let_go[NEVER_SYNCED]));
}

/* The kernel writes no page and no length by itself from here on. */
static void write_nothing_back(void)
{
	long file = MUST(open_file("/proc/sys/vm/dirty_writeback_centisecs", 1));

	CHECK(call(WRITE, file, (long)"0", 1, 0, 0, 0) == 1);
	close_file(file);
}

/* Another process does it, whose files and memory stay as they are when this one ends. */
static void leave_unwritten(void)
{
	int ends[2];
	char done = 0;
	long other;
	word how;

	MUST(call(PIPE, (long)ends, 0, 0, 0, 0, 0));
	other = MUST(call(CLONE, SIGCHLD, 0, 0, 0, 0, 0));
	if (other) {
		close_file(ends[1]);
		CHECK(call(READ, ends[0], (long)&done, 1, 0, 0, 0) == 1);
		leave(ANSWER);
	}
	write_nothing_back();
	for (how = 0; how < LONGER; how++)
		leave_longer(how);
	make_old(RENAMED);
	rename_over();
	leave_cleared();
	leave_locked();
	leave_parts();
	leave_let_go();
	/* The ext4's disk has all of this once the first program synced a file of its own. */
	CHECK(call(WRITE, ends[1], (long)&done, 1, 0, 0, 0) == 1);
	/* It has both ends of another, so nothing ever comes. */
	MUST(call(PIPE, (long)ends, 0, 0, 0, 0, 0));
	for (;;)
		call(READ, ends[0], (long)&done, 1, 0, 0, 0);
}

static void run_unwritten(void)
{
	word how;

	for (how = 0; how < LONGER; how++)
		check_longer(how);
	/* fr51_a_file_that_took_the_name_of_another_is_whole_after_a_crash */
	CHECK(is_changed(RENAMED, NEW_SIZE));
	MUST(remove(RENAMED));
	/* fr51_a_file_that_was_emptied_and_written_anew_is_whole_after_a_crash */
	CHECK(is_changed(CLEARED, NEW_SIZE));
	MUST(remove(CLEARED));
	check_locked();
	check_parts();
	check_let_go();
	say("init: what files of /data had as the host ended the kernel is what was written\n");
}

void begin(word *start);
void begin(word *start)
{
	word of;
	int has;

	stack_top = start;
	/* How many words it was given, and the second of them. */
	if (start[0] > 1 && *(const char *)start[2] == 'k')
		leave_unwritten();
	if (there(longer[0]))
		run_unwritten();
	run_held();
	if (start[0] > 1) {
		if (!there(LEFT))
			leave_given();
		run_left();
		run_coming();
		run_writers();
		run_unsynced();
		run_again();
		run_given();
	} else {
		run_under_fuse();
	}
	run_rewrites();
	run_holed();
	run_renames();
	run_no_room();
	run_locked();
	run_parts();
	run_both(0);
	run_both(1);
	run_ended();
	run_ended_parent();
	run_edges();
	say("init: two programs that map a file of /data have the same bytes\n");
	run_cipher();
	run_vectors();
	run_drained();
	MUST(call(MKNODAT, AT_CWD, (long)"/cp-disk", DISK, DATA_DISK, 0, 0));
	MUST(call(MKNODAT, AT_CWD, (long)"/cp-control", DEVICE, DM_CONTROL, 0, 0));
	MUST(call(MKDIRAT, AT_CWD, (long)"/cp-sys", 0755, 0, 0, 0));
	MUST(call(MOUNT, (long)"sysfs", (long)"/cp-sys", (long)"sysfs", 0, 0, 0));
	run_split();
	control = open_file("/cp-control", READ_WRITE);
	if (control < 0)
		leave(ANSWER);
	unmount_both();
	has = lay_bow();
	if (has)
		MUST(map(DM_DEV_REMOVE, 0));
	mount_both("/cp-disk");
	run_never_there("/cp-disk");
	run_together();
	run_waiting();
	if (!has)
		leave(ANSWER);
	if (start[0] > 1) {
		run_given_after();
		run_full();
		say("init: what /data was before a checkpoint is there after one on a full volume\n");
	} else {
		run_parts_kept();
		run();
		say("init: what /data was before a checkpoint is there after it went back\n"
		    "init: what a committed checkpoint changed in /data stays\n");
		MUST(remove(NEW));
	}
	for (of = 0; of < FILES; of++)
		if (there(names[of]))
			MUST(remove(names[of]));
	call(SYNC, 0, 0, 0, 0, 0, 0);
	close_file(control);
	MUST(call(UMOUNT, (long)"/cp-sys", 0, 0, 0, 0, 0));
	remove("/cp-disk");
	remove("/cp-bow");
	remove("/cp-control");
	leave(ANSWER);
}
