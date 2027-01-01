// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Files of the host whose pages the kernel uses as they are in the host's cache.
 *
 * The host shows the pages 64 KiB at a time (places.c), when the first of them is asked for, and
 * they stay shown until the file is not used any more or the guest comes to rest: nobody says when
 * the last use of one is over, and the memory is the host's cache, which it takes back without
 * asking. What stays is the records of the pages, those of the files that had them, and the host's
 * of what it shows. So when nobody looks at the guest any more, the pieces go of which no program
 * has a page (hosted_pieces_rest()), in the way that is told of below. They are shown again when
 * they are next asked for.
 *
 * What a file holds may come to the host's disk only once somebody asks for it, a piece at a time
 * (file_comes). Whoever needs a piece that is not there sleeps until the host says that it came or that it
 * does not (HOSTED_IRQ_PIECES), and can be ended meanwhile. It has no lock of the file's then, so nobody
 * else waits for that piece who does not need it. A program's page fault has the lock of its address space,
 * which every other thread of it may need: the fault ends without the piece, lets go of the lock, waits,
 * and is made once more, as for a page of any file that has to be read first.
 *
 * Such a piece may also go again (pieces_go), when the host wants the room. Whoever is about to use a piece says
 * so in its own task first (struct pieces_use), until dax_read_unlock() or the end of the fault. A piece that is
 * to go is marked, and stays when a task says that it uses it. Else it is taken from every program that has it
 * and from the kernel's records of the files. Whoever finds it marked meanwhile takes the mark away and uses it:
 * the piece stays, and nobody waits for one that goes.
 *
 * A write that finds the host's volume full waits here until pieces made room for it (hosted_make_room()), with
 * whatever locks its file system has. So the work that takes pieces away waits for nothing that such a write
 * may have, nor for memory, which may be had only once something is written:
 *
 *  - It has a worker of its own, and what it writes down is there from the start.
 *  - It waits for no task that uses a piece: one may be about to write to a page of its own that needs room.
 *  - It takes the lock of a file and that of showing only when nobody has them. The piece stays then.
 *  - It finds the files in a list of its own, and not by their file systems, whose locks who unmounts one has
 *    until everything is written.
 *  - The locks that it does wait for, of its lists, of a file's mappings and of a program's tables, are of tasks
 *    that wait for nobody's write while they have them.
 */

#define pr_fmt(fmt) "hosted_file: " fmt

#include <linux/atomic.h>
#include <linux/dax.h>
#include <linux/err.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/hashtable.h>
#include <linux/magic.h>
#include <linux/minmax.h>
#include <linux/math64.h>
#include <linux/mm.h>
#include <linux/pagemap.h>
#include <linux/printk.h>
#include <linux/rcupdate.h>
#include <linux/sched/signal.h>
#include <linux/slab.h>
#include <linux/timekeeping.h>
#include <linux/wait.h>
#include <linux/workqueue.h>

#include <asm/host.h>
#include <asm/spent.h>
#include <asm/tlbflush.h>

#include "dax-offsets.h"
#include "pieces.h"
#include "places.h"

/* How often the host said that a piece came or did not, and who waits for the next time. */
static atomic_t pieces_told;
static DECLARE_WAIT_QUEUE_HEAD(pieces_wait);

void hosted_pieces_interrupt(void)
{
	atomic_inc(&pieces_told);
	wake_up_all(&pieces_wait);
}

/* On the word of a piece in `shown`: it is to go, and a program used it today. */
#define GOES	XA_MARK_1
#define USED	XA_MARK_2

/* The files whose pieces can go, by their numbers. */
static DEFINE_XARRAY_ALLOC(coming);
/* Which piece is in each place, of such a file: the file's number and the piece's. */
static DEFINE_XARRAY(placed);
#define FILE_SHIFT	32

/* Held by who adds or removes such a file, and by the work that takes pieces away. */
static DEFINE_MUTEX(coming_lock);
static struct workqueue_struct *goes_queue;

/* Which of a task's words says that it uses a piece: a read has one until the next, and in the middle of it may
 * handle a fault, and either may read the disk itself. */
enum { USE_READ, USE_FAULT, USE_DISK };

/* The task is about to look for these pieces, and uses them if they are there. */
static void use_begin(unsigned int word, struct pieces *pieces, unsigned long first, unsigned long last)
{
	struct pieces_use *use = &current->thread.pieces_uses[word];

	WRITE_ONCE(use->first, first);
	WRITE_ONCE(use->last, last);
	WRITE_ONCE(use->pieces, pieces);
	/* Before it is looked whether they are to go (uses_keep()). */
	smp_mb();
}

static void use_end(unsigned int word)
{
	/* After the last access to what it used. */
	smp_store_release(&current->thread.pieces_uses[word].pieces, NULL);
}

static unsigned int use_word(void)
{
	return current->thread.pieces_fault ? USE_FAULT : USE_READ;
}

/* Those of the marked pieces stay that some task uses, or is about to. */
static void uses_keep(struct pieces *pieces)
{
	struct task_struct *process, *task;
	unsigned int word;

	/* After they were marked (use_begin()). */
	smp_mb();
	rcu_read_lock();
	for_each_process_thread(process, task) {
		for (word = 0; word < ARRAY_SIZE(task->thread.pieces_uses); word++) {
			struct pieces_use *use = &task->thread.pieces_uses[word];
			unsigned long number, last;

			if (smp_load_acquire(&use->pieces) != pieces)
				continue;
			/* Of a task that changes them just now they may be of two pieces: it sees the mark itself. */
			last = min(READ_ONCE(use->last), pieces->pages / PIECE_PAGES);
			for (number = READ_ONCE(use->first); number <= last; number++)
				xa_clear_mark(&pieces->shown, number, GOES);
		}
	}
	rcu_read_unlock();
}

/* What a task that handles a fault found missing, and asked for. */
struct pieces_wanted {
	struct pieces *pieces;
	u64 at, length;
	unsigned long asked;
};

/*
 * Whether these bytes are there: 1, or 0 when some are asked for now, or an error. `away` says that some cannot
 * come now, as the computer has no connection.
 */
static int pieces_look(struct pieces *pieces, u64 at, u64 length, unsigned long *asked, bool *away)
{
	u64 began = hosted_spent_now();
	long ready = hosted_host->file_ready(pieces->open, at, length, asked);

	if (away)
		*away = ready == -EAGAIN;
	if (ready == -EAGAIN)
		return 0;
	if (ready > 1)
		hosted_spent_compared(ready - 1, began);
	return ready > 0 ? 1 : ready;
}

/* Tells the host's user which program waits for a connection. Whether they have it ended. */
static bool pieces_waits(struct pieces *pieces, unsigned long how)
{
	char name[TASK_COMM_LEN];

	get_task_comm(name, current->group_leader);
	if (READ_ONCE(current->signal->tty))
		how |= HOSTED_WAITS_TERMINAL;
	return hosted_host->file_waits(pieces->open, task_tgid_nr(current), task_tgid_vnr(current), how, name) > 0;
}

static int pieces_await(struct pieces *pieces, u64 at, u64 length, unsigned long asked)
{
	/* A thread of the kernel's own is no program that the user knows, or could end. */
	bool of_user = !(current->flags & (PF_KTHREAD | PF_USER_WORKER)), waits = false, away;
	int error;

	might_sleep();
	for (;;) {
		/* Read before the host looks at the file: what it tells of later is counted after this. */
		int told = atomic_read_acquire(&pieces_told);
		int ready = pieces_look(pieces, at, length, &asked, &away);

		if (ready) {
			error = ready < 0 ? ready : 0;
			break;
		}
		if (of_user && (away || waits)) {
			bool ends = pieces_waits(pieces, waits ? 0 : HOSTED_WAITS_BEGINS);

			waits = true;
			if (ends)
				do_send_sig_info(SIGKILL, SEND_SIG_PRIV, current, PIDTYPE_TGID);
		}
		if (wait_event_killable(pieces_wait, atomic_read(&pieces_told) != told)) {
			error = -EINTR;
			break;
		}
	}
	if (waits)
		pieces_waits(pieces, HOSTED_WAITS_ENDS);
	return error;
}

int pieces_ready(struct pieces *pieces, u64 at, u64 length)
{
	return pieces->come ? pieces_await(pieces, at, length, 0) : 0;
}

int pieces_use(struct pieces *pieces, u64 at, u64 length)
{
	unsigned long asked = 0;
	int ready;

	if (!pieces->come || !length)
		return 0;
	use_begin(USE_DISK, pieces, at >> PIECE_SHIFT, (at + length - 1) >> PIECE_SHIFT);
	ready = pieces_look(pieces, at, length, &asked, NULL);
	if (ready > 0)
		return 0;
	use_end(USE_DISK);
	return ready ?: -EAGAIN;
}

void pieces_use_end(struct pieces *pieces)
{
	if (pieces->come)
		use_end(USE_DISK);
}

int pieces_go_again(struct pieces *pieces)
{
	int error;

	mutex_lock(&coming_lock);
	error = xa_alloc(&coming, &pieces->id, pieces, xa_limit_31b, GFP_KERNEL);
	pieces->go = !error;
	mutex_unlock(&coming_lock);
	return error;
}

int pieces_come(struct pieces *pieces)
{
	mutex_lock(&coming_lock);
	if (!goes_queue)
		goes_queue = alloc_workqueue("hosted_pieces", WQ_MEM_RECLAIM | WQ_UNBOUND, 1);
	pieces->come = goes_queue;
	mutex_unlock(&coming_lock);
	return pieces->come ? 0 : -ENOMEM;
}

/* A program used the piece, which is told once a day. `ends` says that it had it in its memory and ends. */
static void piece_note(struct pieces *pieces, unsigned long number, bool ends)
{
	u32 day = div_u64(ktime_get_real_seconds(), 86400);

	if (READ_ONCE(pieces->day) != day) {
		mutex_lock(&pieces->showing);
		if (pieces->day != day) {
			unsigned long at;
			void *entry;

			xa_for_each_marked(&pieces->shown, at, entry, USED)
				xa_clear_mark(&pieces->shown, at, USED);
			WRITE_ONCE(pieces->day, day);
		}
		mutex_unlock(&pieces->showing);
	}
	/* What was shown since a program ended last the host tells of now, with a piece that it may know already. */
	if (xa_get_mark(&pieces->shown, number, USED) && !(ends && READ_ONCE(pieces->untold)))
		return;
	xa_set_mark(&pieces->shown, number, USED);
	WRITE_ONCE(pieces->untold, !ends);
	hosted_host->file_used(pieces->open, number, ends);
}

void pieces_start(struct pieces *pieces, unsigned long open, unsigned long pages,
		  const char *name)
{
	pieces->open = open;
	pieces->pages = pages;
	pieces->name = name;
	pieces->go = false;
	pieces->come = false;
	pieces->day = 0;
	pieces->untold = false;
	xa_init(&pieces->shown);
	mutex_init(&pieces->showing);
}

/* Has the host show piece `number`, and returns its place, or an error. */
static long piece_show(struct pieces *pieces, unsigned long number)
{
	long place = place_take();
	long shown;
	int error;

	if (place < 0) {
		pr_err_ratelimited("%s: no place to show bytes %lu to %lu of its file in: %ld\n",
				   pieces->name, number << PIECE_SHIFT,
				   (number + 1) << PIECE_SHIFT, place);
		return place;
	}
	shown = hosted_host->file_show(pieces->open, (unsigned long)pieces,
				       number << PIECE_SHIFT, place_at(place), false);
	if (shown <= 0) {
		pr_err_ratelimited("%s: the host does not show bytes %lu to %lu of its file: %ld\n",
				   pieces->name, number << PIECE_SHIFT,
				   (number + 1) << PIECE_SHIFT, shown);
		place_give(place);
		return shown ?: -EIO;
	}
	error = -EIO;
	/* Less than the file had when it was opened: somebody else made it shorter. */
	if (shown >> PAGE_SHIFT >= min(PIECE_PAGES, pieces->pages - number * PIECE_PAGES))
		error = pieces->go ? xa_err(xa_store(&placed, place, xa_mk_value((unsigned long)pieces->id << FILE_SHIFT |
										   number), GFP_NOFS)) : 0;
	else
		pr_err_ratelimited("%s: the host shows %ld bytes from byte %lu of its file, fewer than it had there\n",
				   pieces->name, shown, number << PIECE_SHIFT);
	if (!error)
		error = xa_err(xa_store(&pieces->shown, number, xa_mk_value(place), GFP_NOFS));
	if (error) {
		if (pieces->go)
			xa_erase(&placed, place);
		hosted_host->file_hide(place_at(place));
		place_give(place);
		return error;
	}
	return place;
}

/* Where the piece is shown, or -ENOENT. One that is to go stays, as somebody uses it. */
static long piece_known(struct pieces *pieces, unsigned long number)
{
	void *entry = xa_load(&pieces->shown, number);

	if (entry && pieces->go && xa_get_mark(&pieces->shown, number, GOES)) {
		mutex_lock(&pieces->showing);
		entry = xa_load(&pieces->shown, number);
		if (entry)
			xa_clear_mark(&pieces->shown, number, GOES);
		mutex_unlock(&pieces->showing);
	}
	return entry ? xa_to_value(entry) : -ENOENT;
}

/* Has a piece of a file that comes be there, or says that a fault is to wait for it (-EAGAIN). */
static int piece_come(struct pieces *pieces, u64 at, u64 length)
{
	struct pieces_wanted *wanted = current->thread.pieces_wanted;
	unsigned long asked = 0;
	int ready;

	/* It uses none while it waits, which may be long. */
	use_end(use_word());
	if (!wanted)
		return pieces_ready(pieces, at, length);
	ready = pieces_look(pieces, at, length, &asked, NULL);
	if (ready)
		return min(ready, 0);
	*wanted = (struct pieces_wanted){ pieces, at, length, asked };
	return -EAGAIN;
}

static long piece_place(struct pieces *pieces, unsigned long number)
{
	u64 at = (u64)number << PIECE_SHIFT;
	u64 length = min((u64)SZ_64K, ((u64)pieces->pages << PAGE_SHIFT) - at);

	for (;;) {
		unsigned long asked = 0;
		bool is_new;
		int ready = 1;
		long place;

		if (pieces->go)
			use_begin(use_word(), pieces, number, number);
		place = piece_known(pieces, number);
		if (place != -ENOENT)
			return place;
		if (pieces->come) {
			int error = piece_come(pieces, at, length);

			if (error)
				return error;
			use_begin(use_word(), pieces, number, number);
		}
		mutex_lock(&pieces->showing);
		/* It may have gone since it came, and goes only with this lock held. */
		is_new = !xa_load(&pieces->shown, number);
		if (is_new && pieces->come)
			ready = pieces_look(pieces, at, length, &asked, NULL);
		if (is_new && ready > 0)
			place = piece_show(pieces, number);
		mutex_unlock(&pieces->showing);
		if (ready < 0)
			return ready;
		if (!is_new || !ready)
			continue;
		if (place >= 0 && pieces->come)
			piece_note(pieces, number, false);
		return place;
	}
}

long pieces_access(struct pieces *pieces, pgoff_t page, void **address, unsigned long *pfn)
{
	unsigned long within = page % PIECE_PAGES;
	unsigned long at;
	long place;

	if (page >= pieces->pages)
		return -ERANGE;
	place = piece_place(pieces, page / PIECE_PAGES);
	if (place < 0)
		return place;
	at = place_at(place) + (within << PAGE_SHIFT);
	if (address)
		*address = __va(at);
	if (pfn)
		*pfn = at >> PAGE_SHIFT;
	return min(PIECE_PAGES - within, pieces->pages - page);
}

void pieces_end(struct pieces *pieces)
{
	unsigned long number;
	void *entry;

	if (pieces->go) {
		/* Nobody is told to take a piece of it away from here on. */
		mutex_lock(&coming_lock);
		xa_erase(&coming, pieces->id);
		mutex_unlock(&coming_lock);
	}
	xa_for_each(&pieces->shown, number, entry) {
		if (pieces->go)
			xa_erase(&placed, xa_to_value(entry));
		hosted_host->file_hide(place_at(xa_to_value(entry)));
		place_give(xa_to_value(entry));
	}
	xa_destroy(&pieces->shown);
}

/* What the page `pfn` is of: the file, which is there as long as somebody has its page, and the piece. */
static struct pieces *piece_of(unsigned long pfn, unsigned long *number)
{
	unsigned long at = pfn << PAGE_SHIFT, first = place_at(0);
	void *entry = at >= first ? xa_load(&placed, (at - first) >> PIECE_SHIFT) : NULL;

	if (!entry)
		return NULL;
	*number = xa_to_value(entry) & ((1UL << FILE_SHIFT) - 1);
	return xa_load(&coming, xa_to_value(entry) >> FILE_SHIFT);
}

/* How much of a mapping is looked at for a page that the program used: it used another part of the file then. */
#define LOOKED_AT	(2UL << 20)

/*
 * A program had files in its memory. One page of each mapping says which package the file is of: the host lays
 * a package's files together, and no two in one piece.
 */
void hosted_pieces_exit(struct mm_struct *mm)
{
	struct vm_area_struct *vma;
	VMA_ITERATOR(all, mm, 0);

	if (!READ_ONCE(goes_queue))
		return;
	mmap_read_lock(mm);
	for_each_vma(all, vma) {
		unsigned long at = vma->vm_start, end = min(vma->vm_end, at + LOOKED_AT), number;
		struct pieces *pieces = NULL;

		if (!vma->vm_file || !IS_DAX(file_inode(vma->vm_file)))
			continue;
		for (; at < end && !pieces; at += PAGE_SIZE) {
			unsigned long pfn = hosted_page_number(mm, at);

			pieces = pfn ? piece_of(pfn, &number) : NULL;
		}
		if (pieces && pieces->come)
			piece_note(pieces, number, true);
	}
	mmap_read_unlock(mm);
}

/* -------- room on a full volume -------- */

/* One asks the host at a time, and whoever comes meanwhile tries its write again after that. */
static DEFINE_MUTEX(room_lock);
static unsigned long rooms_made;

/*
 * The host's volume is full, as a write to its file `open`, or one in its folder `folder` when `open` is 0, was
 * told since rooms_made was `seen`. Whether pieces of files went, for some `bytes` at least: the write is to be
 * made again then. When there is nothing that could go, no time passes.
 *
 * The caller may have any lock but those of this file, and be the one who frees memory.
 */
static bool hosted_make_room(unsigned long open, unsigned long folder, u64 bytes, unsigned long seen)
{
	long ticket, answer = 0;
	bool made;

	if (xa_empty(&coming))
		return false;
	might_sleep();
	mutex_lock(&room_lock);
	made = rooms_made != seen;
	if (!made) {
		ticket = hosted_host->room_want(open, folder, bytes);
		while (ticket > 0 && !answer) {
			/* As in pieces_await(). */
			int told = atomic_read_acquire(&pieces_told);

			answer = hosted_host->room_made(ticket);
			if (!answer)
				wait_event(pieces_wait, atomic_read(&pieces_told) != told);
		}
		made = answer > 0;
		if (made)
			WRITE_ONCE(rooms_made, rooms_made + 1);
	}
	mutex_unlock(&room_lock);
	return made;
}

#define WITH_ROOM(open, folder, bytes, call)						\
({											\
	unsigned long __seen;								\
	long __answer;									\
											\
	do {										\
		__seen = READ_ONCE(rooms_made);						\
		__answer = (call);							\
	} while ((__answer == -ENOSPC || __answer == -EDQUOT) &&			\
		 hosted_make_room(open, folder, bytes, __seen));			\
	__answer;									\
})

long hosted_file_write(unsigned long open, unsigned long at, const char *bytes, unsigned long length)
{
	unsigned long done = 0;
	long put;

	/* The host writes as much as there is room for, and says that there is none the next time. */
	do {
		put = WITH_ROOM(open, 0, length - done,
				hosted_host->file_write(open, at == HOSTED_END ? at : at + done, bytes + done,
							length - done));
		if (put <= 0)
			return done ?: put;
		done += put;
	} while (done < length);
	return done;
}

long hosted_file_reserve(unsigned long open, unsigned long at, unsigned long length)
{
	return WITH_ROOM(open, 0, length, hosted_host->file_reserve(open, at, length));
}

long hosted_file_fill(unsigned long open, unsigned long at, unsigned long length)
{
	return WITH_ROOM(open, 0, length, hosted_host->file_fill(open, at, length));
}

long hosted_file_skip(unsigned long open, unsigned long from, unsigned long at, unsigned long length)
{
	return WITH_ROOM(open, 0, length, hosted_host->file_skip(open, from, at, length));
}

long hosted_file_make(unsigned long folder, const char *path, unsigned long length, unsigned long kind,
		      struct hosted_about *about)
{
	return WITH_ROOM(0, folder, PAGE_SIZE, hosted_host->file_make(folder, path, length, kind, about));
}

long hosted_with_room(unsigned long folder, u64 bytes, long (*call)(void *), void *of)
{
	return WITH_ROOM(0, folder, bytes, call(of));
}

#ifdef CONFIG_FS_DAX
/* As upstream's, by which a read is done with the last piece it found (--wrap in the Makefile). */
void __real_dax_read_unlock(int id);
void __wrap_dax_read_unlock(int id);
void __wrap_dax_read_unlock(int id)
{
	/* What a fault found it has until its end. */
	if (!current->thread.pieces_fault)
		use_end(USE_READ);
	__real_dax_read_unlock(id);
}

static bool piece_goes(unsigned long pfn)
{
	unsigned long number;
	struct pieces *pieces = piece_of(pfn, &number);

	return pieces && xa_get_mark(&pieces->shown, number, GOES);
}

/*
 * The kernel counts in a page's record how many files have it (`share`), but keeps there which page it is of the
 * file while only one does (`index`), and leaves that behind as the file goes. The count would then be of files
 * that there are not. Nothing asks for that number of a page that a file is about to lose.
 */
static void entry_ends(struct address_space *mapping, unsigned long bits)
{
	struct folio *folio;

	if (bits & (DAX_ENTRY_ZERO | DAX_ENTRY_EMPTY))
		return;
	folio = page_folio(pfn_to_page(bits >> DAX_ENTRY_SHIFT));
	if (folio->mapping == mapping)
		folio->index = 0;
}

/*
 * The files that have pages of such pieces, or had: by where the kernel has each one's pages. There is one for each
 * library and program that ran, so what says so is small.
 */
struct noted {
	struct hlist_node among;
	struct address_space *mapping;
	struct rcu_head rcu;
};
static DEFINE_HASHTABLE(files, 9);
/* Held by the work that goes through them, and by who takes one away. */
static DEFINE_MUTEX(files_lock);
/* Held as one is added or taken away. */
static DEFINE_SPINLOCK(files_change);

static struct noted *file_find(struct address_space *mapping)
{
	struct noted *noted;

	hash_for_each_possible_rcu(files, noted, among, (unsigned long)mapping, lockdep_is_held(&files_change))
		if (noted->mapping == mapping)
			return noted;
	return NULL;
}

static bool file_is_noted(struct address_space *mapping)
{
	guard(rcu)();
	return file_find(mapping);
}

/* An inode loses all its pages, as it goes (--wrap in the Makefile). */
void __real_dax_break_layout_final(struct inode *inode);
void __wrap_dax_break_layout_final(struct inode *inode);
void __wrap_dax_break_layout_final(struct inode *inode)
{
	struct address_space *mapping = inode->i_mapping;
	unsigned long index;
	void *entry;

	if (dax_mapping(mapping) && file_is_noted(mapping)) {
		struct noted *noted;

		mutex_lock(&files_lock);
		spin_lock(&files_change);
		noted = file_find(mapping);
		hash_del_rcu(&noted->among);
		spin_unlock(&files_change);
		mutex_unlock(&files_lock);
		kfree_rcu(noted, rcu);
	}
	/* Every inode comes here. In any other file such an entry is what is left of a page that went, or a place in swap. */
	if (dax_mapping(mapping))
		xa_for_each(&mapping->i_pages, index, entry)
			if (xa_is_value(entry))
				entry_ends(mapping, xa_to_value(entry));
	__real_dax_break_layout_final(inode);
}

/* A fault is about to bring a page into the file. One that is not in the list only keeps its pieces. */
static void file_noted(struct address_space *mapping)
{
	struct noted *noted;

	if (xa_empty(&coming) || file_is_noted(mapping))
		return;
	noted = kmalloc(sizeof(*noted), GFP_NOFS | __GFP_NOWARN);
	if (!noted)
		return;
	noted->mapping = mapping;
	spin_lock(&files_change);
	/* Another thread's fault may have been first. */
	if (!file_find(mapping)) {
		hash_add_rcu(files, &noted->among, (unsigned long)mapping);
		noted = NULL;
	}
	spin_unlock(&files_change);
	kfree(noted);
}

/* Takes the pages of pieces that are to go from a file, and from every program that has them by it. */
static void file_leaves(struct address_space *mapping)
{
	unsigned long index;
	void *entry;

	/* Who brings a page into the file, or into a program's memory, has the lock shared. The piece stays then. */
	if (!down_write_trylock(&mapping->invalidate_lock))
		return;
	xa_for_each(&mapping->i_pages, index, entry) {
		unsigned long bits, pfn;

		if (!xa_is_value(entry))
			continue;
		bits = xa_to_value(entry);
		pfn = bits >> DAX_ENTRY_SHIFT;
		if (bits & (DAX_ENTRY_ZERO | DAX_ENTRY_EMPTY) || !piece_goes(pfn))
			continue;
		unmap_mapping_pages(mapping, index, 1, false);
		/* Somebody reads or writes it for another, or a pipe has it. */
		if (!page_ref_count(pfn_to_page(pfn))) {
			entry_ends(mapping, bits);
			dax_delete_mapping_entry(mapping, index);
		}
		cond_resched();
	}
	up_write(&mapping->invalidate_lock);
	/*
	 * An inode with pages is on no list of those that can go. Linux puts it there as the last page of its cache goes,
	 * but not for a page of a device. It is there still: who ends it waits for files_lock first.
	 */
	spin_lock(&mapping->host->i_lock);
	inode_add_lru(mapping->host);
	spin_unlock(&mapping->host->i_lock);
}

static void files_leave(void)
{
	struct noted *noted;
	unsigned int at;

	mutex_lock(&files_lock);
	/* One that is added meanwhile keeps its pieces. */
	for (at = 0; at < HASH_SIZE(files); at++)
		hlist_for_each_entry_rcu(noted, &files[at], among, lockdep_is_held(&files_lock))
			file_leaves(noted->mapping);
	mutex_unlock(&files_lock);
}

/* Whether no file and no program has a page of the piece in place `place`. */
static bool place_rests(unsigned long place)
{
	struct page *page = pfn_to_page(PHYS_PFN(place_at(place)));
	unsigned long at;

	for (at = 0; at < PIECE_PAGES; at++, page++) {
		struct folio *folio = page_folio(page);

		if (page_ref_count(page) || folio_mapped(folio) || folio->mapping || folio->share)
			return false;
	}
	return true;
}

static bool place_mapped(unsigned long place)
{
	struct page *page = pfn_to_page(PHYS_PFN(place_at(place)));
	unsigned long at;

	for (at = 0; at < PIECE_PAGES; at++)
		if (folio_mapped(page_folio(page + at)))
			return true;
	return false;
}

/* Has the piece go if it is marked still and at rest. The host is told where it asked for that. */
static bool piece_go(struct pieces *pieces, unsigned long number, bool asked)
{
	bool gone = false;
	void *entry;

	if (mutex_trylock(&pieces->showing)) {
		entry = xa_load(&pieces->shown, number);
		gone = !entry || (xa_get_mark(&pieces->shown, number, GOES) && place_rests(xa_to_value(entry)));
		if (entry && gone) {
			xa_erase(&pieces->shown, number);
			xa_erase(&placed, xa_to_value(entry));
			hosted_host->file_hide(place_at(xa_to_value(entry)));
			place_give(xa_to_value(entry));
		}
		/* With the lock held: whoever wants the piece next asks the host after this. */
		if (gone && asked)
			hosted_host->file_left(pieces->open, number, true);
		mutex_unlock(&pieces->showing);
	}
	if (!gone) {
		xa_clear_mark(&pieces->shown, number, GOES);
		if (asked)
			hosted_host->file_left(pieces->open, number, false);
	}
	return gone;
}

#define GO_TOGETHER	64

/* With coming_lock held. */
static void pieces_go(struct pieces *pieces)
{
	static unsigned long numbers[GO_TOGETHER];
	long count, at;

	while ((count = hosted_host->file_goes(pieces->open, numbers, GO_TOGETHER)) > 0) {
		for (at = 0; at < count; at++) {
			unsigned long number = numbers[at] & ~HOSTED_PIECE_UNUSED;
			void *entry = xa_load(&pieces->shown, number);

			/* Only this work takes one away: what is shown in the place stays while it is looked at. */
			if (entry && !(numbers[at] & HOSTED_PIECE_UNUSED && place_mapped(xa_to_value(entry))))
				xa_set_mark(&pieces->shown, number, GOES);
		}
		uses_keep(pieces);
		if (xa_marked(&pieces->shown, GOES))
			files_leave();
		for (at = 0; at < count; at++)
			piece_go(pieces, numbers[at] & ~HOSTED_PIECE_UNUSED, true);
	}
}

static void all_go(struct work_struct *work)
{
	struct pieces *pieces;
	unsigned long id;

	mutex_lock(&coming_lock);
	xa_for_each(&coming, id, pieces)
		if (pieces->come)
			pieces_go(pieces);
	mutex_unlock(&coming_lock);
}
static DECLARE_WORK(goes, all_go);

unsigned long hosted_pieces_rest(void)
{
	unsigned long id, number, shown = 0, gone = 0, given;
	u64 start = ktime_get_ns();
	struct pieces *pieces;
	void *entry;

	mutex_lock(&coming_lock);
	xa_for_each(&coming, id, pieces) {
		xa_for_each(&pieces->shown, number, entry) {
			shown++;
			if (!place_mapped(xa_to_value(entry)))
				xa_set_mark(&pieces->shown, number, GOES);
			cond_resched();
		}
		uses_keep(pieces);
	}
	files_leave();
	xa_for_each(&coming, id, pieces)
		xa_for_each_marked(&pieces->shown, number, entry, GOES) {
			gone += piece_go(pieces, number, false);
			cond_resched();
		}
	mutex_unlock(&coming_lock);
	given = places_rest();
	pr_info("nobody looks: %lu of the %lu pieces shown went, and %lu KiB of records of pages of files, of which %lu KiB are there, in %llu us\n",
		gone, shown, given >> 10, places_records() >> 10, (ktime_get_ns() - start) / NSEC_PER_USEC);
	return gone;
}

void hosted_goes_interrupt(void)
{
	/* It is there since the first file that comes, and nothing goes before. */
	if (goes_queue)
		queue_work(goes_queue, &goes);
}

/*
 * A program's page fault in a file whose file system uses the host's own pages (--wrap in the Makefile). The
 * first time it does not wait for a piece with the locks it has. It holds the program's file instead, and with it
 * the mount and the disk, for as long as it waits.
 */
vm_fault_t __real_dax_iomap_fault(struct vm_fault *vmf, unsigned int order, unsigned long *pfn, int *error,
				  const struct iomap_ops *operations);
vm_fault_t __wrap_dax_iomap_fault(struct vm_fault *vmf, unsigned int order, unsigned long *pfn, int *error,
				  const struct iomap_ops *operations);

/*
 * The fault, during which no piece that it finds goes. A file system that is written holds the lock already, by
 * which a page is not taken from a file as it comes into it. EROFS never takes one away, and does not.
 */
static vm_fault_t fault_in_use(struct vm_fault *vmf, unsigned int order, unsigned long *pfn, int *error,
			       const struct iomap_ops *operations)
{
	struct address_space *mapping = vmf->vma->vm_file->f_mapping;
	bool locks = mapping->host->i_sb->s_magic == EROFS_SUPER_MAGIC_V1;
	vm_fault_t fault;

	file_noted(mapping);
	if (locks)
		filemap_invalidate_lock_shared(mapping);
	current->thread.pieces_fault = true;
	fault = __real_dax_iomap_fault(vmf, order, pfn, error, operations);
	use_end(USE_FAULT);
	current->thread.pieces_fault = false;
	if (locks)
		filemap_invalidate_unlock_shared(mapping);
	return fault;
}

vm_fault_t __wrap_dax_iomap_fault(struct vm_fault *vmf, unsigned int order, unsigned long *pfn, int *error,
				  const struct iomap_ops *operations)
{
	struct pieces_wanted wanted = {}, *before = current->thread.pieces_wanted;
	unsigned int flags = vmf->flags;
	struct file *file;
	vm_fault_t fault;

	if (!fault_flag_allow_retry_first(flags) || flags & FAULT_FLAG_RETRY_NOWAIT)
		return fault_in_use(vmf, order, pfn, error, operations);
	current->thread.pieces_wanted = &wanted;
	fault = fault_in_use(vmf, order, pfn, error, operations);
	current->thread.pieces_wanted = before;
	if (!wanted.pieces || !(fault & VM_FAULT_ERROR))
		return fault;
	file = get_file(vmf->vma->vm_file);
	release_fault_lock(vmf);
	/* When it does not come the fault that is made next asks once more, and says so then. */
	pieces_await(wanted.pieces, wanted.at, wanted.length, wanted.asked);
	fput(file);
	return VM_FAULT_RETRY;
}
#else
void hosted_goes_interrupt(void)
{
}

unsigned long hosted_pieces_rest(void)
{
	return 0;
}
#endif
