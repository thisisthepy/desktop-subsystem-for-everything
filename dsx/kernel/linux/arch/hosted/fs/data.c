// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The guest's data, with the contents of its files in files of the host:
 *
 *   mount -t hosted_data -o contents=<folder>/<path> <a folder of an ext4> <where>
 *
 * The names, owners, modes, times, labels and every other thing ext4 keeps of a file stay in
 * that ext4, which this file system passes each call about them to. Only what a regular file
 * holds is elsewhere: in a file of the host's folder, numbered after the file's inode, under
 * <path>. ext4 hands out the numbers, so a number that a removed file had is the next file's,
 * and the host's file it had is used again once it is emptied: opening a file that is there
 * costs the host far less than making one.
 *
 * The host's file holds what the file holds as ext4 would put it on its disk: encrypted with
 * the file's own key when the file is encrypted, as Android encrypts its files. It is read and
 * written past the host's cache, in whole pages, so the host keeps no copy of it in memory.
 * A write of a part of a page is the exception: the page stays in the kernel's cache until the rest of it
 * is written too, the file is synced or the kernel writes out what is old (data_part_waits()). A program that
 * adds a few bytes at a time (a log, a database's journal) then has each page encrypted and written once,
 * and not once for each write. No more than 16 pages of a file and 16 MiB in all wait so. Past that, and
 * when the program asks for each write to be on the disk, the page is read, changed and written at each
 * write, through the host's cache. So are pages that a rename or a close gives the host before the journal has
 * them on the disk (data_order()): a write past the cache would wait for the disk. Both ways lead to the same bytes: a read past the cache has the host
 * write what is in it first.
 * What a program reads with read() goes from the host's file through a page the call takes for
 * the time it runs, where it is decrypted, into the program's memory: the kernel keeps none of
 * it. A page of a file that a program maps is in that program's memory, where the host puts it
 * as it puts a program's own pages; a page that several programs map is once in memory that all of
 * them have. The kernel's process has that memory only while it puts a page there or copies from
 * it: it lets go of each page as it is done with it (hosted_page_rest()), so the page is in the
 * memory of the programs that map it alone. A fault reads ahead as the kernel does for a mapped file (around the
 * page, or on from where the last read ended, as many pages as the file's readahead allows, and
 * only the page when faults seldom find the pages read ahead), and each page it reads goes into
 * the faulting program's memory as the page itself does. Writes go the same ways back.
 * /proc/self/mountstats says how many times the host's files were read, how many of them ext4's
 * journal waited for (order.c), and how many pages wait for the rest of what is written there.
 *
 * ext4 keeps the length of a file, and points at the host's file with it. What a write adds is
 * on the host's disk before ext4's length says it is there: the length grows when the file is
 * synced or its inode is written. A host file is emptied for the next file only once ext4's
 * removal of its file is on ext4's disk, and the part of a host file that a shorter length let
 * go is given back to the host once that length is there: until then, the file a program had a
 * moment before a crash is the one it finds after. ext4 keeps such a file on its own list of what a
 * crash leaves undone until the host's file is done with too, so what the host's file holds is given
 * back after a crash as well, as the ext4 is mounted (left.c).
 *
 * Nobody asks ext4's journal to write a transaction out for that. It does so some seconds after the first
 * change, as on any disk, and says when it is done (order.c): what many programs removed goes at once then.
 * It is asked for it, for all that waits, when somebody finds no room (data_room_back()), and when the host
 * lets go of what a cut left before ext4's disk has the cut (data_hurry()). Meanwhile the file system says
 * that the room is free, as ext4 does of its own, and nobody has it before the host gives it.
 *
 * ext4 keeps room on its disk for what each file holds (unwritten blocks that are never
 * written), so the room that each owner and each project of quotas uses is counted as on a
 * disk, and refused when there is none. The disk of that ext4 is a file of the host's that
 * takes room only for what ext4 writes. How large this file system is and how much of it is
 * free are the host's disk's. Of that, what ext4 has blocks for and the host's files have holes for is
 * nobody else's (given.c), and what the ext4 keeps for the system no other program is given.
 *
 * While a checkpoint of the ext4 lasts (dm-bow under it, after an update of Android), what a host file
 * was is kept before each change of it, and goes back when the ext4 does (checkpoint.c). Everything
 * that changes a host file here is one of these:
 *
 *  - data_put_pages() writes pages, for write(), pages that programs map, the parts of pages at the
 *    edges of a hole and fs-verity's tree. It keeps them, and data_extend() that it calls only makes a
 *    file longer, which goes back by its length.
 *  - data_clear() makes zeros. Its callers keep them, but for data_rest(): there were zeros before.
 *  - data_clear_tail() keeps the end of a file that was cut and grows again, and lets go of it.
 *  - data_cut_end() and data_cut() let go of an end or of all. Those of a file that was there before the
 *    checkpoint wait until it is over (data_release_work()), so that nothing of them is copied. So no
 *    file gets the number of such a removed file meanwhile.
 *  - data_host() empties what an earlier file of the number left after a crash: no file had it.
 *
 * What was given room (fallocate) is in the ext4 alone, and counted (given.c). A zero that goes back takes
 * the host's room again where the ext4 has a block for it. The host's file of the disk under the ext4 has
 * its pieces moved below dm-bow, which does not change what they hold, and does not grow meanwhile.
 *
 * fs-verity keeps its tree after the end of the file in the host's file, encrypted as the file
 * is, and where it is in an extended attribute of ext4's that programs cannot reach.
 */

#include <linux/backing-dev.h>
#include <linux/cred.h>
#include <linux/dcache.h>
#include <linux/falloc.h>
#include <linux/fileattr.h>
#include <linux/fs.h>
#include <linux/fs_context.h>
#include <linux/fs_parser.h>
#include <linux/fscrypt.h>
#include <linux/fsverity.h>
#include <linux/init.h>
#include <linux/magic.h>
#include <linux/mm.h>
#include <linux/mount.h>
#include <linux/namei.h>
#include <linux/pagemap.h>
#include <linux/pagevec.h>
#include <linux/posix_acl.h>
#include <linux/posix_acl_xattr.h>
#include <linux/rcupdate_wait.h>
#include <linux/sched.h>
#include <linux/sched/mm.h>
#include <linux/security.h>
#include <linux/seq_file.h>
#include <linux/sizes.h>
#include <linux/slab.h>
#include <linux/splice.h>
#include <linux/statfs.h>
#include <linux/string.h>
#include <linux/swap.h>
#include <linux/uio.h>
#include <linux/workqueue.h>
#include <linux/writeback.h>
#include <linux/xarray.h>
#include <linux/xattr.h>
#include <uapi/linux/fs.h>
#include <uapi/linux/fscrypt.h>

#include <asm/host.h>
#include <asm/own.h>
#include <asm/page.h>
#include <asm/spent.h>
#include <asm/tlbflush.h>

#include "calls_test.h"
#include "checkpoint.h"
#include "data.h"
#include "data_inode.h"
#include "given.h"
#include "grow.h"
#include "handles.h"
#include "left.h"
#include "locked.h"
#include "order.h"
#include "places.h"
#include "plain.h"
#include "room.h"
#include "taken.h"

/* What the file's key is, and the call that encrypts and decrypts with it. */
#include "../../../fs/crypto/fscrypt_private.h"
/* What the ext4's own mount is called, for where this one is said to be. */
#include "../../../fs/mount.h"

/* The most pages one call reads or writes on the host at a time. */
#define DATA_ORDER	4
#define DATA_PAGES	(1U << DATA_ORDER)
/* The most pages that wait in memory for the rest of what is written there: of a file, and of all. */
#define DATA_PARTS	16
#define DATA_PARTS_ALL	(SZ_16M >> PAGE_SHIFT)
/* Where fs-verity's tree begins after the end of the file, as ext4 has it. */
#define VERITY_ALIGN	65536
/* The longest path of the folder of contents (and room for a file's in it). */
#define CONTENTS_MAX	200
#define PATH_ROOM	(CONTENTS_MAX + 40)
/* Where fs-verity's descriptor is in the host's file: an attribute nobody else may use. */
#define VERITY_PLACE	XATTR_TRUSTED_PREFIX "dsx.verity"
/* Where the host's files are, on the root of the ext4, as `contents` has it: another such attribute. */
#define CONTENTS_PLACE	XATTR_TRUSTED_PREFIX "dsx.contents"
/* How many faults that read may find no page read ahead before faults read only their page. */
#define DATA_LOTSAMISS	100

/* The flags of ext4's inode that this one has as well. */
#define DATA_FLAGS	(S_SYNC | S_APPEND | S_IMMUTABLE | S_DIRSYNC | S_CASEFOLD)

/*
 * A host file to empty, whose file `gone` of ext4's has no name any more, or one to cut after the end
 * of `inode`, which was cut at `end`. `cut` says that ext4's file was cut too, and is on the list until
 * this is done. The transaction `change` has it, and the host's file that is emptied `bytes`.
 */
struct data_release {
	struct list_head node;
	struct inode *gone;
	struct inode *inode;
	bool cut;
	loff_t end;
	unsigned int change;
	u64 bytes;
};

static struct kmem_cache *data_inodes;

static const struct inode_operations data_dir_iops;
static const struct inode_operations data_file_iops;
static const struct inode_operations data_link_iops;
static const struct inode_operations data_special_iops;
static const struct file_operations data_dir_fops;
static const struct file_operations data_file_fops;
static const struct address_space_operations data_aops;
static const struct xattr_handler * const data_xattr_handlers[];

/*
 * ext4's dentry of `inode`, held: dput() lets go. The kernel lets go of names that nobody uses, whether or not
 * something of the file is still to go to ext4, so there may be none. The inode gets one without a name then,
 * as a file has that is opened by its handle. NULL only when there is no memory for it, and no file system is
 * asked for some: this is on the way of what they write.
 */
struct dentry *data_lower_alias(struct inode *inode)
{
	struct inode *lower = DI(inode)->lower;
	unsigned int flags = memalloc_nofs_save();
	struct dentry *alias;

	ihold(lower);
	alias = d_obtain_alias(lower);
	memalloc_nofs_restore(flags);
	return IS_ERR(alias) ? NULL : alias;
}

/* -------- what ext4 says of a file, here too -------- */

void data_copy_attr(struct inode *inode)
{
	struct inode *lower = DI(inode)->lower;

	inode->i_mode = lower->i_mode;
	inode->i_uid = lower->i_uid;
	inode->i_gid = lower->i_gid;
	set_nlink(inode, lower->i_nlink);
	inode_set_atime_to_ts(inode, inode_get_atime(lower));
	inode_set_mtime_to_ts(inode, inode_get_mtime(lower));
	inode_set_ctime_to_ts(inode, inode_get_ctime(lower));
	inode->i_generation = lower->i_generation;
	inode->i_blocks = lower->i_blocks;
	inode_set_flags(inode, lower->i_flags & DATA_FLAGS, DATA_FLAGS);
	/* A regular file's length is its own here: ext4's may not have caught up yet. */
	if (!S_ISREG(inode->i_mode))
		i_size_write(inode, i_size_read(lower));
}

static int data_test(struct inode *inode, void *lower)
{
	return data_is_over(inode, lower);
}

static int data_set(struct inode *inode, void *lower)
{
	DI(inode)->lower = lower;
	ihold(lower);
	inode->i_ino = ((struct inode *)lower)->i_ino;
	return 0;
}

/*
 * Whether ext4 says that fs-verity's tree is after the end of `lower`: 1 or 0, or an error. No tree is
 * only what it says there is none of: the tree of a file that is taken for a plain one is cut off.
 */
static int data_has_tree(struct dentry *dentry, struct inode *lower)
{
	struct { __le64 pos; __le32 size; __le32 unused; } place;
	int got = __vfs_getxattr(dentry, lower, VERITY_PLACE, &place, sizeof(place));

	if (got == sizeof(place))
		return 1;
	if (got == -ENODATA || got == -EOPNOTSUPP)
		return 0;
	/* One of another length is not what was written there. */
	if (got >= 0 || got == -ERANGE)
		got = -EUCLEAN;
	pr_err_ratelimited("hosted_data: where the fs-verity tree of the file %lu is cannot be read, so the file is left alone: %d\n",
			   lower->i_ino, got);
	return got;
}

/* This file system's inode for ext4's `lower`, held, or NULL when it has none. */
struct inode *data_over(struct super_block *sb, struct inode *lower)
{
	return ilookup5(sb, lower->i_ino, data_test, lower);
}

/* This file system's inode for ext4's at `lower`, held. */
struct inode *data_inode_get(struct super_block *sb, struct dentry *lower)
{
	struct inode *lower_inode = d_inode(lower);
	struct inode *inode;
	struct data_inode *di;

	/* What such a file holds may be decrypted in no cache of the host's. */
	if (FS(sb)->plain && IS_ENCRYPTED(lower_inode))
		return ERR_PTR(-EOPNOTSUPP);

	inode = iget5_locked(sb, lower_inode->i_ino, data_test, data_set, lower_inode);
	if (!inode)
		return ERR_PTR(-ENOMEM);
	if (!(inode->i_state & I_NEW))
		return inode;
	di = DI(inode);
	/* Times are ext4's, which each change sets there: none are kept here. */
	inode->i_flags |= S_NOATIME | S_NOCMTIME;
	data_copy_attr(inode);
	inode->i_rdev = lower_inode->i_rdev;
	inode->i_blkbits = lower_inode->i_blkbits;
	switch (inode->i_mode & S_IFMT) {
	case S_IFREG: {
		loff_t size = i_size_read(lower_inode);
		loff_t whole = round_up(size, i_blocksize(lower_inode));
		int tree = FS(sb)->plain ? 0 : data_has_tree(lower, lower_inode);

		if (tree < 0) {
			iget_failed(inode);
			return ERR_PTR(tree);
		}
		di->tree = tree;
		inode->i_op = &data_file_iops;
		inode->i_fop = &data_file_fops;
		inode->i_mapping->a_ops = &data_aops;
		i_size_write(inode, size);
		di->durable = size;
		di->reached = size;
		di->allocated = whole;
		di->holes = (loff_t)lower_inode->i_blocks << 9 < whole;
		if (tree)
			inode->i_flags |= S_VERITY;
		if (FS(sb)->plain) {
			int err = plain_inode(inode, lower);

			if (err) {
				iget_failed(inode);
				return ERR_PTR(err);
			}
		}
		break;
	}
	case S_IFDIR:
		inode->i_op = &data_dir_iops;
		inode->i_fop = &data_dir_fops;
		break;
	case S_IFLNK:
		inode->i_op = &data_link_iops;
		break;
	default:
		inode->i_op = &data_special_iops;
		init_special_inode(inode, inode->i_mode, lower_inode->i_rdev);
		break;
	}
	unlock_new_inode(inode);
	return inode;
}

/* -------- the host's file -------- */

/* The path of the host file of inode number `ino`, in `room`. Returns its length. */
static int data_path(struct data_fs *fs, unsigned long ino, char *room, size_t size)
{
	return hosted_data_path(fs->contents, ino, room, size);
}

/* Opens the host file of `ino`, which `make` makes when there is none: 0 for none. */
long data_open_host(struct data_fs *fs, unsigned long ino, struct hosted_about *about, bool make,
		    unsigned int how)
{
	char path[PATH_ROOM];
	unsigned long open;
	long answer;
	int length = data_path(fs, ino, path, sizeof(path));
	int folder_length = strrchr(path, '/') - path;

	if (length >= sizeof(path))
		return -ENAMETOOLONG;
	answer = hosted_host->file_open(fs->folder, path, length, how, about, &open);
	if (answer != -ENOENT || !make)
		return answer == -ENOENT ? 0 : answer ?: (long)open;
	answer = hosted_file_make(fs->folder, path, length, HOSTED_FILE, about);
	if (answer == -ENOENT) {
		/* The first of 4096 numbers: its folder is made too. */
		answer = hosted_file_make(fs->folder, path, folder_length, HOSTED_FOLDER,
						about);
		if (answer && answer != -EEXIST)
			return answer;
		answer = hosted_file_make(fs->folder, path, length, HOSTED_FILE, about);
	}
	if (answer && answer != -EEXIST)
		return answer;
	answer = hosted_host->file_open(fs->folder, path, length, how, about, &open);
	return answer ?: (long)open;
}

static void data_close_host(struct data_inode *di)
{
	if (di->through)
		hosted_host->file_close(di->through);
	di->through = 0;
	if (di->direct)
		hosted_host->file_close(di->direct);
	di->direct = 0;
	if (di->host)
		hosted_host->file_close(di->host);
	di->host = 0;
}

/*
 * The host's file of `inode` for a part of a page, whose file past the cache is `host`. That one
 * does as well when it cannot be opened a second time.
 */
static unsigned long data_through(struct inode *inode, unsigned long host)
{
	struct data_inode *di = DI(inode);
	struct hosted_about about;
	unsigned long through;
	long open;

	mutex_lock(&di->host_lock);
	if (!di->through) {
		open = data_open_host(FS(inode->i_sb), inode->i_ino, &about, false,
				      HOSTED_READ | HOSTED_WRITE);
		if (open > 0)
			di->through = open;
	}
	through = di->through;
	mutex_unlock(&di->host_lock);
	return through ?: host;
}

/*
 * Has the host's disk have what was written of the file. The host is asked for the file that goes
 * through its cache if there is one: it says then if what was there could not be written. The
 * caller holds host_lock.
 */
long data_sync_host(struct data_inode *di)
{
	struct given *given = &FS(di->vfs.i_sb)->given;
	u64 writes = given_writes(given, di->vfs.i_ino);
	/* The host does not know yet what of these pages was written (plain_settle()). */
	bool shown = READ_ONCE(di->shown.written);
	long answer = hosted_host->file_sync(di->through ?: di->host);

	if (!answer) {
		di->unsynced = shown;
		given_synced(given, di->vfs.i_ino, writes);
	}
	return answer;
}

/*
 * ext4 may have blocks for pages of the file that the host has no room for, and that are not counted: that
 * is looked at whenever the file is written from here on (data_stale()). The caller holds host_lock.
 */
static void data_suspect(struct data_inode *di)
{
	di->stale = true;
	smp_store_release(&di->looked, true);
}

static bool data_cut_end(struct inode *inode, unsigned long host);
static void data_cut_over(struct inode *inode);

/*
 * The host's open file of `inode`, which `make` makes when there is none: 0 when there is none
 * and nothing is to be written. The caller holds host_lock.
 */
long data_host(struct inode *inode, bool make)
{
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	struct hosted_about about;
	long open;

	if (di->host)
		return di->host;
	open = data_open_host(fs, inode->i_ino, &about, make,
			      HOSTED_READ | HOSTED_WRITE | (fs->plain ? HOSTED_OWN : HOSTED_DIRECT));
	if (open <= 0)
		return open;
	/* Who reads a plain file asks for it with no lock (plain_host()), once all of it is known. */
	if (!fs->plain)
		di->host = open;
	if (di->fresh && about.size) {
		/* An earlier file's bytes, which a crash left: nothing of this file's. */
		long answer = hosted_host->file_resize(open, 0);

		if (answer) {
			di->host = open;
			data_close_host(di);
			return answer;
		}
		limit_drops(inode, about.size, 0);
		about.size = 0;
	}
	di->fresh = false;
	if (!di->known) {
		di->known = true;
		di->host_end = about.size;
		di->tail_clean = about.size <= i_size_read(inode);
		/*
		 * What a crash left after the length that ext4 has is no part of the file. A file
		 * system that is only read, or frozen, is left as it is: what is there is zeros
		 * before the file grows over it.
		 */
		if (!sb_rdonly(inode->i_sb) && sb_start_write_trylock(inode->i_sb)) {
			if (data_cut_end(inode, open))
				limit_drops(inode, about.size, i_size_read(inode));
			sb_end_write(inode->i_sb);
		}
		/* What stays goes when the file grows, and ext4 may have blocks there. */
		if (!fs->plain && di->host_end > round_up(i_size_read(inode), PAGE_SIZE))
			data_suspect(di);
	}
	smp_store_release(&di->host, open);
	return open;
}

/*
 * The host lets go of the pages from `pos` up to `end`. Those that ext4 has blocks for are the file's still,
 * so nobody else is given their room. The caller holds the file's name (given_hold()).
 */
static int data_count_holes(struct inode *inode, loff_t pos, loff_t end)
{
	int err = 0;
	loff_t past;

	for (; !err && hosted_ext4_having(DI(inode)->lower, &pos, end, &past); pos = past)
		err = given_add(&FS(inode->i_sb)->given, inode->i_ino, pos >> PAGE_SHIFT,
				(past - 1) >> PAGE_SHIFT);
	return err;
}

/*
 * The host is about to let go of the pages from `pos` up to `end`, before anything else is done to them. What
 * ext4 has blocks for there is counted, and stays so after a crash: ext4 may have those blocks then
 * even when it was told right after this to let go of them. On an error the host is to keep them.
 *
 * That takes the file's name on ext4's disk. With `named` the caller holds it (given_hold()). Without, this
 * says 1 when it is needed, and did nothing.
 */
static int data_let_go(struct inode *inode, loff_t pos, loff_t end, bool named)
{
	struct given *given = &FS(inode->i_sb)->given;
	loff_t at = pos, past;
	bool more = false;

	/* Those that are given already have holes, so nothing changes for them. */
	for (; !more && hosted_ext4_having(DI(inode)->lower, &at, end, &past); at = past) {
		unsigned long first = at >> PAGE_SHIFT, until;

		more = given_lacking(given, inode->i_ino, &first, (past - 1) >> PAGE_SHIFT, &until);
	}
	if (!more)
		return 0;
	return named ? data_count_holes(inode, pos, end) : 1;
}

/*
 * The host did not let go of all that was counted between `pos` and `end`: only what is a hole there stays
 * counted. Where the host cannot say it, it stays so too, and the file system has less free than it could.
 */
static void data_count_again(struct inode *inode, unsigned long host, loff_t pos, loff_t end)
{
	while (pos < end) {
		unsigned long past = end;
		long hole = hosted_host->file_hole(host, pos, end - pos, &past);

		if (hole < 0)
			return;
		if (hole >> PAGE_SHIFT > pos >> PAGE_SHIFT)
			given_gone(&FS(inode->i_sb)->given, inode->i_ino, pos >> PAGE_SHIFT,
				   (hole >> PAGE_SHIFT) - 1, false);
		pos = round_up(past, PAGE_SIZE);
	}
}

/* The host has all of the file that was coming. The caller holds host_lock. */
static void data_came(struct data_inode *di)
{
	atomic64_sub(di->coming, &FS(di->vfs.i_sb)->coming);
	di->coming = 0;
}

/* Whether ext4's disk may still have the file as it was before its last cut. The caller holds host_lock. */
bool data_cut_waits(struct data_inode *di)
{
	struct order *order = FS(di->vfs.i_sb)->order;

	return di->cuts && order && order_has(order, di->cut) <= 0;
}

/* Has the host's file of `inode` end at `end`, if it is longer. The caller holds host_lock. */
long data_end_host(struct data_inode *di, unsigned long host, loff_t end)
{
	struct hosted_about about;
	long answer = hosted_host->file_about(host, &about);

	/* It is shorter than host_end when a write there failed, and is not made longer here. */
	if (!answer && about.size > end)
		answer = hosted_host->file_resize(host, end);
	if (!answer) {
		di->host_end = end;
		data_came(di);
	}
	return answer;
}

/*
 * Cuts the host's file of `inode` at the page of the file's end, and says whether it did. fs-verity's
 * tree is after the end, also while it is made. A checkpoint may need what is there: then it is cut after
 * that. After a cut that ext4's disk does not have yet, whoever waits for that calls it again. The caller
 * holds host_lock, and the mapping's invalidate lock unless it is the first to open the host's file or
 * nobody can write to it.
 */
static bool data_cut_end(struct inode *inode, unsigned long host)
{
	struct data_inode *di = DI(inode);
	loff_t end = round_up(i_size_read(inode), PAGE_SIZE);

	/* A plain one ends where the file does, but for room that a program had kept after it. */
	if (FS(inode->i_sb)->plain) {
		if (di->mark & PLAIN_PAST || !xa_empty(&di->shown.pieces))
			return false;
		end = i_size_read(inode);
	}
	if (di->tree || di->verity_busy || di->host_end <= end || data_cut_waits(di))
		return false;
	if (!checkpoint_may_cut(FS(inode->i_sb)->checkpoint, inode->i_ino)) {
		ihold(inode);
		data_queue(FS(inode->i_sb), NULL, inode, false, end, order_last(di->lower), 0);
		return false;
	}
	/*
	 * A crash may have left ext4 with blocks for what was written and never got into the file's length.
	 * They have no room of the host's then, which data_stale() finds.
	 */
	return !data_end_host(di, host, end);
}

static bool data_in_use(struct data_inode *di)
{
	return atomic_read(&di->opens) || atomic_read(&di->trims);
}

/* Closes the host's file when nothing uses it and nothing waits to be done with it. */
void data_host_idle(struct inode *inode)
{
	struct data_inode *di = DI(inode);

	if (!data_in_use(di))
		given_closed(&FS(inode->i_sb)->given, inode->i_ino);
	mutex_lock(&di->host_lock);
	if (di->host && !di->unsynced && di->durable >= i_size_read(inode) &&
	    !data_in_use(di) && !inode->i_mapping->nrpages && xa_empty(&di->shown.pieces))
		data_close_host(di);
	mutex_unlock(&di->host_lock);
}

/*
 * Has ext4's disk have soon what the host's files wait for, for all of them at once. Nobody waits for that
 * here. When nothing is left that waits, nothing is written.
 */
void data_hurry(struct data_fs *fs)
{
	WRITE_ONCE(fs->hurry, true);
	queue_work(system_unbound_wq, &fs->release_work);
}

static int data_flush(struct address_space *mapping, loff_t start, loff_t end);
static int data_writepages_how(struct address_space *mapping, struct writeback_control *wbc, bool cached);
static int data_read_pages(struct inode *inode, unsigned long host, pgoff_t index,
			   struct page *page, unsigned int count, bool data);
static int data_put_pages(struct inode *inode, unsigned long host, loff_t pos,
			  struct page *page, unsigned int count, bool locked);

/* What the `length` bytes from `pos` of the host's file of `inode` are is kept, if a checkpoint lasts. */
static int data_keep(struct inode *inode, unsigned long host, loff_t pos, loff_t length)
{
	return checkpoint_keep(FS(inode->i_sb)->checkpoint, inode->i_ino, host, pos, length);
}

/*
 * Has the `length` bytes from `pos` of the host's file of `inode` be zeros without room. What they were is
 * kept already, or was zeros.
 */
long data_clear(struct inode *inode, unsigned long host, loff_t pos, loff_t length)
{
	long answer = hosted_host->file_clear(host, pos, length);

	if (answer < 0)
		return answer;
	WRITE_ONCE(FS(inode->i_sb)->as_one, answer);
	return 0;
}

/*
 * The file grows past `size`: the host's file lets go of what it holds after it first, for it
 * may be what a part that was cut away or a write that ext4 never had the length of left
 * there. The caller holds host_lock.
 *
 * It is cut there, and not cleared. On some computers with Windows a write to what was just cleared takes some
 * 15 ms when another file of the volume is written meanwhile, and so does that other write, which is mostly the
 * journal's. What makes a file longer does not. When a checkpoint lasts, all that goes is kept, and the
 * file's length with it.
 */
static int data_clear_tail(struct inode *inode, unsigned long host, loff_t size)
{
	struct data_inode *di = DI(inode);
	loff_t end = round_up(size, PAGE_SIZE);
	long answer = 0;

	if (di->tail_clean)
		return 0;
	if (end != size && di->host_end > size) {
		/* The rest of the page of the end. */
		struct page *page = alloc_page(GFP_KERNEL);

		if (!page)
			return -ENOMEM;
		answer = data_read_pages(inode, host, size >> PAGE_SHIFT, page, 1, true);
		if (!answer)
			answer = data_put_pages(inode, host, end - PAGE_SIZE, page, 1, true);
		__free_page(page);
		if (answer)
			return answer;
	}
	/*
	 * When the file was just cut, ext4's disk may not have that yet, and a crash would bring its blocks
	 * back with no room of the host's under them. Who writes does not wait for the disk here:
	 * nobody has that room then, and data_stale() finds it before the file is written again. But what the
	 * file held is gone then, so the disk is to have the cut soon.
	 */
	if (IS_ENABLED(CONFIG_HOSTED_TEST_DATA_CALLS) && di->host_end > end && data_test_waits())
		answer = hosted_ext4_commit(FS(inode->i_sb)->lower_sb);
	if (di->host_end > end && data_cut_waits(di))
		data_hurry(FS(inode->i_sb));
	if (!answer && di->host_end > end)
		answer = data_keep(inode, host, end, di->host_end - end) ?:
			 data_end_host(di, host, end);
	if (!answer)
		di->tail_clean = true;
	return answer;
}

/* As data_lower_size(), for a file that ext4 has no blocks for: there is nothing to let go of. */
static int data_plain_size(struct inode *inode, loff_t size, const struct cred *cred)
{
	struct data_fs *fs = FS(inode->i_sb);
	struct inode *lower_inode = DI(inode)->lower;
	struct iattr attr = { .ia_valid = ATTR_SIZE, .ia_size = size };
	struct dentry *lower = data_lower_alias(inode);
	const struct cred *old;
	int err;

	if (!lower)
		return -ENOENT;
	old = override_creds(cred);
	err = mnt_want_write(fs->lower_mnt);
	if (!err) {
		inode_lock(lower_inode);
		err = size > i_size_read(lower_inode) ? hosted_ext4_lengthen(lower_inode, size) :
							 notify_change(&nop_mnt_idmap, lower, &attr, NULL);
		inode_unlock(lower_inode);
		mnt_drop_write(fs->lower_mnt);
	}
	revert_creds(old);
	dput(lower);
	return err;
}

/*
 * Gives ext4's file the length `size`. ext4 would make the rest of the block of an end that is
 * not a whole block zeros on its disk when it moves the end there, as if it held the file's
 * bytes: it holds none, so that block is never in its cache or written. A longer file gets its
 * length the way fallocate() gives it, and a shorter one has its last block let go of first and
 * taken back after.
 *
 * With `cut` the file here ends at `size` now. ext4 may have had a shorter length, or this one, as what
 * was written since the file was synced has blocks there and no length yet. It lets go of those too: a
 * block that it kept would count for the file still, and a write there later would take the host's room
 * without asking. `by` is ext4's file that the cut is made through, if there is one open to write: who
 * has it may cut the file also when it could not open it now.
 */
int data_lower_size(struct inode *inode, loff_t size, const struct cred *cred, bool appends, bool cut,
		    struct file *by)
{
	struct data_fs *fs = FS(inode->i_sb);
	struct inode *lower_inode = DI(inode)->lower;
	loff_t now = i_size_read(lower_inode);
	unsigned int block = i_blocksize(lower_inode);
	loff_t edge = round_down(size, block);
	bool part = size & (block - 1);
	const struct cred *old;
	struct dentry *lower;
	struct file *file;
	int err;

	if (size == now && !(cut && lower_inode->i_blocks))
		return 0;
	if (fs->plain)
		return data_plain_size(inode, size, cred);
	lower = data_lower_alias(inode);
	if (!lower)
		return -ENOENT;
	old = override_creds(cred);
	if (by && by->f_mode & FMODE_WRITE) {
		file = get_file(by);
	} else {
		struct path path = { .mnt = fs->lower_mnt, .dentry = lower };

		file = dentry_open(&path, O_WRONLY | O_LARGEFILE |
					  (appends || IS_APPEND(lower_inode) ? O_APPEND : 0),
				   cred);
	}
	err = PTR_ERR_OR_ZERO(file);
	if (err)
		goto out;
	if (size > now)
		err = vfs_fallocate(file, 0, size - 1, 1);
	if (!err && (size < now || cut)) {
		struct iattr attr = {
			.ia_valid = ATTR_SIZE | ATTR_FILE, .ia_size = size, .ia_file = file,
		};

		if (part)
			err = vfs_fallocate(file, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, edge,
					    block);
		if (!err) {
			err = mnt_want_write(fs->lower_mnt);
			if (!err) {
				inode_lock(lower_inode);
				err = notify_change(&nop_mnt_idmap, lower, &attr, NULL);
				inode_unlock(lower_inode);
				mnt_drop_write(fs->lower_mnt);
			}
		}
		if (!err && part)
			err = vfs_fallocate(file, FALLOC_FL_KEEP_SIZE, edge, block);
	}
	fput(file);
out:
	revert_creds(old);
	dput(lower);
	return err;
}

/* How long a file was, and how often it had been cut, as somebody began to give the host its pages. */
struct data_seen {
	loff_t size;
	unsigned long cuts;
};

/* The byte after the one at `last`, which may be the last there can be. */
static loff_t data_after(loff_t last)
{
	return last == LLONG_MAX ? last : last + 1;
}

static struct data_seen data_look(struct data_inode *di)
{
	struct data_seen seen;

	mutex_lock(&di->host_lock);
	seen.size = i_size_read(&di->vfs);
	seen.cuts = di->cuts;
	mutex_unlock(&di->host_lock);
	return seen;
}

/* The host was given what the file held from `from` up to `to` as `seen` was looked at. */
static void data_reached(struct data_inode *di, struct data_seen seen, loff_t from, loff_t to)
{
	mutex_lock(&di->host_lock);
	if (seen.cuts == di->cuts && from <= di->reached)
		di->reached = max(di->reached, min(seen.size, to));
	mutex_unlock(&di->host_lock);
}

/* Where the first page is, at `pos` or after it, that the cache has with `tag`. */
static loff_t data_tagged(struct address_space *mapping, loff_t pos, xa_mark_t tag)
{
	unsigned long index = pos >> PAGE_SHIFT;

	if (!mapping_tagged(mapping, tag) || !xa_find(&mapping->i_pages, &index, ULONG_MAX, tag))
		return LLONG_MAX;
	return (loff_t)index << PAGE_SHIFT;
}

/*
 * How long ext4 may say that the file is once the host's disk has what the host was given so far: as long
 * as it is, or up to the first page that is still to be written. A crash would leave zeros there otherwise,
 * with the file's bytes after them. A page is written before it is no longer on its way, so those that are
 * to be written are looked for first. The caller holds host_lock.
 */
static loff_t data_given_to(struct inode *inode)
{
	struct data_inode *di = DI(inode);
	loff_t size = i_size_read(inode);
	loff_t dirty = data_tagged(inode->i_mapping, di->reached, PAGECACHE_TAG_DIRTY);
	loff_t under_way = data_tagged(inode->i_mapping, di->reached, PAGECACHE_TAG_WRITEBACK);

	return min(size, max(di->reached, min(dirty, under_way)));
}

/*
 * Has the host's disk have what was written of `inode`, and ext4 its length, as far as the host has the
 * file. Whoever writes the pages after that sees to the rest (data_writepages_once()).
 *
 * With `later` nobody waits for the host's disk here. ext4's journal does, before its own disk has the
 * length, or anything else that ext4 is told after this. The file counts as unsynced still.
 */
static int data_commit_how(struct inode *inode, bool later)
{
	struct order *order = FS(inode->i_sb)->order;
	struct data_inode *di = DI(inode);
	loff_t length;
	int err = 0;

	mutex_lock(&di->host_lock);
	length = data_given_to(inode);
	if (di->host && di->unsynced)
		err = later && order ? order_before(order, di->lower) : data_sync_host(di);
	if (!err && di->durable < length) {
		err = data_lower_size(inode, length, di->writer ?: current_cred(), di->appends,
				      false, NULL);
		if (!err)
			di->durable = di->reached = length;
	}
	mutex_unlock(&di->host_lock);
	return err;
}

int data_commit(struct inode *inode)
{
	return data_commit_how(inode, false);
}

/*
 * ext4's journal has the host's file of the number `ino` on the host's disk. No lock of the file is held.
 *
 * It is opened to be written alone. A host may look through a file that was written since it was last open
 * before it lets anybody read it, which takes longer than all the rest here, and each file that comes this
 * way was just written. Whoever syncs, and the journal, wait for one after the other.
 */
static int data_ordered(void *of, unsigned long ino)
{
	struct data_fs *fs = of;
	struct hosted_about about;
	long open = data_open_host(fs, ino, &about, false, HOSTED_WRITE), answer;

	/* A file that was removed meanwhile, with nothing written. */
	if (open <= 0)
		return open;
	answer = hosted_host->file_sync(open);
	hosted_host->file_close(open);
	atomic_long_inc(&fs->ordered);
	return answer;
}

/*
 * What ext4 is told of `inode` after this is on its disk only once the host's disk has what the file holds
 * now, and ext4 its length: a crash leaves both, or neither. The host gets the file's pages here, and
 * nobody waits for its disk.
 */
static int data_order(struct inode *inode)
{
	struct writeback_control wbc = {
		.sync_mode	= WB_SYNC_ALL,
		.nr_to_write	= LONG_MAX,
		.range_end	= LLONG_MAX,
	};
	struct data_inode *di = DI(inode);
	struct data_seen seen = data_look(di);
	int err;

	/* Whoever holds a page of a plain file now writes to it later, as far as anybody can tell. */
	if (FS(inode->i_sb)->plain)
		return plain_settle(inode, false) ?: data_commit_how(inode, true);
	/* A write past the host's cache would wait for the disk. The journal has this one on it later. */
	err = inode->i_mapping->nrpages ? data_writepages_how(inode->i_mapping, &wbc, true) : 0;
	filemap_fdatawait_keep_errors(inode->i_mapping);
	if (err)
		return err;
	data_reached(di, seen, 0, LLONG_MAX);
	return data_commit_how(inode, true);
}

/* -------- what the host's file holds -------- */

/* Whether the `length` bytes from `offset` of `page` are all zeros: never written. */
static bool data_hole(struct page *page, unsigned int offset, unsigned int length)
{
	return !memchr_inv(page_address(page) + offset, 0, length);
}

/* Encrypts or decrypts the page at file position `pos` in place, as ext4 would. */
static int data_crypt(struct inode *inode, fscrypt_direction_t rw, struct page *page, loff_t pos)
{
	struct inode *lower = DI(inode)->lower;
	const struct fscrypt_inode_info *ci;
	unsigned int unit, offset;
	bool ciphered = false;
	u64 began;
	int err;

	if (!IS_ENCRYPTED(lower))
		return 0;
	err = fscrypt_require_key(lower);
	if (err)
		return err;
	ci = fscrypt_get_inode_info(lower);
	unit = 1U << ci->ci_data_unit_bits;
	began = hosted_spent_now();
	for (offset = 0; offset < PAGE_SIZE; offset += unit) {
		/* A part nothing was written to reads as zeros, as a hole of ext4's does. */
		if (rw == FS_DECRYPT && data_hole(page, offset, unit))
			continue;
		err = fscrypt_crypt_data_unit(ci, rw, (pos + offset) >> ci->ci_data_unit_bits, page,
					      page, unit, offset);
		if (err)
			return err;
		ciphered = true;
	}
	if (ciphered)
		hosted_spent_ciphered(rw == FS_DECRYPT ? HOSTED_SPENT_FILE_READ : HOSTED_SPENT_FILE_WRITTEN,
				      began);
	return 0;
}

/* Has fs-verity check a page of the file that was just read, at page `index`. */
static int data_verify(struct inode *inode, struct page *page, pgoff_t index)
{
	struct fsverity_info *vi = fsverity_get_info(inode);
	struct folio *folio = page_folio(page);
	bool cached = folio->mapping;
	bool good;

	if (!vi)
		return 0;
	/* The check reads where the page is in the file from it, locked as a read leaves it. */
	if (!cached) {
		folio->index = index;
		__folio_set_locked(folio);
	}
	good = fsverity_verify_blocks(vi, folio, PAGE_SIZE, 0);
	if (!cached) {
		__folio_clear_locked(folio);
		folio->index = 0;
	}
	return good ? 0 : -EIO;
}

/*
 * Reads `count` pages of the file from page `index` into the pages from `page`, which lie
 * together, and decrypts them. With `data` they are what the file holds: what is past its end
 * reads as zeros, and fs-verity checks them. Without, they are fs-verity's own, past the end.
 */
static int data_read_pages(struct inode *inode, unsigned long host, pgoff_t index,
			   struct page *page, unsigned int count, bool data)
{
	loff_t pos = (loff_t)index << PAGE_SHIFT;
	loff_t size = i_size_read(inode);
	size_t length = (size_t)count << PAGE_SHIFT;
	unsigned int i;
	long got = 0;
	int err;

	if (host) {
		got = hosted_host->file_read(host, pos, page_address(page), length);
		if (got < 0)
			return got;
		atomic_long_inc(&FS(inode->i_sb)->reads);
	}
	if (got < length)
		memset(page_address(page) + got, 0, length - got);
	for (i = 0; i < count; i++) {
		loff_t at = pos + ((loff_t)i << PAGE_SHIFT);

		if (data && at >= size) {
			clear_page(page_address(page + i));
			continue;
		}
		err = data_crypt(inode, FS_DECRYPT, page + i, at);
		if (err)
			return err;
		if (!data)
			continue;
		if (size - at < PAGE_SIZE)
			memset(page_address(page + i) + (size - at), 0, PAGE_SIZE - (size - at));
		err = data_verify(inode, page + i, index + i);
		if (err)
			return err;
	}
	return 0;
}

/*
 * The host's file of `inode` is about to be written from `pos` up to `end`, past its own end. What it
 * then has before `pos` was never written, and takes no room on the host's disk. The end counts as
 * moved from here on, so that whoever writes further on leaves alone what is written here. The
 * caller holds host_lock.
 */
static long data_extend(struct data_inode *di, loff_t pos, loff_t end)
{
	long answer = 0;

	if (di->host_end < pos)
		answer = hosted_file_skip(di->host, di->host_end, pos, end - pos);
	if (!answer && di->host_end < end)
		WRITE_ONCE(di->host_end, end);
	return answer;
}

/*
 * Encrypts the `count` pages from `page` and writes them to the host's file of `inode` from
 * file position `pos`. Their plain bytes are lost. `locked` says the caller holds host_lock.
 */
static int data_put_pages(struct inode *inode, unsigned long host, loff_t pos,
			  struct page *page, unsigned int count, bool locked)
{
	struct data_inode *di = DI(inode);
	size_t length = (size_t)count << PAGE_SHIFT;
	bool first = false;
	unsigned int i;
	long put;
	int err;

	for (i = 0; i < count; i++) {
		err = data_crypt(inode, FS_ENCRYPT, page + i, pos + ((loff_t)i << PAGE_SHIFT));
		if (err)
			return err;
	}
	err = data_keep(inode, host, pos, length);
	if (err)
		return err;
	if (READ_ONCE(di->host_end) < pos + length) {
		if (!locked)
			mutex_lock(&di->host_lock);
		put = data_extend(di, pos, pos + length);
		if (!locked)
			mutex_unlock(&di->host_lock);
		if (put)
			return put;
	}
	put = hosted_file_write(host, pos, page_address(page), length);
	if (put < 0)
		return put;
	if (put != length)
		return -ENOSPC;
	given_gone(&FS(inode->i_sb)->given, inode->i_ino, pos >> PAGE_SHIFT,
		   (pos >> PAGE_SHIFT) + count - 1, true);
	if (!locked)
		mutex_lock(&di->host_lock);
	if (!di->unsynced)
		first = di->unsynced = true;
	if (!locked)
		mutex_unlock(&di->host_lock);
	/* The inode is written when the file is synced: the host's disk gets the bytes then. */
	if (first)
		__mark_inode_dirty(inode, I_DIRTY_DATASYNC);
	return 0;
}

static int data_write_pages(struct inode *inode, unsigned long host, loff_t pos,
			    struct page *page, unsigned int count)
{
	return data_put_pages(inode, host, pos, page, count, false);
}

/*
 * Pages that lie together for one call that is about `length` bytes, for its time: 64 KiB at most, and one
 * page for a line of text.
 */
static struct page *data_bounce(unsigned int *order, size_t length)
{
	struct page *pages;

	*order = min(get_order(length), DATA_ORDER);
	pages = *order ? alloc_pages(GFP_KERNEL | __GFP_NORETRY | __GFP_NOWARN, *order) : NULL;
	if (pages)
		return pages;
	*order = 0;
	return alloc_page(GFP_KERNEL);
}

/*
 * The bytes of a page of the file's cache, wherever they are, without moving them. False when they are lost
 * (hosted_page_lost()): the page is in the cache as it was, but nobody has what it holds.
 */
static bool data_folio_bytes(struct folio *folio, void *to)
{
	void *at = folio_address(folio);

	if (hosted_host->page_owners && hosted_page_elsewhere(at) &&
	    hosted_host->page_reach(__pa(at), to, PAGE_SIZE, 0))
		return true;
	hosted_page_here(at);
	if (hosted_page_lost(at))
		return false;
	memcpy(to, at, PAGE_SIZE);
	/* One that waits for more is the kernel's alone, which is not done with it. */
	if (!folio_test_private(folio))
		hosted_page_rest(at);
	return true;
}

/* Writes bytes to a page of the file's cache, which is locked and in the kernel's memory (data_here()). */
static void data_folio_put(struct folio *folio, size_t offset, const void *from, size_t length)
{
	void *at = folio_address(folio);

	memcpy(at + offset, from, length);
	if (!folio_test_private(folio))
		hosted_page_rest(at);
}

/* -------- pages that went with the program that had them -------- */

/*
 * The first program that maps a page has it in its own memory (data_place()), and the host or its user can end
 * that program at any time, before the kernel hears of it. The page is still in the cache then, and whoever
 * wants it next, another program that maps it or the kernel, finds that nobody has its bytes. The host's file
 * has them, so they are read from there again.
 *
 * That holds for a page that was not written since it was read. What is written there is nowhere else until it
 * is in the host's file, so a page is in the kernel's memory from before it is written: as a program is about
 * to write it in memory (data_page_mkwrite()), and as somebody writes a part of it (data_write_range()). It
 * stays there until it leaves the cache.
 */

/* Reads the page of the host's file that `folio`, whose bytes are lost, is to hold into `to`. */
static int data_lost_read(struct folio *folio, struct address_space *mapping, struct page *to)
{
	struct inode *inode = mapping->host;
	struct data_inode *di = DI(inode);
	long host;

	/* It would be older than what was written. There is no such page: whoever wants it is told rather. */
	if (folio_test_dirty(folio) || folio_test_writeback(folio))
		return -EIO;
	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	mutex_unlock(&di->host_lock);
	return host < 0 ? host : data_read_pages(inode, host, folio->index, to, 1, true);
}

/* Has `folio`, which is locked, hold its bytes again if they are lost. One that left the file is nobody's. */
static int data_refill(struct folio *folio)
{
	void *at = folio_address(folio);
	int err;

	if (!folio->mapping || !hosted_page_lost(at))
		return 0;
	/* The page has memory of the kernel's behind it after this. */
	hosted_page_here(at);
	err = data_lost_read(folio, folio->mapping, folio_page(folio, 0));
	if (err)
		return err;
	data_test_way(WAY_AGAIN);
	hosted_page_found(at);
	hosted_page_rest(at);
	return 0;
}

/* The same for one that the caller holds and has not locked. */
static int data_found(struct folio *folio)
{
	int err;

	if (!hosted_page_lost(folio_address(folio)))
		return 0;
	folio_lock(folio);
	err = data_refill(folio);
	folio_unlock(folio);
	return err;
}

/* Has `folio`, which is locked, be in the kernel's memory for good, with its bytes. */
static int data_here(struct folio *folio)
{
	hosted_page_here(folio_address(folio));
	return data_refill(folio);
}

/*
 * What is before or after `at` in its page is to be made zeros in the cache, which the kernel does in its own
 * memory: the page is there first, and not a program's. The caller holds the mapping's invalidate lock.
 */
static int data_edge(struct address_space *mapping, loff_t at)
{
	struct folio *folio;
	int err = 0;

	if (!(at & ~PAGE_MASK))
		return 0;
	folio = filemap_lock_folio(mapping, at >> PAGE_SHIFT);
	if (IS_ERR(folio))
		return 0;
	if (folio_test_uptodate(folio))
		err = data_here(folio);
	folio_unlock(folio);
	folio_put(folio);
	return err;
}

int hosted_data_again(const void *page)
{
	return hosted_page_lost(page) ? data_found(virt_to_folio(page)) : 0;
}

/*
 * The caller may have the page locked, so it stays as it is. Somebody may fill it again meanwhile, and write
 * to it then: the file is no older than the page for as long as the page is lost.
 */
int hosted_data_copy(void *to, const void *page)
{
	struct folio *folio = virt_to_folio(page);
	struct address_space *mapping = folio_mapping(folio);
	int err;

	/* It left the file, and every program's memory before. Who copies it finds that, and has no use for it. */
	if (!mapping) {
		clear_page(to);
		return 0;
	}
	err = data_lost_read(folio, mapping, virt_to_page(to));
	if (hosted_page_lost(page))
		return err;
	memcpy(to, page, PAGE_SIZE);
	return 0;
}

/* -------- pages that wait for the rest of what is written there -------- */

/*
 * A write of a part of a page goes to that page in the kernel's cache, which goes to the host's file as a page
 * that a program wrote in memory does: when the file is synced, when the kernel writes out what is old, or
 * when the kernel lacks memory. A program that writes a line at a time has each page read at most once, and
 * encrypted and written once, and the host is asked nothing for each line. As on any ext4, what was not
 * synced is not on the disk yet when the kernel ends.
 *
 * Such a page is marked as private, for which the kernel tells this file system whenever one leaves the cache.
 * It is there for that alone: once it is written it leaves, unless a program maps the file by then, and it is
 * a page as any other mapped one. One that is filled at the end of the file goes to the host at once. There
 * are few at a time: past that, a part of a page is read, changed and written as it comes.
 */

/* `folio`, which is locked, waits for more, if there are not too many. */
static bool data_part_waits(struct inode *inode, struct folio *folio)
{
	struct data_fs *fs = FS(inode->i_sb);
	long most = DATA_PARTS_ALL;

	if (IS_ENABLED(CONFIG_HOSTED_TEST_DATA_CALLS))
		most = data_test_parts(most);
	if (atomic_inc_return(&DI(inode)->parts) > DATA_PARTS)
		goto full;
	if (atomic_long_inc_return(&fs->parts) > most) {
		atomic_long_dec(&fs->parts);
		goto full;
	}
	folio_attach_private(folio, inode);
	return true;
full:
	atomic_dec(&DI(inode)->parts);
	return false;
}

/* It waits no longer: it is written, leaves the cache or is a page that a program maps. It is locked. */
static void data_part_ends(struct folio *folio)
{
	struct inode *inode = folio_detach_private(folio);

	if (!inode)
		return;
	atomic_dec(&DI(inode)->parts);
	atomic_long_dec(&FS(inode->i_sb)->parts);
}

/* The page at `index`, which the cache does not have: locked and in it, with what is in `bytes`, or NULL. */
static struct folio *data_part_new(struct inode *inode, pgoff_t index, struct page *bytes)
{
	struct address_space *mapping = inode->i_mapping;
	gfp_t gfp = mapping_gfp_mask(mapping);
	struct folio *folio = filemap_alloc_folio(gfp, 0);

	if (!folio)
		return NULL;
	if (filemap_add_folio(mapping, folio, index, gfp)) {
		folio_put(folio);
		return NULL;
	}
	if (!data_part_waits(inode, folio)) {
		filemap_remove_folio(folio);
		folio_unlock(folio);
		folio_put(folio);
		return NULL;
	}
	copy_highpage(folio_page(folio, 0), bytes);
	folio_mark_uptodate(folio);
	/* The processor's list of new pages would keep it when it is written and done with. */
	lru_add_drain();
	return folio;
}

/* `folio` was written, and `mapping` had it wait for that: it leaves the cache. */
static void data_part_written(struct address_space *mapping, struct folio *folio)
{
	if (!folio_test_private(folio))
		return;
	folio_lock(folio);
	/* One that was written to since is still to be written. */
	if (folio->mapping == mapping && folio_test_private(folio) && !folio_test_dirty(folio) &&
	    !folio_test_writeback(folio)) {
		data_part_ends(folio);
		if (folio_mapped(folio))
			hosted_page_rest(folio_address(folio));
		else
			filemap_remove_folio(folio);
	}
	folio_unlock(folio);
}

static void data_invalidate_folio(struct folio *folio, size_t offset, size_t length)
{
	if (!offset && length == folio_size(folio))
		data_part_ends(folio);
}

static bool data_release_folio(struct folio *folio, gfp_t gfp)
{
	data_part_ends(folio);
	return true;
}

/* -------- read() and write() -------- */

static ssize_t data_read_iter(struct kiocb *iocb, struct iov_iter *to)
{
	struct file *file = iocb->ki_filp;
	struct inode *inode = file_inode(file);
	struct address_space *mapping = inode->i_mapping;
	struct data_inode *di = DI(inode);
	loff_t pos = iocb->ki_pos;
	ssize_t done = 0;
	struct page *pages;
	unsigned int order;
	long host;
	int err = 0;

	if (!iov_iter_count(to))
		return 0;
	if (pos < 0)
		return -EINVAL;
	pages = data_bounce(&order, (pos & ~PAGE_MASK) + iov_iter_count(to));
	if (!pages)
		return -ENOMEM;
	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	mutex_unlock(&di->host_lock);
	if (host < 0) {
		err = host;
		goto out;
	}
	while (iov_iter_count(to)) {
		bool cached[DATA_PAGES] = {};
		loff_t size = i_size_read(inode);
		pgoff_t first = pos >> PAGE_SHIFT;
		size_t from = pos & ~PAGE_MASK, length, copied;
		unsigned int count, i, run;

		if (pos >= size)
			break;
		count = min_t(loff_t, 1U << order,
			      DIV_ROUND_UP(min_t(loff_t, size, pos + iov_iter_count(to)), PAGE_SIZE) -
				      first);
		filemap_invalidate_lock_shared(mapping);
		/* A page a program maps holds the file's last bytes: those are read from there. */
		for (i = 0; mapping->nrpages && i < count; i++) {
			struct folio *folio = filemap_get_folio(mapping, first + i);

			if (IS_ERR(folio))
				continue;
			if (folio_test_uptodate(folio)) {
				cached[i] = data_folio_bytes(folio, page_address(pages + i));
				if (!cached[i]) {
					err = data_found(folio);
					cached[i] = !err && data_folio_bytes(folio, page_address(pages + i));
					if (!cached[i] && !err)
						err = -EIO;
				}
			} else {
				/* Read from the host's file while the cache still fills it. */
				pr_info_ratelimited("hosted data: read of page %lu of file %lu (%pD) from the host's file while its cached page is not filled yet\n",
						    first + i, inode->i_ino, file);
			}
			folio_put(folio);
			if (err)
				break;
		}
		for (i = 0; !err && i < count; i = run) {
			for (run = i; run < count && !cached[run]; run++)
				;
			if (run > i)
				err = data_read_pages(inode, host, first + i, pages + i, run - i, true);
			while (run < count && cached[run])
				run++;
		}
		filemap_invalidate_unlock_shared(mapping);
		if (err)
			break;
		length = min_t(loff_t, ((size_t)count << PAGE_SHIFT) - from, size - pos);
		/* The program's memory may be a mapping of this file, so nothing is held for it. */
		copied = copy_to_iter(page_address(pages) + from, length, to);
		pos += copied;
		done += copied;
		if (copied < length) {
			if (!done)
				err = -EFAULT;
			break;
		}
	}
	iocb->ki_pos = pos;
	file_accessed(file->private_data);
	data_copy_attr(inode);
out:
	__free_pages(pages, order);
	return done ?: err;
}

/* Who asks for room, and how much of what is counted as given is what is asked for now. */
struct data_ask {
	struct super_block *sb;
	u64 own;
	/* How much is asked for. */
	u64 length;
};

/* Asks the host of its volume, for what the files here take of it (taken.c). */
static long data_ask_host(void *of, struct taken_answer *answer)
{
	struct data_ask *ask = of;
	struct data_fs *fs = FS(ask->sb);

	/* What programs wrote to pages they map gets to the volume soon, and what was given may. */
	answer->waiting = ((u64)max(wb_stat(&ask->sb->s_bdi->wb, WB_RECLAIMABLE), 0L) << PAGE_SHIFT) +
			  max_t(s64, atomic64_read(&fs->given.bytes) - ask->own, 0);
	/* The ext4 of plain files has none of the host's volume to keep for anybody. */
	answer->kept = fs->plain ? 0 : hosted_ext4_keeps(fs->lower_sb);
	/* Before the host is asked: what comes meanwhile counts twice for a moment, and never not at all. */
	answer->coming = max_t(s64, atomic64_read_acquire(&fs->coming), 0);
	return hosted_host->folder_space(fs->folder, "/", 1, &answer->total, &answer->free);
}

static bool data_may_all(void *of)
{
	struct data_ask *ask = of;

	return hosted_ext4_gives_all(FS(ask->sb)->lower_sb);
}

/* Takes room of the host's volume for `length` bytes, `own` of which are counted as given already. */
static long data_take_once(void *of)
{
	struct data_ask *ask = of;

	return taken_take(&FS(ask->sb)->taken, ask->length, data_ask_host, data_may_all, ask);
}

static int data_take_room(struct super_block *sb, u64 length, u64 own)
{
	struct data_ask ask = { .sb = sb, .own = own, .length = length };

	return hosted_with_room(FS(sb)->folder, length, data_take_once, &ask);
}

/* Whether the ext4 has room for more names and files, as when somebody else had it grow just now. */
static bool data_has_places(struct data_fs *fs)
{
	struct path path = { .mnt = fs->lower_mnt, .dentry = fs->lower_mnt->mnt_root };
	struct kstatfs has;

	return !vfs_statfs(&path, &has) && has.f_ffree > has.f_files / 16 &&
	       has.f_bavail > has.f_blocks / 16;
}

/*
 * Gives the ext4 the size of the host's disk, which may have grown since it was made. That of plain files grows
 * when it has no room for a name or a file.
 */
static void data_grow_work(struct work_struct *work)
{
	struct data_fs *fs = container_of(work, struct data_fs, grow_work);
	bool full = xchg(&fs->full, false);
	unsigned long total, free;
	int grown;

	if (hosted_host->folder_space(fs->folder, "/", 1, &total, &free))
		return;
	/* It has names alone, and is twice as large each time it is full of them. */
	if (fs->plain) {
		if (!full || data_has_places(fs))
			return;
		total = min_t(u64, total, 2 * bdev_nr_bytes(fs->lower_sb->s_bdev));
	}
	grown = hosted_ext4_grow(fs->lower_sb, total, full);
	WRITE_ONCE(fs->volume, total);
	if (grown < 0)
		pr_err("hosted_data: the ext4 does not grow to the host's disk of %lu bytes: %d\n",
		       total, grown);
}

/*
 * Whatever ext4's disk has by now is let go of when this returns. A file that was cut and then removed goes
 * with its cut, and lets go of the rest after that.
 */
static void data_release_now(struct data_fs *fs)
{
	queue_work(system_unbound_wq, &fs->release_work);
	flush_work(&fs->release_work);
	flush_work(&fs->release_work);
}

/*
 * There was no room. What files let go of is the host's again only once ext4's disk has that they did, so
 * room may be on its way: this has it there now, and says whether any came back since `let_go` was
 * `seen`. All who come here meanwhile wait for the same transaction. With nothing on its way it says no at
 * once. What waits for the end of a checkpoint is not on its way.
 *
 * The caller may hold the inode lock of any file here, a program's memory (a page that is written to) and
 * a write of this file system: nothing that release_work waits for needs one of them. It takes the
 * locks of a file that is cut: the mapping's invalidate lock, host_lock, pages and that of ext4's
 * inode. No program's memory is touched under those, which would need that of who waits here. Not to
 * be held: any of those, a checkpoint's lock, and a write of the ext4 (mnt_want_write()), as one that is
 * being frozen waits for its writes to end and lets no other begin, also not one that release_work waits
 * for. So room is asked for again from the start, and not where it was refused.
 */
static bool data_room_back(struct data_fs *fs, unsigned long seen)
{
	/* Who frees memory does not wait for a worker, which may need some. */
	if (current->flags & PF_MEMALLOC)
		return false;
	WRITE_ONCE(fs->hurry, true);
	data_release_now(fs);
	return READ_ONCE(fs->let_go) != seen;
}

/* -ENOSPC when the host's volume has no room for what the ext4 would write, or 0. */
static int data_full(struct data_fs *fs)
{
	struct room *room = hosted_disk_room(fs->lower_sb->s_bdev);

	return room ? room_to_add(room) : 0;
}

/*
 * Whether what ended with `answer` is to be done again. When a checkpoint has to begin before anything
 * changes, it began here, or `answer` says why it cannot. That waits for ext4's journal: the caller holds
 * no lock that who reads the file takes. For room it is done again once, which `waited` says.
 */
bool data_again(struct data_fs *fs, long *answer, unsigned long seen, bool *waited)
{
	if (*answer == CHECKPOINT_FIRST) {
		int lasts = checkpoint_lasts(fs->checkpoint);

		if (lasts < 0)
			*answer = lasts;
		return lasts >= 0;
	}
	if (*answer != -ENOSPC || *waited)
		return false;
	*waited = true;
	/* The ext4 of plain files was full, and not the host's volume. */
	if (fs->plain && !(current->flags & PF_MEMALLOC) && !data_has_places(fs) && !data_full(fs)) {
		WRITE_ONCE(fs->full, true);
		queue_work(system_long_wq, &fs->grow_work);
		flush_work(&fs->grow_work);
		if (data_has_places(fs))
			return true;
	}
	return data_room_back(fs, seen);
}

/*
 * Whether something may be added to what the ext4 keeps: a name, a file, an attribute, or a place
 * of a file. On a host's volume that is full that is refused here, before the ext4 begins with it:
 * once it began it cannot be told that there is no room. What takes things away goes on.
 */
int data_adds(struct super_block *sb)
{
	return data_full(FS(sb));
}

/*
 * ext4 keeps room in the lower file as `mode` says, for what the host's volume has room for. It has
 * the room it says it has (data_statfs()), so when the ext4 has none it grows to the host's disk
 * first, and is asked again. What the file has blocks for already takes nothing, and is never refused.
 * `given` says that the rest is counted as given (data_give()).
 */
static int data_keep_room(struct super_block *sb, struct file *lower, int mode, loff_t pos,
			  loff_t length, bool given)
{
	struct data_fs *fs = FS(sb);
	u64 lacks = hosted_ext4_lacks(file_inode(lower), pos, length);
	int err = lacks ? data_adds(sb) : 0;

	if (!err)
		err = data_take_room(sb, lacks, given ? lacks : 0);
	if (err)
		return err;
	err = vfs_fallocate(lower, mode, pos, length);
	/* Neither the kernel's own workers nor who frees memory wait for another one here. */
	if (err == -ENOSPC && !(current->flags & (PF_MEMALLOC | PF_WQ_WORKER))) {
		WRITE_ONCE(fs->full, true);
		queue_work(system_long_wq, &fs->grow_work);
		flush_work(&fs->grow_work);
		err = vfs_fallocate(lower, mode, pos, length);
	}
	if (err)
		taken_back(&fs->taken, lacks);
	return err;
}

/* What of the pages from `pos` up to `end` ext4 has no blocks for is no longer given. */
static void data_give_back(struct inode *inode, loff_t pos, loff_t end)
{
	loff_t past;

	for (; hosted_ext4_lacking(DI(inode)->lower, &pos, end, &past); pos = past)
		given_gone(&FS(inode->i_sb)->given, inode->i_ino, pos >> PAGE_SHIFT,
			   (past - 1) >> PAGE_SHIFT, false);
}

/*
 * What of the pages from `pos` up to `end` ext4 has no blocks for is about to be given room, and written
 * later. It counts before the host is asked, so that nobody else is given it. The caller holds the
 * inode's lock, and the file's name.
 */
static int data_give(struct inode *inode, loff_t pos, loff_t end)
{
	loff_t at = pos, past;

	for (; hosted_ext4_lacking(DI(inode)->lower, &at, end, &past); at = past) {
		int err = given_add(&FS(inode->i_sb)->given, inode->i_ino, at >> PAGE_SHIFT,
				    (past - 1) >> PAGE_SHIFT);

		if (err) {
			data_give_back(inode, pos, at);
			return err;
		}
	}
	return 0;
}

/*
 * Finds the first part from `at` up to `end` that ext4 has blocks for and the host has no room for, and
 * that is not counted: 1, or 0 when there is none, or an error. The caller holds host_lock.
 */
static int data_uncounted(struct inode *inode, unsigned long host, loff_t *at, loff_t end, loff_t *past)
{
	loff_t until;

	while (*at < end && hosted_ext4_having(DI(inode)->lower, at, end, &until)) {
		unsigned long stop = until, first, last;
		long hole = host ? hosted_host->file_hole(host, *at, until - *at, &stop) : *at;

		if (hole < 0)
			return hole;
		first = hole >> PAGE_SHIFT;
		if (hole < until &&
		    given_lacking(&FS(inode->i_sb)->given, inode->i_ino, &first,
				  (stop - 1) >> PAGE_SHIFT, &last)) {
			*at = (loff_t)first << PAGE_SHIFT;
			*past = (loff_t)(last + 1) << PAGE_SHIFT;
			return 1;
		}
		*at = hole < until ? stop : until;
		cond_resched();
	}
	return 0;
}

/*
 * A crash may leave ext4 with blocks for pages that never got to the host, or that the host let go of just
 * before (data_clear_tail()). Nobody has their room since. A file that was cut to nothing or is new has no
 * blocks, so nothing is asked of the host for it. Says whether the file has any, or an error. It is looked at once.
 */
static int data_stale(struct inode *inode)
{
	struct data_inode *di = DI(inode);
	loff_t at = 0, past;
	int found = 0;
	long host;

	/* It stays so: from here on what the host has no room for is counted. */
	if (smp_load_acquire(&di->looked) && !di->stale)
		return 0;
	mutex_lock(&di->host_lock);
	if (!di->looked) {
		host = data_host(inode, false);
		found = host < 0 ? host :
				   data_uncounted(inode, host, &at, inode->i_sb->s_maxbytes, &past);
		if (found >= 0) {
			di->stale = found;
			smp_store_release(&di->looked, true);
		}
	}
	if (found >= 0)
		found = di->stale;
	mutex_unlock(&di->host_lock);
	return found;
}

/*
 * Takes room for what of the pages from `pos` up to `end` a crash left without any, as for new ones. With
 * `give` they are written later, and count until then: the caller holds the file's name.
 */
static int data_take_stale(struct inode *inode, loff_t pos, loff_t end, bool give)
{
	struct given *given = &FS(inode->i_sb)->given;
	struct data_inode *di = DI(inode);
	int found = data_stale(inode), err = 0;
	loff_t past;
	long host;

	if (found <= 0)
		return found;
	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	if (host < 0)
		err = host;
	for (; !err; pos = past) {
		unsigned long first, last;

		err = data_uncounted(inode, host, &pos, end, &past);
		if (err <= 0)
			break;
		first = pos >> PAGE_SHIFT;
		last = (past - 1) >> PAGE_SHIFT;
		err = give ? given_add(given, inode->i_ino, first, last) : 0;
		if (err)
			break;
		err = data_take_room(inode->i_sb, past - pos, give ? past - pos : 0);
		if (err && give)
			given_gone(given, inode->i_ino, first, last, false);
	}
	mutex_unlock(&di->host_lock);
	return err;
}

/* What data_allocate() had room kept for was not written: whoever writes there later asks for it again. */
static void data_unwritten(struct inode *inode)
{
	mutex_lock(&DI(inode)->host_lock);
	data_suspect(DI(inode));
	mutex_unlock(&DI(inode)->host_lock);
}

/*
 * ext4 keeps room for the `length` bytes from `pos` of the file, which a write fills: it counts
 * them for quotas, and refuses them when there is no room, as it does for its own writes.
 */
static int data_allocate(struct inode *inode, struct file *lower, loff_t pos, loff_t length)
{
	struct data_inode *di = DI(inode);
	loff_t end = pos + length;
	int err;

	err = data_take_stale(inode, pos, end, false);
	if (err)
		return err;
	if (!di->holes && end <= di->allocated)
		return 0;
	/*
	 * A file with holes may have these blocks all the same. The ext4 is not asked for them again then:
	 * that takes its journal and changes nothing, and most of what is written to such a file is
	 * written to pages it has.
	 */
	if (di->holes && !hosted_ext4_lacks(di->lower, pos, length))
		return 0;
	if (pos > di->allocated)
		di->holes = true;
	err = data_keep_room(inode->i_sb, lower, FALLOC_FL_KEEP_SIZE, pos, length, false);
	/* ext4 gives whole blocks: what is added to the last one later needs nothing of it. */
	if (!err && end > di->allocated)
		di->allocated = round_up(end, i_blocksize(di->lower));
	return err;
}

/*
 * The page of the end of a file that grows is made clean in the host's file (data_clear_tail()), once after the
 * file was opened or cut. What the cache has of it goes first: written meanwhile, it would be lost.
 */
static int data_flush_tail(struct inode *inode, loff_t size)
{
	if (DI(inode)->tail_clean || !(size & ~PAGE_MASK))
		return 0;
	return data_flush(inode->i_mapping, size - 1, size - 1);
}

/* Those of a file's pages that wait go to the host when it has as many as it may, and `more` are to come. */
static int data_flush_parts(struct inode *inode, unsigned int more)
{
	int err;

	if (!more || atomic_read(&DI(inode)->parts) + more <= DATA_PARTS)
		return 0;
	err = data_flush(inode->i_mapping, 0, LLONG_MAX);
	/* With no room for them now, this write goes its own way, and says what it finds. */
	return err == CHECKPOINT_FIRST ? err : 0;
}

/* How data_write_range() writes. */
enum {
	/* The bytes are the file's own, which may make it longer. Without, they are fs-verity's, past the end. */
	DATA_OWN = 1,
	/* A part of a page may wait for the rest: nobody asked for the bytes to be on a disk, or past the cache. */
	DATA_WAITS = 2,
};

/*
 * Writes the `length` bytes at `from` of the pages from `pages`, which are to go to file
 * position `pos`, where `from` is that position within its page. A page that the cache has, as a program maps
 * it or it waits for more, has them written into it. A part of another goes to such a page, with what the file
 * held around it. Whole pages, and those that are filled at the end of the file, go to the host's file. The
 * caller holds the inode's lock, or nobody else may write to the file. A cut of the host's
 * file (data_trim()) is kept off by the invalidate lock, until the file has the length of what is written.
 */
static int data_write_range(struct inode *inode, struct page *pages, loff_t pos, size_t length,
			    unsigned int how)
{
	/* What becomes of each page: written now, or through the host's cache, or into the kernel's. */
	enum { NOW, THROUGH, HERE } way[DATA_PAGES] = {};
	struct address_space *mapping = inode->i_mapping;
	struct data_inode *di = DI(inode);
	/* What the cache has, locked, so that nobody writes it meanwhile. */
	struct folio *folios[DATA_PAGES] = {};
	size_t from = pos & ~PAGE_MASK;
	pgoff_t first = pos >> PAGE_SHIFT;
	unsigned int count = DIV_ROUND_UP(from + length, PAGE_SIZE), more = 0, i, run;
	loff_t size = i_size_read(inode), end = pos + length;
	struct page *old = NULL;
	unsigned long through = 0;
	bool data = how & DATA_OWN;
	long host;
	int err = 0;

	filemap_invalidate_lock(mapping);
	if (data && end > size)
		err = data_flush_tail(inode, size);
	if (!err && how & DATA_WAITS) {
		if (from && !xa_load(&mapping->i_pages, first))
			more++;
		if (end & ~PAGE_MASK && (count > 1 || !from) &&
		    !xa_load(&mapping->i_pages, first + count - 1))
			more++;
		err = data_flush_parts(inode, more);
	}
	if (err)
		goto unlock;
	mutex_lock(&di->host_lock);
	host = data_host(inode, true);
	err = host < 0 ? host : 0;
	if (!err && data && end > size)
		err = data_clear_tail(inode, host, size);
	mutex_unlock(&di->host_lock);
	if (err)
		goto unlock;
	/* Nothing is changed in this loop. */
	for (i = 0; i < count; i++) {
		loff_t at = (loff_t)(first + i) << PAGE_SHIFT;
		size_t start = i ? 0 : from;
		size_t stop = min_t(size_t, PAGE_SIZE, from + length - ((size_t)i << PAGE_SHIFT));
		bool whole = start == 0 && stop == PAGE_SIZE;
		bool filled = whole || (stop == PAGE_SIZE && data && at + PAGE_SIZE >= size);
		struct folio *folio = NULL;

		if (data && mapping->nrpages) {
			folio = filemap_lock_folio(mapping, first + i);
			if (IS_ERR(folio)) {
				folio = NULL;
			} else if (!folio_test_uptodate(folio)) {
				folio_unlock(folio);
				folio_put(folio);
				folio = NULL;
			}
			folios[i] = folio;
		}
		/* One that a program maps, or that waits for more still. */
		if (folio && (!folio_test_private(folio) || folio_mapped(folio) ||
			      (!filled && how & DATA_WAITS)))
			way[i] = HERE;
		else if (!folio && !filled)
			way[i] = data && how & DATA_WAITS ? HERE : THROUGH;
		if (folio && way[i] == HERE) {
			/* What is written there is nowhere else until it goes to the host's file. */
			err = data_here(folio);
			if (err)
				break;
		}
		if (way[i] == HERE && !(folio && folio_test_dirty(folio))) {
			/* It goes to the host's file later, when nobody can be told that there is no room. */
			err = checkpoint_take(FS(inode->i_sb)->checkpoint, inode->i_ino, at);
			if (err)
				break;
		}
		if (whole || (folio && way[i] == HERE))
			continue;
		/* A part of a page: the rest of it is what the file holds there. */
		if (!old) {
			old = alloc_page(GFP_KERNEL);
			if (!old) {
				err = -ENOMEM;
				break;
			}
		}
		if (way[i] == THROUGH && !through)
			through = data_through(inode, host);
		if (folio)
			err = data_folio_bytes(folio, page_address(old)) ? 0 : -EIO;
		else if (!data || (at < size && (start || at + stop < size)))
			err = data_read_pages(inode, way[i] == THROUGH ? through : host, first + i, old, 1,
					      data);
		else
			clear_page(page_address(old));
		if (err)
			break;
		memcpy(page_address(pages + i), page_address(old), start);
		memcpy(page_address(pages + i) + stop, page_address(old) + stop, PAGE_SIZE - stop);
	}
	/* What is new here comes into the cache. A page that may not wait is written as it is. */
	for (i = 0; !err && i < count; i++) {
		if (way[i] != HERE || folios[i])
			continue;
		folios[i] = data_part_new(inode, first + i, pages + i);
		if (!folios[i]) {
			if (!through)
				through = data_through(inode, host);
			way[i] = THROUGH;
		}
	}
	for (i = 0; !err && i < count; i = run) {
		/* Whole pages in one call, and a page of which a part was written in its own way. */
		for (run = i; run < count && way[run] != HERE && way[run] == way[i]; run++) {
			/* The room to keep what it was in was taken as it was first written. */
			if (!err && folios[run] && folio_test_dirty(folios[run]))
				err = checkpoint_gather(FS(inode->i_sb)->checkpoint, inode->i_ino, host,
							folio_pos(folios[run]), PAGE_SIZE, true);
			/* It may be under way to the host, as it was. */
			if (folios[run])
				folio_wait_writeback(folios[run]);
		}
		if (!err && run > i)
			err = data_write_pages(inode, way[i] == THROUGH ? through : host,
					       (loff_t)(first + i) << PAGE_SHIFT, pages + i,
					       run - i);
		if (run == i)
			run++;
	}
	for (i = 0; i < count; i++) {
		struct folio *folio = folios[i];
		size_t start = i ? 0 : from;
		size_t stop = min_t(size_t, PAGE_SIZE, from + length - ((size_t)i << PAGE_SHIFT));

		if (!folio)
			continue;
		if (way[i] != HERE) {
			/* The host has it now, with what waited there. */
			if (!err) {
				folio_cancel_dirty(folio);
				data_part_ends(folio);
				filemap_remove_folio(folio);
			}
		} else if (!err) {
			/* One that was mapped once and has stayed is let go of as any other is. */
			if (folio_mapped(folio))
				data_part_ends(folio);
			else if (!folio_test_private(folio))
				data_part_waits(inode, folio);
			data_folio_put(folio, start, page_address(pages + i) + start, stop - start);
			/* Before the file has the length: ext4 is given none that ends after this page. */
			folio_mark_dirty(folio);
		} else if (folio_test_private(folio) && !folio_test_dirty(folio) &&
			   !folio_test_writeback(folio)) {
			/* It came here for what was not written after all. */
			data_part_ends(folio);
			filemap_remove_folio(folio);
		}
	}
	if (!err && data && end > size) {
		i_size_write(inode, end);
		mark_inode_dirty(inode);
	}
	for (i = 0; i < count; i++) {
		if (!folios[i])
			continue;
		folio_unlock(folios[i]);
		folio_put(folios[i]);
	}
unlock:
	filemap_invalidate_unlock(mapping);
	if (old)
		__free_page(old);
	return err;
}

/*
 * A write of `length` bytes at `pos` goes to the host 64 KiB at a time. What they were is kept for up to
 * 1 MiB of them at once, so that the host's disk is waited for once. Returns up to where: each part
 * that is written sees to its own when that is not kept here.
 */
static loff_t data_keep_ahead(struct inode *inode, loff_t pos, size_t length)
{
	struct checkpoint *checkpoint = FS(inode->i_sb)->checkpoint;
	struct data_inode *di = DI(inode);
	long host;

	length = min_t(size_t, length, SZ_1M);
	if (checkpoint_look(checkpoint) > 0) {
		mutex_lock(&di->host_lock);
		host = data_host(inode, false);
		mutex_unlock(&di->host_lock);
		if (host > 0)
			checkpoint_gather(checkpoint, inode->i_ino, host, pos, length, false);
	}
	return pos + length;
}

/* What a change of the file's bytes does to ext4's inode: its times, and set-ids it loses. */
int data_modified(struct inode *inode, struct file *lower)
{
	int err;

	file_start_write(lower);
	err = file_modified(lower);
	file_end_write(lower);
	data_copy_attr(inode);
	return err;
}

static ssize_t data_write_iter(struct kiocb *iocb, struct iov_iter *from)
{
	struct file *file = iocb->ki_filp;
	struct file *lower = file->private_data;
	struct inode *inode = file_inode(file);
	ssize_t done = 0, err;
	struct page *pages = NULL;
	unsigned int order;
	loff_t kept = 0;
	/* Room was waited for, and nothing was written since. */
	bool waited = false;
	unsigned long seen = 0;
	size_t got = 0;

	inode_lock(inode);
	err = generic_write_checks(iocb, from);
	if (err <= 0)
		goto unlock;
	err = data_modified(inode, lower);
	if (err)
		goto unlock;
	pages = data_bounce(&order, (iocb->ki_pos & ~PAGE_MASK) + iov_iter_count(from));
	if (!pages) {
		err = -ENOMEM;
		goto unlock;
	}
again:
	while (iov_iter_count(from)) {
		loff_t pos = iocb->ki_pos;
		size_t offset = pos & ~PAGE_MASK;
		size_t length = min_t(size_t, iov_iter_count(from), (PAGE_SIZE << order) - offset);

		got = 0;
		seen = READ_ONCE(FS(inode->i_sb)->let_go);
		file_start_write(lower);
		err = data_allocate(inode, lower, pos, length);
		file_end_write(lower);
		if (err)
			break;
		/* Copied before any lock: the program's memory may be a mapping of this file. */
		got = copy_from_iter(page_address(pages) + offset, length, from);
		if (!got) {
			err = -EFAULT;
			break;
		}
		if (pos >= kept)
			kept = data_keep_ahead(inode, pos, got + iov_iter_count(from));
		err = data_write_range(inode, pages, pos, got,
				       iocb->ki_flags & IOCB_DIRECT || iocb_is_dsync(iocb) ?
					       DATA_OWN : DATA_OWN | DATA_WAITS);
		if (err)
			break;
		iocb->ki_pos = pos + got;
		done += got;
		waited = false;
	}
	/* ext4 may have kept room for some of it. */
	if (err)
		data_unwritten(inode);
	/*
	 * A checkpoint has to begin first. Who reads the file does not wait for that. Who else changes it does,
	 * for the same reason.
	 */
	if (err == CHECKPOINT_FIRST) {
		iov_iter_revert(from, got);
		got = 0;
		kept = 0;
		err = checkpoint_lasts(FS(inode->i_sb)->checkpoint);
		if (err >= 0)
			goto again;
	}
	/* The file has no room for it, or a checkpoint none for what was there. */
	if (err == -ENOSPC && !waited && data_room_back(FS(inode->i_sb), seen)) {
		iov_iter_revert(from, got);
		waited = true;
		goto again;
	}
	__free_pages(pages, order);
unlock:
	inode_unlock(inode);
	if (done)
		return generic_write_sync(iocb, done);
	return err;
}

/* -------- pages a program maps -------- */

/*
 * Whether `vma` runs the file as code on a processor that fetches instructions apart from what is written.
 * The kernel brings a page to those that fetch it at the address it has the page at itself
 * (mm/code_arm64.c), so the page has to be in its memory.
 */
static bool data_is_code(const struct vm_area_struct *vma)
{
	return IS_ENABLED(CONFIG_ARM64) && (vma->vm_flags & VM_EXEC);
}

/* Whether the page has to be brought before `vma` maps it: another program has it, or it is code. */
static bool data_elsewhere(struct folio *folio, const struct vm_area_struct *vma)
{
	const void *at = folio_address(folio);

	return hosted_page_elsewhere_for(at, vma->vm_mm) ||
	       (data_is_code(vma) && hosted_page_elsewhere(at));
}

/*
 * Puts the bytes of `bytes` into the new page of the file's cache `folio`, which the faulting
 * program is the first to map: in that program's memory when the host can, else the kernel's.
 */
static void data_place(struct vm_area_struct *vma, struct folio *folio, struct page *bytes)
{
	unsigned long thread = current->thread.guest;

	if (hosted_host->page_owners && thread && vma->vm_mm == current->mm && !data_is_code(vma) &&
	    hosted_host->page_copy(folio_pfn(folio) << PAGE_SHIFT,
				   page_to_pfn(bytes) << PAGE_SHIFT, thread))
		return;
	copy_highpage(folio_page(folio, 0), bytes);
	hosted_page_rest(folio_address(folio));
}

/*
 * The pages a fault at page `index` reads, from `*start`, as the kernel's readahead picks them
 * for a mapped file: the page alone where the program said its reads are random, or where most
 * faults found no page read ahead; else as many pages as the file's readahead allows, on from
 * where the last read ended when the fault is there or the program said its reads are in order,
 * and around the page otherwise. Only pages of the mapping and of the file.
 */
static unsigned int data_window(struct vm_fault *vmf, pgoff_t pages, pgoff_t *start)
{
	struct vm_area_struct *vma = vmf->vma;
	struct file_ra_state *ra = &vma->vm_file->f_ra;
	pgoff_t index = vmf->pgoff, first = vma->vm_pgoff;
	pgoff_t end = min_t(pgoff_t, first + vma_pages(vma), pages);
	unsigned int size = ra->ra_pages;

	*start = index;
	if (vma->vm_flags & VM_RAND_READ || size <= 1)
		return 1;
	if (!(vma->vm_flags & VM_SEQ_READ) && index != ra->start + ra->size) {
		if (READ_ONCE(ra->mmap_miss) > DATA_LOTSAMISS)
			return 1;
		*start = index - min_t(pgoff_t, index - first, size / 2);
	}
	ra->start = *start;
	ra->size = min_t(pgoff_t, size, end - *start);
	return ra->size;
}

/*
 * Reads the `count` pages of the file from `start` that its cache does not have into new pages
 * of the cache, each in the memory of the program that faulted. Returns an error when the page
 * of the fault could not be had, else 0.
 *
 * Pages of the file that follow each other are pages of memory that do, where there is a block of
 * them, so that the host shows them to the program together (hosted_space_mapped()). Each is a page of
 * its own for all else, and those of a block that no page of the file needs are free again at the end.
 */
static int data_read_window(struct vm_fault *vmf, pgoff_t start, unsigned int count)
{
	struct vm_area_struct *vma = vmf->vma;
	struct inode *inode = file_inode(vma->vm_file);
	struct address_space *mapping = inode->i_mapping;
	struct data_inode *di = DI(inode);
	struct folio *folios[DATA_PAGES];
	pgoff_t at = start, end = start + count;
	struct page *bytes, *block = NULL;
	unsigned int order, left = 0;
	bool blocks;
	int err = 0;
	long host;

	/* The bytes are decrypted in pages of the fault's own, and go where the folios' are. */
	bytes = data_bounce(&order, (size_t)count << PAGE_SHIFT);
	if (!bytes)
		return -ENOMEM;
	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	mutex_unlock(&di->host_lock);
	if (host < 0) {
		err = host;
		goto out;
	}
	blocks = order;
	while (at < end) {
		pgoff_t run = at;
		unsigned int n = 0, i;
		int failed = 0;

		/* The list of new pages of the processor that they are added on is let go of below. */
		migrate_disable();
		for (; run < end && n < (1U << order); run++) {
			gfp_t gfp = run == vmf->pgoff ? mapping_gfp_mask(mapping) :
							readahead_gfp_mask(mapping);
			struct folio *folio;

			if (!left && blocks) {
				block = alloc_pages(readahead_gfp_mask(mapping), order);
				/* With none now there is none for the pages after it either. */
				blocks = block;
				if (block) {
					split_page(block, order);
					left = 1U << order;
				}
			}
			folio = left ? page_folio(block) : filemap_alloc_folio(gfp, 0);
			if (!folio) {
				failed = -ENOMEM;
				break;
			}
			failed = filemap_add_folio(mapping, folio, run, gfp);
			if (failed) {
				/* One of a block is for the next page. */
				if (!left)
					folio_put(folio);
				break;
			}
			if (left) {
				block++;
				left--;
			}
			folios[n++] = folio;
		}
		/*
		 * It would hold the pages after the last mapping of them ended, which the program may see on
		 * another processor: data_vma_close() has every processor let go of its list then, and waits.
		 */
		if (n)
			lru_add_drain();
		migrate_enable();
		if (!n) {
			/* A page the cache has already is passed over; the fault's own is a failure. */
			if (run < end && run == vmf->pgoff && failed != -EEXIST) {
				err = failed;
				break;
			}
			at = run + 1;
			continue;
		}
		failed = data_read_pages(inode, host, at, bytes, n, true);
		for (i = 0; i < n; i++) {
			if (!failed) {
				data_place(vma, folios[i], bytes + i);
				folio_mark_uptodate(folios[i]);
			} else {
				filemap_remove_folio(folios[i]);
			}
			folio_unlock(folios[i]);
			folio_put(folios[i]);
		}
		if (failed && vmf->pgoff >= at && vmf->pgoff < at + n) {
			err = failed;
			break;
		}
		at += n;
	}
out:
	while (left--)
		__free_page(block++);
	__free_pages(bytes, order);
	return err;
}

static vm_fault_t data_fault(struct vm_fault *vmf)
{
	struct file_ra_state *ra = &vmf->vma->vm_file->f_ra;
	struct inode *inode = file_inode(vmf->vma->vm_file);
	struct address_space *mapping = inode->i_mapping;
	pgoff_t index = vmf->pgoff, pages, start;
	bool read = false;
	struct folio *folio;
	unsigned int count;
	vm_fault_t ret;
	int err;

	filemap_invalidate_lock_shared(mapping);
again:
	pages = DIV_ROUND_UP(i_size_read(inode), PAGE_SIZE);
	if (index >= pages) {
		ret = VM_FAULT_SIGBUS;
		goto out;
	}
	folio = filemap_lock_folio(mapping, index);
	if (!IS_ERR(folio)) {
		if (folio->mapping != mapping || !folio_test_uptodate(folio)) {
			folio_unlock(folio);
			folio_put(folio);
			goto again;
		}
		/*
		 * A page another program mapped first is in that program's memory: one that a
		 * second program maps is once in memory that both have, where the first one puts
		 * it, and the kernel's process has no part in it after that. It is brought with
		 * the folio unlocked, as the program that has it may be waiting for the folio.
		 */
		if (data_elsewhere(folio, vmf->vma)) {
			data_test_way(WAY_BROUGHT);
			folio_unlock(folio);
			hosted_page_here(folio_address(folio));
			hosted_page_rest(folio_address(folio));
			err = data_found(folio);
			folio_put(folio);
			if (!err)
				goto again;
			ret = vmf_error(err);
			goto out;
		}
		/* It goes to the host as any page that a program maps from here on, and is the program's. */
		if (folio_test_private(folio)) {
			data_part_ends(folio);
			hosted_page_rest(folio_address(folio));
		}
		/* A page read ahead was used. */
		if (!read && READ_ONCE(ra->mmap_miss))
			WRITE_ONCE(ra->mmap_miss, ra->mmap_miss - 1);
		vmf->page = folio_file_page(folio, index);
		ret = VM_FAULT_LOCKED;
		goto out;
	}
	if (READ_ONCE(ra->mmap_miss) < DATA_LOTSAMISS * 10)
		WRITE_ONCE(ra->mmap_miss, ra->mmap_miss + 1);
	data_test_way(WAY_READ);
	count = data_window(vmf, pages, &start);
	err = data_read_window(vmf, start, count);
	if (err) {
		ret = vmf_error(err);
		goto out;
	}
	read = true;
	goto again;
out:
	filemap_invalidate_unlock_shared(mapping);
	return ret;
}

/* Has the page at `pos` of a file that is `size` long, whose ext4 file is `lower`, have room to be written. */
static int data_page_room(struct inode *inode, struct file *lower, loff_t pos, loff_t size)
{
	int err;

	file_start_write(lower);
	err = data_allocate(inode, lower, pos, min_t(loff_t, PAGE_SIZE, size - pos));
	/* The page goes to the host's file later, when nobody can be told that there is no room. */
	if (!err)
		err = checkpoint_take(FS(inode->i_sb)->checkpoint, inode->i_ino, pos);
	if (!err)
		err = file_update_time(lower);
	file_end_write(lower);
	if (err)
		data_unwritten(inode);
	return err;
}

static vm_fault_t data_page_mkwrite(struct vm_fault *vmf)
{
	struct file *file = vmf->vma->vm_file;
	struct inode *inode = file_inode(file);
	struct folio *folio = page_folio(vmf->page);
	loff_t pos = folio_pos(folio), size = i_size_read(inode);
	vm_fault_t ret;
	int err;

	sb_start_pagefault(inode->i_sb);
	if (pos >= size) {
		ret = VM_FAULT_NOPAGE;
		goto out;
	}
	/*
	 * What is written to the page is nowhere else until it goes to the host's file, and the
	 * host may end the program's process before: it is written in memory the kernel has too.
	 * With the folio unlocked, as for any page that is brought.
	 */
	if (hosted_page_elsewhere(folio_address(folio))) {
		hosted_page_here(folio_address(folio));
		hosted_page_rest(folio_address(folio));
		err = data_found(folio);
		if (err) {
			ret = vmf_error(err);
			goto out;
		}
	}
	err = DATA_ASK(inode->i_sb, data_page_room(inode, file->private_data, pos, size));
	data_copy_attr(inode);
	folio_lock(folio);
	if (folio->mapping != inode->i_mapping || folio_pos(folio) >= i_size_read(inode)) {
		folio_unlock(folio);
		data_unwritten(inode);
		ret = VM_FAULT_NOPAGE;
		goto out;
	}
	if (err) {
		folio_unlock(folio);
		ret = vmf_error(err);
		goto out;
	}
	folio_mark_dirty(folio);
	folio_wait_stable(folio);
	ret = VM_FAULT_LOCKED;
out:
	sb_end_pagefault(inode->i_sb);
	return ret;
}

/*
 * Whether the cache has a page of `first` to `last` that nothing maps. With `bring`, the bytes
 * of each such page are brought out of the memory of the program that had it.
 */
static bool data_left(struct address_space *mapping, pgoff_t first, pgoff_t last, bool bring)
{
	struct folio_batch batch;
	pgoff_t at = first;
	bool left = false;
	unsigned int i;

	folio_batch_init(&batch);
	while ((bring || !left) && filemap_get_folios(mapping, &at, last, &batch)) {
		for (i = 0; i < folio_batch_count(&batch); i++) {
			struct folio *folio = batch.folios[i];

			if (folio_mapped(folio))
				continue;
			left = true;
			if (!bring)
				break;
			hosted_page_here(folio_address(folio));
			hosted_page_rest(folio_address(folio));
		}
		folio_batch_release(&batch);
		cond_resched();
	}
	return left;
}

/*
 * A mapping ends. The pages of it that no other mapping has go to the host's file, if they
 * were written, and leave the cache: their bytes are in the memory of the program that had
 * them, which may end next. A processor's list of new pages would hold a page that was read lately, and
 * keep it in the cache with no program to be in the memory of: whoever read it had that processor let go
 * of it (data_read_window()). This processor's list goes here, and the others' only when a page is still
 * there: each has to be woken for that, and all are waited for. One that somebody else holds, as a
 * transfer that is under way does, has to stay, and is brought out of the program's memory. When
 * the program's process is gone by then, whoever wants the page next has it read again.
 */
static void data_vma_close(struct vm_area_struct *vma)
{
	struct address_space *mapping = vma->vm_file->f_mapping;
	pgoff_t first = vma->vm_pgoff, last = first + vma_pages(vma) - 1;

	if (!mapping->nrpages)
		return;
	filemap_write_and_wait_range(mapping, (loff_t)first << PAGE_SHIFT,
				     ((loff_t)last << PAGE_SHIFT) + PAGE_SIZE - 1);
	lru_add_drain();
	invalidate_mapping_pages(mapping, first, last);
	if (!data_left(mapping, first, last, false))
		return;
	data_test_way(WAY_DRAINED);
	lru_add_drain_all();
	invalidate_mapping_pages(mapping, first, last);
	data_left(mapping, first, last, true);
}

/*
 * Whether a page that another program has in its memory may be mapped for this one before it is
 * brought. The fault tells the host of the pages it mapped after the last (hosted_space_mapped()), with
 * no folio locked, and the host brings those that are elsewhere before it shows them: all of them with
 * one wait for the program that has them, and with no more memory than before, as they leave that one's.
 * What faults in another way tells of each page at once, and the page of a program that ended has to be
 * read again: those come one by one, as does code that has to be in the kernel's memory before it is
 * mapped (data_is_code()).
 */
static bool data_brought_later(struct folio *folio, const struct vm_area_struct *vma)
{
	const struct hosted_mapped *mapped = current->thread.mapped;

	return mapped && mapped->around && vma->vm_mm == current->mm && !data_is_code(vma) &&
	       !hosted_page_lost(folio_address(folio));
}

/*
 * Maps the pages of the cache around a fault, as filemap_map_pages() does, unless one of them is
 * in another program's memory and cannot be brought once it is mapped: this program would map other
 * bytes than the cache holds. The kernel calls this under rcu_read_lock(), where nothing may be brought,
 * so the fault maps its own page alone then (data_fault(), which brings it), and each other page as it is
 * touched.
 */
static vm_fault_t data_map_pages(struct vm_fault *vmf, pgoff_t start, pgoff_t end)
{
	XA_STATE(xas, &vmf->vma->vm_file->f_mapping->i_pages, start);
	struct folio *folio;
	vm_fault_t answer;

	if (hosted_host->page_owners) {
		xas_for_each(&xas, folio, end) {
			if (xas_retry(&xas, folio) || xa_is_value(folio))
				continue;
			if (data_elsewhere(folio, vmf->vma) && !data_brought_later(folio, vmf->vma)) {
				data_test_way(WAY_ELSEWHERE);
				return 0;
			}
		}
	}
	answer = filemap_map_pages(vmf, start, end);
	data_test_way(answer ? WAY_AROUND : WAY_ABSENT);
	return answer;
}

static const struct vm_operations_struct data_vm_ops = {
	.fault		= data_fault,
	.map_pages	= data_map_pages,
	.page_mkwrite	= data_page_mkwrite,
	.close		= data_vma_close,
};

static int data_mmap(struct file *file, struct vm_area_struct *vma)
{
	file_accessed(file->private_data);
	vma->vm_ops = &data_vm_ops;
	return 0;
}

/*
 * What the pages that data_writepages() is about to write were is kept, those that follow each other in
 * one, and all of it is on the host's disk at once as the first is written. What fails here is seen as
 * each is written, but for CHECKPOINT_FIRST: then none is.
 */
static int data_keep_dirty(struct address_space *mapping, struct writeback_control *wbc,
			   unsigned long host)
{
	struct inode *inode = mapping->host;
	struct checkpoint *checkpoint = FS(inode->i_sb)->checkpoint;
	pgoff_t at = wbc->range_cyclic ? 0 : wbc->range_start >> PAGE_SHIFT;
	pgoff_t last = wbc->range_cyclic ? -1 : wbc->range_end >> PAGE_SHIFT;
	pgoff_t first = 0, end = 0;
	struct folio_batch batch;
	int lasts = checkpoint_look(checkpoint);
	unsigned int i;

	if (lasts <= 0)
		return lasts == CHECKPOINT_FIRST ? lasts : 0;
	folio_batch_init(&batch);
	while (filemap_get_folios_tag(mapping, &at, last, PAGECACHE_TAG_DIRTY, &batch)) {
		for (i = 0; i < folio_batch_count(&batch); i++) {
			pgoff_t index = batch.folios[i]->index;

			if (index != end) {
				checkpoint_gather(checkpoint, inode->i_ino, host,
						  (loff_t)first << PAGE_SHIFT,
						  (loff_t)(end - first) << PAGE_SHIFT, true);
				first = index;
			}
			end = index + 1;
		}
		folio_batch_release(&batch);
		cond_resched();
	}
	checkpoint_gather(checkpoint, inode->i_ino, host, (loff_t)first << PAGE_SHIFT,
			  (loff_t)(end - first) << PAGE_SHIFT, true);
	return 0;
}

/* Says CHECKPOINT_FIRST when that is so: what was not written is still to be. */
static int data_writepages_once(struct address_space *mapping, struct writeback_control *wbc,
				bool cached)
{
	struct inode *inode = mapping->host;
	struct data_inode *di = DI(inode);
	struct folio *folio = NULL;
	struct data_seen seen = data_look(di);
	loff_t from, to = min(data_after(wbc->range_end),
			      data_tagged(mapping, 0, PAGECACHE_TAG_WRITEBACK));
	struct page *bytes;
	unsigned long into;
	int error = 0;
	long host;

	bytes = alloc_page(GFP_NOFS);
	if (!bytes)
		return -ENOMEM;
	mutex_lock(&di->host_lock);
	host = data_host(inode, true);
	mutex_unlock(&di->host_lock);
	if (host < 0) {
		__free_page(bytes);
		return host;
	}
	error = data_keep_dirty(mapping, wbc, host);
	if (error) {
		__free_page(bytes);
		return error;
	}
	into = cached ? data_through(inode, host) : host;
	from = wbc->range_cyclic ? (loff_t)mapping->writeback_index << PAGE_SHIFT :
				   round_down(wbc->range_start, PAGE_SIZE);
	while ((folio = writeback_iter(mapping, wbc, folio, &error))) {
		loff_t pos = folio_pos(folio), size = i_size_read(inode);

		/* This may be the last one that is written now. */
		if (wbc->sync_mode == WB_SYNC_NONE && wbc->nr_to_write <= 1)
			to = min_t(loff_t, to, pos + PAGE_SIZE);
		if (pos >= size) {
			folio_unlock(folio);
			continue;
		}
		folio_start_writeback(folio);
		folio_unlock(folio);
		/* A page that was written is in the kernel's memory. Zeros are not written for one that is not. */
		error = data_folio_bytes(folio, page_address(bytes)) ? 0 : -EIO;
		if (size - pos < PAGE_SIZE)
			memset(page_address(bytes) + (size - pos), 0, PAGE_SIZE - (size - pos));
		/* One that was written to since is kept now, in the room it took then. */
		error = error ?:
			checkpoint_gather(FS(inode->i_sb)->checkpoint, inode->i_ino, host, pos,
					  PAGE_SIZE, true) ?:
			data_write_pages(inode, into, pos, bytes, 1);
		/*
		 * A volume of the host that is full now may have room later, as others write to it too. The page
		 * stays to be written then, and a sync says until then that it is not.
		 */
		if (error == CHECKPOINT_FIRST || error == -ENOSPC)
			folio_redirty_for_writepage(wbc, folio);
		if (error && error != CHECKPOINT_FIRST)
			mapping_set_error(mapping, error);
		folio_end_writeback(folio);
		if (!error)
			data_part_written(mapping, folio);
	}
	__free_page(bytes);
	/*
	 * A page that somebody else is writing is not the host's yet. One that was under way as this began may
	 * have been left out, with what was written there after it went.
	 */
	if (!error)
		data_reached(di, seen, from,
			     min(to, data_tagged(mapping, from, PAGECACHE_TAG_WRITEBACK)));
	/* ext4 may have been given a length meanwhile that ends before these pages. */
	if (READ_ONCE(di->durable) < i_size_read(inode))
		__mark_inode_dirty(inode, I_DIRTY_DATASYNC);
	return error;
}

/* Nobody who asks for this holds a lock that who reads the file takes. Those who do use data_flush(). */
static int data_writepages_how(struct address_space *mapping, struct writeback_control *wbc, bool cached)
{
	int error, lasts;

	for (;;) {
		error = data_writepages_once(mapping, wbc, cached);
		if (error != CHECKPOINT_FIRST)
			return error;
		lasts = checkpoint_lasts(FS(mapping->host->i_sb)->checkpoint);
		if (lasts < 0)
			return lasts;
	}
}

static int data_writepages(struct address_space *mapping, struct writeback_control *wbc)
{
	return data_writepages_how(mapping, wbc, false);
}

/*
 * As filemap_write_and_wait_range(), with the mapping's invalidate lock held: when a checkpoint has to
 * begin before the pages are written, it says so, and the caller lets go of the lock for that.
 */
static int data_flush(struct address_space *mapping, loff_t start, loff_t end)
{
	struct writeback_control wbc = {
		.sync_mode	= WB_SYNC_ALL,
		.nr_to_write	= LONG_MAX,
		.range_start	= start,
		.range_end	= end,
	};
	int error = mapping->nrpages ? data_writepages_once(mapping, &wbc, false) : 0;
	int waited = filemap_fdatawait_range(mapping, start, end);

	return error ?: waited;
}

/* A page the kernel reads for itself: fs-verity's tree, or the file for another kernel user. */
static int data_read_folio(struct file *file, struct folio *folio)
{
	struct inode *inode = folio->mapping->host;
	struct data_inode *di = DI(inode);
	bool data = folio->index < DIV_ROUND_UP(i_size_read(inode), PAGE_SIZE) ||
		    !IS_VERITY(inode);
	long host;
	int err;

	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	mutex_unlock(&di->host_lock);
	err = host < 0 ? host :
			 data_read_pages(inode, host, folio->index, folio_page(folio, 0), 1, data);
	if (!err)
		folio_mark_uptodate(folio);
	folio_unlock(folio);
	return err;
}

bool hosted_data_page(const void *page)
{
	struct address_space *mapping;

	/* What is behind the memory is pages of the host's files, whose records say other things. */
	if (__pa(page) >= hosted_host->memory_size)
		return false;
	mapping = folio_mapping(virt_to_folio(page));
	return mapping && mapping->a_ops == &data_aops;
}

static const struct address_space_operations data_aops = {
	.read_folio	= data_read_folio,
	.writepages	= data_writepages,
	.dirty_folio	= filemap_dirty_folio,
	.invalidate_folio = data_invalidate_folio,
	.release_folio	= data_release_folio,
	.migrate_folio	= filemap_migrate_folio,
};

/* -------- a file whose pages are shown -------- */

bool hosted_data_file(struct file *file)
{
	return S_ISREG(file_inode(file)->i_mode) &&
	       (file->f_mapping->a_ops == &data_aops || plain_file(file));
}

/*
 * A file that is not encrypted is in the host's file as it is, so the host's cache may have it as
 * it has any file's. What an encrypted one holds, decrypted, may be in no cache of the host's.
 */
long hosted_data_open_shown(struct file *file, loff_t length, const char **why)
{
	struct inode *inode = file_inode(file);
	struct data_fs *fs = FS(inode->i_sb);
	struct hosted_about about;
	char path[PATH_ROOM];
	unsigned long open;
	long answer;
	int room;

	if (IS_ENCRYPTED(DI(inode)->lower)) {
		*why = "the file they are in is encrypted, and what it holds may be decrypted in no cache of the host's";
		return -EPERM;
	}
	if (IS_VERITY(inode)) {
		*why = "fs-verity checks each page that is read of the file they are in";
		return -EPERM;
	}
	/* What was written before goes to the host's file first. */
	answer = vfs_fsync(file, 0);
	if (answer) {
		*why = "the file they are in could not be written to the host's disk";
		return answer;
	}
	*why = "the host does not open the file they are in";
	room = data_path(fs, inode->i_ino, path, sizeof(path));
	if (room >= sizeof(path))
		return -ENAMETOOLONG;
	answer = hosted_host->file_open(fs->folder, path, room, HOSTED_READ, &about, &open);
	if (answer)
		return answer;
	if (about.size < length) {
		hosted_host->file_close(open);
		*why = "the host has not all of the file they are in";
		return -ENODATA;
	}
	return open;
}

/* -------- files -------- */

int data_open(struct inode *inode, struct file *file)
{
	struct data_fs *fs = FS(inode->i_sb);
	struct path path = { .mnt = fs->lower_mnt, .dentry = data_lower(file->f_path.dentry) };
	int flags = file->f_flags & ~(O_CREAT | O_EXCL | O_NOCTTY | O_TRUNC | O_DIRECT);
	struct file *lower;
	int err;

	if (!path.dentry)
		return -ENOENT;
	/* What is written past its end would go over the tree. */
	if (S_ISREG(inode->i_mode) && DI(inode)->tree && file->f_mode & FMODE_WRITE)
		return -EPERM;
	lower = dentry_open(&path, flags, current_cred());
	if (IS_ERR(lower))
		return PTR_ERR(lower);
	file->private_data = lower;
	if (!S_ISREG(inode->i_mode))
		return 0;
	err = fsverity_file_open(inode, file);
	if (err) {
		fput(lower);
		return err;
	}
	/* Nothing of a regular file is kept in the kernel's cache anyway. */
	file->f_mode |= FMODE_CAN_ODIRECT;
	atomic_inc(&DI(inode)->opens);
	if (file->f_mode & FMODE_WRITE) {
		const struct cred *was;

		mutex_lock(&DI(inode)->host_lock);
		was = DI(inode)->writer;
		DI(inode)->writer = get_cred(current_cred());
		DI(inode)->appends = file->f_flags & O_APPEND;
		mutex_unlock(&DI(inode)->host_lock);
		if (was)
			put_cred(was);
	}
	return 0;
}

int data_release(struct inode *inode, struct file *file)
{
	/*
	 * A program that empties a file and writes it anew has nothing of the old one left after a crash, and
	 * may close the new one without a sync. As ext4 does then, what was written goes on its way now, and the
	 * new length with it. Nobody waits for a disk. What fails stays to be written, and a sync says it.
	 */
	if (S_ISREG(inode->i_mode) && READ_ONCE(DI(inode)->emptied)) {
		WRITE_ONCE(DI(inode)->emptied, false);
		if (DI(inode)->lower->i_nlink)
			data_order(inode);
	}
	if (S_ISREG(inode->i_mode) && atomic_dec_and_test(&DI(inode)->opens)) {
		data_host_idle(inode);
		data_cut_over(inode);
	}
	fput(file->private_data);
	return 0;
}

int data_fsync(struct file *file, loff_t start, loff_t end, int datasync)
{
	struct inode *inode = file_inode(file);
	int err;

	if (S_ISREG(inode->i_mode)) {
		struct data_inode *di = DI(inode);
		struct data_seen seen = data_look(di);
		/* ext4 can say how long the file is only when the host has all that is before that. */
		loff_t from = seen.size > READ_ONCE(di->durable) ? min(start, READ_ONCE(di->durable)) : start;

		err = file_write_and_wait_range(file, from, end);
		if (!err) {
			data_reached(di, seen, from, data_after(end));
			err = data_commit(inode);
		}
		if (err)
			return err;
	}
	return vfs_fsync_range(file->private_data, start, end, datasync);
}

/*
 * Makes the `length` bytes from `pos` zeros: whole pages on the host as holes, parts of one
 * written. The caller holds the inode's lock and the cache has no page of them.
 */
static int data_zero_range(struct inode *inode, loff_t pos, loff_t length)
{
	struct data_inode *di = DI(inode);
	loff_t size = i_size_read(inode), end = min(pos + length, size);
	/* Nothing of the file is after its end, so the page of the end goes as a whole. */
	loff_t inner = round_up(pos, PAGE_SIZE);
	loff_t outer = end == size ? round_up(end, PAGE_SIZE) : round_down(end, PAGE_SIZE);
	struct page *page;
	long host;
	int err = 0;

	if (pos >= end)
		return 0;
	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	mutex_unlock(&di->host_lock);
	if (host <= 0)
		return host;
	if (inner < outer) {
		err = data_keep(inode, host, inner, outer - inner) ?:
		      data_clear(inode, host, inner, outer - inner);
		if (err)
			return err;
	}
	page = alloc_page(GFP_KERNEL);
	if (!page)
		return -ENOMEM;
	if (pos < inner || inner > outer) {
		loff_t at = round_down(pos, PAGE_SIZE);
		size_t start = pos - at, stop = min_t(loff_t, PAGE_SIZE, end - at);

		err = data_read_pages(inode, host, at >> PAGE_SHIFT, page, 1, true);
		if (!err) {
			memset(page_address(page) + start, 0, stop - start);
			err = data_write_pages(inode, host, at, page, 1);
		}
	}
	if (!err && end > outer && outer >= inner) {
		err = data_read_pages(inode, host, outer >> PAGE_SHIFT, page, 1, true);
		if (!err) {
			memset(page_address(page), 0, end - outer);
			err = data_write_pages(inode, host, outer, page, 1);
		}
	}
	__free_page(page);
	return err;
}

/* Whether the bytes of the host's file from `pos` up to `end` are zeros, read with `pages`. */
static bool data_nothing(unsigned long host, loff_t pos, loff_t end, struct page *pages,
			 unsigned int order)
{
	while (pos < end) {
		size_t length = min_t(loff_t, end - pos, PAGE_SIZE << order);
		long got = hosted_host->file_read(host, pos, page_address(pages), length);

		if (got < 0 || memchr_inv(page_address(pages), 0, got))
			return false;
		/* The host's file ends here. */
		if (got < length)
			return true;
		pos += length;
	}
	return true;
}

/*
 * The bytes from `from` up to `to` of the host's file of `inode` are zeros now, and the host may keep the
 * room of the piece of `one` bytes at `start` until one call clears it whole. It is cleared so when all
 * of it is zeros and nothing of it is on its way there. What ext4 has blocks for there is the file's still,
 * and is counted for it, also from `from` up to `to`: somebody may have written there since.
 *
 * The caller holds the mapping's invalidate lock, as all who write to the file do, so nobody does and
 * no page of it gets into the cache. Those that are there already may be written from it at any time:
 * their locks keep that off, from before the piece is read until it is cleared. host_lock would not, as
 * nobody holds it while pages are written.
 *
 * Says whether the file has to have its name (given_hold()) first, and then did nothing: that waits for
 * ext4's journal, and nobody can read the file meanwhile. With `named` the caller holds it.
 */
static bool data_rest(struct inode *inode, unsigned long host, loff_t start, loff_t from, loff_t to,
		      unsigned long one, bool named)
{
	struct data_inode *di = DI(inode);
	loff_t end = min_t(loff_t, start + one, round_up(READ_ONCE(di->host_end), PAGE_SIZE));
	loff_t near = to < end ? to : from - PAGE_SIZE;
	struct folio *folios[DATA_PAGES];
	bool counts = false, unnamed = false;
	unsigned int held = 0, order;
	struct page *pages;
	loff_t pos, past;

	/* The kernel has no buffer for larger ones, and no host that is known has them. */
	if (one > PAGE_SIZE * DATA_PAGES || start >= end || (from <= start && to >= end) ||
	    di->tree || di->verity_busy || !xa_empty(&di->shown.pieces))
		return false;
	pages = data_bounce(&order, PAGE_SIZE * DATA_PAGES);
	if (!pages)
		return false;
	/* Whoever writes to a plain file has this one, and not always the invalidate lock. */
	mutex_lock(&di->shown.showing);
	/* Mostly the rest is in use, which the page beside what was cleared says. */
	if (!data_nothing(host, near, near + PAGE_SIZE, pages, 0))
		goto free;
	/* The name has to be there before the host lets go. */
	pos = start;
	counts = hosted_ext4_having(di->lower, &pos, end, &past);
	unnamed = counts && !named;
	if (unnamed)
		goto free;
	for (pos = start; pos < end; pos += PAGE_SIZE) {
		struct folio *folio = filemap_lock_folio(inode->i_mapping, pos >> PAGE_SHIFT);

		if (IS_ERR(folio))
			continue;
		folios[held++] = folio;
		folio_wait_writeback(folio);
		if (folio_test_dirty(folio))
			goto unlock;
	}
	if (data_nothing(host, start, end, pages, order)) {
		int err = counts ? data_count_holes(inode, start, end) : 0;

		if (err || data_clear(inode, host, start, end - start))
			data_count_again(inode, host, start, end);
	}
unlock:
	while (held) {
		folio_unlock(folios[--held]);
		folio_put(folios[held]);
	}
free:
	mutex_unlock(&di->shown.showing);
	__free_pages(pages, order);
	return unnamed;
}

/*
 * As data_rest(), of the pieces at the two ends of what a hole made zeros. The caller holds no lock: somebody
 * may have written there since, and all is looked at anew.
 */
void data_rest_ends(struct inode *inode, loff_t pos, loff_t end)
{
	struct given *given = &FS(inode->i_sb)->given;
	struct data_inode *di = DI(inode);
	long one = READ_ONCE(FS(inode->i_sb)->as_one), host;
	loff_t size = i_size_read(inode), first, last;
	bool named = false, again;

	if (one <= (long)PAGE_SIZE)
		return;
	pos = round_up(pos, PAGE_SIZE);
	end = end >= size ? round_up(size, PAGE_SIZE) : round_down(end, PAGE_SIZE);
	if (pos >= end)
		return;
	first = round_down(pos, one);
	last = round_down(end - 1, one);
	do {
		inode_lock(inode);
		filemap_invalidate_lock(inode->i_mapping);
		mutex_lock(&di->host_lock);
		host = data_host(inode, false);
		mutex_unlock(&di->host_lock);
		again = host > 0 && (data_rest(inode, host, first, pos, end, one, named) ||
				     (last != first &&
				      data_rest(inode, host, last, pos, end, one, named)));
		filemap_invalidate_unlock(inode->i_mapping);
		inode_unlock(inode);
		/* Once more at most: it has its name then. */
		again = again && !given_hold(given, inode->i_ino, true);
		named |= again;
	} while (again);
	if (named)
		given_put(given, inode->i_ino);
}

static long data_fallocate_once(struct file *file, int mode, loff_t offset, loff_t length)
{
	struct inode *inode = file_inode(file);
	struct file *lower = file->private_data;
	struct address_space *mapping = inode->i_mapping;
	struct data_inode *di = DI(inode);
	struct given *given = &FS(inode->i_sb)->given;
	loff_t end = offset + length;
	bool named = false, zeros = false;
	long host;
	int err = 0;

	if (mode & ~(FALLOC_FL_KEEP_SIZE | FALLOC_FL_PUNCH_HOLE | FALLOC_FL_ZERO_RANGE))
		return -EOPNOTSUPP;
again:
	inode_lock(inode);
	if (mode & (FALLOC_FL_PUNCH_HOLE | FALLOC_FL_ZERO_RANGE)) {
		filemap_invalidate_lock(mapping);
		err = data_flush(mapping, offset, end - 1) ?:
		      data_edge(mapping, offset) ?: data_edge(mapping, end);
		if (!err) {
			loff_t size = i_size_read(inode);
			loff_t inner = round_up(offset, PAGE_SIZE);
			loff_t outer = end < size ? round_down(end, PAGE_SIZE) : round_up(size, PAGE_SIZE);

			/*
			 * The host has the room of these pages back. ext4 keeps the blocks of zeros, and
			 * lets go of those of a hole below.
			 */
			if (inner < outer)
				err = data_let_go(inode, inner, outer, named);
			/*
			 * The file is to have its name first, which waits for ext4's journal. Nobody who
			 * reads or writes it waits for that: nothing was changed yet, and all is looked at
			 * anew after it.
			 */
			if (err > 0) {
				filemap_invalidate_unlock(mapping);
				inode_unlock(inode);
				err = given_hold(given, inode->i_ino, true);
				if (err)
					return err;
				named = true;
				goto again;
			}
			if (!err) {
				truncate_pagecache_range(inode, offset, end - 1);
				err = data_zero_range(inode, offset, length);
			}
			if (err && inner < outer) {
				mutex_lock(&di->host_lock);
				host = data_host(inode, false);
				mutex_unlock(&di->host_lock);
				if (host > 0)
					data_count_again(inode, host, inner, outer);
			}
		}
		filemap_invalidate_unlock(mapping);
		if (err)
			goto out;
		zeros = true;
	}
	if (!(mode & FALLOC_FL_KEEP_SIZE) && end > i_size_read(inode)) {
		filemap_invalidate_lock(mapping);
		err = data_flush_tail(inode, i_size_read(inode));
		mutex_lock(&di->host_lock);
		host = err ? 0 : data_host(inode, true);
		if (!err)
			err = host < 0 ? host : data_clear_tail(inode, host, i_size_read(inode));
		mutex_unlock(&di->host_lock);
		filemap_invalidate_unlock(mapping);
		if (err)
			goto out;
	}
	if (mode & FALLOC_FL_PUNCH_HOLE) {
		/*
		 * ext4 lets go of the room of the whole blocks of a hole. A block at an edge keeps
		 * the rest of what it holds, and its room: ext4 would write zeros into it.
		 */
		unsigned int block = i_blocksize(di->lower);
		loff_t inner = round_up(offset, block), outer = round_down(end, block);

		err = inner < outer ? vfs_fallocate(lower, mode, inner, outer - inner) : 0;
		if (!err && inner < outer) {
			loff_t first = round_up(inner, PAGE_SIZE), past = round_down(outer, PAGE_SIZE);

			di->holes = true;
			if (first < past)
				given_gone(&FS(inode->i_sb)->given, inode->i_ino,
					   first >> PAGE_SHIFT, (past >> PAGE_SHIFT) - 1, false);
		}
	} else {
		/* What ext4's longer length is to point at is on the host's disk first. */
		if (!(mode & FALLOC_FL_KEEP_SIZE) && end > di->durable) {
			filemap_invalidate_lock(mapping);
			err = data_flush(mapping, di->durable, LLONG_MAX);
			filemap_invalidate_unlock(mapping);
			if (err)
				goto out;
			mutex_lock(&di->host_lock);
			if (di->host && di->unsynced)
				err = data_sync_host(di);
			mutex_unlock(&di->host_lock);
			if (err)
				goto out;
		}
		/* ext4 keeps room for the rest, which counts for quotas. */
		int stale = data_stale(inode);
		bool gives = stale > 0 || hosted_ext4_lacks(di->lower, offset, length);

		err = stale < 0 ? stale : 0;
		if (!err && gives)
			err = data_adds(inode->i_sb) ?:
			      given_hold(&FS(inode->i_sb)->given, inode->i_ino, false);
		if (err)
			goto out;
		err = data_take_stale(inode, offset, end, true);
		if (!err)
			err = data_give(inode, offset, end);
		if (!err) {
			err = data_keep_room(inode->i_sb, lower, mode & FALLOC_FL_KEEP_SIZE, offset,
					     length, true);
			if (err)
				data_give_back(inode, offset, end);
		}
		if (gives)
			given_put(&FS(inode->i_sb)->given, inode->i_ino);
	}
	if (err)
		goto out;
	if (!(mode & FALLOC_FL_PUNCH_HOLE) && end > di->allocated && !di->holes) {
		if (offset > di->allocated)
			di->holes = true;
		else
			di->allocated = end;
	}
	if (!(mode & FALLOC_FL_KEEP_SIZE)) {
		if (end > i_size_read(inode))
			i_size_write(inode, end);
		mutex_lock(&di->host_lock);
		di->durable = max(di->durable, i_size_read(di->lower));
		di->reached = max(di->reached, di->durable);
		mutex_unlock(&di->host_lock);
	}
	data_copy_attr(inode);
out:
	inode_unlock(inode);
	if (zeros)
		data_rest_ends(inode, offset, end);
	if (named)
		given_put(given, inode->i_ino);
	return err;
}

static long data_fallocate(struct file *file, int mode, loff_t offset, loff_t length)
{
	return DATA_ASK(file_inode(file)->i_sb, data_fallocate_once(file, mode, offset, length));
}

/* What ext4 is asked through a file: the keys and rules of encryption, and its own labels. */
long data_ioctl(struct file *file, unsigned int cmd, unsigned long arg)
{
	struct super_block *sb = file_inode(file)->i_sb;
	struct file *lower = file->private_data;
	long err, synced = 0;

	switch (cmd) {
	case FS_IOC_REMOVE_ENCRYPTION_KEY:
	case FS_IOC_REMOVE_ENCRYPTION_KEY_ALL_USERS:
		/*
		 * When this returns, what was written of the files is on the disk. ext4 sees to that for its own
		 * inodes alone, which have no pages. This also waits for the host files of removed files to be
		 * empty: they would count as in use. The key goes also when something could not be written.
		 */
		down_read(&sb->s_umount);
		synced = sync_filesystem(sb);
		up_read(&sb->s_umount);
		err = locked_remove(&FS(sb)->locked, sb, lower, cmd, arg);
		return err ?: synced;
	}
	if (FS(sb)->plain) {
		switch (cmd) {
		/* What is plain stays so. */
		case FS_IOC_SET_ENCRYPTION_POLICY:
		/* The super block has no functions for these, as an ext4 without fs-verity. */
		case FS_IOC_ENABLE_VERITY:
		case FS_IOC_MEASURE_VERITY:
		case FS_IOC_READ_VERITY_METADATA:
			return -EOPNOTSUPP;
		}
	}
	switch (cmd) {
	case FS_IOC_ENABLE_VERITY:
		return fsverity_ioctl_enable(file, (const void __user *)arg);
	case FS_IOC_MEASURE_VERITY:
		return fsverity_ioctl_measure(file, (void __user *)arg);
	case FS_IOC_READ_VERITY_METADATA:
		return fsverity_ioctl_read_metadata(file, (const void __user *)arg);
	case FS_IOC_SET_ENCRYPTION_POLICY:
	case FS_IOC_GET_ENCRYPTION_POLICY:
	case FS_IOC_GET_ENCRYPTION_POLICY_EX:
	case FS_IOC_GET_ENCRYPTION_PWSALT:
	case FS_IOC_ADD_ENCRYPTION_KEY:
	case FS_IOC_GET_ENCRYPTION_KEY_STATUS:
	case FS_IOC_GET_ENCRYPTION_NONCE:
	case FS_IOC_GETVERSION:
	case FS_IOC_GETFSLABEL:
		if (!lower->f_op->unlocked_ioctl)
			return -ENOTTY;
		err = lower->f_op->unlocked_ioctl(lower, cmd, arg);
		data_copy_attr(file_inode(file));
		return err;
	}
	return -ENOTTY;
}

static const struct file_operations data_file_fops = {
	.open		= data_open,
	.release	= data_release,
	.llseek		= generic_file_llseek,
	.read_iter	= data_read_iter,
	.write_iter	= data_write_iter,
	.mmap		= data_mmap,
	.fsync		= data_fsync,
	.fallocate	= data_fallocate,
	.unlocked_ioctl	= data_ioctl,
	.splice_read	= copy_splice_read,
	.splice_write	= iter_file_splice_write,
};

/* Whether the folder `dentry` is the one of the ext4 where this file system has a folder of its own. */
static bool data_hidden_place(struct dentry *dentry)
{
	return IS_ROOT(dentry) && data_lower(dentry) == FS(dentry->d_sb)->lower_sb->s_root;
}

static bool data_hidden_name(const char *name, unsigned int length)
{
	return length == strlen(GIVEN_FOLDER) && !memcmp(name, GIVEN_FOLDER, length);
}

/* Whoever lists that folder, and what ext4 tells of its names meanwhile. */
struct data_names {
	struct dir_context ctx;
	struct dir_context *to;
};

static bool data_name_found(struct dir_context *ctx, const char *name, int length, loff_t offset,
			    u64 ino, unsigned int type)
{
	struct data_names *names = container_of(ctx, struct data_names, ctx);

	if (data_hidden_name(name, length))
		return true;
	names->to->pos = ctx->pos;
	return names->to->actor(names->to, name, length, offset, ino, type);
}

static int data_iterate(struct file *file, struct dir_context *ctx)
{
	struct file *lower = file->private_data;
	struct data_names names = {
		.ctx = { .actor = data_name_found, .pos = ctx->pos, .count = ctx->count,
			 .dt_flags_mask = ctx->dt_flags_mask },
		.to = ctx,
	};
	bool root = data_hidden_place(file->f_path.dentry);
	int err;

	lower->f_pos = ctx->pos;
	err = iterate_dir(lower, root ? &names.ctx : ctx);
	if (root)
		ctx->pos = names.ctx.pos;
	data_copy_attr(file_inode(file));
	return err;
}

static loff_t data_dir_llseek(struct file *file, loff_t offset, int whence)
{
	loff_t pos = vfs_llseek(file->private_data, offset, whence);

	if (pos >= 0)
		file->f_pos = pos;
	return pos;
}

static const struct file_operations data_dir_fops = {
	.open		= data_open,
	.release	= data_release,
	.llseek		= data_dir_llseek,
	.read		= generic_read_dir,
	.iterate_shared	= data_iterate,
	.fsync		= data_fsync,
	.unlocked_ioctl	= data_ioctl,
};

/* -------- names -------- */

static struct dentry *data_lookup(struct inode *dir, struct dentry *dentry, unsigned int flags)
{
	struct qstr name = QSTR_LEN(dentry->d_name.name, dentry->d_name.len);
	struct dentry *lower;
	struct inode *inode = NULL;

	/* No program sees this file system's own folder, or makes something of that name. */
	if (data_hidden_place(dentry->d_parent) && data_hidden_name(name.name, name.len))
		return ERR_PTR(-ENOENT);
	lower = lookup_one_unlocked(&nop_mnt_idmap, &name, data_lower(dentry->d_parent));
	if (IS_ERR(lower))
		return ERR_CAST(lower);
	if (d_really_is_positive(lower)) {
		inode = data_inode_get(dir->i_sb, lower);
		if (IS_ERR(inode)) {
			dput(lower);
			return ERR_CAST(inode);
		}
	} else if (IS_CASEFOLDED(dir)) {
		/* As ext4: a name that is not there in another spelling is not kept. */
		dput(lower);
		return NULL;
	}
	dentry->d_fsdata = lower;
	return d_splice_alias(inode, dentry);
}

/* ext4's dentry for the name of `dentry`, in its folder, which is locked: unlock_child ends. */
static struct dentry *data_lock_child(struct dentry *dentry)
{
	struct dentry *parent = data_lower(dentry->d_parent);
	struct qstr name = QSTR_LEN(dentry->d_name.name, dentry->d_name.len);
	struct dentry *lower;

	inode_lock_nested(d_inode(parent), I_MUTEX_PARENT);
	lower = lookup_one(&nop_mnt_idmap, &name, parent);
	if (IS_ERR(lower))
		inode_unlock(d_inode(parent));
	return lower;
}

static void data_unlock_child(struct dentry *lower)
{
	inode_unlock(d_inode(lower->d_parent));
	dput(lower);
}

/* `dentry` names the file that ext4's dentry `lower` does from now on. */
static void data_name(struct dentry *dentry, struct dentry *lower, struct inode *inode)
{
	struct dentry *was = data_lower(dentry);

	WRITE_ONCE(dentry->d_fsdata, dget(lower));
	dput(was);
	d_instantiate(dentry, inode);
}

/* Makes a file, folder, link or special file at `dentry`, as ext4's. */
static int data_make_once(struct inode *dir, struct dentry *dentry, umode_t mode, dev_t rdev,
			  const char *target, bool excl)
{
	struct data_fs *fs = FS(dir->i_sb);
	struct inode *lower_dir, *inode;
	struct dentry *lower;
	int err, lasts;

	/* It begins before a file is made that is not to be there when things go back. */
	lasts = S_ISREG(mode) ? checkpoint_lasts(fs->checkpoint) : 0;
	err = lasts < 0 ? lasts : data_adds(dir->i_sb);
	/* A folder has a block of its own from the start. */
	if (!err && S_ISDIR(mode))
		err = data_take_room(dir->i_sb, i_blocksize(dir), 0);
	if (err)
		return err;
	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	lower = data_lock_child(dentry);
	err = PTR_ERR_OR_ZERO(lower);
	if (err)
		goto drop;
	lower_dir = d_inode(lower->d_parent);
	switch (mode & S_IFMT) {
	case S_IFREG:
		err = vfs_create(&nop_mnt_idmap, lower_dir, lower, mode, excl);
		break;
	case S_IFDIR: {
		struct dentry *made = vfs_mkdir(&nop_mnt_idmap, lower_dir, dget(lower), mode);

		err = PTR_ERR_OR_ZERO(made);
		if (!err && made != lower) {
			dput(lower);
			lower = made;
		} else if (!err) {
			dput(made);
		}
		break;
	}
	case S_IFLNK:
		err = vfs_symlink(&nop_mnt_idmap, lower_dir, lower, target);
		break;
	default:
		err = vfs_mknod(&nop_mnt_idmap, lower_dir, lower, mode, rdev);
		break;
	}
	if (!err && d_really_is_negative(lower))
		err = -ENOENT;
	if (!err) {
		inode = data_inode_get(dir->i_sb, lower);
		err = PTR_ERR_OR_ZERO(inode);
		if (!err) {
			if (S_ISREG(inode->i_mode))
				DI(inode)->fresh = true;
			if (S_ISREG(inode->i_mode) && lasts)
				checkpoint_made(fs->checkpoint, inode->i_ino);
			data_name(dentry, lower, inode);
		}
	}
	data_copy_attr(dir);
	data_unlock_child(lower);
drop:
	mnt_drop_write(fs->lower_mnt);
	return err;
}

static int data_make(struct inode *dir, struct dentry *dentry, umode_t mode, dev_t rdev,
		     const char *target, bool excl)
{
	return DATA_ASK(dir->i_sb, data_make_once(dir, dentry, mode, rdev, target, excl));
}

static int data_create(struct mnt_idmap *idmap, struct inode *dir, struct dentry *dentry,
		       umode_t mode, bool excl)
{
	return data_make(dir, dentry, mode | S_IFREG, 0, NULL, excl);
}

static struct dentry *data_mkdir(struct mnt_idmap *idmap, struct inode *dir,
				 struct dentry *dentry, umode_t mode)
{
	return ERR_PTR(data_make(dir, dentry, mode | S_IFDIR, 0, NULL, false));
}

static int data_symlink(struct mnt_idmap *idmap, struct inode *dir, struct dentry *dentry,
			const char *target)
{
	return data_make(dir, dentry, S_IFLNK | 0777, 0, target, false);
}

static int data_mknod(struct mnt_idmap *idmap, struct inode *dir, struct dentry *dentry,
		      umode_t mode, dev_t rdev)
{
	return data_make(dir, dentry, mode, rdev, NULL, false);
}

static int data_tmpfile_once(struct inode *dir, struct file *file, umode_t mode)
{
	struct data_fs *fs = FS(dir->i_sb);
	struct dentry *dentry = file->f_path.dentry;
	struct path parent = { .mnt = fs->lower_mnt, .dentry = data_lower(dentry->d_parent) };
	/*
	 * Only what the program itself asked for: the policy may let it append to such a file and
	 * neither read nor write anywhere in it, as Android's tombstoned.
	 */
	int flags = (file->f_flags & (O_ACCMODE | O_APPEND)) | O_LARGEFILE;
	struct file *lower;
	struct inode *inode;
	int err, lasts;

	lasts = checkpoint_lasts(fs->checkpoint);
	err = lasts < 0 ? lasts : data_adds(dir->i_sb);
	if (err)
		return err;
	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	lower = kernel_tmpfile_open(&nop_mnt_idmap, &parent, mode, flags, current_cred());
	err = PTR_ERR_OR_ZERO(lower);
	if (err)
		goto drop;
	inode = data_inode_get(dir->i_sb, lower->f_path.dentry);
	err = PTR_ERR_OR_ZERO(inode);
	if (!err) {
		DI(inode)->fresh = true;
		if (lasts)
			checkpoint_made(fs->checkpoint, inode->i_ino);
		WRITE_ONCE(dentry->d_fsdata, dget(lower->f_path.dentry));
		d_tmpfile(file, inode);
		err = finish_open_simple(file, 0);
	}
	fput(lower);
drop:
	mnt_drop_write(fs->lower_mnt);
	return err;
}

static int data_tmpfile(struct mnt_idmap *idmap, struct inode *dir, struct file *file,
			umode_t mode)
{
	return DATA_ASK(dir->i_sb, data_tmpfile_once(dir, file, mode));
}

static int data_link_once(struct dentry *old, struct inode *dir, struct dentry *dentry)
{
	struct data_fs *fs = FS(dir->i_sb);
	struct inode *inode = d_inode(old);
	struct dentry *lower;
	int err;

	err = data_adds(dir->i_sb);
	if (err)
		return err;
	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	lower = data_lock_child(dentry);
	err = PTR_ERR_OR_ZERO(lower);
	if (err)
		goto drop;
	err = vfs_link(data_lower(old), &nop_mnt_idmap, d_inode(lower->d_parent), lower, NULL);
	if (!err) {
		ihold(inode);
		data_name(dentry, lower, inode);
		data_copy_attr(inode);
	}
	data_copy_attr(dir);
	data_unlock_child(lower);
drop:
	mnt_drop_write(fs->lower_mnt);
	return err;
}

static int data_link(struct dentry *old, struct inode *dir, struct dentry *dentry)
{
	return DATA_ASK(dir->i_sb, data_link_once(old, dir, dentry));
}

/* Takes away the name of `dentry`, a folder's when `folder`. */
static int data_remove(struct inode *dir, struct dentry *dentry, bool folder)
{
	struct data_fs *fs = FS(dir->i_sb);
	struct inode *inode = d_inode(dentry);
	struct dentry *lower;
	int err;

	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	lower = data_lock_child(dentry);
	err = PTR_ERR_OR_ZERO(lower);
	if (err)
		goto drop;
	if (d_inode(lower) != DI(inode)->lower)
		err = -ENOENT;
	else if (folder)
		err = vfs_rmdir(&nop_mnt_idmap, d_inode(lower->d_parent), lower);
	else
		err = vfs_unlink(&nop_mnt_idmap, d_inode(lower->d_parent), lower, NULL);
	data_copy_attr(inode);
	data_copy_attr(dir);
	data_unlock_child(lower);
	/* As ext4: a name in a folder that does not tell large letters from small is not kept. */
	if (!err && IS_CASEFOLDED(dir))
		d_invalidate(dentry);
drop:
	mnt_drop_write(fs->lower_mnt);
	if (!err)
		data_cut_over(inode);
	return err;
}

static int data_unlink(struct inode *dir, struct dentry *dentry)
{
	return data_remove(dir, dentry, false);
}

static int data_rmdir(struct inode *dir, struct dentry *dentry)
{
	return data_remove(dir, dentry, true);
}

static int data_rename_once(struct inode *old_dir, struct dentry *old, struct inode *new_dir,
			    struct dentry *new, unsigned int flags)
{
	struct data_fs *fs = FS(old_dir->i_sb);
	struct dentry *old_parent = data_lower(old->d_parent);
	struct dentry *new_parent = data_lower(new->d_parent);
	struct qstr old_name = QSTR_LEN(old->d_name.name, old->d_name.len);
	struct qstr new_name = QSTR_LEN(new->d_name.name, new->d_name.len);
	struct dentry *trap, *lower_old, *lower_new;
	struct renamedata rd = {};
	int err;

	err = data_adds(old_dir->i_sb);
	if (err)
		return err;
	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	trap = lock_rename(old_parent, new_parent);
	err = PTR_ERR_OR_ZERO(trap);
	if (err)
		goto drop;
	lower_old = lookup_one(&nop_mnt_idmap, &old_name, old_parent);
	err = PTR_ERR_OR_ZERO(lower_old);
	if (err)
		goto unlock;
	lower_new = lookup_one(&nop_mnt_idmap, &new_name, new_parent);
	err = PTR_ERR_OR_ZERO(lower_new);
	if (err)
		goto put_old;
	err = -ENOENT;
	if (d_inode(lower_old) != DI(d_inode(old))->lower)
		goto put_new;
	if (d_really_is_positive(new) && d_inode(lower_new) != DI(d_inode(new))->lower)
		goto put_new;
	err = -EINVAL;
	if (lower_old == trap)
		goto put_new;
	err = -ENOTEMPTY;
	if (lower_new == trap)
		goto put_new;
	rd.mnt_idmap = &nop_mnt_idmap;
	rd.old_parent = old_parent;
	rd.old_dentry = lower_old;
	rd.new_parent = new_parent;
	rd.new_dentry = lower_new;
	rd.flags = flags;
	err = vfs_rename(&rd);
	data_copy_attr(old_dir);
	data_copy_attr(new_dir);
	data_copy_attr(d_inode(old));
	if (d_really_is_positive(new))
		data_copy_attr(d_inode(new));
put_new:
	dput(lower_new);
put_old:
	dput(lower_old);
unlock:
	unlock_rename(old_parent, new_parent);
drop:
	mnt_drop_write(fs->lower_mnt);
	return err;
}

static int data_rename(struct mnt_idmap *idmap, struct inode *old_dir, struct dentry *old,
		       struct inode *new_dir, struct dentry *new, unsigned int flags)
{
	int err;

	/*
	 * A program that writes a file anew and gives it the name of the old one expects one of the two after a
	 * crash. So does ext4, which has the new file's pages written before.
	 */
	if (d_really_is_positive(new) && !(flags & RENAME_EXCHANGE) && S_ISREG(d_inode(old)->i_mode)) {
		err = data_order(d_inode(old));
		if (err)
			return err;
	}
	err = DATA_ASK(old_dir->i_sb, data_rename_once(old_dir, old, new_dir, new, flags));
	if (!err && d_really_is_positive(new))
		data_cut_over(d_inode(new));
	return err;
}

/* -------- what is said of a file -------- */

/*
 * Has a work item empty the host's file of ext4's file `gone`, or cut that of `inode`, which was cut at
 * `end`, once ext4's disk has the transaction `change`. It lets go of the one that is given. `bytes` are
 * coming from the host's file of `gone`, and are counted already.
 */
void data_queue(struct data_fs *fs, struct inode *gone, struct inode *inode, bool cut, loff_t end,
		unsigned int change, u64 bytes)
{
	struct data_release *one = kmalloc(sizeof(*one), GFP_NOFS | __GFP_NOFAIL);
	bool now;

	one->gone = gone;
	one->inode = inode;
	one->cut = cut;
	one->end = end;
	one->change = change;
	one->bytes = bytes;
	spin_lock(&fs->lock);
	list_add_tail(&one->node, &fs->releases);
	/* If the journal is done with it already, it says nothing any more. Otherwise it finds this one there. */
	now = !fs->order || fs->closing || order_has(fs->order, change);
	spin_unlock(&fs->lock);
	if (now)
		queue_work(system_unbound_wq, &fs->release_work);
}

/*
 * When `inode` has no name any more and nobody has it open, the cut of its host's file that waits for ext4's
 * disk is over: the file is emptied with its removal. The cut would hold the inode until then, and all that is
 * left of the file with it. The caller has it itself. A work item that began with the cut holds it a while
 * longer, and what the file counts for is given back without waiting for that.
 */
static void data_cut_over(struct inode *inode)
{
	struct data_fs *fs = FS(inode->i_sb);
	struct data_inode *di = DI(inode);
	struct data_release *one, *next;
	LIST_HEAD(list);
	bool waits;

	if (!S_ISREG(inode->i_mode) || inode->i_nlink || atomic_read(&di->opens))
		return;
	limit_gone(inode);
	mutex_lock(&di->host_lock);
	waits = data_cut_waits(di);
	mutex_unlock(&di->host_lock);
	if (!waits)
		return;
	spin_lock(&fs->lock);
	list_for_each_entry_safe(one, next, &fs->releases, node)
		if (one->inode == inode)
			list_move_tail(&one->node, &list);
	spin_unlock(&fs->lock);
	list_for_each_entry_safe(one, next, &list, node) {
		if (one->cut)
			hosted_ext4_cut_end(di->lower);
		iput(inode);
		kfree(one);
	}
}

/* ext4's disk has another transaction. The journal's thread says so, which goes on at once. */
static void data_down(void *of)
{
	struct data_fs *fs = of;

	spin_lock(&fs->lock);
	if (!list_empty(&fs->releases))
		queue_work(system_unbound_wq, &fs->release_work);
	spin_unlock(&fs->lock);
}

/*
 * How many bytes from the page `index` of a file on are in the kernel's cache and still to be written. The host
 * may not have them.
 */
static u64 data_dirty(struct address_space *mapping, unsigned long index)
{
	XA_STATE(xas, &mapping->i_pages, index);
	struct folio *folio;
	u64 pages = 0;

	if (!mapping_tagged(mapping, PAGECACHE_TAG_DIRTY))
		return 0;
	rcu_read_lock();
	xas_for_each_marked(&xas, folio, ULONG_MAX, PAGECACHE_TAG_DIRTY) {
		if (xas_retry(&xas, folio))
			continue;
		pages++;
		if (need_resched()) {
			xas_pause(&xas);
			cond_resched_rcu();
		}
	}
	rcu_read_unlock();
	return pages << PAGE_SHIFT;
}

/*
 * The host's file `ino` is to let go of the room of `blocks` bytes of ext4's, of which it never had `less`,
 * and holds `most` at most. Says how much comes, and counts it. What a checkpoint may go back to stays, and is
 * not coming.
 */
u64 data_comes(struct data_fs *fs, unsigned long ino, u64 blocks, u64 less, u64 most)
{
	u64 bytes = min(blocks > less ? blocks - less : 0, most);

	if (!bytes || !checkpoint_may_cut(fs->checkpoint, ino))
		return 0;
	atomic64_add(bytes, &fs->coming);
	return bytes;
}

static int data_zero_range(struct inode *inode, loff_t pos, loff_t length);

static int data_setattr_once(struct mnt_idmap *idmap, struct dentry *dentry, struct iattr *attr)
{
	struct inode *inode = d_inode(dentry);
	struct address_space *mapping = inode->i_mapping;
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	struct dentry *lower = data_lower(dentry);
	struct iattr lower_attr = *attr;
	bool size = attr->ia_valid & ATTR_SIZE && S_ISREG(inode->i_mode);
	struct file *by = attr->ia_valid & ATTR_FILE ? attr->ia_file->private_data : NULL;
	bool cut = false;
	loff_t old = i_size_read(inode), new = attr->ia_size;
	long host = 0;
	u64 blocks;
	int err;

	if (!lower)
		return -ENOENT;
	err = setattr_prepare(idmap, dentry, attr);
	if (err)
		return err;
	/* ext4 has the file as a plain one, and would not refuse it. */
	if (size && di->tree)
		return -EPERM;
	/* ext4 is told what is to change; it works out the rest itself. */
	if (lower_attr.ia_valid & (ATTR_KILL_SUID | ATTR_KILL_SGID))
		lower_attr.ia_valid &= ~ATTR_MODE;
	lower_attr.ia_valid &= ~(ATTR_FILE | ATTR_OPEN);
	if (size)
		lower_attr.ia_valid &= ~ATTR_SIZE;
	/* Another owner may be one that quotas have no block for yet. */
	err = lower_attr.ia_valid & (ATTR_UID | ATTR_GID) ? data_adds(inode->i_sb) : 0;
	if (err)
		return err;
	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	if (size && fs->plain) {
		err = plain_resize(inode, new, by);
	} else if (size) {
		/* No file may be open with it, and its host file is not to be closed meanwhile. */
		atomic_inc(&di->opens);
		filemap_invalidate_lock(mapping);
		/*
		 * ext4 has the new length at once, so what is before that is the host's first. What is after a
		 * shorter one need not be: a volume with no room for it is no reason to keep it. It stays in the
		 * cache until the file is cut.
		 */
		if (new >= old && new > di->durable)
			err = data_flush(mapping, di->durable, LLONG_MAX);
		else if (new < old && min(new, di->durable) < round_up(new, PAGE_SIZE))
			err = data_flush(mapping, min(new, di->durable), round_up(new, PAGE_SIZE) - 1);
		if (!err && new < old)
			err = data_edge(mapping, new);
		if (!err && new < old && new & ~PAGE_MASK) {
			/* What the cut leaves of the last page holds nothing after the end. */
			truncate_pagecache_range(inode, new, round_up(new, PAGE_SIZE) - 1);
			err = data_zero_range(inode, new, round_up(new, PAGE_SIZE) - new);
		}
		mutex_lock(&di->host_lock);
		if (!err) {
			host = data_host(inode, new > old);
			err = host < 0 ? host : 0;
		}
		/* What ext4 is to point at is on the host's disk first. */
		if (!err && host && di->unsynced && new > di->durable)
			err = data_sync_host(di);
		if (!err && host && new > old)
			err = data_clear_tail(inode, host, old);
		/*
		 * From here on, a crash is to leave a word of the host's file, also when ext4 has the length
		 * already, or never had what is cut off.
		 */
		cut = !err && (new < old || new < i_size_read(di->lower));
		if (cut)
			hosted_ext4_cut_begin(di->lower);
		blocks = inode_get_bytes(di->lower);
		if (!err)
			err = data_lower_size(inode, new, current_cred(), false, new <= old, by);
		if (err && cut)
			hosted_ext4_cut_end(di->lower);
		if (!err) {
			di->durable = new;
			di->reached = new;
			di->cuts++;
			/* Whoever looks from here on sees the file as it was cut (data_look()). */
			i_size_write(inode, new);
			if (!new)
				WRITE_ONCE(di->emptied, true);
			if (new < old)
				di->tail_clean = false;
			if (new < di->allocated)
				di->allocated = round_up(new, i_blocksize(di->lower));
			/* ext4 let go of all that is after it, also of what was given past the end. */
			if (new <= old) {
				loff_t end = round_up(new, PAGE_SIZE);
				unsigned long first = end >> PAGE_SHIFT;
				u64 less = given_gone(&fs->given, inode->i_ino, first, ULONG_MAX, false) +
					   data_dirty(mapping, first), left = inode_get_bytes(di->lower);

				di->coming += data_comes(fs, inode->i_ino, blocks > left ? blocks - left : 0,
							 less, di->known && di->host_end > end ?
							       di->host_end - end : 0);
			}
			if (cut)
				di->cut = order_last(di->lower);
		}
		mutex_unlock(&di->host_lock);
		if (!err && new < old)
			truncate_pagecache(inode, new);
		/* The host has the room back once ext4's disk has the new length. */
		if (!err && (new < old || cut)) {
			ihold(inode);
			data_queue(fs, NULL, inode, cut, new, di->cut, 0);
			/* The host has zeros in the page of the end already. */
			if (new & ~PAGE_MASK)
				data_hurry(fs);
		}
		filemap_invalidate_unlock(mapping);
		atomic_dec(&di->opens);
		/* The work item that was given the inode closes it otherwise. */
		if (err || (new >= old && !cut))
			data_host_idle(inode);
	}
	if (!err && lower_attr.ia_valid & (ATTR_MODE | ATTR_UID | ATTR_GID | ATTR_ATIME |
					   ATTR_MTIME | ATTR_CTIME | ATTR_SIZE |
					   ATTR_KILL_SUID | ATTR_KILL_SGID)) {
		inode_lock(di->lower);
		err = notify_change(&nop_mnt_idmap, lower, &lower_attr, NULL);
		inode_unlock(di->lower);
	}
	mnt_drop_write(fs->lower_mnt);
	data_copy_attr(inode);
	return err;
}

static int data_setattr(struct mnt_idmap *idmap, struct dentry *dentry, struct iattr *attr)
{
	return DATA_ASK(dentry->d_sb, data_setattr_once(idmap, dentry, attr));
}

static int data_getattr(struct mnt_idmap *idmap, const struct path *path, struct kstat *stat,
			u32 mask, unsigned int flags)
{
	struct inode *inode = d_inode(path->dentry);
	struct path lower = { .mnt = FS(inode->i_sb)->lower_mnt,
			      .dentry = data_lower(path->dentry) };
	int err;

	if (!lower.dentry) {
		struct dentry *alias = data_lower_alias(inode);

		if (!alias)
			return -ENOENT;
		lower.dentry = alias;
		err = vfs_getattr_nosec(&lower, stat, mask, flags);
		dput(alias);
	} else {
		err = vfs_getattr_nosec(&lower, stat, mask, flags);
	}
	if (err)
		return err;
	stat->dev = inode->i_sb->s_dev;
	if (S_ISREG(inode->i_mode))
		stat->size = i_size_read(inode);
	if (S_ISREG(inode->i_mode) && FS(inode->i_sb)->plain && mask & STATX_BLOCKS)
		stat->blocks = plain_blocks(inode, stat->blocks);
	stat->attributes_mask |= STATX_ATTR_VERITY;
	if (IS_VERITY(inode))
		stat->attributes |= STATX_ATTR_VERITY;
	return 0;
}

/*
 * A walk of a path that holds nothing but rcu_read_lock() may come to an inode that goes at this moment
 * (data_evict_inode()). The walk is done again with what it goes through held then. An inode of ext4's that is
 * still seen here stays until the walk is over.
 */
int data_permission(struct mnt_idmap *idmap, struct inode *inode, int mask)
{
	struct inode *lower = READ_ONCE(DI(inode)->lower);

	if (!lower)
		return mask & MAY_NOT_BLOCK ? -ECHILD : -EIO;
	return inode_permission(&nop_mnt_idmap, lower, mask);
}

static const char *data_get_link(struct dentry *dentry, struct inode *inode,
				 struct delayed_call *done)
{
	if (!dentry)
		return ERR_PTR(-ECHILD);
	return vfs_get_link(data_lower(dentry), done);
}

static struct posix_acl *data_get_acl(struct mnt_idmap *idmap, struct dentry *dentry, int type)
{
	struct posix_acl *acl;

	acl = vfs_get_acl(&nop_mnt_idmap, data_lower(dentry),
			  type == ACL_TYPE_ACCESS ? XATTR_NAME_POSIX_ACL_ACCESS :
						    XATTR_NAME_POSIX_ACL_DEFAULT);
	if (PTR_ERR(acl) == -ENODATA || PTR_ERR(acl) == -EOPNOTSUPP)
		return NULL;
	return acl;
}

static int data_set_acl_once(struct dentry *dentry, struct posix_acl *acl, int type)
{
	const char *name = type == ACL_TYPE_ACCESS ? XATTR_NAME_POSIX_ACL_ACCESS :
						     XATTR_NAME_POSIX_ACL_DEFAULT;
	struct data_fs *fs = FS(dentry->d_sb);
	int err;

	err = acl ? data_adds(dentry->d_sb) : 0;
	if (err)
		return err;
	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	if (acl)
		err = vfs_set_acl(&nop_mnt_idmap, data_lower(dentry), name, acl);
	else
		err = vfs_remove_acl(&nop_mnt_idmap, data_lower(dentry), name);
	if (err == -ENODATA)
		err = 0;
	mnt_drop_write(fs->lower_mnt);
	data_copy_attr(d_inode(dentry));
	return err;
}

static int data_set_acl(struct mnt_idmap *idmap, struct dentry *dentry, struct posix_acl *acl,
			int type)
{
	return DATA_ASK(dentry->d_sb, data_set_acl_once(dentry, acl, type));
}

/* Whether the extended attribute `name` is this file system's own, which no program reaches. */
static bool data_own_name(const char *name)
{
	return !strcmp(name, VERITY_PLACE) || !strcmp(name, CONTENTS_PLACE) ||
	       !strcmp(name, CHECKPOINT_MARK) || !strcmp(name, PLAIN_PLACE);
}

static ssize_t data_listxattr(struct dentry *dentry, char *list, size_t size)
{
	struct dentry *lower = data_lower(dentry);
	struct inode *lower_inode = d_inode(lower);
	ssize_t length;
	char *name;

	if (!lower_inode->i_op->listxattr)
		return -EOPNOTSUPP;
	length = lower_inode->i_op->listxattr(lower, list, size);
	if (length <= 0 || !size)
		return length;
	/* Those that are this file system's own. */
	for (name = list; name < list + length;) {
		size_t one = strnlen(name, list + length - name) + 1;

		if (data_own_name(name)) {
			memmove(name, name + one, list + length - name - one);
			length -= one;
			continue;
		}
		name += one;
	}
	return length;
}

static int data_fileattr_get(struct dentry *dentry, struct file_kattr *fa)
{
	int err = vfs_fileattr_get(data_lower(dentry), fa);

	if (!err && IS_VERITY(d_inode(dentry)))
		fa->flags |= FS_VERITY_FL;
	return err;
}

static int data_fileattr_set_once(struct dentry *dentry, struct file_kattr *fa)
{
	struct data_fs *fs = FS(dentry->d_sb);
	int err;

	fa->flags &= ~FS_VERITY_FL;
	err = data_adds(dentry->d_sb);
	if (err)
		return err;
	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	err = vfs_fileattr_set(&nop_mnt_idmap, data_lower(dentry), fa);
	mnt_drop_write(fs->lower_mnt);
	data_copy_attr(d_inode(dentry));
	return err;
}

static int data_fileattr_set(struct mnt_idmap *idmap, struct dentry *dentry,
			     struct file_kattr *fa)
{
	return DATA_ASK(dentry->d_sb, data_fileattr_set_once(dentry, fa));
}

static const struct inode_operations data_dir_iops = {
	.lookup		= data_lookup,
	.create		= data_create,
	.link		= data_link,
	.unlink		= data_unlink,
	.symlink	= data_symlink,
	.mkdir		= data_mkdir,
	.rmdir		= data_rmdir,
	.mknod		= data_mknod,
	.rename		= data_rename,
	.tmpfile	= data_tmpfile,
	.setattr	= data_setattr,
	.getattr	= data_getattr,
	.permission	= data_permission,
	.listxattr	= data_listxattr,
	.get_acl	= data_get_acl,
	.set_acl	= data_set_acl,
	.fileattr_get	= data_fileattr_get,
	.fileattr_set	= data_fileattr_set,
};

static const struct inode_operations data_file_iops = {
	.setattr	= data_setattr,
	.getattr	= data_getattr,
	.permission	= data_permission,
	.listxattr	= data_listxattr,
	.get_acl	= data_get_acl,
	.set_acl	= data_set_acl,
	.fileattr_get	= data_fileattr_get,
	.fileattr_set	= data_fileattr_set,
};

static const struct inode_operations data_link_iops = {
	.get_link	= data_get_link,
	.setattr	= data_setattr,
	.getattr	= data_getattr,
	.listxattr	= data_listxattr,
};

static const struct inode_operations data_special_iops = {
	.setattr	= data_setattr,
	.getattr	= data_getattr,
	.permission	= data_permission,
	.listxattr	= data_listxattr,
	.get_acl	= data_get_acl,
	.set_acl	= data_set_acl,
};

/* Every extended attribute is ext4's, but those that are this file system's own. */
static int data_xattr_get(const struct xattr_handler *handler, struct dentry *dentry,
			  struct inode *inode, const char *name, void *value, size_t size)
{
	struct dentry *lower = dentry ? data_lower(dentry) : NULL;
	int err;

	if (data_own_name(name))
		return -ENODATA;
	if (lower)
		return __vfs_getxattr(lower, DI(inode)->lower, name, value, size);
	lower = data_lower_alias(inode);
	if (!lower)
		return -ENODATA;
	err = __vfs_getxattr(lower, DI(inode)->lower, name, value, size);
	dput(lower);
	return err;
}

static int data_xattr_set_once(struct dentry *dentry, struct inode *inode, const char *name,
			       const void *value, size_t size, int flags)
{
	struct data_fs *fs = FS(inode->i_sb);
	struct dentry *lower = data_lower(dentry);
	int err;

	if (data_own_name(name))
		return -EPERM;
	err = value ? data_adds(inode->i_sb) : 0;
	if (err)
		return err;
	err = mnt_want_write(fs->lower_mnt);
	if (err)
		return err;
	/* What may be set was checked for this inode, which has the same owner and label. */
	inode_lock(DI(inode)->lower);
	if (value)
		err = __vfs_setxattr_noperm(&nop_mnt_idmap, lower, name, value, size, flags);
	else
		err = __vfs_removexattr(&nop_mnt_idmap, lower, name);
	inode_unlock(DI(inode)->lower);
	mnt_drop_write(fs->lower_mnt);
	data_copy_attr(inode);
	return err;
}

static int data_xattr_set(const struct xattr_handler *handler, struct mnt_idmap *idmap,
			  struct dentry *dentry, struct inode *inode, const char *name,
			  const void *value, size_t size, int flags)
{
	return DATA_ASK(inode->i_sb, data_xattr_set_once(dentry, inode, name, value, size, flags));
}

static const struct xattr_handler data_xattr_handler = {
	.prefix	= "",
	.get	= data_xattr_get,
	.set	= data_xattr_set,
};

static const struct xattr_handler * const data_xattr_handlers[] = {
	&data_xattr_handler,
	NULL,
};

/* -------- fs-verity -------- */

#ifdef CONFIG_FS_VERITY
struct data_verity_place {
	__le64 pos;
	__le32 size;
	__le32 unused;
};

static loff_t data_verity_pos(struct inode *inode)
{
	return round_up(i_size_read(inode), VERITY_ALIGN);
}

/* Writes `length` bytes of fs-verity's at `pos`, past the end of the file. */
static int data_write_kernel(struct inode *inode, loff_t pos, const void *bytes, size_t length)
{
	struct page *pages;
	unsigned int order;
	int err = 0;

	pages = data_bounce(&order, (pos & ~PAGE_MASK) + length);
	if (!pages)
		return -ENOMEM;
	while (!err && length) {
		size_t offset = pos & ~PAGE_MASK;
		size_t one = min_t(size_t, length, (PAGE_SIZE << order) - offset);

		/* The write encrypts the pages in place. */
		err = DATA_ASK(inode->i_sb, (memcpy(page_address(pages) + offset, bytes, one),
					     data_write_range(inode, pages, pos, one, 0)));
		pos += one;
		bytes += one;
		length -= one;
	}
	__free_pages(pages, order);
	return err;
}

/* Reads `length` bytes of fs-verity's at `pos`, past the end of the file. */
static int data_read_kernel(struct inode *inode, loff_t pos, void *bytes, size_t length)
{
	struct data_inode *di = DI(inode);
	struct page *pages;
	unsigned int order;
	long host;
	int err = 0;

	mutex_lock(&di->host_lock);
	host = data_host(inode, false);
	mutex_unlock(&di->host_lock);
	if (host < 0)
		return host;
	pages = data_bounce(&order, (pos & ~PAGE_MASK) + length);
	if (!pages)
		return -ENOMEM;
	while (!err && length) {
		size_t offset = pos & ~PAGE_MASK;
		size_t one = min_t(size_t, length, (PAGE_SIZE << order) - offset);

		err = data_read_pages(inode, host, pos >> PAGE_SHIFT, pages,
				      DIV_ROUND_UP(offset + one, PAGE_SIZE), false);
		memcpy(bytes, page_address(pages) + offset, one);
		pos += one;
		bytes += one;
		length -= one;
	}
	__free_pages(pages, order);
	return err;
}

static int data_begin_enable_verity_once(struct file *filp)
{
	struct inode *inode = file_inode(filp);
	struct data_inode *di = DI(inode);
	long host;
	int err;

	if (di->verity_busy)
		return -EBUSY;
	err = filemap_write_and_wait(inode->i_mapping);
	if (err)
		return err;
	/* The tree goes after the end, where nothing of an earlier length may stay. */
	filemap_invalidate_lock(inode->i_mapping);
	mutex_lock(&di->host_lock);
	host = data_host(inode, true);
	err = host < 0 ? host : data_clear_tail(inode, host, i_size_read(inode));
	if (!err)
		di->verity_busy = true;
	mutex_unlock(&di->host_lock);
	filemap_invalidate_unlock(inode->i_mapping);
	return err;
}

static int data_begin_enable_verity(struct file *filp)
{
	return DATA_ASK(file_inode(filp)->i_sb, data_begin_enable_verity_once(filp));
}

static int data_end_enable_verity(struct file *filp, const void *desc, size_t desc_size,
				  u64 merkle_tree_size)
{
	struct inode *inode = file_inode(filp);
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	loff_t desc_pos = round_up(data_verity_pos(inode) + merkle_tree_size, PAGE_SIZE);
	struct data_verity_place place = {
		.pos = cpu_to_le64(desc_pos),
		.size = cpu_to_le32(desc_size),
	};
	struct dentry *lower;
	const struct cred *old;
	bool placed = false;
	int err;

	if (!desc) {
		err = 0;
		goto undo;
	}
	err = data_write_kernel(inode, desc_pos, desc, desc_size);
	if (!err)
		err = data_commit(inode);
	if (err)
		goto undo;
	/* The tree is on the host's disk before ext4 says the file has one. */
	lower = data_lower_alias(inode);
	err = lower ? 0 : -ENOENT;
	if (!err) {
		old = override_creds(fs->creds);
		err = mnt_want_write(fs->lower_mnt);
		if (!err) {
			inode_lock(di->lower);
			err = __vfs_setxattr_noperm(&nop_mnt_idmap, lower, VERITY_PLACE, &place,
						    sizeof(place), 0);
			placed = !err;
			inode_unlock(di->lower);
			mnt_drop_write(fs->lower_mnt);
		}
		revert_creds(old);
		dput(lower);
	}
	if (!err)
		err = vfs_fsync(filp->private_data, 0);
	if (err)
		goto undo;
	inode_set_flags(inode, S_VERITY, S_VERITY);
	/* Who cuts the host's file sees one of them. */
	mutex_lock(&di->host_lock);
	di->tree = true;
	di->verity_busy = false;
	mutex_unlock(&di->host_lock);
	/* fs-verity read the file through the kernel's cache to build the tree: none of it stays. */
	invalidate_mapping_pages(inode->i_mapping, 0, -1);
	return 0;
undo:
	truncate_inode_pages_range(inode->i_mapping, data_verity_pos(inode), -1);
	mutex_lock(&di->host_lock);
	di->tail_clean = false;
	di->verity_busy = false;
	/* What was written of the tree goes. ext4 may have the place of a whole one. */
	if (placed)
		di->tree = true;
	else if (di->host)
		data_cut_end(inode, di->host);
	mutex_unlock(&di->host_lock);
	return err;
}

static int data_get_verity_descriptor(struct inode *inode, void *buf, size_t bufsize)
{
	struct data_verity_place place;
	struct dentry *lower = data_lower_alias(inode);
	size_t size;
	int got, err;

	if (!lower)
		return -ENOENT;
	got = __vfs_getxattr(lower, DI(inode)->lower, VERITY_PLACE, &place, sizeof(place));
	dput(lower);
	if (got != sizeof(place))
		return got < 0 ? got : -EINVAL;
	size = le32_to_cpu(place.size);
	if (!bufsize)
		return size;
	if (size > bufsize)
		return -ERANGE;
	err = data_read_kernel(inode, le64_to_cpu(place.pos), buf, size);
	return err ?: size;
}

static struct page *data_read_merkle_tree_page(struct inode *inode, pgoff_t index)
{
	return generic_read_merkle_tree_page(inode,
					     index + (data_verity_pos(inode) >> PAGE_SHIFT));
}

static int data_write_merkle_tree_block(struct file *file, const void *buf, u64 pos,
					unsigned int size)
{
	struct inode *inode = file_inode(file);

	return data_write_kernel(inode, data_verity_pos(inode) + pos, buf, size);
}

static const struct fsverity_operations data_verity_ops = {
	.begin_enable_verity		= data_begin_enable_verity,
	.end_enable_verity		= data_end_enable_verity,
	.get_verity_descriptor		= data_get_verity_descriptor,
	.read_merkle_tree_page		= data_read_merkle_tree_page,
	.write_merkle_tree_block	= data_write_merkle_tree_block,
};
#endif

/* -------- dentries -------- */

static int data_d_revalidate(struct inode *dir, const struct qstr *name, struct dentry *dentry,
			     unsigned int flags)
{
	struct dentry *lower = READ_ONCE(dentry->d_fsdata), *parent;
	int valid;

	/* Only a name that was found without the folder's key changes when the key comes. */
	if (!lower || !(READ_ONCE(lower->d_flags) & DCACHE_NOKEY_NAME))
		return 1;
	if (flags & LOOKUP_RCU)
		return -ECHILD;
	parent = dget_parent(lower);
	valid = fscrypt_d_revalidate(d_inode(parent), name, lower, flags);
	dput(parent);
	return valid;
}

/* The file goes before ext4's dentry, which may be the last that holds ext4's file. */
static void data_d_iput(struct dentry *dentry, struct inode *inode)
{
	struct dentry *lower = dentry->d_fsdata;

	WRITE_ONCE(dentry->d_fsdata, NULL);
	iput(inode);
	dput(lower);
}

static void data_d_release(struct dentry *dentry)
{
	dput(dentry->d_fsdata);
}

static const struct dentry_operations data_dentry_ops = {
	.d_revalidate	= data_d_revalidate,
	.d_iput		= data_d_iput,
	.d_release	= data_d_release,
};

#if IS_ENABLED(CONFIG_UNICODE)
static const struct dentry_operations data_ci_dentry_ops = {
	.d_hash		= generic_ci_d_hash,
	.d_compare	= generic_ci_d_compare,
	.d_revalidate	= data_d_revalidate,
	.d_iput		= data_d_iput,
	.d_release	= data_d_release,
};
#endif

/* -------- the file system -------- */

static struct inode *data_alloc_inode(struct super_block *sb)
{
	struct data_inode *di = alloc_inode_sb(sb, data_inodes, GFP_KERNEL);

	if (!di)
		return NULL;
	di->lower = NULL;
	di->host = 0;
	di->through = 0;
	di->direct = 0;
	di->host_end = 0;
	di->known = false;
	di->tail_clean = false;
	di->unsynced = false;
	di->fresh = false;
	di->holes = false;
	di->emptied = false;
	di->verity_busy = false;
	di->looked = false;
	di->stale = false;
	di->allocated = 0;
	di->durable = 0;
	di->reached = 0;
	di->cuts = 0;
	di->tree = false;
	atomic_set(&di->opens, 0);
	atomic_set(&di->trims, 0);
	atomic_set(&di->parts, 0);
	di->writer = NULL;
	di->appends = false;
	di->held = NULL;
	di->cut = 0;
	di->coming = 0;
	plain_inode_begin(&di->vfs);
	return &di->vfs;
}

static void data_free_inode(struct inode *inode)
{
	kmem_cache_free(data_inodes, DI(inode));
}

static int data_write_inode(struct inode *inode, struct writeback_control *wbc)
{
	int err;

	/*
	 * The inode is dirty while the host's file has bytes its disk may not have yet, or ext4 a
	 * shorter length: both go to their disks now, as ext4's own data and inodes would.
	 */
	if (!S_ISREG(inode->i_mode))
		return 0;
	err = data_commit(inode);
	if (err) {
		/* The kernel takes the inode for written, and tells nobody: it stays to be, and a sync says why. */
		mapping_set_error(inode->i_mapping, err);
		mark_inode_dirty(inode);
		return err;
	}
	data_host_idle(inode);
	return 0;
}

/*
 * Whether an inode that nobody uses any more is let go of now. As ext4's own (fscrypt_drop_inode()), one whose
 * key is gone is, with the pages that the file has here. One with something to be written stays until it is.
 */
static int data_drop_inode(struct inode *inode)
{
	if (inode_generic_drop(inode))
		return 1;
	return !(inode->i_state & I_DIRTY_ALL) && locked_drops(&FS(inode->i_sb)->locked, DI(inode)->lower);
}

static void data_evict_inode(struct inode *inode)
{
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	struct inode *lower = di->lower;
	bool gone = S_ISREG(inode->i_mode) && lower && !lower->i_nlink;
	/* What the host's file does not have, and the most that it has. */
	u64 less = gone ? data_dirty(&inode->i_data, 0) : 0, most = di->known ? di->host_end : U64_MAX;

	if (fs->plain)
		plain_inode_end(inode);
	if (fs->plain)
		limit_file_end(inode, gone);
	truncate_inode_pages_final(&inode->i_data);
	clear_inode(inode);
	data_close_host(di);
	/* data_permission() may read it now. */
	WRITE_ONCE(di->lower, NULL);
	if (di->writer)
		put_cred(di->writer);
	di->writer = NULL;
	if (S_ISREG(inode->i_mode))
		less += given_leave(&fs->given, inode->i_ino, gone);
	/*
	 * Its host file is emptied for the next file, once ext4's disk has the name gone. ext4's inode
	 * is held until then: after a crash it is on the ext4's list, and no other file has the
	 * number while its host file is not empty. Its blocks are no quota's any more.
	 */
	if (gone) {
		/* ext4 has no blocks for a plain one, and nobody knows how much one with holes has. */
		u64 blocks = !fs->plain ? inode_get_bytes(lower) : di->mark ? 0 : i_size_read(inode);
		u64 bytes = data_comes(fs, inode->i_ino, blocks, less, most);
		/* The removal, and not that of the blocks, which a crash may leave to the next mount. */
		unsigned int change = order_last(lower);

		/* With what it was cut off, if that did not come yet. */
		bytes += di->coming;
		di->coming = 0;
		hosted_ext4_let_go(lower);
		data_queue(fs, lower, NULL, false, 0, change, bytes);
	} else {
		iput(lower);
	}
}

/*
 * Cuts the host file of `ino`, which nobody has open, at byte `end` when it is longer. Says how much less it
 * takes of the host's disk then, as limit_says() counts it, when `counts` is there.
 */
static void data_cut(struct data_fs *fs, unsigned long ino, loff_t end, u64 *counts)
{
	struct hosted_about about;
	long open = data_open_host(fs, ino, &about, false,
				   HOSTED_READ | HOSTED_WRITE | HOSTED_DIRECT);

	if (open <= 0)
		return;
	if (about.size > end) {
		if (counts)
			*counts = limit_says(open, about.size);
		if (!hosted_host->file_resize(open, end) && counts)
			*counts -= min(*counts, limit_says(open, end));
		else if (counts)
			*counts = 0;
	}
	hosted_host->file_close(open);
}

void hosted_data_left(struct inode *lower)
{
	struct dentry *root = lower->i_sb->s_root;
	struct data_fs fs = {};
	char *contents, *slash;
	long folder;
	u64 less = 0;
	int length = __vfs_getxattr(root, d_inode(root), CONTENTS_PLACE, NULL, 0);

	/* What this ext4's files hold is on its own disk. */
	if (length <= 0)
		return;
	contents = kzalloc(length + 1, GFP_NOFS | __GFP_NOFAIL);
	length = __vfs_getxattr(root, d_inode(root), CONTENTS_PLACE, contents, length);
	slash = length > 0 ? strchr(contents, '/') : NULL;
	folder = slash ? hosted_host->folder_find(contents, slash - contents) : -ENOENT;
	if (folder < 0) {
		pr_err_ratelimited("hosted_data: the host's file of the file %lu, which a crash left, stays: the host has no folder \"%s\": %ld\n",
				   lower->i_ino, contents, folder);
		goto free;
	}
	fs.folder = folder;
	fs.contents = slash;
	/* The ext4 may be what it was before a checkpoint: then the host's file is to be that first. */
	if (checkpoint_settle(lower->i_sb, folder, slash))
		goto free;
	/* fs-verity's tree is after the end of the file. */
	if (!lower->i_nlink)
		data_cut(&fs, lower->i_ino, 0, &less);
	else if (!data_has_tree(root, lower))
		data_cut(&fs, lower->i_ino, round_up(i_size_read(lower), PAGE_SIZE), &less);
	limit_left(lower->i_sb, less);
free:
	kfree(contents);
}

/*
 * Cuts the host's file of `inode`, which was cut at `cut`, at the page of its end. A piece there may have
 * been in use only after it. It does without the inode's lock: who holds that may wait for this, or for a
 * program's memory whose holder does.
 */
static void data_trim(struct inode *inode, loff_t cut)
{
	struct given *given = &FS(inode->i_sb)->given;
	struct data_inode *di = DI(inode);
	long one = READ_ONCE(FS(inode->i_sb)->as_one);
	bool named = false, again;
	long host;

	/* The host has not said it yet: 64 KiB is what a Windows host has. */
	if (one < 0)
		one = SZ_64K;
	cut = round_up(cut, PAGE_SIZE);
	/*
	 * The host's file is not closed between its cut and the look at its last piece. This is no program that
	 * has it open: who removes the file, or closes it last, finds that nobody does (data_cut_over()).
	 */
	atomic_inc(&di->trims);
	do {
		filemap_invalidate_lock(inode->i_mapping);
		mutex_lock(&di->host_lock);
		host = data_host(inode, false);
		if (host > 0 && data_cut_end(inode, host))
			di->tail_clean = true;
		/* A file that was cut again meanwhile has its host's file cut after that. */
		if (!data_cut_waits(di))
			data_came(di);
		/* A page on its way to the host's file needs this lock to get there. */
		mutex_unlock(&di->host_lock);
		again = host > 0 && di->holes && cut && one > (long)PAGE_SIZE &&
			data_rest(inode, host, round_down(cut - 1, one), cut, cut, one, named);
		filemap_invalidate_unlock(inode->i_mapping);
		/* Once more at most: it has its name then. The file may have changed, so all is looked at anew. */
		again = again && !given_hold(given, inode->i_ino, true);
		named |= again;
	} while (again);
	if (named)
		given_put(given, inode->i_ino);
	atomic_dec(&di->trims);
	data_host_idle(inode);
}

/* What `one` has the host let go of is let go of, or stays: it is not on its way any more. */
static void data_came_of(struct data_fs *fs, struct data_release *one)
{
	if (one->inode) {
		mutex_lock(&DI(one->inode)->host_lock);
		data_came(DI(one->inode));
		mutex_unlock(&DI(one->inode)->host_lock);
	}
	atomic64_sub(one->bytes, &fs->coming);
	one->bytes = 0;
}

/*
 * Whether `one` waits until the checkpoint that lasts is over: what it lets go of was there as that
 * began. A file whose cut waits already waits once, from its shortest length on.
 */
static bool data_hold(struct data_fs *fs, struct data_release *one)
{
	struct data_release *held;

	/* One that has to begin does here, where no file is locked. When it cannot, nothing is cut. */
	checkpoint_lasts(fs->checkpoint);
	if (checkpoint_may_cut(fs->checkpoint, (one->inode ?: one->gone)->i_ino))
		return false;
	data_came_of(fs, one);
	held = one->inode ? DI(one->inode)->held : NULL;
	if (!held) {
		if (one->inode)
			DI(one->inode)->held = one;
		list_move_tail(&one->node, &fs->held);
		return true;
	}
	held->end = min(held->end, one->end);
	/* ext4 counts the cuts it waits for: one is enough. */
	if (one->cut && held->cut)
		hosted_ext4_cut_end(DI(one->inode)->lower);
	held->cut |= one->cut;
	iput(one->inode);
	list_del(&one->node);
	kfree(one);
	return true;
}

/* Puts what ext4's disk has on `list`, or what will never be there, and with `all` the rest too. */
static void data_releases_take(struct data_fs *fs, struct list_head *list, bool all)
{
	struct data_release *one, *next;

	spin_lock(&fs->lock);
	list_for_each_entry_safe(one, next, &fs->releases, node)
		if (all || (fs->order && order_has(fs->order, one->change)))
			list_move_tail(&one->node, list);
	spin_unlock(&fs->lock);
}

static void data_release_work(struct work_struct *work)
{
	struct data_fs *fs = container_of(work, struct data_fs, release_work);
	struct data_release *one, *next;
	/* Without a journal nothing says when ext4's disk has something. */
	bool closing, now = xchg(&fs->hurry, false) || !fs->order, let_go = false;
	unsigned int noio;
	LIST_HEAD(list);
	int err = 0;

	if (IS_ENABLED(CONFIG_HOSTED_TEST_DATA_CALLS) && data_test_keeps())
		return;
	spin_lock(&fs->lock);
	closing = fs->closing;
	now |= closing;
	if (fs->ended && !closing) {
		spin_unlock(&fs->lock);
		return;
	}
	spin_unlock(&fs->lock);
	data_releases_take(fs, &list, false);
	if (!list_empty(&fs->held) && (closing || !checkpoint_lasts(fs->checkpoint)))
		list_splice_init(&fs->held, &list);
	if (list_empty(&list) && !(now && !list_empty_careful(&fs->releases)))
		return;
	/*
	 * What ext4 let go of is on its disk before the host's file lets go of it. When it does not get
	 * there, the file is as it was after the next mount, and so is what it holds. A disk in a file here
	 * may wait for this to write (data_room_back()), so no memory is freed by writing to one.
	 */
	noio = memalloc_noio_save();
	if (now && !list_empty_careful(&fs->releases)) {
		LIST_HEAD(rest);

		/* Without an order there is no other way to tell, so what comes after this waits for the next. */
		if (!fs->order) {
			spin_lock(&fs->lock);
			list_splice_init(&fs->releases, &rest);
			spin_unlock(&fs->lock);
		}
		down_read(&fs->lower_sb->s_umount);
		err = fs->lower_sb->s_op->sync_fs(fs->lower_sb, 1);
		up_read(&fs->lower_sb->s_umount);
		if (fs->order)
			data_releases_take(fs, &rest, closing);
		list_splice_tail(&rest, &list);
	}
	list_for_each_entry_safe(one, next, &list, node) {
		bool cuts = fs->order ? order_has(fs->order, one->change) > 0 : !err;

		if (closing)
			cuts &= checkpoint_may_cut(fs->checkpoint, (one->inode ?: one->gone)->i_ino);
		else if (data_hold(fs, one))
			continue;
		let_go |= cuts;
		if (one->inode) {
			DI(one->inode)->held = NULL;
			if (cuts)
				data_trim(one->inode, one->end);
			else
				data_came_of(fs, one);
			if (one->cut)
				hosted_ext4_cut_end(DI(one->inode)->lower);
			iput(one->inode);
		} else {
			if (cuts)
				data_cut(fs, one->gone->i_ino, 0, NULL);
			data_came_of(fs, one);
			iput(one->gone);
		}
		kfree(one);
	}
	memalloc_noio_restore(noio);
	if (let_go)
		WRITE_ONCE(fs->let_go, fs->let_go + 1);
}

static int data_sync_fs(struct super_block *sb, int wait)
{
	struct data_fs *fs = FS(sb);
	int err, plain;

	if (!wait)
		return 0;
	plain = plain_sync(fs);
	down_read(&fs->lower_sb->s_umount);
	err = sync_filesystem(fs->lower_sb);
	up_read(&fs->lower_sb->s_umount);
	/* The journal may not have said yet that it is done. */
	data_release_now(fs);
	return plain ?: err;
}

static void data_put_super(struct super_block *sb)
{
	data_release_now(FS(sb));
	cancel_work_sync(&FS(sb)->grow_work);
}

/* The size of the host's disk, and what of it is free for the guest: that is the room it has. */
static int data_statfs(struct dentry *dentry, struct kstatfs *buf)
{
	struct data_fs *fs = FS(dentry->d_sb);
	struct path lower = { .mnt = fs->lower_mnt, .dentry = fs->lower_mnt->mnt_root };
	struct data_ask ask = { .sb = dentry->d_sb };
	struct taken_answer said = {};
	u64 kept;
	long answer;
	int err;

	err = vfs_statfs(&lower, buf);
	if (err)
		return err;
	answer = taken_look(&fs->taken, data_ask_host, &ask, &said);
	if (answer)
		return answer;
	/* ext4 keeps some of its room for those it says; so much is kept of the host's too. */
	kept = said.kept / buf->f_bsize;
	buf->f_blocks = said.total / buf->f_bsize;
	buf->f_bfree = said.free / buf->f_bsize;
	buf->f_bavail = buf->f_bfree > kept ? buf->f_bfree - kept : 0;
	if (fs->plain) {
		/* The ext4 grows with the files, up to what is free of the host's volume. */
		u64 more = min_t(u64, buf->f_bfree, U32_MAX - min_t(u64, buf->f_files, U32_MAX));

		buf->f_files += more;
		buf->f_ffree += more;
		limit_statfs(&fs->limit, buf);
		return 0;
	}
	/* The host's disk is larger than it was: the ext4 is to have room for all that is free. */
	if (said.total > READ_ONCE(fs->volume))
		queue_work(system_long_wq, &fs->grow_work);
	return 0;
}

static int data_show_options(struct seq_file *m, struct dentry *root)
{
	struct data_fs *fs = FS(root->d_sb);

	seq_show_option(m, "contents", NULL);
	seq_printf(m, "=%s", fs->folder_name);
	seq_escape(m, fs->contents, ", \t\n\\");
	if (fs->plain)
		seq_puts(m, ",plain");
	if (fs->limit.most)
		seq_printf(m, ",limit=%llu", fs->limit.most);
	return 0;
}

/*
 * How many times the host's files were read, how many of them ext4's journal had on the host's disk
 * before its own (data_order()), and how many pages wait for the rest of what is written there
 * (data_part_waits()), for /proc/self/mountstats.
 */
static int data_show_stats(struct seq_file *m, struct dentry *root)
{
	struct data_fs *fs = FS(root->d_sb);

	seq_printf(m, "reads %ld ordered %ld waiting %ld straight %ld past %ld", atomic_long_read(&fs->reads),
		   atomic_long_read(&fs->ordered), atomic_long_read(&fs->parts),
		   atomic_long_read(&fs->straight), atomic_long_read(&fs->past));
	return 0;
}

/* ext4's own device, where quotas are asked for. */
static int data_show_devname(struct seq_file *m, struct dentry *root)
{
	seq_escape(m, FS(root->d_sb)->devname, " \t\n\\");
	return 0;
}

static const struct super_operations data_super_ops = {
	.alloc_inode	= data_alloc_inode,
	.free_inode	= data_free_inode,
	.write_inode	= data_write_inode,
	.drop_inode	= data_drop_inode,
	.evict_inode	= data_evict_inode,
	.sync_fs	= data_sync_fs,
	.put_super	= data_put_super,
	.statfs		= data_statfs,
	.show_options	= data_show_options,
	.show_devname	= data_show_devname,
	.show_stats	= data_show_stats,
};

static void data_fs_free(struct data_fs *fs)
{
	if (!fs)
		return;
	order_end(fs->order);
	/* What the journal said last finds nothing to do. */
	flush_work(&fs->release_work);
	checkpoint_end(fs->checkpoint);
	given_end(&fs->given);
	if (fs->lower_mnt)
		kern_unmount(fs->lower_mnt);
	if (fs->creds)
		put_cred(fs->creds);
	kfree(fs->devname);
	kfree(fs->folder_name);
	kfree(fs->contents);
	kfree(fs);
}

/*
 * Says on the ext4 where the host's files are: it is mounted before this file system, and has to have
 * them emptied then that a crash left (hosted_data_left()). It is there before any file is removed, so
 * it is on ext4's disk before any removal is.
 */
static void data_say_contents(struct super_block *sb)
{
	struct data_fs *fs = FS(sb);
	struct dentry *root = fs->lower_sb->s_root;
	char *said = NULL, *contents = kasprintf(GFP_KERNEL, "%s%s", fs->folder_name, fs->contents);
	int length, err = -ENOMEM;

	if (contents)
		said = kzalloc(strlen(contents) + 1, GFP_KERNEL);
	if (!said)
		goto out;
	length = strlen(contents);
	err = 0;
	if (__vfs_getxattr(root, d_inode(root), CONTENTS_PLACE, said, length) == length &&
	    !memcmp(said, contents, length))
		goto out;
	err = data_adds(sb) ?: mnt_want_write(fs->lower_mnt);
	if (err)
		goto out;
	inode_lock(d_inode(root));
	err = __vfs_setxattr_noperm(&nop_mnt_idmap, root, CONTENTS_PLACE, contents, length, 0);
	inode_unlock(d_inode(root));
	mnt_drop_write(fs->lower_mnt);
out:
	/* An ext4 that is only read has nothing removed. */
	if (err && err != -EROFS)
		pr_err("hosted_data: the ext4 does not know where the host's files are, and one that a crash leaves would keep its room: %d\n",
		       err);
	kfree(said);
	kfree(contents);
}

/*
 * Takes room of the host's volume for what a checkpoint keeps. Its lock and a file's are held: who changes
 * the file waits for room that is on its way once they are not.
 */
static int data_take(void *sb, u64 length)
{
	return data_take_room(sb, length, 0);
}

static int data_fill_super(struct super_block *sb, struct fs_context *fc)
{
	struct data_fs *fs = FS(sb);
	struct super_block *lower_sb = fs->lower_sb;
	struct dentry *root = fs->lower_mnt->mnt_root;
	struct checkpoint_of of = {
		.ext4 = lower_sb, .mnt = fs->lower_mnt, .creds = fs->creds, .folder = fs->folder,
		.contents = fs->contents, .take = data_take, .data = sb,
	};
	struct inode *inode;
	int err;

	/*
	 * To what is laid over it this is the file system of a disk, and not one more layer: the ext4
	 * is a part of it, which holds names and room and never what a file holds. Android sets how many
	 * file systems may lie on one another by a /data that is a disk's. So the media provider lets
	 * FUSE pass on only files of a file system that lies on no other, and answers a call that makes
	 * or opens a file under /sdcard with EFAULT when the kernel refuses that.
	 */
	sb->s_stack_depth = lower_sb->s_stack_depth;
	sb->s_magic = EXT4_SUPER_MAGIC;
	sb->s_maxbytes = lower_sb->s_maxbytes;
	sb->s_blocksize = lower_sb->s_blocksize;
	sb->s_blocksize_bits = lower_sb->s_blocksize_bits;
	sb->s_time_gran = lower_sb->s_time_gran;
	sb->s_time_min = lower_sb->s_time_min;
	sb->s_time_max = lower_sb->s_time_max;
	sb->s_flags |= lower_sb->s_flags & SB_POSIXACL;
	sb->s_op = &data_super_ops;
	/* The kernel's writeback calls write_inode() for the inodes and pages this one has. */
	err = super_setup_bdi(sb);
	if (err)
		return err;
	sb->s_xattr = data_xattr_handlers;
#ifdef CONFIG_FS_VERITY
	sb->s_vop = &data_verity_ops;
#endif
	if (fs->plain) {
		sb->s_export_op = &data_handles;
#ifdef CONFIG_FS_VERITY
		sb->s_vop = NULL;
#endif
		super_set_uuid(sb, lower_sb->s_uuid.b, lower_sb->s_uuid_len);
	}
	set_default_d_op(sb, &data_dentry_ops);
#if IS_ENABLED(CONFIG_UNICODE)
	if (lower_sb->s_encoding) {
		sb->s_encoding = lower_sb->s_encoding;
		sb->s_encoding_flags = lower_sb->s_encoding_flags;
		set_default_d_op(sb, &data_ci_dentry_ops);
	}
#endif
	limit_begin(&fs->limit, lower_sb);
	/* No host file is looked at before it is what the ext4 says. */
	err = checkpoint_settle(lower_sb, fs->folder, fs->contents);
	if (err) {
		errorf(fc, "hosted_data: what the files hold is not what the ext4 says yet");
		return err;
	}
	fs->checkpoint = checkpoint_begin(&of);
	if (IS_ERR(fs->checkpoint)) {
		err = PTR_ERR(fs->checkpoint);
		fs->checkpoint = NULL;
		return err;
	}
	/* What was in a page would have to be kept before each write of a program to it, which nobody sees. */
	if (fs->plain && fs->checkpoint) {
		errorf(fc, "hosted_data: plain files cannot go back to a checkpoint of dm-bow");
		return -EINVAL;
	}
	/* The ext4 of plain files has no blocks that the host may lack room for. */
	err = fs->plain ? 0 :
			  given_start(&fs->given, fs->lower_mnt, fs->creds, fs->folder, fs->contents);
	if (err) {
		errorf(fc, "hosted_data: what files were given room for cannot be told: %d", err);
		return err;
	}
	fs->order = order_begin(lower_sb, data_ordered, data_down, fs);
	if (IS_ERR(fs->order)) {
		err = PTR_ERR(fs->order);
		fs->order = NULL;
		return err;
	}
	inode = data_inode_get(sb, root);
	if (IS_ERR(inode))
		return PTR_ERR(inode);
	sb->s_root = d_make_root(inode);
	if (!sb->s_root)
		return -ENOMEM;
	sb->s_root->d_fsdata = dget(root);
	data_say_contents(sb);
	return 0;
}

enum { OPT_CONTENTS, OPT_CHECKPOINT, OPT_PLAIN, OPT_LIMIT, OPT_USED };

static const struct fs_parameter_spec data_parameters[] = {
	fsparam_string("contents", OPT_CONTENTS),
	fsparam_string("checkpoint", OPT_CHECKPOINT),
	fsparam_flag("plain", OPT_PLAIN),
	fsparam_u64("limit", OPT_LIMIT),
	fsparam_u64("used", OPT_USED),
	{}
};

static int data_parse_param(struct fs_context *fc, struct fs_parameter *param)
{
	struct data_fs *fs = fc->s_fs_info;
	struct fs_parse_result result;
	int option = fs_parse(fc, data_parameters, param, &result);
	char *slash;

	if (option < 0)
		return option;
	if (option == OPT_CHECKPOINT) {
		if (fc->purpose != FS_CONTEXT_FOR_RECONFIGURE || strcmp(param->string, "commit"))
			return invalf(fc, "hosted_data: checkpoint is only commit, of a remount");
		fs->commits = true;
		return 0;
	}
	if (option == OPT_PLAIN) {
		fs->plain = true;
		return 0;
	}
	if (option == OPT_LIMIT || option == OPT_USED) {
		if (result.uint_64 > S64_MAX)
			return invalf(fc, "hosted_data: %s is too large", param->key);
		if (option == OPT_LIMIT)
			fs->limit.most = result.uint_64;
		else
			atomic64_set(&fs->limit.used, result.uint_64);
		return 0;
	}
	/* <the host's folder>/<the path in it> */
	slash = strchr(param->string, '/');
	if (!slash || slash == param->string)
		return invalf(fc, "hosted_data: contents is <folder>/<path>");
	kfree(fs->folder_name);
	kfree(fs->contents);
	fs->folder_name = kstrndup(param->string, slash - param->string, GFP_KERNEL);
	fs->contents = kstrdup(slash, GFP_KERNEL);
	if (!fs->folder_name || !fs->contents)
		return -ENOMEM;
	if (strlen(fs->contents) > CONTENTS_MAX)
		return invalf(fc, "hosted_data: contents is longer than %d", CONTENTS_MAX);
	/* No '/' at the end: each number's folder follows one. */
	while (strlen(fs->contents) > 1 && fs->contents[strlen(fs->contents) - 1] == '/')
		fs->contents[strlen(fs->contents) - 1] = '\0';
	return 0;
}

static int data_is_same(struct super_block *sb, struct fs_context *fc)
{
	struct data_fs *have = FS(sb), *want = fc->s_fs_info;

	return have->lower_mnt->mnt_root == want->lower_mnt->mnt_root;
}

static int data_get_tree(struct fs_context *fc)
{
	struct data_fs *fs = fc->s_fs_info;
	struct super_block *sb;
	struct path path;
	long answer;
	int err;

	if (!fc->source)
		return invalf(fc, "hosted_data: the folder of an ext4 is missing");
	if (!fs->contents)
		return invalf(fc, "hosted_data: contents=<folder>/<path> is missing");
	if (fs->plain && !places_exist())
		return invalf(fc, "hosted_data: this host shows no pages of its files, which plain is about");
	if (fs->limit.most && !fs->plain)
		return invalf(fc, "hosted_data: limit is only of plain files");
	answer = hosted_host->folder_find(fs->folder_name, strlen(fs->folder_name));
	if (answer < 0)
		return answer;
	fs->folder = answer;
	err = kern_path(fc->source, LOOKUP_FOLLOW | LOOKUP_DIRECTORY, &path);
	if (err)
		return err;
	err = -EINVAL;
	if (strcmp(path.mnt->mnt_sb->s_type->name, "ext4")) {
		errorf(fc, "hosted_data: %s is not on an ext4", fc->source);
		goto put;
	}
	/* The contents are encrypted here, which a key that the disk keeps would not allow. */
	if (path.mnt->mnt_sb->s_flags & SB_INLINECRYPT) {
		errorf(fc, "hosted_data: the ext4 is mounted with inlinecrypt");
		goto put;
	}
	fs->devname = kstrdup(real_mount(path.mnt)->mnt_devname ?: "none", GFP_KERNEL);
	fs->lower_mnt = clone_private_mount(&path);
	if (IS_ERR(fs->lower_mnt)) {
		err = PTR_ERR(fs->lower_mnt);
		fs->lower_mnt = NULL;
		goto put;
	}
	fs->lower_sb = fs->lower_mnt->mnt_sb;
	fs->creds = prepare_creds();
	err = -ENOMEM;
	if (!fs->devname || !fs->creds)
		goto put;
	path_put(&path);

	sb = sget_fc(fc, data_is_same, set_anon_super_fc);
	if (IS_ERR(sb))
		return PTR_ERR(sb);
	if (!sb->s_root) {
		err = data_fill_super(sb, fc);
		if (err) {
			deactivate_locked_super(sb);
			return err;
		}
		sb->s_flags |= SB_ACTIVE;
	} else if (FS(sb)->plain != fs->plain || FS(sb)->limit.most != fs->limit.most) {
		errorf(fc, "hosted_data: it is mounted already, with other options");
		deactivate_locked_super(sb);
		return -EBUSY;
	}
	fc->root = dget(sb->s_root);
	return 0;
put:
	path_put(&path);
	return err;
}

/*
 * A remount with checkpoint=commit: the ext4 stays what it is now, as dm-bow was told before. What the
 * host's files were goes, and what waits is let go of.
 */
static int data_reconfigure(struct fs_context *fc)
{
	struct data_fs *asked = fc->s_fs_info, *fs = FS(fc->root->d_sb);
	struct super_block *sb = fc->root->d_sb;
	int err;

	/*
	 * What was written is on the disks before nothing may be written any more: from then on the kernel syncs
	 * no such file system, also as it goes, and the files would end where they did at their last sync.
	 */
	if (fc->sb_flags_mask & SB_RDONLY && fc->sb_flags & SB_RDONLY && !sb_rdonly(sb)) {
		err = sync_filesystem(sb);
		if (err)
			return err;
	}
	if (fc->sb_flags_mask & SB_RDONLY && !(fc->sb_flags & SB_RDONLY) && fs->ended) {
		spin_lock(&fs->lock);
		fs->ended = false;
		spin_unlock(&fs->lock);
		queue_work(system_unbound_wq, &fs->release_work);
	}
	if (!asked->commits)
		return 0;
	err = checkpoint_commit(fs->checkpoint);
	queue_work(system_unbound_wq, &fs->release_work);
	return err;
}

static void data_free_context(struct fs_context *fc)
{
	data_fs_free(fc->s_fs_info);
}

static const struct fs_context_operations data_context_operations = {
	.parse_param	= data_parse_param,
	.get_tree	= data_get_tree,
	.reconfigure	= data_reconfigure,
	.free		= data_free_context,
};

static int data_init_context(struct fs_context *fc)
{
	struct data_fs *fs = kzalloc(sizeof(*fs), GFP_KERNEL);

	if (!fs)
		return -ENOMEM;
	spin_lock_init(&fs->lock);
	INIT_LIST_HEAD(&fs->releases);
	INIT_LIST_HEAD(&fs->held);
	INIT_LIST_HEAD(&fs->written);
	INIT_WORK(&fs->release_work, data_release_work);
	INIT_WORK(&fs->grow_work, data_grow_work);
	fs->as_one = -1;
	locked_begin(&fs->locked, data_over);
	given_begin(&fs->given);
	fc->s_fs_info = fs;
	fc->ops = &data_context_operations;
	return 0;
}

static void data_kill_sb(struct super_block *sb)
{
	struct data_fs *fs = FS(sb);

	/*
	 * What waits for the end of a checkpoint holds inodes, which are to go now. When dm-bow lets the
	 * ext4 stay already, that is the end. Otherwise the host's files stay as they are: the ext4 may
	 * go back.
	 */
	if (sb->s_root) {
		checkpoint_commit(fs->checkpoint);
		spin_lock(&fs->lock);
		fs->closing = true;
		spin_unlock(&fs->lock);
		queue_work(system_unbound_wq, &fs->release_work);
		flush_work(&fs->release_work);
	}
	kill_anon_super(sb);
	data_fs_free(fs);
}

static struct file_system_type data_type = {
	.name			= "hosted_data",
	.init_fs_context	= data_init_context,
	.parameters		= data_parameters,
	.kill_sb		= data_kill_sb,
};

bool hosted_data_is(const struct super_block *sb)
{
	return sb->s_type == &data_type;
}

void hosted_data_ends(struct super_block *sb)
{
	struct data_fs *fs;

	if (!hosted_data_is(sb))
		return;
	fs = FS(sb);
	spin_lock(&fs->lock);
	fs->ended = true;
	spin_unlock(&fs->lock);
	/* One that began before that may be at an inode of the ext4's now. */
	flush_work(&fs->release_work);
}

static void data_inode_once(void *object)
{
	struct data_inode *di = object;

	inode_init_once(&di->vfs);
	mutex_init(&di->host_lock);
	plain_inode_once(&di->vfs);
}

static int __init data_init(void)
{
	data_inodes = kmem_cache_create("data_inode", sizeof(struct data_inode), 0,
					SLAB_RECLAIM_ACCOUNT | SLAB_ACCOUNT, data_inode_once);
	if (!data_inodes)
		return -ENOMEM;
	return register_filesystem(&data_type);
}
fs_initcall(data_init);
