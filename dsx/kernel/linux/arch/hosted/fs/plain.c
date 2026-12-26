// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * hosted_data mounted with `plain`: what a file holds is in the host's file as it is, and in memory
 * once, in the host's cache. A read copies from there and a write copies there. A program that maps a
 * file has the host's own pages of it (pages.c). Nothing of a file is in the kernel's cache.
 * A large read goes straight into memory that the program lent a driver (straight.c), and past the
 * host's cache when it asks for that and the host's disk has all that was written.
 *
 * The host's file ends where the file ends, so any program of the host reads it right. The host alone
 * counts its room: ext4 has names, owners and attributes, and no block for what a file holds.
 *
 *  - A write past the end makes the host's file longer first and ext4's length follows with the next
 *    commit, once the host's disk has the bytes (data_commit()). A crash leaves a file at a length it had.
 *  - A cut is the other way round, as for other files (data_queue()): the host's file is cut once ext4's
 *    disk has the new length.
 *  - The host learns that a page was written in memory when no program has it any more, so a sync takes
 *    them from the programs first (plain_settle()). They come back with the next touch.
 *
 * What the host's file has room for is what the file has, but for files with holes and for those with
 * room kept past the end. ext4 says which those are (PLAIN_PLACE), before the first hole is made.
 *
 * Locks, from the outside in: the inode's, the mapping's invalidate lock, `showing` of the pages,
 * host_lock, ext4's inode's. Whoever changes the length has the first two. Whoever writes within the file has
 * the first and `showing`. A program that touches a page has the invalidate lock shared.
 */

#include <linux/cred.h>
#include <linux/falloc.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/mm.h>
#include <linux/mount.h>
#include <linux/pagemap.h>
#include <linux/sched/signal.h>
#include <linux/sizes.h>
#include <linux/slab.h>
#include <linux/splice.h>
#include <linux/uio.h>
#include <linux/writeback.h>
#include <linux/xattr.h>

#include <asm/host.h>

#include "data.h"
#include "data_inode.h"
#include "left.h"
#include "order.h"
#include "plain.h"
#include "straight.h"

/* The most that one call reads or writes at a time. */
#define PLAIN_MOST	SZ_64K

/* The host's file of `inode`, which somebody has open: 0 when there is none and `make` makes none. */
static long plain_host(struct inode *inode, bool make)
{
	struct data_inode *di = DI(inode);
	long host = READ_ONCE(di->host);

	if (host)
		return host;
	mutex_lock(&di->host_lock);
	host = data_host(inode, make);
	mutex_unlock(&di->host_lock);
	return host;
}

/* The host's file was changed: its disk has to have that, and ext4 the length, with the next commit. */
static void plain_changed(struct inode *inode)
{
	struct data_inode *di = DI(inode);

	mutex_lock(&di->host_lock);
	di->unsynced = true;
	mutex_unlock(&di->host_lock);
	mark_inode_dirty(inode);
}

/* Has ext4 say `mark` of the room of the host's file (PLAIN_*). No host_lock is held. */
static int plain_mark(struct inode *inode, u8 mark)
{
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	const struct cred *old;
	struct dentry *lower;
	int err;

	if (di->mark == mark)
		return 0;
	if (!di->mark) {
		err = limit_pieces(inode);
		if (err)
			return err;
	}
	lower = data_lower_alias(inode);
	if (!lower) {
		err = -ENOENT;
		goto out;
	}
	old = override_creds(fs->creds);
	err = mnt_want_write(fs->lower_mnt);
	if (!err) {
		inode_lock(di->lower);
		if (mark)
			err = __vfs_setxattr_noperm(&nop_mnt_idmap, lower, PLAIN_PLACE, &mark,
						    sizeof(mark), 0);
		else
			err = __vfs_removexattr(&nop_mnt_idmap, lower, PLAIN_PLACE);
		inode_unlock(di->lower);
		mnt_drop_write(fs->lower_mnt);
	}
	revert_creds(old);
	dput(lower);
	if (!err) {
		WRITE_ONCE(di->mark, mark);
		di->holes = mark & PLAIN_HOLES;
	}
out:
	/* Without a mark, also when ext4 did not take one, the file counts as one without holes. */
	if (!di->mark)
		limit_whole(inode);
	return err;
}

/* Writes zeros from `from` up to `to`, less than a page. */
static int plain_zeros(struct inode *inode, unsigned long host, loff_t from, loff_t to)
{
	struct data_inode *di = DI(inode);
	long answer;

	if (from >= to)
		return 0;
	answer = hosted_host->file_write(host, from, page_address(ZERO_PAGE(0)), to - from);
	if (answer > 0)
		di->host_end = max(di->host_end, from + answer);
	return answer < 0 ? answer : answer < to - from ? -ENOSPC : 0;
}

/*
 * The file is about to grow: what the host's file has after the end is zeros when this returns 0. It may
 * be what a cut left that waits for ext4's disk, or a crash. Room that is kept there stays kept. The
 * caller has the invalidate lock.
 */
static int plain_clean_tail(struct inode *inode, unsigned long host)
{
	struct data_inode *di = DI(inode);
	loff_t size = i_size_read(inode);
	int err = 0;

	if (di->tail_clean)
		return 0;
	/* The host shortens no file that programs have pages of. */
	if (di->host_end > size)
		err = shown_let_go(&di->shown, inode->i_mapping, true);
	if (err)
		return err;
	mutex_lock(&di->host_lock);
	if (di->host_end > size) {
		if (data_cut_waits(di))
			data_hurry(FS(inode->i_sb));
		if (di->mark & PLAIN_PAST)
			err = data_clear(inode, host, size, di->host_end - size) ?:
			      hosted_host->file_fill(host, size, di->host_end - size);
		else
			err = data_end_host(di, host, size);
	}
	if (!err)
		di->tail_clean = true;
	mutex_unlock(&di->host_lock);
	return err;
}

/*
 * The host's file is about to have `length` bytes at `pos`, which is not before the end of the file. What
 * is between the two is zeros, and takes no room. The caller has the invalidate lock.
 */
static int plain_extend(struct inode *inode, unsigned long host, loff_t pos, loff_t length)
{
	struct data_inode *di = DI(inode);
	loff_t size = i_size_read(inode), from = min_t(loff_t, pos, round_up(size, PAGE_SIZE));
	int err = plain_clean_tail(inode, host);

	/* A program that has the last page in its memory may have written after the end there. */
	if (!err && size < from)
		err = limit_take(inode, size, from);
	if (!err)
		err = plain_zeros(inode, host, size, from);
	if (!err && round_up(from, PAGE_SIZE) < round_down(pos, PAGE_SIZE))
		err = plain_mark(inode, di->mark | PLAIN_HOLES);
	if (!err)
		err = limit_take(inode, pos, pos + length);
	if (err)
		return err;
	/* The host may make it that long now. */
	di->host_end = max(di->host_end, pos + length);
	return pos > from ? hosted_host->file_skip(host, from, pos, length) : 0;
}

/* -------- read and write -------- */

/*
 * The host's file of `inode` past the host's cache, or 0 when a read is to go through that: some of what was
 * written may be in the cache alone, or in the memory of programs. Whoever's write came back before this is
 * asked has said so (plain_changed(), shown_file.written). The caller has the invalidate lock.
 */
static unsigned long plain_past(struct inode *inode)
{
	struct data_inode *di = DI(inode);
	unsigned long past = 0;
	struct hosted_about about;

	mutex_lock(&di->host_lock);
	if (di->host && !di->unsynced && !READ_ONCE(di->shown.written)) {
		if (!di->direct) {
			long open = data_open_host(FS(inode->i_sb), inode->i_ino, &about, false,
						   HOSTED_READ | HOSTED_DIRECT);

			if (open > 0)
				di->direct = open;
		}
		past = di->direct;
	}
	mutex_unlock(&di->host_lock);
	return past;
}

int hosted_data_lent(struct file *file, unsigned long *open, bool *past)
{
	struct inode *inode = file_inode(file);
	struct data_inode *di = DI(inode);
	long host;

	if (!plain_file(file))
		return -EOPNOTSUPP;
	host = plain_host(inode, false);
	if (host <= 0)
		return host ?: -ENODATA;
	*open = host;
	mutex_lock(&di->host_lock);
	*past = !di->unsynced && !READ_ONCE(di->shown.written);
	mutex_unlock(&di->host_lock);
	return 0;
}

/* A large read into memory that the kernel has (straight_fn). */
static long plain_read_straight(void *of, loff_t pos, const struct hosted_part *parts, unsigned int count,
				size_t length, bool whole)
{
	struct kiocb *iocb = of;
	struct inode *inode = file_inode(iocb->ki_filp);
	struct data_fs *fs = FS(inode->i_sb);
	unsigned long past = 0;
	long host, answer = 0;

	filemap_invalidate_lock_shared(inode->i_mapping);
	host = plain_host(inode, false);
	/* The end of the file, and what of it the host's file has not, are for the read that fills it with zeros. */
	if (host > 0 && pos + length <= i_size_read(inode)) {
		if (whole && iocb->ki_flags & IOCB_DIRECT)
			past = plain_past(inode);
		if (past)
			answer = hosted_host->file_read_parts(past, pos, parts, count);
		if (answer <= 0) {
			past = 0;
			answer = hosted_host->file_read_parts(host, pos, parts, count);
		}
	}
	filemap_invalidate_unlock_shared(inode->i_mapping);
	if (answer <= 0)
		return 0;
	atomic_long_inc(&fs->straight);
	if (past)
		atomic_long_inc(&fs->past);
	return answer;
}

static ssize_t plain_read_iter(struct kiocb *iocb, struct iov_iter *to)
{
	struct file *file = iocb->ki_filp;
	struct inode *inode = file_inode(file);
	/* Past the host's cache a read waits for the disk each time, so it asks for more at once. */
	bool direct = iocb->ki_flags & IOCB_DIRECT && iov_iter_count(to) >= STRAIGHT_LEAST &&
		      PAGE_ALIGNED(iocb->ki_pos);
	char *bytes = NULL;
	ssize_t done = 0, came;
	long answer = 0;
	size_t room;

	if (!iov_iter_count(to))
		return 0;
	while ((came = straight_read(to, iocb->ki_pos, i_size_read(inode) - iocb->ki_pos, plain_read_straight,
				     iocb))) {
		iocb->ki_pos += came;
		done += came;
		if (fatal_signal_pending(current))
			goto out;
	}
	if (!iov_iter_count(to))
		goto out;
	if (direct) {
		room = min_t(size_t, PAGE_ALIGN(iov_iter_count(to)), STRAIGHT_MOST);
		bytes = kvmalloc(room, GFP_KERNEL | __GFP_NOWARN);
		direct = bytes && PAGE_ALIGNED(bytes);
	}
	if (!bytes) {
		room = min_t(size_t, iov_iter_count(to), PLAIN_MOST);
		bytes = kvmalloc(room, GFP_KERNEL);
	}
	if (!bytes)
		return done ?: -ENOMEM;
	while (iov_iter_count(to)) {
		size_t length = min(iov_iter_count(to), room), copied;
		unsigned long past;
		loff_t size;
		long host;

		if (fatal_signal_pending(current)) {
			answer = -EINTR;
			break;
		}
		filemap_invalidate_lock_shared(inode->i_mapping);
		size = i_size_read(inode);
		if (iocb->ki_pos >= size) {
			filemap_invalidate_unlock_shared(inode->i_mapping);
			break;
		}
		length = min_t(loff_t, length, size - iocb->ki_pos);
		host = plain_host(inode, false);
		past = host > 0 && direct && PAGE_ALIGNED(iocb->ki_pos) ? plain_past(inode) : 0;
		if (past) {
			answer = hosted_host->file_read(past, iocb->ki_pos, bytes, PAGE_ALIGN(length));
			if (answer > 0)
				atomic_long_inc(&FS(inode->i_sb)->past);
			answer = min_t(long, answer, length);
		}
		if (!past || answer < 0)
			answer = host > 0 ? hosted_host->file_read(host, iocb->ki_pos, bytes, length) : host;
		filemap_invalidate_unlock_shared(inode->i_mapping);
		if (answer < 0)
			break;
		/* What the host's file does not have was never written. */
		memset(bytes + answer, 0, length - answer);
		/* The program's memory may be a mapping of this file, so nothing is held for it. */
		copied = copy_to_iter(bytes, length, to);
		iocb->ki_pos += copied;
		done += copied;
		if (copied < length) {
			answer = -EFAULT;
			break;
		}
	}
out:
	kvfree(bytes);
	file_accessed(file->private_data);
	data_copy_attr(inode);
	return done ?: min(answer, 0L);
}

/* Writes `length` bytes at `pos`, and returns how many the host took. The caller has the inode's lock. */
static long plain_put(struct inode *inode, loff_t pos, const char *bytes, size_t length)
{
	struct data_inode *di = DI(inode);
	loff_t size = i_size_read(inode), end = pos + length;
	long host = plain_host(inode, true), answer;

	if (host < 0)
		return host;
	if (end <= size && end <= READ_ONCE(di->host_end)) {
		mutex_lock(&di->shown.showing);
		answer = di->mark ? limit_take(inode, pos, end) : 0;
		if (!answer)
			answer = hosted_host->file_write(host, pos, bytes, length);
		mutex_unlock(&di->shown.showing);
	} else {
		filemap_invalidate_lock(inode->i_mapping);
		answer = pos >= size ? plain_extend(inode, host, pos, length) :
				       plain_clean_tail(inode, host) ?: limit_take(inode, pos, end);
		if (!answer) {
			answer = hosted_host->file_write(host, pos, bytes, length);
			di->host_end = max(di->host_end, end);
			if (answer > 0 && pos + answer > size)
				i_size_write(inode, pos + answer);
		}
		/* Of the rest nobody knows what the host's file has. */
		if (answer < (long)length) {
			di->tail_clean = false;
			limit_ends(inode, false);
		}
		filemap_invalidate_unlock(inode->i_mapping);
	}
	if (answer > 0)
		plain_changed(inode);
	return answer ?: -ENOSPC;
}

static ssize_t plain_write_iter(struct kiocb *iocb, struct iov_iter *from)
{
	struct file *file = iocb->ki_filp;
	struct inode *inode = file_inode(file);
	ssize_t done = 0, err;
	char *bytes = NULL;
	size_t room;

	inode_lock(inode);
	err = generic_write_checks(iocb, from);
	if (err <= 0)
		goto out;
	err = data_modified(inode, file->private_data);
	if (err)
		goto out;
	room = min_t(size_t, iov_iter_count(from), PLAIN_MOST);
	bytes = kvmalloc(room, GFP_KERNEL);
	if (!bytes) {
		err = -ENOMEM;
		goto out;
	}
	while (iov_iter_count(from)) {
		size_t length = min(iov_iter_count(from), room);
		long put;

		if (fatal_signal_pending(current)) {
			err = -EINTR;
			break;
		}
		/* Copied before any lock: the program's memory may be a mapping of this file. */
		length = copy_from_iter(bytes, length, from);
		if (!length) {
			err = -EFAULT;
			break;
		}
		put = DATA_ASK(inode->i_sb, plain_put(inode, iocb->ki_pos, bytes, length));
		if (put < 0) {
			err = put;
			break;
		}
		iocb->ki_pos += put;
		done += put;
		/* What is left of it is written again, and the host says why it cannot be. */
		iov_iter_revert(from, length - put);
	}
out:
	inode_unlock(inode);
	kvfree(bytes);
	return done ? generic_write_sync(iocb, done) : err;
}

/* -------- pages a program maps -------- */

static long plain_shown_open(struct file *file)
{
	long host = plain_host(file_inode(file), false);

	return host ?: -ENODATA;
}

static int plain_begin(struct file *file)
{
	struct file *lower = file->private_data;
	struct inode *inode = file_inode(file);
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	int err;

	file_start_write(lower);
	err = file_update_time(lower);
	file_end_write(lower);
	if (err)
		return err;
	data_copy_attr(inode);
	spin_lock(&fs->lock);
	if (list_empty(&di->written))
		list_add_tail(&di->written, &fs->written);
	spin_unlock(&fs->lock);
	return 0;
}

static int plain_room(struct file *file, pgoff_t first)
{
	struct inode *inode = file_inode(file);
	struct data_inode *di = DI(inode);
	loff_t from = (loff_t)first << PAGE_SHIFT;
	loff_t to = min_t(loff_t, from + (1 << HOSTED_PIECE_SHIFT), READ_ONCE(di->host_end));
	int err = 0;

	if (di->mark & PLAIN_HOLES && from < to)
		err = limit_take(inode, from, to) ?:
		      hosted_host->file_fill(READ_ONCE(di->host), from, to - from);
	/*
	 * The piece is shown to be written by now (shown_file.written). From here on a commit leaves the file
	 * unsynced until the host has let go of it.
	 */
	if (!err)
		plain_changed(inode);
	return err;
}

static const struct shown_operations plain_shown = {
	.open	= plain_shown_open,
	.begin	= plain_begin,
	.room	= plain_room,
};

static int plain_mmap(struct file *file, struct vm_area_struct *vma)
{
	file_accessed(file->private_data);
	return shown_mmap(&DI(file_inode(file))->shown, vma);
}

int plain_settle(struct inode *inode, bool wait)
{
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	int err;

	if (!READ_ONCE(di->shown.written))
		return 0;
	filemap_invalidate_lock(inode->i_mapping);
	err = shown_let_go(&di->shown, inode->i_mapping, wait);
	if (!READ_ONCE(di->shown.written)) {
		spin_lock(&fs->lock);
		list_del_init(&di->written);
		spin_unlock(&fs->lock);
	}
	filemap_invalidate_unlock(inode->i_mapping);
	return err;
}

int plain_sync(struct data_fs *fs)
{
	LIST_HEAD(list);
	int first = 0;

	spin_lock(&fs->lock);
	/* Each stays on one of the two lists, for plain_inode_end() to take it off. */
	list_splice_init(&fs->written, &list);
	while (!list_empty(&list)) {
		struct data_inode *di = list_first_entry(&list, struct data_inode, written);
		struct inode *inode = igrab(&di->vfs);
		int err;

		if (!inode) {
			/* It is about to end, and is committed by whoever ends it. */
			list_del_init(&di->written);
			continue;
		}
		list_move_tail(&di->written, &fs->written);
		spin_unlock(&fs->lock);
		err = plain_settle(inode, true) ?: data_commit(inode);
		first = first ?: err;
		iput(inode);
		cond_resched();
		spin_lock(&fs->lock);
	}
	spin_unlock(&fs->lock);
	return first;
}

static int plain_fsync(struct file *file, loff_t start, loff_t end, int datasync)
{
	struct inode *inode = file_inode(file);
	int err = plain_settle(inode, true) ?: data_commit(inode);

	return err ?: vfs_fsync_range(file->private_data, start, end, datasync);
}

/* -------- the length and the room -------- */

/* Cuts the file at `new`, which is not after its end. The caller has the invalidate lock. */
static int plain_cut(struct inode *inode, loff_t new, struct file *by, bool *cut)
{
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	loff_t old = i_size_read(inode), edge = min_t(loff_t, old, round_up(new, PAGE_SIZE));
	bool holes = di->mark & PLAIN_HOLES;
	long host = plain_host(inode, false);
	int err = host < 0 ? host : limit_know(inode) ?:
				    shown_let_go(&di->shown, inode->i_mapping, true);

	/* What the cut leaves of the last page holds nothing after the end. A hole takes no room for that. */
	if (!err && host && new < edge)
		err = holes ? data_clear(inode, host, new, edge - new) :
			      plain_zeros(inode, host, new, edge);
	if (err)
		return err;
	mutex_lock(&di->host_lock);
	/* What ext4 is to point at is on the host's disk first. */
	if (host && di->unsynced && new > di->durable)
		err = data_sync_host(di);
	/* A crash is to leave a word of the host's file, which is longer still. */
	*cut = !err && new < old;
	if (*cut)
		hosted_ext4_cut_begin(di->lower);
	if (!err)
		err = data_lower_size(inode, new, current_cred(), false, true, by);
	if (err) {
		if (*cut)
			hosted_ext4_cut_end(di->lower);
		*cut = false;
	} else {
		di->durable = new;
		di->reached = new;
		i_size_write(inode, new);
		if (*cut) {
			di->cuts++;
			di->tail_clean = false;
			di->cut = order_last(di->lower);
		}
		if (!new)
			WRITE_ONCE(di->emptied, true);
		/* Nobody knows how much of one with holes comes back. */
		if (*cut && di->known && di->host_end > new && !holes)
			di->coming += data_comes(fs, inode->i_ino, di->host_end - new, 0, U64_MAX);
	}
	mutex_unlock(&di->host_lock);
	if (err)
		return err;
	limit_ends(inode, true);
	if (new < old)
		truncate_pagecache(inode, new);
	/* Room that was kept past the end goes with a cut, also with one at the end, which waits for nothing. */
	if (di->mark & PLAIN_PAST && !*cut && host) {
		mutex_lock(&di->host_lock);
		err = data_end_host(di, host, new);
		mutex_unlock(&di->host_lock);
	}
	return err ?: plain_mark(inode, new ? di->mark & ~PLAIN_PAST : 0);
}

int plain_resize(struct inode *inode, loff_t new, struct file *by)
{
	struct data_inode *di = DI(inode);
	struct data_fs *fs = FS(inode->i_sb);
	bool cut = false;
	int err;

	/* No file may be open with it, and its host file is not to be closed meanwhile. */
	atomic_inc(&di->opens);
	filemap_invalidate_lock(inode->i_mapping);
	if (new <= i_size_read(inode)) {
		err = plain_cut(inode, new, by, &cut);
	} else {
		long host = plain_host(inode, true);

		err = host < 0 ? host : plain_extend(inode, host, new, 0);
		if (!err && !(di->mark & PLAIN_PAST && di->host_end > new))
			err = hosted_host->file_resize(host, new);
		if (err) {
			di->tail_clean = false;
			limit_ends(inode, false);
		} else {
			i_size_write(inode, new);
		}
	}
	/* The host has the room back once ext4's disk has the new length. */
	if (cut) {
		ihold(inode);
		data_queue(fs, NULL, inode, true, new, di->cut, 0);
		/* The host has zeros in the page of the end already. */
		if (new & ~PAGE_MASK)
			data_hurry(fs);
	}
	filemap_invalidate_unlock(inode->i_mapping);
	if (!err && !cut)
		plain_changed(inode);
	atomic_dec(&di->opens);
	/* The work item that was given the inode closes it otherwise. */
	if (!cut)
		data_host_idle(inode);
	return err;
}

/* Has room for the bytes from `offset` up to `end`, with the file as long as `end` or as it was. */
static int plain_keep(struct inode *inode, unsigned long host, loff_t offset, loff_t end, bool longer)
{
	struct data_inode *di = DI(inode);
	loff_t size = i_size_read(inode), from = max(offset, size);
	int err = 0;

	if (di->mark & PLAIN_HOLES && offset < size)
		err = limit_take(inode, offset, min(end, size)) ?:
		      hosted_host->file_fill(host, offset, min(end, size) - offset);
	if (err || end <= size)
		return err;
	if (!longer)
		err = plain_clean_tail(inode, host) ?: plain_mark(inode, di->mark | PLAIN_PAST);
	if (!err)
		err = plain_extend(inode, host, from, end - from);
	if (!err)
		err = hosted_host->file_reserve(host, from, end - from);
	/* A file that may have holes has one there still. */
	if (!err && di->mark & PLAIN_HOLES)
		err = hosted_host->file_fill(host, from, end - from);
	if (!err && longer)
		i_size_write(inode, end);
	if (err) {
		di->tail_clean = false;
		limit_ends(inode, false);
	}
	return err;
}

static long plain_fallocate_once(struct file *file, int mode, loff_t offset, loff_t length)
{
	struct inode *inode = file_inode(file);
	struct data_inode *di = DI(inode);
	bool punch = mode & FALLOC_FL_PUNCH_HOLE, zero = mode & FALLOC_FL_ZERO_RANGE;
	bool longer = !(mode & FALLOC_FL_KEEP_SIZE);
	loff_t end = offset + length, past;
	long host;
	int err = 0;

	if (mode & ~(FALLOC_FL_KEEP_SIZE | FALLOC_FL_PUNCH_HOLE | FALLOC_FL_ZERO_RANGE))
		return -EOPNOTSUPP;
	inode_lock(inode);
	if (longer && end > i_size_read(inode))
		err = inode_newsize_ok(inode, end);
	if (!err)
		err = data_modified(inode, file->private_data);
	if (err) {
		inode_unlock(inode);
		return err;
	}
	filemap_invalidate_lock(inode->i_mapping);
	host = plain_host(inode, !punch);
	err = host < 0 ? host : shown_let_go(&di->shown, inode->i_mapping, true);
	if (!err && host && (punch || zero)) {
		/* A hole also takes what is kept past the end. */
		past = min(end, punch ? di->host_end : min(i_size_read(inode), di->host_end));
		if (offset < past)
			err = plain_mark(inode, di->mark | PLAIN_HOLES) ?:
			      data_clear(inode, host, offset, past - offset);
		if (!err && offset < past)
			limit_clears(inode, offset, past, past >= di->host_end);
	}
	if (!err && !punch)
		err = plain_keep(inode, host, offset, end, longer);
	filemap_invalidate_unlock(inode->i_mapping);
	if (host > 0)
		plain_changed(inode);
	inode_unlock(inode);
	if (!err && punch) {
		data_rest_ends(inode, offset, end);
		limit_rest(inode, offset, end);
	}
	return err;
}

static long plain_fallocate(struct file *file, int mode, loff_t offset, loff_t length)
{
	return DATA_ASK(file_inode(file)->i_sb, plain_fallocate_once(file, mode, offset, length));
}

blkcnt_t plain_blocks(struct inode *inode, blkcnt_t lower)
{
	struct data_inode *di = DI(inode);
	loff_t at = 0, end = i_size_read(inode);
	u64 bytes = 0;
	long host;

	if (!READ_ONCE(di->mark))
		return lower + (round_up(end, i_blocksize(inode)) >> SECTOR_SHIFT);
	atomic_inc(&di->opens);
	host = plain_host(inode, false);
	if (host > 0)
		end = max(end, READ_ONCE(di->host_end));
	while (host > 0 && at < end && !fatal_signal_pending(current)) {
		unsigned long past = end;
		long hole = hosted_host->file_hole(host, at, end - at, &past);

		if (hole < 0 || past <= at)
			break;
		bytes += hole - at;
		at = past;
		cond_resched();
	}
	atomic_dec(&di->opens);
	data_host_idle(inode);
	return lower + (round_up(bytes, i_blocksize(inode)) >> SECTOR_SHIFT);
}

/* The first byte from `at` on that is in a hole, or is not, as `whence` says. */
static loff_t plain_seek(struct inode *inode, loff_t at, int whence)
{
	struct data_inode *di = DI(inode);
	loff_t size = i_size_read(inode);
	long host;
	int err;

	if (at < 0 || at >= size)
		return -ENXIO;
	if (!(di->mark & PLAIN_HOLES))
		return whence == SEEK_DATA ? at : size;
	host = plain_host(inode, false);
	if (host <= 0)
		return host ?: whence == SEEK_DATA ? -ENXIO : at;
	/* A host may call a hole what its disk does not have yet, and a program would leave that out. */
	err = plain_settle(inode, true);
	if (err)
		return err;
	mutex_lock(&di->host_lock);
	if (di->unsynced)
		err = data_sync_host(di);
	mutex_unlock(&di->host_lock);
	while (!err && at < size) {
		unsigned long past = size;
		long hole = hosted_host->file_hole(host, at, size - at, &past);

		if (hole < 0)
			return hole;
		if (whence == SEEK_HOLE)
			return min_t(loff_t, hole, size);
		if (hole > at)
			return at;
		at = past;
	}
	return err ?: whence == SEEK_DATA ? -ENXIO : size;
}

static loff_t plain_llseek(struct file *file, loff_t offset, int whence)
{
	struct inode *inode = file_inode(file);

	if (whence != SEEK_HOLE && whence != SEEK_DATA)
		return generic_file_llseek(file, offset, whence);
	inode_lock_shared(inode);
	offset = plain_seek(inode, offset, whence);
	inode_unlock_shared(inode);
	return offset < 0 ? offset : vfs_setpos(file, offset, inode->i_sb->s_maxbytes);
}

static const struct file_operations plain_fops = {
	.open		= data_open,
	.release	= data_release,
	.llseek		= plain_llseek,
	.read_iter	= plain_read_iter,
	.write_iter	= plain_write_iter,
	.mmap		= plain_mmap,
	.fsync		= plain_fsync,
	.fallocate	= plain_fallocate,
	.unlocked_ioctl	= data_ioctl,
	.splice_read	= copy_splice_read,
	.splice_write	= iter_file_splice_write,
};

/* -------- inodes -------- */

bool plain_file(struct file *file)
{
	return file->f_op == &plain_fops;
}

int plain_inode(struct inode *inode, struct dentry *lower)
{
	struct data_inode *di = DI(inode);
	u8 mark = 0;
	int got = __vfs_getxattr(lower, di->lower, PLAIN_PLACE, &mark, sizeof(mark));

	if (got < 0 && got != -ENODATA && got != -EOPNOTSUPP)
		return got;
	inode->i_fop = &plain_fops;
	inode->i_mapping->a_ops = &shown_pages_operations;
	di->mark = mark;
	di->holes = mark & PLAIN_HOLES;
	return 0;
}

void plain_inode_once(struct inode *inode)
{
	shown_once(&DI(inode)->shown);
	INIT_LIST_HEAD(&DI(inode)->written);
}

void plain_inode_begin(struct inode *inode)
{
	shown_begin(&DI(inode)->shown, &plain_shown);
	DI(inode)->mark = 0;
	limit_file_begin(&DI(inode)->limit);
}

void plain_inode_end(struct inode *inode)
{
	struct data_fs *fs = FS(inode->i_sb);

	spin_lock(&fs->lock);
	list_del_init(&DI(inode)->written);
	spin_unlock(&fs->lock);
	filemap_invalidate_lock(inode->i_mapping);
	shown_let_go_at_end(&DI(inode)->shown, inode->i_mapping);
	filemap_invalidate_unlock(inode->i_mapping);
}
