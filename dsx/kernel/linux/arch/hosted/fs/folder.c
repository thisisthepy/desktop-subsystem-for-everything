// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A folder of the host as a file system: "mount -t hosted <name> <where>", where <name> is
 * what the host process calls the folder.
 *
 * A file here is the host's file. Each call asks the host, which answers with its own file
 * calls, so what another program of the host writes is what the guest reads next, and the
 * host's cache of the file is the only one. Nothing is kept here but names that were found
 * and what the host last said of them, and a name is asked for again when a path ends at it.
 *
 * The host knows a file by its path from the folder. What it says of a file has an id and the
 * moment it was made, which together tell one file from the next of the same name.
 *
 * A write is the host's write in the same way: nothing waits here to be written later. Whose a
 * file is and its mode are the mount's, except that the host knows whether it may be written.
 * With "records=<folder>" the guest may change them, and give files extended attributes: they
 * are kept in that folder of the guest's own (records.c). A mode the guest gave a file is the
 * guest's alone then, and the host's own mark is only taken away, when the file is to be written.
 *
 * A mode that WSL wrote beside a file counts where links are shown (below) and the guest said nothing of
 * the file itself. A record is always the later word, also one of a file whose place another took.
 *
 * With "links=<folder>" a link of the host's is a link here, and the guest makes links and gives a
 * file more names than one. The kernel follows them as those of any file system, so one leads to what
 * the guest has at its text, and to nothing of the host's that the guest is not shown. <folder> is
 * where the guest has the host's drives, for a link whose text names a place on one. Without the
 * option there are no links: a name is the file that a link of the host's leads to, in the folder.
 *
 * A folder can be taken away while it is mounted (FOLDER_IOC_SHUTDOWN on a folder of it, as other
 * file systems have it). Every call then gives EIO, also of files that are open, a page of a
 * file in a program's memory is SIGBUS when it is touched, and only to unmount it is left.
 *
 * Files in a process's memory are in pages.c.
 */

#include <linux/capability.h>
#include <linux/cred.h>
#include <linux/dcache.h>
#include <linux/fs.h>
#include <linux/fs_context.h>
#include <linux/fs_parser.h>
#include <linux/init.h>
#include <linux/limits.h>
#include <linux/mm.h>
#include <linux/namei.h>
#include <linux/sched/signal.h>
#include <linux/seq_file.h>
#include <linux/slab.h>
#include <linux/splice.h>
#include <linux/statfs.h>
#include <linux/string.h>
#include <linux/time64.h>
#include <linux/uaccess.h>
#include <linux/uio.h>
#include <linux/xattr.h>

#include <asm/host.h>
#include <asm/pass.h>

#include "folder.h"
#include "straight.h"

#define FOLDER_MAGIC	0x44535846	/* "DSXF" */

/* The most that one call reads, and the room for the names of a folder in one call. */
#define READ_MOST	(64UL << 10)
#define WRITE_MOST	(64UL << 10)
#define LIST_ROOM	(16UL << 10)

/*
 * The call that shuts a mounted file system down, and the most it says of what is written first:
 * ext4, XFS and F2FS each have it under a name of their own, with the same number.
 */
#define FOLDER_IOC_SHUTDOWN	_IOR('X', 125, __u32)
#define FOLDER_SHUTDOWN_MOST	2

struct folder {
	/* The host's number for the folder. */
	unsigned long number;
	/* Whose the files are, for the guest: the host has no owners the guest knows. */
	kuid_t uid;
	kgid_t gid;
	/* The modes of a file and a folder that have no record. */
	umode_t file_mode;
	umode_t folder_mode;
	/* What the guest says of files, or NULL, and where the mount said it is. */
	struct records *records;
	char *records_path;
	/* Where the host's drives are, for a folder whose links are links, or NULL. */
	char *links;
	/* It was taken away: the host is asked nothing of it any more. */
	bool gone;
};

static const struct inode_operations folder_inode_operations;
static const struct inode_operations file_inode_operations;
static const struct inode_operations link_inode_operations;
static const struct file_operations folder_operations;
static const struct file_operations file_operations;

static struct folder *folder_of(struct super_block *sb)
{
	return sb->s_fs_info;
}

static bool folder_is_gone(struct inode *inode)
{
	return READ_ONCE(folder_of(inode->i_sb)->gone);
}

/*
 * Puts in `answer` what `call` of the host answers, a call about the file `dentry` names: it
 * has the folder's number and the path with its length as `folder`, `path` and `length`.
 */
#define ASK(answer, dentry, call)						\
do {										\
	unsigned long folder = folder_of((dentry)->d_sb)->number;		\
	char *room = NULL;							\
										\
	if (READ_ONCE(folder_of((dentry)->d_sb)->gone)) {			\
		answer = -EIO;							\
	} else if ((room = __getname())) {					\
		char *path = dentry_path_raw(dentry, room, PATH_MAX);		\
										\
		if (IS_ERR(path)) {						\
			answer = PTR_ERR(path);					\
		} else {							\
			unsigned long length = strlen(path);			\
										\
			answer = hosted_host->call;				\
		}								\
		__putname(room);						\
	} else {								\
		answer = -ENOMEM;						\
	}									\
} while (0)

/* What the file is that `dentry` names. */
static int ask(struct dentry *dentry, struct hosted_about *about)
{
	long answer;

	ASK(answer, dentry, file_look(folder, path, length, about));
	return answer;
}

/*
 * The host may find a file by a spelling that is not its own. To give it that spelling is a
 * change of its name, so when a file is to be given the name of `dentry`, only a file that is
 * spelled so has it: 1 then, 0 when not, or an error.
 */
static int is_spelled(struct dentry *dentry)
{
	long answer;

	ASK(answer, dentry, file_is_spelled(folder, path, length));
	return answer;
}

/* What anybody may do with a link, which is to follow it. */
#define LINK_MODE	0777

static umode_t mode_of(struct super_block *sb, const struct hosted_about *about)
{
	struct folder *folder = folder_of(sb);

	if (about->kind == HOSTED_LINK)
		return S_IFLNK | LINK_MODE;
	return about->kind == HOSTED_FOLDER ? S_IFDIR | folder->folder_mode : S_IFREG | folder->file_mode;
}

/* Whether what the host says is of the file that `inode` stands for. */
static bool is_same(struct inode *inode, const struct hosted_about *about)
{
	return inode->i_ino == about->id &&
	       (long)inode->i_private == about->born &&
	       S_ISDIR(inode->i_mode) == (about->kind == HOSTED_FOLDER) &&
	       S_ISLNK(inode->i_mode) == (about->kind == HOSTED_LINK);
}

static void learn(struct inode *inode, const struct hosted_about *about)
{
	struct folder_inode *known = folder_inode(inode);

	spin_lock(&inode->i_lock);
	known->read_only = about->read_only;
	if (about->mode & HOSTED_MODE_GIVEN)
		known->mode = about->mode & 0777;
	else if (about->mode & HOSTED_MODE_LOOKED)
		known->mode = mode_of(inode->i_sb, about) & 0777;
	if (known->recorded && !S_ISLNK(inode->i_mode)) {
		inode->i_mode = (inode->i_mode & S_IFMT) | known->record.mode;
		if (about->read_only)
			inode->i_mode &= ~0222;
	} else {
		inode->i_mode = (inode->i_mode & S_IFMT) | known->mode;
		if (about->read_only && !S_ISLNK(inode->i_mode))
			inode->i_mode &= ~0222;
	}
	i_size_write(inode, about->size);
	inode->i_blocks = DIV_ROUND_UP_ULL(about->size, 512);
	set_nlink(inode, about->links);
	inode_set_atime_to_ts(inode, ns_to_timespec64(about->read));
	inode_set_mtime_to_ts(inode, ns_to_timespec64(about->changed));
	inode_set_ctime_to_ts(inode, ns_to_timespec64(about->changed));
	spin_unlock(&inode->i_lock);
}

/*
 * The host has said what `inode` is while a path was followed to it. The same system call
 * often wants just that next, as stat does, and need not ask again. A task that makes no
 * system calls has no moment at which this ends, so it asks each time.
 */
static void remember_told(struct inode *inode)
{
	if (!(current->flags & (PF_KTHREAD | PF_USER_WORKER)))
		current_thread_info()->told = inode;
}

/* Whether the host was asked in this system call. What it said then is used once. */
static bool was_told(struct inode *inode)
{
	bool told = current_thread_info()->told == inode;

	current_thread_info()->told = NULL;
	return told;
}

static int test_inode(struct inode *inode, void *about)
{
	return is_same(inode, about);
}

static int set_inode(struct inode *inode, void *data)
{
	const struct hosted_about *about = data;

	inode->i_ino = about->id;
	inode->i_private = (void *)about->born;
	inode->i_mode = mode_of(inode->i_sb, about);
	folder_inode(inode)->mode = inode->i_mode & 0777;
	return 0;
}

/* Takes `record` for what the guest says of `inode`, or without one the mount's own values. */
static void take_record(struct inode *inode, const struct record *record)
{
	struct folder_inode *known = folder_inode(inode);
	struct folder *folder = folder_of(inode->i_sb);
	umode_t mode = known->mode;

	spin_lock(&inode->i_lock);
	known->recorded = record;
	if (record) {
		known->record = *record;
		mode = record->mode;
	}
	if (known->read_only)
		mode &= ~0222;
	if (S_ISLNK(inode->i_mode))
		mode = LINK_MODE;
	inode->i_mode = (inode->i_mode & S_IFMT) | mode;
	inode->i_uid = record ? record->uid : folder->uid;
	inode->i_gid = record ? record->gid : folder->gid;
	spin_unlock(&inode->i_lock);
}

/* Reads what the guest says of the new `inode`, which `dentry` names. */
static int read_record(struct inode *inode, struct dentry *dentry,
		       const struct hosted_about *about)
{
	struct folder *folder = folder_of(inode->i_sb);
	struct record record;
	int found = RECORD_NONE;

	if (folder->records)
		found = records_find(folder->records, dentry, about, &record);
	if (found < 0)
		return found;
	/* Another file is in the place of the one the record is of: whose it is, the mount says. */
	if (found == RECORD_MODE_ONLY) {
		record.uid = folder->uid;
		record.gid = folder->gid;
	}
	take_record(inode, found ? &record : NULL);
	return 0;
}

/* The inode of the file that `about` is of. `dentry` names it, or is NULL for the mount's own. */
static struct inode *inode_for(struct super_block *sb, struct dentry *dentry,
			       struct hosted_about *about)
{
	struct inode *inode = iget5_locked(sb, about->id, test_inode, set_inode, about);

	if (!inode)
		return ERR_PTR(-ENOMEM);
	if (inode->i_state & I_NEW) {
		int error = 0;

		folder_inode(inode)->read_only = about->read_only;
		if (dentry)
			error = read_record(inode, dentry, about);
		else
			take_record(inode, NULL);
		if (error) {
			iget_failed(inode);
			return ERR_PTR(error);
		}
	}
	learn(inode, about);
	if (inode->i_state & I_NEW) {
		inode->i_mapping->a_ops = &shown_pages_operations;
		if (S_ISDIR(inode->i_mode)) {
			inode->i_op = &folder_inode_operations;
			inode->i_fop = &folder_operations;
		} else if (S_ISLNK(inode->i_mode)) {
			inode->i_op = &link_inode_operations;
		} else {
			inode->i_op = &file_inode_operations;
			inode->i_fop = &file_operations;
		}
		unlock_new_inode(inode);
	}
	return inode;
}

static struct dentry *folder_lookup(struct inode *dir, struct dentry *dentry, unsigned int flags)
{
	struct hosted_about about;
	struct inode *inode = NULL;
	int answer;

	if (dentry->d_name.len > NAME_MAX)
		return ERR_PTR(-ENAMETOOLONG);
	answer = ask(dentry, &about);
	if (!answer && (flags & LOOKUP_RENAME_TARGET)) {
		int spelled = is_spelled(dentry);

		if (spelled <= 0)
			answer = spelled ?: -ENOENT;
	}
	if (!answer) {
		inode = inode_for(dir->i_sb, dentry, &about);
		if (!IS_ERR(inode))
			remember_told(inode);
	} else if (answer != -ENOENT) {
		return ERR_PTR(answer);
	}
	return d_splice_alias(inode, dentry);
}

/*
 * Whether the name still leads to the file it did. The host is asked where a path ends, with
 * the whole path, so a name on the way that has come to mean something else is found out too.
 */
static int still_there(struct dentry *dentry, unsigned int flags)
{
	struct inode *inode = d_inode_rcu(dentry);
	struct hosted_about about;
	int answer;

	/* That there is no such file is asked again each time. */
	if (!inode)
		return 0;
	if ((flags & LOOKUP_PARENT) && !(flags & LOOKUP_REVAL))
		return 1;
	if (flags & LOOKUP_RCU)
		return -ECHILD;
	answer = ask(dentry, &about);
	if (answer == -ENOMEM)
		return answer;
	/* The folder itself is what is mounted, also when the host has it no more. */
	if (answer == -EIO && IS_ROOT(dentry))
		return 1;
	if (answer || !is_same(inode, &about))
		return 0;
	if ((flags & LOOKUP_RENAME_TARGET) && !is_spelled(dentry))
		return 0;
	learn(inode, &about);
	remember_told(inode);
	return 1;
}

static int folder_revalidate(struct inode *dir, const struct qstr *name, struct dentry *dentry,
			     unsigned int flags)
{
	return still_there(dentry, flags);
}

static const struct dentry_operations folder_dentry_operations = {
	.d_revalidate		= folder_revalidate,
	.d_weak_revalidate	= still_there,
};

static int folder_getattr(struct mnt_idmap *idmap, const struct path *path, struct kstat *stat,
			  u32 mask, unsigned int flags)
{
	struct inode *inode = d_inode(path->dentry);
	struct hosted_about about;

	/* A file whose name is gone, but which is still open, is what it last was. */
	if (!was_told(inode) && !ask(path->dentry, &about) && is_same(inode, &about))
		learn(inode, &about);
	generic_fillattr(idmap, mask, inode, stat);
	return 0;
}

/* Has the host open the file that `dentry` names, and puts its number for it in `open`. */
static int open_by_name(struct dentry *dentry, unsigned long how, unsigned long *open)
{
	struct inode *inode = d_inode(dentry);
	struct hosted_about about;
	long answer;

	ASK(answer, dentry, file_open(folder, path, length, how, &about, open));
	/* The file went between finding its name and this: the name is looked for again. */
	if (answer == -ENOENT)
		return -ESTALE;
	if (answer)
		return answer;
	if (!is_same(inode, &about)) {
		hosted_host->file_close(*open);
		return -ESTALE;
	}
	learn(inode, &about);
	return 0;
}

static int host_open(struct inode *inode, struct file *file)
{
	unsigned long how = 0;
	unsigned long open;
	int answer;

	if (file->f_mode & FMODE_READ)
		how |= HOSTED_READ;
	if (file->f_mode & FMODE_WRITE)
		how |= HOSTED_WRITE;
	answer = open_by_name(file->f_path.dentry, how, &open);
	/* So that one that the host has no more can be shut down. It has no names: 0 is no file. */
	if (answer == -EIO && IS_ROOT(file->f_path.dentry)) {
		open = 0;
		answer = 0;
	}
	if (!answer)
		file->private_data = (void *)open;
	return answer;
}

static int host_release(struct inode *inode, struct file *file)
{
	hosted_host->file_close((unsigned long)file->private_data);
	return 0;
}

/*
 * Through the host's cache, also for who asks for a read past it: programs of the host write these files as well,
 * and what one wrote in its memory is on the disk only later.
 */
static long folder_read_straight(void *of, loff_t pos, const struct hosted_part *parts, unsigned int count,
				 size_t length, bool whole)
{
	return hosted_host->file_read_parts((unsigned long)of, pos, parts, count);
}

static ssize_t file_read_iter(struct kiocb *iocb, struct iov_iter *to)
{
	unsigned long open = (unsigned long)iocb->ki_filp->private_data;
	size_t room = min_t(size_t, iov_iter_count(to), READ_MOST);
	ssize_t done = 0, came;
	long answer = 0;
	char *bytes;

	if (!room)
		return 0;
	if (folder_is_gone(file_inode(iocb->ki_filp)))
		return -EIO;
	while ((came = straight_read(to, iocb->ki_pos, LLONG_MAX, folder_read_straight, (void *)open))) {
		iocb->ki_pos += came;
		done += came;
		if (fatal_signal_pending(current))
			return done;
	}
	if (!iov_iter_count(to))
		return done;
	bytes = kvmalloc(room, GFP_KERNEL);
	if (!bytes)
		return done ?: -ENOMEM;
	while (iov_iter_count(to)) {
		size_t asked = min(iov_iter_count(to), room);
		size_t copied;

		if (fatal_signal_pending(current)) {
			answer = -EINTR;
			break;
		}
		answer = hosted_host->file_read(open, iocb->ki_pos, bytes, asked);
		if (answer <= 0)
			break;
		copied = copy_to_iter(bytes, answer, to);
		iocb->ki_pos += copied;
		done += copied;
		if (copied != answer) {
			answer = -EFAULT;
			break;
		}
		/* The file ended. */
		if (copied != asked)
			break;
	}
	kvfree(bytes);
	return done ? done : answer;
}

bool hosted_folder_open(struct file *file, unsigned long *open)
{
	if (file->f_op != &file_operations || folder_is_gone(file_inode(file)))
		return false;
	*open = (unsigned long)file->private_data;
	return true;
}

/* Asks the host what an open file is now, which it knows also when the file's name is gone. */
static int folder_refresh(struct file *file)
{
	struct hosted_about about;
	long answer;

	if (folder_is_gone(file_inode(file)))
		return -EIO;
	answer = hosted_host->file_about((unsigned long)file->private_data, &about);
	if (!answer)
		learn(file_inode(file), &about);
	return answer;
}

static ssize_t file_write_iter(struct kiocb *iocb, struct iov_iter *from)
{
	struct file *file = iocb->ki_filp;
	struct inode *inode = file_inode(file);
	unsigned long open = (unsigned long)file->private_data;
	bool at_end = iocb->ki_flags & IOCB_APPEND;
	ssize_t done = 0;
	ssize_t answer = 0;
	char *bytes = NULL;
	size_t room;

	inode_lock(inode);
	if (folder_is_gone(inode))
		answer = -EIO;
	/* Another program of the host may have moved the end, which the limits count from. */
	else if (at_end)
		answer = folder_refresh(file);
	if (!answer)
		answer = generic_write_checks(iocb, from);
	if (answer <= 0)
		goto out;
	room = min_t(size_t, iov_iter_count(from), WRITE_MOST);
	bytes = kvmalloc(room, GFP_KERNEL);
	if (!bytes) {
		answer = -ENOMEM;
		goto out;
	}
	while (iov_iter_count(from)) {
		size_t asked = min(iov_iter_count(from), room);
		size_t copied;

		if (fatal_signal_pending(current)) {
			answer = -EINTR;
			break;
		}
		copied = copy_from_iter(bytes, asked, from);
		if (!copied) {
			answer = -EFAULT;
			break;
		}
		answer = hosted_file_write(open, at_end ? HOSTED_END : iocb->ki_pos, bytes,
						 copied);
		if (answer <= 0)
			break;
		iocb->ki_pos += answer;
		done += answer;
		if (answer != copied || copied != asked)
			break;
	}
	/* Where the end is now, the host knows: it put the bytes there. */
	if (done && at_end && !folder_refresh(file)) {
		iocb->ki_pos = i_size_read(inode);
	} else if (done && iocb->ki_pos > i_size_read(inode)) {
		spin_lock(&inode->i_lock);
		i_size_write(inode, iocb->ki_pos);
		spin_unlock(&inode->i_lock);
	}
out:
	inode_unlock(inode);
	kvfree(bytes);
	return done ? generic_write_sync(iocb, done) : answer;
}

static long file_fallocate(struct file *file, int mode, loff_t offset, loff_t length)
{
	struct inode *inode = file_inode(file);
	long answer;

	if (mode)
		return -EOPNOTSUPP;
	inode_lock(inode);
	answer = folder_is_gone(inode) ? -EIO : inode_newsize_ok(inode, offset + length);
	if (!answer)
		answer = hosted_file_reserve((unsigned long)file->private_data, offset,
						   length);
	if (!answer)
		answer = folder_refresh(file);
	inode_unlock(inode);
	return answer;
}

static int host_fsync(struct file *file, loff_t from, loff_t to, int datasync)
{
	struct inode *inode = file_inode(file);
	int error = 0;

	if (folder_is_gone(inode))
		return -EIO;
	/* The host learns which pages programs wrote when they have them no more. */
	if (READ_ONCE(folder_inode(inode)->shown.written)) {
		filemap_invalidate_lock(inode->i_mapping);
		error = shown_let_go(&folder_inode(inode)->shown, inode->i_mapping, true);
		filemap_invalidate_unlock(inode->i_mapping);
	}
	return error ?: hosted_host->file_sync((unsigned long)file->private_data);
}

/* Where the file ends is the host's to say, and another program may have moved it. */
static loff_t file_llseek(struct file *file, loff_t offset, int whence)
{
	if (whence != SEEK_SET && whence != SEEK_CUR) {
		int answer = folder_refresh(file);

		if (answer)
			return answer;
	}
	return generic_file_llseek(file, offset, whence);
}

static int folder_iterate(struct file *file, struct dir_context *ctx)
{
	unsigned long open = (unsigned long)file->private_data;
	long answer;
	char *names;

	if (folder_is_gone(file_inode(file)))
		return -EIO;
	if (!dir_emit_dots(file, ctx))
		return 0;
	names = kmalloc(LIST_ROOM, GFP_KERNEL);
	if (!names)
		return -ENOMEM;
	for (;;) {
		long at = 0;

		answer = hosted_host->file_list(open, ctx->pos - 2, names, LIST_ROOM);
		if (answer <= 0)
			break;
		while (at < answer) {
			const struct hosted_name *name = (const void *)(names + at);

			if (!dir_emit(ctx, name->name, name->length, name->id,
				      name->kind == HOSTED_FOLDER ? DT_DIR :
				      name->kind == HOSTED_LINK ? DT_LNK : DT_REG)) {
				answer = 0;
				goto out;
			}
			ctx->pos++;
			at += ALIGN(sizeof(*name) + name->length, 8);
		}
	}
out:
	kfree(names);
	return answer;
}

/*
 * Has the guest say of the new file `inode` that it is the caller's, with `mode`. What an earlier
 * file of that name left is not the new one's. A file as the mount makes them needs no record.
 */
static int record_new(struct dentry *dentry, struct inode *inode, umode_t mode)
{
	struct folder *folder = folder_of(inode->i_sb);
	bool directory = S_ISDIR(inode->i_mode);
	struct record record = {
		.uid = current_fsuid(),
		.gid = current_fsgid(),
		.mode = mode & RECORD_MODE(directory),
	};
	int error;

	/* A link has the mode of every link. */
	if (uid_eq(record.uid, folder->uid) && gid_eq(record.gid, folder->gid) &&
	    (S_ISLNK(inode->i_mode) ||
	     record.mode == (directory ? folder->folder_mode : folder->file_mode))) {
		error = records_drop(folder->records, dentry);
		if (!error)
			take_record(inode, NULL);
	} else {
		error = records_keep(folder->records, dentry, inode, &record);
		if (!error)
			take_record(inode, &record);
	}
	return error;
}

/* Has the guest have what the host just made of `kind`, of which it said `about`, as `dentry`. */
static int made(struct inode *dir, struct dentry *dentry, unsigned long kind, umode_t mode,
		struct hosted_about *about)
{
	struct inode *inode = inode_for(dir->i_sb, dentry, about);
	long answer;

	if (IS_ERR(inode))
		return PTR_ERR(inode);
	if (folder_of(dir->i_sb)->records) {
		int error = record_new(dentry, inode, mode);

		/* A file that is open to more than its maker said is not left there. */
		if (error) {
			ASK(answer, dentry, file_remove(folder, path, length, kind));
			iput(inode);
			return error;
		}
	}
	d_instantiate(dentry, inode);
	return 0;
}

/*
 * Makes a file or a folder of `kind`. The mode the program asks for is not the host's to keep,
 * and one that forbids writing would be in the way of the open that made the file.
 */
static int make(struct inode *dir, struct dentry *dentry, unsigned long kind, umode_t mode)
{
	struct hosted_about about;
	long answer;

	ASK(answer, dentry, file_make(folder, path, length, kind, &about));
	return answer ?: made(dir, dentry, kind, mode, &about);
}

static int folder_symlink(struct mnt_idmap *idmap, struct inode *dir, struct dentry *dentry,
			  const char *text)
{
	unsigned long text_length = strlen(text);
	struct hosted_about about;
	long answer;

	if (!folder_of(dir->i_sb)->links)
		return -EPERM;
	ASK(answer, dentry, file_link_make(folder, path, length, text, text_length, &about));
	return answer ?: made(dir, dentry, HOSTED_LINK, LINK_MODE, &about);
}

/* Gives the file that `old` names the name `new` as well. */
static int folder_link(struct dentry *old, struct inode *dir, struct dentry *new)
{
	struct folder *folder = folder_of(dir->i_sb);
	struct inode *inode = d_inode(old);
	char *room, *from;
	long answer;

	if (!folder->links)
		return -EPERM;
	room = __getname();
	if (!room)
		return -ENOMEM;
	from = dentry_path_raw(old, room, PATH_MAX);
	if (IS_ERR(from))
		answer = PTR_ERR(from);
	else
		ASK(answer, new, file_link(folder, from, strlen(from), path, length));
	__putname(room);
	if (answer)
		return answer;
	/* What the guest says of the file it says by each of its names. */
	if (folder->records) {
		struct record record;

		spin_lock(&inode->i_lock);
		record.uid = inode->i_uid;
		record.gid = inode->i_gid;
		record.mode = folder_inode(inode)->recorded ? folder_inode(inode)->record.mode :
							      folder_inode(inode)->mode;
		spin_unlock(&inode->i_lock);
		answer = records_link(folder->records, old, new, inode, &record);
		if (answer) {
			long gone;

			ASK(gone, new, file_remove(folder, path, length,
						   S_ISLNK(inode->i_mode) ? HOSTED_LINK : HOSTED_FILE));
			if (gone)
				pr_warn_ratelimited("hosted: %pd stays without its record: %ld\n",
						    new, gone);
			return answer;
		}
		take_record(inode, &record);
	}
	inc_nlink(inode);
	ihold(inode);
	d_instantiate(new, inode);
	return 0;
}

/* The text of the link that `dentry` names, which is the caller's until `done`. */
static const char *link_get(struct dentry *dentry, struct inode *inode,
			    struct delayed_call *done)
{
	char *text;
	long answer;

	/* The host is asked, which may sleep. */
	if (!dentry)
		return ERR_PTR(-ECHILD);
	text = kmalloc(PATH_MAX, GFP_KERNEL);
	if (!text)
		return ERR_PTR(-ENOMEM);
	ASK(answer, dentry, file_link_read(folder, path, length, text, PATH_MAX - 1));
	if (answer < 0) {
		kfree(text);
		/* Another program put something else there since the name was found. */
		return ERR_PTR(answer == -ENOENT || answer == -EINVAL ? -ESTALE : answer);
	}
	text[answer] = 0;
	set_delayed_call(done, kfree_link, text);
	return text;
}

static int folder_create(struct mnt_idmap *idmap, struct inode *dir, struct dentry *dentry,
			 umode_t mode, bool exclusive)
{
	struct hosted_about about;
	int answer = make(dir, dentry, HOSTED_FILE, mode);

	/*
	 * A program of the host made one just now, which is as good when the program here does
	 * not need to be first: the name is looked for again. Or what is there is not shown to
	 * the guest, such as a link out of the folder.
	 */
	if (answer == -EEXIST && !exclusive)
		return ask(dentry, &about) ? -EACCES : -ESTALE;
	return answer;
}

static struct dentry *folder_mkdir(struct mnt_idmap *idmap, struct inode *dir,
				   struct dentry *dentry, umode_t mode)
{
	return ERR_PTR(make(dir, dentry, HOSTED_FOLDER, mode));
}

/* The record of a file goes with its name, so that the next file of that name begins anew. */
static void drop_record(struct dentry *dentry)
{
	struct records *records = folder_of(dentry->d_sb)->records;
	int error = records ? records_drop(records, dentry) : 0;

	if (error)
		pr_warn_ratelimited("hosted: the record of %pd stays: %d\n", dentry, error);
}

static int folder_unlink(struct inode *dir, struct dentry *dentry)
{
	struct inode *inode = d_inode(dentry);
	long answer;

	ASK(answer, dentry, file_remove(folder, path, length,
					S_ISLNK(inode->i_mode) ? HOSTED_LINK : HOSTED_FILE));
	if (!answer) {
		if (inode->i_nlink)
			drop_nlink(inode);
		drop_record(dentry);
	}
	return answer;
}

static int folder_rmdir(struct inode *dir, struct dentry *dentry)
{
	long answer;

	ASK(answer, dentry, file_remove(folder, path, length, HOSTED_FOLDER));
	if (!answer) {
		clear_nlink(d_inode(dentry));
		drop_record(dentry);
	}
	return answer;
}

static int folder_rename(struct mnt_idmap *idmap, struct inode *old_dir, struct dentry *old,
			 struct inode *new_dir, struct dentry *new, unsigned int flags)
{
	unsigned long replace = !(flags & RENAME_NOREPLACE);
	struct inode *gone = d_inode(new);
	char *room, *to;
	long answer;

	if (flags & ~RENAME_NOREPLACE)
		return -EINVAL;
	room = __getname();
	if (!room)
		return -ENOMEM;
	to = dentry_path_raw(new, room, PATH_MAX);
	if (IS_ERR(to))
		answer = PTR_ERR(to);
	else
		ASK(answer, old, file_rename(folder, path, length, to, strlen(to), replace));
	__putname(room);
	if (!answer && gone) {
		if (S_ISDIR(gone->i_mode))
			clear_nlink(gone);
		else if (gone->i_nlink)
			drop_nlink(gone);
	}
	if (!answer && folder_of(old->d_sb)->records) {
		int error = records_move(folder_of(old->d_sb)->records, old, new);

		if (error)
			pr_warn_ratelimited("hosted: the record of %pd stays: %d\n", old, error);
	}
	return answer;
}

/* The caller has the mapping's invalidate lock: no page of the file comes back meanwhile. */
static int resize_locked(struct dentry *dentry, const struct iattr *change)
{
	struct inode *inode = d_inode(dentry);
	struct file *file = change->ia_valid & ATTR_FILE ? change->ia_file : NULL;
	unsigned long open;
	long answer;

	/* The host shortens no file that programs have pages of. */
	answer = shown_let_go(&folder_inode(inode)->shown, inode->i_mapping, true);
	if (answer)
		return answer;
	if (file && (file->f_mode & FMODE_WRITE)) {
		answer = hosted_host->file_resize((unsigned long)file->private_data,
						  change->ia_size);
	} else {
		answer = open_by_name(dentry, HOSTED_WRITE, &open);
		if (answer)
			return answer;
		answer = hosted_host->file_resize(open, change->ia_size);
		hosted_host->file_close(open);
	}
	if (!answer) {
		spin_lock(&inode->i_lock);
		i_size_write(inode, change->ia_size);
		spin_unlock(&inode->i_lock);
		/* A process's own copies of pages go too, where the file ends before them. */
		truncate_pagecache(inode, change->ia_size);
	}
	return answer;
}

static int resize(struct dentry *dentry, const struct iattr *change)
{
	struct address_space *mapping = d_inode(dentry)->i_mapping;
	int answer;

	filemap_invalidate_lock(mapping);
	answer = resize_locked(dentry, change);
	filemap_invalidate_unlock(mapping);
	return answer;
}

/* Changes what the guest says of the file: whose it is and its mode. */
static int change_record(struct mnt_idmap *idmap, struct dentry *dentry, struct iattr *change)
{
	struct inode *inode = d_inode(dentry);
	struct folder_inode *known = folder_inode(inode);
	struct folder *folder = folder_of(inode->i_sb);
	bool directory = S_ISDIR(inode->i_mode);
	struct record record;
	long answer;

	spin_lock(&inode->i_lock);
	record.uid = inode->i_uid;
	record.gid = inode->i_gid;
	record.mode = known->recorded ? known->record.mode : known->mode;
	spin_unlock(&inode->i_lock);
	if (change->ia_valid & ATTR_UID)
		record.uid = from_vfsuid(idmap, i_user_ns(inode), change->ia_vfsuid);
	if (change->ia_valid & ATTR_GID)
		record.gid = from_vfsgid(idmap, i_user_ns(inode), change->ia_vfsgid);
	if (change->ia_valid & ATTR_MODE)
		record.mode = change->ia_mode & RECORD_MODE(directory);
	if ((change->ia_valid & ATTR_MODE) && (record.mode & 0222) && READ_ONCE(known->read_only)) {
		ASK(answer, dentry,
		    file_set_read_only(folder, path, length, inode->i_ino, false));
		if (answer)
			return answer;
		WRITE_ONCE(known->read_only, false);
	}
	/* A file whose name is gone has nothing a record could be found by again. */
	if (!d_unlinked(dentry)) {
		answer = records_keep(folder->records, dentry, inode, &record);
		if (answer)
			return answer;
	}
	take_record(inode, &record);
	return 0;
}

static int host_setattr(struct mnt_idmap *idmap, struct dentry *dentry, struct iattr *change)
{
	struct inode *inode = d_inode(dentry);
	unsigned int valid = change->ia_valid;
	struct hosted_about about;
	long answer = folder_is_gone(inode) ? -EIO : setattr_prepare(idmap, dentry, change);

	if (answer)
		return answer;
	if (folder_of(inode->i_sb)->records) {
		if (valid & (ATTR_UID | ATTR_GID | ATTR_MODE)) {
			answer = change_record(idmap, dentry, change);
			if (answer)
				return answer;
			valid &= ~(ATTR_UID | ATTR_GID | ATTR_MODE);
		}
	/* Whose the files are is the mount's. */
	} else if (i_uid_needs_update(idmap, change, inode) || i_gid_needs_update(idmap, change, inode)) {
		return -EPERM;
	}
	if (valid & ATTR_SIZE) {
		answer = resize(dentry, change);
		if (answer)
			return answer;
		/* The host notes the time of that itself. */
		if (!(valid & ATTR_MTIME_SET))
			valid &= ~ATTR_MTIME;
	}
	if (valid & (ATTR_ATIME | ATTR_MTIME)) {
		long read = HOSTED_STAYS, changed = HOSTED_STAYS;

		if (valid & ATTR_ATIME)
			read = timespec64_to_ns(&change->ia_atime);
		if (valid & ATTR_MTIME)
			changed = timespec64_to_ns(&change->ia_mtime);
		ASK(answer, dentry, file_set_times(folder, path, length, inode->i_ino, read, changed));
		if (answer)
			return answer;
		/* Also for a file without a name, which the host is not asked about below. */
		if (valid & ATTR_ATIME)
			inode_set_atime_to_ts(inode, change->ia_atime);
		if (valid & ATTR_MTIME)
			inode_set_mtime_to_ts(inode, change->ia_mtime);
	}
	/* Of the mode, the host keeps whether a file may be written. */
	if ((valid & ATTR_MODE) && S_ISREG(inode->i_mode) &&
	    !(change->ia_mode & 0222) != !(inode->i_mode & 0222)) {
		ASK(answer, dentry,
		    file_set_read_only(folder, path, length, inode->i_ino,
				       !(change->ia_mode & 0222)));
		if (answer)
			return answer;
		spin_lock(&inode->i_lock);
		inode->i_mode ^= 0220;
		spin_unlock(&inode->i_lock);
	}
	if ((valid & (ATTR_ATIME | ATTR_MTIME | ATTR_MODE)) && !ask(dentry, &about) &&
	    is_same(inode, &about))
		learn(inode, &about);
	return 0;
}

static ssize_t folder_listxattr(struct dentry *dentry, char *names, size_t size)
{
	struct records *records = folder_of(dentry->d_sb)->records;

	return records ? records_list(records, dentry, d_inode(dentry), names, size) : 0;
}

static int user_get(const struct xattr_handler *handler, struct dentry *dentry,
		    struct inode *inode, const char *name, void *value, size_t size)
{
	return records_get(folder_of(inode->i_sb)->records, dentry, inode,
			   xattr_full_name(handler, name), value, size);
}

static int user_set(const struct xattr_handler *handler, struct mnt_idmap *idmap,
		    struct dentry *dentry, struct inode *inode, const char *name,
		    const void *value, size_t size, int flags)
{
	struct folder_inode *known = folder_inode(inode);
	struct record record = {
		.uid = inode->i_uid,
		.gid = inode->i_gid,
		.mode = known->recorded ? known->record.mode : inode->i_mode & ~S_IFMT,
	};
	int error = records_set(folder_of(inode->i_sb)->records, dentry, inode,
				xattr_full_name(handler, name), value, size, flags);

	/* What was the mount's to say is the file's own now, as it is kept. */
	if (!error && value)
		take_record(inode, &record);
	return error;
}

static const struct xattr_handler user_attributes = {
	.prefix	= XATTR_USER_PREFIX,
	.get	= user_get,
	.set	= user_set,
};

/* No others: a program's capabilities would let a file the host changed do more than its user. */
static const struct xattr_handler * const folder_attributes[] = {
	&user_attributes,
	NULL
};

static int folder_statfs(struct dentry *dentry, struct kstatfs *space)
{
	unsigned long total, free;
	long answer;

	ASK(answer, dentry, folder_space(folder, path, length, &total, &free));
	if (answer)
		return answer;
	space->f_type = FOLDER_MAGIC;
	space->f_bsize = PAGE_SIZE;
	space->f_blocks = total >> PAGE_SHIFT;
	space->f_bfree = free >> PAGE_SHIFT;
	space->f_bavail = free >> PAGE_SHIFT;
	space->f_namelen = NAME_MAX;
	return 0;
}

static int folder_show_options(struct seq_file *m, struct dentry *root)
{
	struct folder *folder = folder_of(root->d_sb);

	seq_printf(m, ",uid=%u,gid=%u,fmode=%o,dmode=%o",
		   from_kuid_munged(&init_user_ns, folder->uid),
		   from_kgid_munged(&init_user_ns, folder->gid), folder->file_mode,
		   folder->folder_mode);
	if (folder->records_path)
		seq_show_option(m, "records", folder->records_path);
	if (folder->links)
		seq_show_option(m, "links", folder->links);
	return 0;
}

/*
 * Takes the folder away: no call asks the host about it from now on, no guest process keeps a
 * right to call the host's kernel on a file of it, and none has a page of one. -EBUSY when
 * something still holds a page, such as a pipe: that one the host has back when its file ends.
 */
static int folder_shut_down(struct super_block *sb)
{
	struct inode *inode, *last = NULL;
	int answer = 0;

	WRITE_ONCE(folder_of(sb)->gone, true);
	/* A right that is being given now is not: the count of changes went on after `gone`. */
	hosted_pass_forget(sb);

	spin_lock(&sb->s_inode_list_lock);
	list_for_each_entry(inode, &sb->s_inodes, i_sb_list) {
		spin_lock(&inode->i_lock);
		/* One that ends lets its pages go itself, and a new one has none. */
		if (!S_ISREG(inode->i_mode) || (inode->i_state & (I_FREEING | I_WILL_FREE | I_NEW))) {
			spin_unlock(&inode->i_lock);
			continue;
		}
		__iget(inode);
		spin_unlock(&inode->i_lock);
		spin_unlock(&sb->s_inode_list_lock);
		/* The inode held here keeps its place in the list, so the one before goes now. */
		iput(last);
		last = inode;

		/* A fault that saw the folder before this has the lock shared, and is waited for. */
		filemap_invalidate_lock(inode->i_mapping);
		shown_let_go(&folder_inode(inode)->shown, inode->i_mapping, false);
		if (!xa_empty(&folder_inode(inode)->shown.pieces))
			answer = -EBUSY;
		filemap_invalidate_unlock(inode->i_mapping);
		cond_resched();
		spin_lock(&sb->s_inode_list_lock);
	}
	spin_unlock(&sb->s_inode_list_lock);
	iput(last);
	return answer;
}

static long folder_ioctl(struct file *file, unsigned int command, unsigned long arg)
{
	struct super_block *sb = file_inode(file)->i_sb;
	u32 how;

	if (command != FOLDER_IOC_SHUTDOWN)
		return -ENOTTY;
	if (!capable(CAP_SYS_ADMIN))
		return -EPERM;
	/* How much is written first is of no matter: nothing waits here to be written. */
	if (get_user(how, (u32 __user *)arg))
		return -EFAULT;
	if (how > FOLDER_SHUTDOWN_MOST)
		return -EINVAL;
	return folder_shut_down(sb);
}

static long folder_shown_open(struct file *file)
{
	return (long)file->private_data;
}

static const struct shown_operations folder_shown = {
	.open		= folder_shown_open,
	.is_gone	= folder_is_gone,
	.refresh	= folder_refresh,
};

static int folder_mmap(struct file *file, struct vm_area_struct *vma)
{
	return shown_mmap(&folder_inode(file_inode(file))->shown, vma);
}

static const struct inode_operations folder_inode_operations = {
	.lookup		= folder_lookup,
	.create		= folder_create,
	.mkdir		= folder_mkdir,
	.unlink		= folder_unlink,
	.rmdir		= folder_rmdir,
	.symlink	= folder_symlink,
	.link		= folder_link,
	.rename		= folder_rename,
	.getattr	= folder_getattr,
	.setattr	= host_setattr,
	.listxattr	= folder_listxattr,
};

static const struct inode_operations link_inode_operations = {
	.get_link	= link_get,
	.getattr	= folder_getattr,
	.setattr	= host_setattr,
};

static const struct inode_operations file_inode_operations = {
	.getattr	= folder_getattr,
	.setattr	= host_setattr,
	.listxattr	= folder_listxattr,
};

static const struct file_operations folder_operations = {
	.open		= host_open,
	.release	= host_release,
	.iterate_shared	= folder_iterate,
	.llseek		= generic_file_llseek,
	.read		= generic_read_dir,
	.unlocked_ioctl	= folder_ioctl,
	.fsync		= host_fsync,
};

static const struct file_operations file_operations = {
	.open		= host_open,
	.release	= host_release,
	.read_iter	= file_read_iter,
	.write_iter	= file_write_iter,
	.mmap		= folder_mmap,
	.fallocate	= file_fallocate,
	.fsync		= host_fsync,
	.splice_read	= copy_splice_read,
	.splice_write	= iter_file_splice_write,
	.llseek		= file_llseek,
};

static struct kmem_cache *folder_inodes;

static void folder_inode_once(void *made)
{
	struct folder_inode *folder = made;

	inode_init_once(&folder->inode);
	shown_once(&folder->shown);
}

static struct inode *folder_alloc_inode(struct super_block *sb)
{
	struct folder_inode *folder = alloc_inode_sb(sb, folder_inodes, GFP_KERNEL);

	if (!folder)
		return NULL;
	shown_begin(&folder->shown, &folder_shown);
	folder->recorded = false;
	folder->read_only = false;
	return &folder->inode;
}

static void folder_free_inode(struct inode *inode)
{
	kmem_cache_free(folder_inodes, folder_inode(inode));
}

static void folder_evict_inode(struct inode *inode)
{
	truncate_inode_pages_final(inode->i_mapping);
	shown_let_go_at_end(&folder_inode(inode)->shown, inode->i_mapping);
	clear_inode(inode);
}

static const struct super_operations folder_super_operations = {
	.alloc_inode	= folder_alloc_inode,
	.free_inode	= folder_free_inode,
	.evict_inode	= folder_evict_inode,
	.statfs		= folder_statfs,
	.show_options	= folder_show_options,
};

static int folder_fill_super(struct super_block *sb, struct fs_context *fc)
{
	struct folder *folder = folder_of(sb);
	struct hosted_about about;
	struct inode *inode;
	long answer;

	sb->s_magic = FOLDER_MAGIC;
	sb->s_maxbytes = MAX_LFS_FILESIZE;
	sb->s_blocksize = PAGE_SIZE;
	sb->s_blocksize_bits = PAGE_SHIFT;
	sb->s_time_gran = 1;
	/* Times go to the host in nanoseconds, in one word. */
	sb->s_time_min = LONG_MIN / NSEC_PER_SEC + 1;
	sb->s_time_max = LONG_MAX / NSEC_PER_SEC - 1;
	sb->s_op = &folder_super_operations;
	set_default_d_op(sb, &folder_dentry_operations);

	answer = folder->links ? hosted_host->file_links(folder->number, folder->links,
							 strlen(folder->links)) : 0;
	if (!answer)
		answer = hosted_host->file_look(folder->number, "/", 1, &about);
	if (answer)
		return answer;
	if (about.kind != HOSTED_FOLDER)
		return -ENOTDIR;
	if (folder->records) {
		sb->s_xattr = folder_attributes;
		sb->s_stack_depth = records_depth(folder->records);
		if (sb->s_stack_depth > FILESYSTEM_MAX_STACK_DEPTH)
			return -EINVAL;
		if (about.folds)
			records_fold(folder->records);
	}
	inode = inode_for(sb, NULL, &about);
	if (IS_ERR(inode))
		return PTR_ERR(inode);
	sb->s_root = d_make_root(inode);
	if (!sb->s_root)
		return -ENOMEM;
	return read_record(inode, sb->s_root, &about);
}

enum { OPT_UID, OPT_GID, OPT_FILE_MODE, OPT_FOLDER_MODE, OPT_RECORDS, OPT_LINKS };

static const struct fs_parameter_spec folder_parameters[] = {
	fsparam_uid("uid", OPT_UID),
	fsparam_gid("gid", OPT_GID),
	fsparam_u32oct("fmode", OPT_FILE_MODE),
	fsparam_u32oct("dmode", OPT_FOLDER_MODE),
	fsparam_string("records", OPT_RECORDS),
	fsparam_string("links", OPT_LINKS),
	{}
};

static int folder_parse_param(struct fs_context *fc, struct fs_parameter *param)
{
	struct folder *folder = fc->s_fs_info;
	struct fs_parse_result result;
	int option = fs_parse(fc, folder_parameters, param, &result);

	if (option < 0)
		return option;
	switch (option) {
	case OPT_UID:
		folder->uid = result.uid;
		break;
	case OPT_GID:
		folder->gid = result.gid;
		break;
	case OPT_FILE_MODE:
		folder->file_mode = result.uint_32 & 0777;
		break;
	case OPT_FOLDER_MODE:
		folder->folder_mode = result.uint_32 & 0777;
		break;
	case OPT_RECORDS:
		kfree(folder->records_path);
		folder->records_path = param->string;
		param->string = NULL;
		break;
	case OPT_LINKS:
		if (*param->string != '/')
			return invalf(fc, "links= names no folder of the guest: %s", param->string);
		kfree(folder->links);
		folder->links = param->string;
		param->string = NULL;
		break;
	}
	return 0;
}

static int folder_is_same(struct super_block *sb, struct fs_context *fc)
{
	struct folder *have = folder_of(sb), *want = fc->s_fs_info;

	return !READ_ONCE(have->gone) && have->number == want->number && uid_eq(have->uid, want->uid) &&
	       gid_eq(have->gid, want->gid) && have->file_mode == want->file_mode &&
	       have->folder_mode == want->folder_mode &&
	       !strcmp(have->links ?: "", want->links ?: "") &&
	       records_are_same(have->records, want->records);
}

/*
 * A folder that is mounted already is the same file system in its second place, as a disk is:
 * each file is one inode, so the kernel knows every mapping of it when it cuts the file. Only a
 * mount that gives the files to someone else is a file system of its own.
 */
static int folder_get_tree(struct fs_context *fc)
{
	struct folder *folder = fc->s_fs_info;
	struct super_block *sb;
	long answer;
	int error;

	if (!fc->source)
		return invalf(fc, "the name of the host's folder is missing");
	answer = hosted_host->folder_find(fc->source, strlen(fc->source));
	if (answer < 0)
		return answer;
	folder->number = answer;
	if (folder->records_path && !folder->records) {
		struct records *records = records_open(folder->records_path);

		if (IS_ERR(records))
			return invalf(fc, "the folder for the records cannot be used: %ld",
				      PTR_ERR(records));
		folder->records = records;
	}

	sb = sget_fc(fc, folder_is_same, set_anon_super_fc);
	if (IS_ERR(sb))
		return PTR_ERR(sb);
	if (!sb->s_root) {
		error = folder_fill_super(sb, fc);
		if (error) {
			deactivate_locked_super(sb);
			return error;
		}
		sb->s_flags |= SB_ACTIVE;
	} else if (sb_rdonly(sb) && !(fc->sb_flags & SB_RDONLY)) {
		/* The place it had before stays one to read from: its own mount says so. */
		WRITE_ONCE(sb->s_flags, sb->s_flags & ~SB_RDONLY);
	}
	fc->root = dget(sb->s_root);
	return 0;
}

static void folder_free(struct folder *folder)
{
	if (!folder)
		return;
	records_close(folder->records);
	kfree(folder->records_path);
	kfree(folder->links);
	kfree(folder);
}

static void folder_free_context(struct fs_context *fc)
{
	folder_free(fc->s_fs_info);
}

static const struct fs_context_operations folder_context_operations = {
	.parse_param	= folder_parse_param,
	.get_tree	= folder_get_tree,
	.free		= folder_free_context,
};

static int folder_init_context(struct fs_context *fc)
{
	struct folder *folder = kzalloc(sizeof(*folder), GFP_KERNEL);

	if (!folder)
		return -ENOMEM;
	folder->uid = GLOBAL_ROOT_UID;
	folder->gid = GLOBAL_ROOT_GID;
	folder->file_mode = 0660;
	folder->folder_mode = 0770;
	fc->s_fs_info = folder;
	fc->ops = &folder_context_operations;
	return 0;
}

static void folder_kill_sb(struct super_block *sb)
{
	struct folder *folder = folder_of(sb);

	kill_anon_super(sb);
	folder_free(folder);
}

static struct file_system_type folder_type = {
	.name			= "hosted",
	.init_fs_context	= folder_init_context,
	.parameters		= folder_parameters,
	.kill_sb		= folder_kill_sb,
};

static int __init folder_init(void)
{
	folder_inodes = kmem_cache_create("folder_inode", sizeof(struct folder_inode), 0,
					  SLAB_RECLAIM_ACCOUNT | SLAB_ACCOUNT, folder_inode_once);
	if (!folder_inodes)
		return -ENOMEM;
	return register_filesystem(&folder_type);
}
fs_initcall(folder_init);
