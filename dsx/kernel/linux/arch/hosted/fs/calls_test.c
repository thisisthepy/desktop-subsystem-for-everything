// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What files of /data cost the host, counted for a test program: how often the host was asked for each
 * kind of thing, how long it took, and what ext4's journal wrote. How long a program waits for a
 * disk is another number on each computer. How often it is asked is not.
 *
 * A program writes one digit to /proc/hosted_data_calls. What is asked from then on is counted for
 * that part, and anything else that it writes ends that. The part 7 has only what came since it began
 * last. In the parts 2 and 3 alone, a file that was cut and grows
 * again waits for ext4's journal first (data_test_waits()). After an "n" no write to a file of /data finds
 * room on the host's volume, until the program writes anything else. After an "m" no more than 40 pages of
 * all files wait for the rest of what is written there. After a "k" no host file of a file that was removed or cut
 * lets go of anything, though ext4's disk has it. With a "c" the cipher that encrypts the files is timed
 * alone, page by page, which the last line says. With an "e" and a process's number the host ends that process,
 * as the host's user may, and nothing in the kernel is told. Read, the file has a line for each part:
 *
 *   0: commits 12 of 60 blocks 9000 us, disk: write 70 of 300 KiB 4000 us (300), files: open 3 60 us (30)
 *
 * After "memory:" a line says what the kernel had the host do with the pages of all programs: copy one into a
 * program's own memory, show some to a program or show it none there, bring one out of a program's memory, let go
 * of one that programs have, and wait until a process has what was changed for it. "reached" are the bytes the host
 * read or wrote in a program's own memory for the kernel, "locked" the pages it took the right to write from, as a
 * fork does, "committed" the memory it made for new pages, and "freed" the pages it was told are free. "saved" and
 * "loaded" are the floating point and vector registers of a program, as a signal has them. After "ext4:" it says how
 * often ext4 was asked to keep room for a file.
 *
 * After "faults:" it says what came of the faults in mapped files of /data (enum data_way). After "program:" are the
 * parts of a fault of the program that has the calls counted, from when its thread runs to when it runs on: "left"
 * is from when the kernel has the thread run until the kernel has its fault, "handled" from then until the kernel
 * has it run on. "asked" is as "left" is for the system calls of the program, which change nothing in its memory:
 * what "left" is longer is the wait for the changes.
 *
 * The longest call of a kind is in brackets. A write is "cached" when the file goes through the host's cache,
 * so that it waits for no disk. The disk is ext4's, and the files are the host's that hold
 * what is in the files of /data. The disks are opened before any program runs, and the host counts what
 * it opens, so a number says which of the two a file is.
 */

#include <crypto/skcipher.h>

#include <linux/atomic.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/jbd2.h>
#include <linux/ktime.h>
#include <linux/kstrtox.h>
#include <linux/proc_fs.h>
#include <linux/sched/mm.h>
#include <linux/sched/task.h>
#include <linux/scatterlist.h>
#include <linux/seq_file.h>
#include <linux/uaccess.h>
#include <linux/xarray.h>
#include <../fs/ext4/ext4.h>
#include <trace/events/ext4.h>
#include <trace/events/jbd2.h>

#include <asm/host.h>
#include <asm/spent.h>

#include "calls_test.h"

enum { OPEN, MAKE, CLOSE, ABOUT, READ_IT, WRITE_IT, RESIZE, CLEAR, SKIP, HOLE, SYNC_IT, CACHED, KINDS };

static const char *const kinds[KINDS] = {
	"open", "make", "close", "about", "read", "write", "resize", "clear", "skip", "hole", "sync", "cached",
};

enum { COPIED, SHOWN, HIDDEN, BROUGHT, RESTED, SETTLED, LET_GO, REACHED, LOCKED, COMMITTED, FREED, SAVED, LOADED,
       MEMORY };

static const char *const memory[MEMORY] = {
	"copied", "shown", "hidden", "brought", "rested", "settled", "dropped", "reached", "locked", "committed",
	"freed", "saved", "loaded",
};

static const char *const ways[WAYS] = {
	[WAY_READ] = "wanted", [WAY_BROUGHT] = "fetched", [WAY_ELSEWHERE] = "elsewhere", [WAY_ABSENT] = "absent",
	[WAY_AROUND] = "around", [WAY_AGAIN] = "again", [WAY_DRAINED] = "drained",
};

enum { LEFT, HANDLED, ASKED, PROGRAM };

static const char *const program[PROGRAM] = { "left", "handled", "asked" };

struct counted {
	atomic64_t times;
	atomic64_t bytes;
	atomic64_t took;
	atomic64_t longest;
};

#define PARTS 8
/* How many of a part's clearings are told one by one. */
#define CLEARS 16
/* The last part is counted anew each time it begins, for a program that has many things to count. */
#define ANEW (PARTS - 1)
/* The parts from the first to the second are those that wait. */
#define WAITS 2
#define WAITS_END 4

static struct part {
	/* Of the disks, and of the other files. */
	struct counted calls[2][KINDS];
	struct counted memory[MEMORY];
	struct counted kept;
	struct counted ways[WAYS];
	struct counted program[PROGRAM];
	struct counted commits;
	atomic64_t blocks;
	/* What was cleared of the disks: in which of the host's open files, and where. */
	atomic_t clears;
	struct {
		unsigned long open, at, length, had;
	} cleared[CLEARS];
	/* Clearings where the file had nothing, and those that gave no room back as they had no whole piece. */
	atomic_t empty, vain;
	/* How often a disk was asked about a part of it where nothing is. */
	atomic_t nothing;
} parts[PARTS];

/* The part that is counted, or a negative number. */
static int counting = -1;
/* The host's volume is said to be full. */
static bool full;
/* Few pages may wait. */
static bool few;
/* What was let go of stays. */
static bool keeps;
static const struct hosted_host *real;
static struct hosted_host counter;
/* The first number that the host gave a file since programs run. */
static unsigned long first_file = ULONG_MAX;
/* The host's files that are open through its cache. */
static DEFINE_XARRAY(cached_files);
/* When the commit that is under way began. One thread makes them, one after the other. */
static u64 commit_began;
/* Who asks ext4 for room now, of those that are counted one at a time, and since when. */
static struct task_struct *keeps_room;
static u64 keep_began;

/* The task that has the calls counted. The rest is of its last run, and nobody else's to touch. */
static struct task_struct *watched;
/* It is at a fault, since then. */
static bool faulted;
static u64 faulted_since;
/* It runs, since then, though the kernel had the processor in between. */
static bool runs;
static u64 runs_since;

/*
 * The spaces whose processes the host ended for a test, by their numbers, which no other space gets, each with
 * what the host said of its queue then. The kernel lets go of an address space some time after its program's end
 * is known: a processor that has run nothing else since holds it, and a kernel thread asks the host after that.
 */
static DEFINE_XARRAY_FLAGS(ended, XA_FLAGS_LOCK_IRQ);

bool data_test_keeps(void)
{
	return READ_ONCE(keeps);
}

bool data_test_waits(void)
{
	int part = READ_ONCE(counting);

	return part >= WAITS && part < WAITS_END;
}

long data_test_parts(long most)
{
	return READ_ONCE(few) ? 40 : most;
}

static void count(struct counted *of, u64 began, unsigned long bytes)
{
	s64 took = ktime_get_ns() - began, longest = atomic64_read(&of->longest);

	atomic64_inc(&of->times);
	atomic64_add(bytes, &of->bytes);
	atomic64_add(took, &of->took);
	while (took > longest && !atomic64_try_cmpxchg(&of->longest, &longest, took))
		;
}

/*
 * The host's files since the start, whether or not a part is counted: a host may look into a file each time one
 * is opened, and each time one that was written is closed. They are said with where the kernel's time went.
 */
enum { OPENED, OPENED_AGAIN, OPENED_CACHED, OPENED_NONE, MADE, CLOSED, CLOSED_WRITTEN, SINCE_START };

static const char *const since_start[SINCE_START] = {
	"opened for the first time", "opened again", "opened again to go through its cache",
	"not there to open", "made", "closed as they were",
	"closed after they were written",
};

static struct counted files[SINCE_START];
/* The files that were opened, by the host's number for each, and the open ones that were written. */
static DEFINE_XARRAY(opened_files);
static DEFINE_XARRAY(written_files);

static void count_opened(long answer, unsigned long id, unsigned long how, u64 began)
{
	unsigned int what = OPENED_NONE;

	if (!answer && !xa_store(&opened_files, id, xa_mk_value(1), GFP_NOFS | __GFP_NOFAIL))
		what = OPENED;
	else if (!answer)
		what = how & HOSTED_DIRECT ? OPENED_AGAIN : OPENED_CACHED;
	count(&files[what], began, 0);
}

static void count_written(unsigned long open)
{
	if (!xa_load(&written_files, open))
		xa_store(&written_files, open, xa_mk_value(1), GFP_NOFS | __GFP_NOFAIL);
}

void data_test_say(void)
{
	unsigned int what;

	for (what = 0; what < SINCE_START; what++)
		pr_info("hosted_spent: the host's files %s: %lld in %lld us, %lld us at most\n", since_start[what],
			atomic64_read(&files[what].times), atomic64_read(&files[what].took) / NSEC_PER_USEC,
			atomic64_read(&files[what].longest) / NSEC_PER_USEC);
}

static void count_call(int part, unsigned int kind, unsigned long open, u64 began, unsigned long bytes)
{
	if (part >= 0)
		count(&parts[part].calls[open >= READ_ONCE(first_file)][kind], began, bytes);
}

/* A call that began in one part counts for that one. */
#define COUNTED(kind, open, bytes, call) ({				\
	int part = READ_ONCE(counting);					\
	u64 began = part < 0 ? 0 : ktime_get_ns();			\
	u64 since = hosted_spent_now();					\
	long answer = real->call;					\
									\
	hosted_waits_host(kinds[kind], since);				\
	count_call(part, kind, open, began, bytes);			\
	answer;								\
})

static long count_open(unsigned long folder, const char *path, unsigned long length, unsigned long how,
		       struct hosted_about *about, unsigned long *open)
{
	u64 began = ktime_get_ns();
	long answer = COUNTED(OPEN, ULONG_MAX, 0, file_open(folder, path, length, how, about, open));

	count_opened(answer, answer ? 0 : about->id, how, began);
	if (!answer && READ_ONCE(first_file) == ULONG_MAX)
		cmpxchg(&first_file, ULONG_MAX, *open);
	if (!answer && !(how & HOSTED_DIRECT))
		xa_store(&cached_files, *open, xa_mk_value(1), GFP_NOFS | __GFP_NOFAIL);
	return answer;
}

static long count_make(unsigned long folder, const char *path, unsigned long length, unsigned long kind,
		       struct hosted_about *about)
{
	u64 began = ktime_get_ns();
	long answer = COUNTED(MAKE, ULONG_MAX, 0, file_make(folder, path, length, kind, about));

	count(&files[MADE], began, 0);
	return answer;
}

static void count_close(unsigned long open)
{
	int part = READ_ONCE(counting);
	bool written = xa_erase(&written_files, open);
	u64 began = ktime_get_ns();

	/* The number may be another file's as soon as it is closed. */
	xa_erase(&cached_files, open);
	real->file_close(open);
	count(&files[written ? CLOSED_WRITTEN : CLOSED], began, 0);
	count_call(part, CLOSE, open, began, 0);
}

static long count_about(unsigned long open, struct hosted_about *about)
{
	return COUNTED(ABOUT, open, 0, file_about(open, about));
}

static long count_read(unsigned long open, unsigned long at, char *bytes, unsigned long length)
{
	return COUNTED(READ_IT, open, length, file_read(open, at, bytes, length));
}

static long count_write(unsigned long open, unsigned long at, const char *bytes, unsigned long length)
{
	if (READ_ONCE(full) && open >= READ_ONCE(first_file))
		return -ENOSPC;
	count_written(open);
	return COUNTED(xa_load(&cached_files, open) ? CACHED : WRITE_IT, open, length,
		       file_write(open, at, bytes, length));
}

static long count_resize(unsigned long open, unsigned long size)
{
	count_written(open);
	return COUNTED(RESIZE, open, 0, file_resize(open, size));
}

/* How many of the `length` bytes from byte `at` of the host's file are in no hole. */
static unsigned long bytes_there(unsigned long open, unsigned long at, unsigned long length)
{
	unsigned long end = at + length, there = 0;

	while (at < end) {
		unsigned long past = end;
		long hole = real->file_hole(open, at, end - at, &past);

		if (hole < 0)
			return there + end - at;
		there += hole - at;
		if (past <= at)
			break;
		at = past;
	}
	return there;
}

static long count_clear(unsigned long open, unsigned long at, unsigned long length)
{
	int part = READ_ONCE(counting);

	if (part >= 0 && open < READ_ONCE(first_file)) {
		unsigned int one = atomic_inc_return(&parts[part].clears) - 1;
		unsigned long had = bytes_there(open, at, length), piece = real->cleared_as_one;

		if (!had)
			atomic_inc(&parts[part].empty);
		if (piece > PAGE_SIZE && round_up(at, piece) + piece > at + length)
			atomic_inc(&parts[part].vain);

		if (one < CLEARS) {
			parts[part].cleared[one].open = open;
			parts[part].cleared[one].at = at;
			parts[part].cleared[one].length = length;
			parts[part].cleared[one].had = had;
		}
	}
	return COUNTED(CLEAR, open, length, file_clear(open, at, length));
}

static long count_skip(unsigned long open, unsigned long from, unsigned long at, unsigned long length)
{
	return COUNTED(SKIP, open, 0, file_skip(open, from, at, length));
}

static long count_hole(unsigned long open, unsigned long at, unsigned long length, unsigned long *past)
{
	int part = READ_ONCE(counting);
	long hole = COUNTED(HOLE, open, 0, file_hole(open, at, length, past));

	if (part >= 0 && open < READ_ONCE(first_file) && hole >= 0 && hole == at && *past >= at + length)
		atomic_inc(&parts[part].nothing);
	return hole;
}

static long count_sync(unsigned long open)
{
	return COUNTED(SYNC_IT, open, 0, file_sync(open));
}

/* Counts `call`, which is about `length` bytes of programs' memory. Any lock may be held. */
#define COUNTED_MEMORY(kind, length, call) do {				\
	int part = READ_ONCE(counting);					\
	u64 began = part < 0 ? 0 : ktime_get_ns();			\
									\
	call;								\
	if (part >= 0)							\
		count(&parts[part].memory[kind], began, length);	\
} while (0)

static unsigned long count_copied(unsigned long to, unsigned long from, unsigned long thread)
{
	unsigned long done;

	COUNTED_MEMORY(COPIED, PAGE_SIZE, done = real->page_copy(to, from, thread));
	return done;
}

static unsigned long count_copied_for(unsigned long to, unsigned long from, unsigned long space)
{
	unsigned long done;

	COUNTED_MEMORY(COPIED, PAGE_SIZE, done = real->page_copy_for(to, from, space));
	return done;
}

static unsigned long count_reached(unsigned long at, void *bytes, unsigned long length, unsigned long write)
{
	unsigned long done;

	COUNTED_MEMORY(REACHED, length, done = real->page_reach(at, bytes, length, write));
	return done;
}

static void count_locked(unsigned long space, unsigned long guest, unsigned long pages)
{
	COUNTED_MEMORY(LOCKED, pages << PAGE_SHIFT, real->space_read_only(space, guest, pages));
}

static unsigned long count_committed(unsigned long at, unsigned long length)
{
	unsigned long done;

	COUNTED_MEMORY(COMMITTED, length, done = real->memory_commit(at, length));
	return done;
}

static void count_freed(unsigned long at, unsigned long pages)
{
	COUNTED_MEMORY(FREED, pages << PAGE_SHIFT, real->page_drop(at, pages));
}

static unsigned long count_saved(unsigned long thread, unsigned long at, unsigned long capacity,
				 unsigned long *features)
{
	unsigned long length;

	COUNTED_MEMORY(SAVED, 0, length = real->guest_extended(thread, at, capacity, features));
	return length;
}

static unsigned long count_loaded(unsigned long thread, unsigned long at, unsigned long length)
{
	unsigned long done;

	COUNTED_MEMORY(LOADED, length, done = real->guest_set_extended(thread, at, length));
	return done;
}

static void count_shown(unsigned long space, unsigned long guest, unsigned long pages, unsigned long at,
			unsigned int access)
{
	COUNTED_MEMORY(SHOWN, pages << PAGE_SHIFT, real->space_map(space, guest, pages, at, access));
}

static void count_hidden(unsigned long space, unsigned long guest, unsigned long pages)
{
	COUNTED_MEMORY(HIDDEN, 0, real->space_unmap(space, guest, pages));
}

static void count_brought(unsigned long at, unsigned long thread)
{
	COUNTED_MEMORY(BROUGHT, PAGE_SIZE, real->page_bring(at, thread));
}

static void count_rested(unsigned long at, unsigned long length)
{
	COUNTED_MEMORY(RESTED, length, real->page_rest(at, length));
}

static void count_let_go(unsigned long at, unsigned long length)
{
	COUNTED_MEMORY(LET_GO, length, real->file_rest(at, length));
}

static void count_settled(unsigned long space)
{
	COUNTED_MEMORY(SETTLED, 0, real->space_settle(space));
}

/* The kernel lets go of one that the host has ended already as well. The host said then what becomes of its queue. */
static unsigned long count_ends(unsigned long space, unsigned long shared)
{
	unsigned long free = real->space_close(space, shared), flags;
	void *was;

	xa_lock_irqsave(&ended, flags);
	was = __xa_erase(&ended, space);
	xa_unlock_irqrestore(&ended, flags);
	return was ? xa_to_value(was) : free;
}

/*
 * The host ends the process of the task `number`. What is in that process's memory is not brought first, and no
 * file system or anything else is told: that is all the kernel knows of one that the host's user ended.
 */
static int end_process(pid_t number)
{
	struct task_struct *task = find_get_task_by_vpid(number);
	struct mm_struct *mm = task ? get_task_mm(task) : NULL;
	unsigned long space;
	int error = -ESRCH;

	if (task)
		put_task_struct(task);
	if (!mm)
		return error;
	space = mm->context.space;
	/* The kernel cannot let go of it itself for as long as this has its memory. Each is ended once. */
	if (space)
		error = xa_insert_irq(&ended, space, xa_mk_value(0), GFP_KERNEL);
	if (space && !error)
		xa_store_irq(&ended, space, xa_mk_value(real->space_close(space, 0)), GFP_KERNEL);
	mmput(mm);
	return error;
}

static void commit_begins(void *data, journal_t *journal, transaction_t *commit)
{
	WRITE_ONCE(commit_began, ktime_get_ns());
}

static void commit_done(void *data, dev_t dev, tid_t tid, struct transaction_run_stats_s *stats)
{
	int part = READ_ONCE(counting);

	if (part < 0)
		return;
	count(&parts[part].commits, READ_ONCE(commit_began), 0);
	atomic64_add(stats->rs_blocks_logged, &parts[part].blocks);
}

static void keep_begins(void *data, struct inode *inode, loff_t at, loff_t length, int mode)
{
	if (READ_ONCE(counting) >= 0 && !cmpxchg(&keeps_room, NULL, current))
		keep_began = ktime_get_ns();
}

static void keep_done(void *data, struct inode *inode, loff_t at, unsigned int blocks, int error)
{
	int part = READ_ONCE(counting);
	u64 began = keep_began;

	/* One that was asked for beside another is counted without a time. */
	if (READ_ONCE(keeps_room) == current)
		smp_store_release(&keeps_room, NULL);
	else
		began = ktime_get_ns();
	if (part >= 0)
		count(&parts[part].kept, began, 0);
}

void data_test_ways(enum data_way way)
{
	int part = READ_ONCE(counting);

	if (part >= 0)
		count(&parts[part].ways[way], ktime_get_ns(), 0);
}

static void count_run(unsigned long thread, unsigned long *registers, unsigned long set, struct hosted_left *left)
{
	int part = READ_ONCE(counting);

	if (part < 0 || READ_ONCE(watched) != current) {
		real->guest_run(thread, registers, set, left);
		return;
	}
	if (faulted)
		count(&parts[part].program[HANDLED], faulted_since, 0);
	faulted = false;
	if (!runs)
		runs_since = ktime_get_ns();
	real->guest_run(thread, registers, set, left);
	/* It was let go to run by itself, or an interrupt came: the run is not over. */
	runs = left->reason == HOSTED_LEFT_AWAY || left->reason == HOSTED_LEFT_INTERRUPT;
	if (left->reason == HOSTED_LEFT_SYSCALL)
		count(&parts[part].program[ASKED], runs_since, 0);
	if (left->reason != HOSTED_LEFT_MEMORY)
		return;
	count(&parts[part].program[LEFT], runs_since, 0);
	faulted = true;
	faulted_since = ktime_get_ns();
}

/* What a page of a file costs that is encrypted and decrypted, with nothing else done to it. */
#define CIPHERED 2000
static struct {
	char name[CRYPTO_MAX_ALG_NAME];
	/* Nanoseconds for a page. */
	u64 encrypts, decrypts;
} cipher;

static u64 cipher_took(struct crypto_sync_skcipher *with, struct page *page, bool encrypts, int *error)
{
	SYNC_SKCIPHER_REQUEST_ON_STACK(request, with);
	struct scatterlist list;
	u64 began = ktime_get_ns();
	unsigned int i;

	/* As fscrypt_crypt_data_unit() does it, and hosted_data with it. */
	for (i = 0; !*error && i < CIPHERED; i++) {
		__le64 place[2] = { cpu_to_le64(i) };

		skcipher_request_set_callback(request, CRYPTO_TFM_REQ_MAY_BACKLOG | CRYPTO_TFM_REQ_MAY_SLEEP,
					      NULL, NULL);
		sg_init_table(&list, 1);
		sg_set_page(&list, page, PAGE_SIZE, 0);
		skcipher_request_set_crypt(request, &list, &list, PAGE_SIZE, place);
		*error = encrypts ? crypto_skcipher_encrypt(request) : crypto_skcipher_decrypt(request);
		cond_resched();
	}
	return div_u64(ktime_get_ns() - began, CIPHERED);
}

static int cipher_measure(void)
{
	struct crypto_sync_skcipher *with = crypto_alloc_sync_skcipher("xts(aes)", 0, 0);
	struct page *page;
	u8 key[64];
	int error;

	if (IS_ERR(with))
		return PTR_ERR(with);
	page = alloc_page(GFP_KERNEL | __GFP_ZERO);
	/* Any key will do whose halves are not the same. */
	for (error = 0; error < sizeof(key); error++)
		key[error] = error;
	error = page ? crypto_sync_skcipher_setkey(with, key, sizeof(key)) : -ENOMEM;
	if (!error)
		cipher.encrypts = cipher_took(with, page, true, &error);
	if (!error)
		cipher.decrypts = cipher_took(with, page, false, &error);
	if (!error)
		strscpy(cipher.name, crypto_skcipher_driver_name(&with->base));
	if (page)
		__free_page(page);
	crypto_free_sync_skcipher(with);
	return error;
}

static void show_one(struct seq_file *to, const char *name, struct counted *of)
{
	if (!atomic64_read(&of->times))
		return;
	seq_printf(to, " %s %lld", name, atomic64_read(&of->times));
	if (atomic64_read(&of->bytes))
		seq_printf(to, " of %lld KiB", atomic64_read(&of->bytes) >> 10);
	seq_printf(to, " %lld us (%lld)", atomic64_read(&of->took) / NSEC_PER_USEC,
		   atomic64_read(&of->longest) / NSEC_PER_USEC);
}

static int calls_show(struct seq_file *to, void *data)
{
	unsigned int i, files, kind;

	for (i = 0; i < PARTS; i++) {
		struct part *part = &parts[i];

		seq_printf(to, "%u: commits %lld of %lld blocks %lld us (%lld)", i,
			   atomic64_read(&part->commits.times), atomic64_read(&part->blocks),
			   atomic64_read(&part->commits.took) / NSEC_PER_USEC,
			   atomic64_read(&part->commits.longest) / NSEC_PER_USEC);
		for (files = 0; files < 2; files++) {
			seq_puts(to, files ? ", files:" : ", disk:");
			for (kind = 0; kind < KINDS; kind++)
				show_one(to, kinds[kind], &part->calls[files][kind]);
		}
		seq_printf(to, ", nothing: %d", atomic_read(&part->nothing));
		/* Each as <open file>:<where, KiB>+<how much, KiB>=<how much of that was there, KiB>. */
		if (atomic_read(&part->clears))
			seq_printf(to, ", cleared: empty %d vain %d", atomic_read(&part->empty),
				   atomic_read(&part->vain));
		for (kind = 0; kind < min(atomic_read(&part->clears), CLEARS); kind++)
			seq_printf(to, " %lu:%lu+%lu=%lu", part->cleared[kind].open, part->cleared[kind].at >> 10,
				   part->cleared[kind].length >> 10, part->cleared[kind].had >> 10);
		seq_puts(to, ", memory:");
		for (kind = 0; kind < MEMORY; kind++)
			show_one(to, memory[kind], &part->memory[kind]);
		seq_puts(to, ", ext4:");
		show_one(to, "kept", &part->kept);
		seq_puts(to, ", faults:");
		for (kind = 0; kind < WAYS; kind++)
			show_one(to, ways[kind], &part->ways[kind]);
		seq_puts(to, ", program:");
		for (kind = 0; kind < PROGRAM; kind++)
			show_one(to, program[kind], &part->program[kind]);
		seq_putc(to, '\n');
	}
	if (cipher.name[0])
		seq_printf(to, "cipher %s: a page encrypted %llu ns, decrypted %llu ns\n", cipher.name,
			   cipher.encrypts, cipher.decrypts);
	return 0;
}

static int calls_open(struct inode *inode, struct file *file)
{
	return single_open(file, calls_show, NULL);
}

static ssize_t calls_write(struct file *file, const char __user *from, size_t length, loff_t *at)
{
	char digit;

	if (!length || get_user(digit, from))
		return -EFAULT;
	if (digit == 'c')
		return cipher_measure() ?: length;
	if (digit == 'e') {
		int number, error = kstrtoint_from_user(from + 1, length - 1, 10, &number);

		return error ?: end_process(number) ?: length;
	}
	WRITE_ONCE(full, digit == 'n');
	WRITE_ONCE(few, digit == 'm');
	WRITE_ONCE(keeps, digit == 'k');
	/* This is a system call of whoever is watched from here on: its next run is a new one. */
	faulted = false;
	runs = false;
	WRITE_ONCE(watched, current);
	if (digit == '0' + ANEW)
		memset(&parts[ANEW], 0, sizeof(parts[ANEW]));
	WRITE_ONCE(counting, digit >= '0' && digit < '0' + PARTS ? digit - '0' : -1);
	return length;
}

static const struct proc_ops calls_ops = {
	.proc_open	= calls_open,
	.proc_read	= seq_read,
	.proc_write	= calls_write,
	.proc_lseek	= seq_lseek,
	.proc_release	= single_release,
};

static int __init calls_init(void)
{
	int error = register_trace_jbd2_start_commit(commit_begins, NULL) ?:
		    register_trace_jbd2_run_stats(commit_done, NULL) ?:
		    register_trace_ext4_fallocate_enter(keep_begins, NULL) ?:
		    register_trace_ext4_fallocate_exit(keep_done, NULL);

	if (error)
		return error;
	real = hosted_host;
	counter = *real;
	counter.file_open = count_open;
	counter.file_make = count_make;
	counter.file_close = count_close;
	counter.file_about = count_about;
	counter.file_read = count_read;
	counter.file_write = count_write;
	counter.file_resize = count_resize;
	counter.file_clear = count_clear;
	counter.file_skip = count_skip;
	counter.file_hole = count_hole;
	counter.file_sync = count_sync;
	counter.page_copy = count_copied;
	counter.page_copy_for = count_copied_for;
	counter.page_reach = count_reached;
	counter.space_read_only = count_locked;
	counter.memory_commit = count_committed;
	counter.page_drop = count_freed;
	counter.guest_extended = count_saved;
	counter.guest_set_extended = count_loaded;
	counter.space_map = count_shown;
	counter.space_unmap = count_hidden;
	counter.page_bring = count_brought;
	counter.page_rest = count_rested;
	counter.file_rest = count_let_go;
	counter.space_settle = count_settled;
	counter.space_close = count_ends;
	counter.guest_run = count_run;
	/* Another processor may read it from here on. */
	smp_store_release(&hosted_host, &counter);
	return proc_create("hosted_data_calls", 0600, NULL, &calls_ops) ? 0 : -ENOMEM;
}
late_initcall(calls_init);
