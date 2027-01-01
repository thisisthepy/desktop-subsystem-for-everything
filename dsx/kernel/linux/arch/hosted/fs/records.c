// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What the guest says of a host's file that the host has no place for: whose it is, its mode and
 * its extended attributes.
 *
 * They are kept in a folder of the guest's own disk, which only root may enter and only this
 * writes. Under "names" there is an empty file for each file with a record, and a folder for
 * each folder, at the path the host's file has below the mount. Its owner, mode and extended
 * attributes are the record. The attribute RECORD_FILE says which file of the host it was made
 * for; a folder without it is only on the way to others.
 *
 * A program of the host may put another file in the place of one with a record, as editors do
 * when they save. The new file has the old one's permission bits and nothing else of it: its
 * owner is the mount's, so a file that was put there never runs or is read as somebody else's.
 * What a record may not say at all (setuid, setgid, capabilities, a device) is never kept.
 *
 * Where the host does not tell large letters from small ones, neither do the paths here, so no
 * other spelling of a name finds the file without its record.
 *
 * A file of the host with several names has one record, which has them all too (records_link). Once a
 * program of the host puts another file at one of them, that name has a record of its own again.
 *
 * What is taken away with things still in it goes under "gone", which is emptied by whoever
 * mounts the folder.
 */

#include <linux/atomic.h>
#include <linux/cred.h>
#include <linux/dcache.h>
#include <linux/err.h>
#include <linux/mount.h>
#include <linux/mutex.h>
#include <linux/namei.h>
#include <linux/sched/task.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/timekeeping.h>
#include <linux/unicode.h>
#include <linux/xattr.h>

#include "records.h"

#define RECORD_FILE	XATTR_TRUSTED_PREFIX "dsx.file"

/* Which file of the host a record is of. */
struct record_file {
	__le64 id;
	__le64 born;
};

struct records {
	struct vfsmount *mount;
	struct dentry *names;
	struct dentry *gone;
	const struct cred *cred;
	struct unicode_map *letters;
	/* Whoever changes the records. */
	struct mutex changing;
	atomic64_t next;
};

/* Finds `name` of `length` in `parent`; with `make`, a folder that is not there is made. */
static struct dentry *step(struct dentry *parent, const char *name, size_t length, bool make)
{
	struct qstr one = QSTR_INIT(name, length);
	struct dentry *at = lookup_one_unlocked(&nop_mnt_idmap, &one, parent);

	if (IS_ERR(at) || d_is_positive(at) || !make)
		return at;
	dput(at);
	inode_lock_nested(d_inode(parent), I_MUTEX_PARENT);
	at = lookup_one(&nop_mnt_idmap, &one, parent);
	if (!IS_ERR(at) && d_is_negative(at))
		at = vfs_mkdir(&nop_mnt_idmap, d_inode(parent), at, 0700);
	inode_unlock(d_inode(parent));
	return at;
}

/* Writes the path of `dentry` below the mount to `path`, spelled as the records are. */
static char *path_of(struct records *records, struct dentry *dentry, char *path)
{
	char *room, *from, *name;
	size_t done = 0;

	room = __getname();
	if (!room)
		return ERR_PTR(-ENOMEM);
	from = dentry_path_raw(dentry, room, PATH_MAX);
	if (IS_ERR(from)) {
		path = from;
		goto out;
	}
	while ((name = strsep(&from, "/"))) {
		struct qstr one = QSTR_INIT(name, strlen(name));
		int length = -EINVAL;

		if (!*name)
			continue;
		if (done + 2 >= PATH_MAX)
			goto too_long;
		if (done)
			path[done++] = '/';
		if (records->letters)
			length = utf8_casefold(records->letters, &one, path + done,
					       PATH_MAX - done);
		/* A name that is no text has one spelling. */
		if (length < 0) {
			length = strscpy(path + done, name, PATH_MAX - done);
			if (length < 0)
				goto too_long;
		}
		if (length > NAME_MAX)
			goto too_long;
		done += length;
	}
	path[done] = 0;
	goto out;
too_long:
	path = ERR_PTR(-ENAMETOOLONG);
out:
	__putname(room);
	return path;
}

/*
 * The place of the record of `dentry`, which may be negative, or with `parent_only` the folder it
 * is in, and then its name in `name`. With `make` the folders on the way are made.
 */
static struct dentry *place_of(struct records *records, struct dentry *dentry, bool make,
			       bool parent_only, char *name)
{
	struct dentry *at = dget(records->names);
	char *room, *path, *next;

	room = __getname();
	if (!room) {
		dput(at);
		return ERR_PTR(-ENOMEM);
	}
	path = path_of(records, dentry, room);
	if (IS_ERR(path)) {
		dput(at);
		at = ERR_CAST(path);
		goto out;
	}
	while ((next = strsep(&path, "/")) && *next) {
		struct dentry *below;

		if (parent_only && !path) {
			strscpy(name, next, NAME_MAX + 1);
			break;
		}
		if (!d_is_dir(at)) {
			dput(at);
			at = ERR_PTR(-ENOENT);
			break;
		}
		below = step(at, next, strlen(next), make && path);
		dput(at);
		at = below;
		if (IS_ERR(at))
			break;
		if (d_is_negative(at) && path) {
			dput(at);
			at = ERR_PTR(-ENOENT);
			break;
		}
	}
out:
	__putname(room);
	return at;
}

/* Takes the record at `at` away, and all below it. The caller has `changing`. */
static int bury(struct records *records, struct dentry *at)
{
	struct dentry *parent = dget_parent(at);
	struct inode *dir = d_inode(parent);
	struct renamedata move = {};
	struct dentry *trap, *to;
	char name[40];
	int error;

	inode_lock_nested(dir, I_MUTEX_PARENT);
	if (d_is_negative(at) || at->d_parent != parent)
		error = 0;
	else if (d_is_dir(at))
		error = vfs_rmdir(&nop_mnt_idmap, dir, at);
	else
		error = vfs_unlink(&nop_mnt_idmap, dir, at, NULL);
	inode_unlock(dir);
	if (error != -ENOTEMPTY)
		goto out;

	snprintf(name, sizeof(name), "%llx-%llx", ktime_get_real_ns(),
		 atomic64_inc_return(&records->next));
	trap = lock_rename(parent, records->gone);
	if (IS_ERR(trap)) {
		error = PTR_ERR(trap);
		goto out;
	}
	to = lookup_one(&nop_mnt_idmap, &QSTR(name), records->gone);
	if (IS_ERR(to)) {
		error = PTR_ERR(to);
	} else {
		move.mnt_idmap = &nop_mnt_idmap;
		move.old_parent = parent;
		move.old_dentry = at;
		move.new_parent = records->gone;
		move.new_dentry = to;
		error = trap == at || trap == to ? -EINVAL : vfs_rename(&move);
		dput(to);
	}
	unlock_rename(parent, records->gone);
out:
	dput(parent);
	return error;
}

/* Which file the record at `at` is of: whether of the one with `id` and `born`. */
static int is_of(struct dentry *at, u64 id, s64 born)
{
	struct record_file file;
	ssize_t size;

	size = vfs_getxattr(&nop_mnt_idmap, at, RECORD_FILE, &file, sizeof(file));
	if (size != sizeof(file))
		return RECORD_NONE;
	return le64_to_cpu(file.id) == id && (s64)le64_to_cpu(file.born) == born ?
		RECORD_WHOLE : RECORD_MODE_ONLY;
}

int records_find(struct records *records, struct dentry *dentry, const struct hosted_about *about,
		 struct record *record)
{
	const struct cred *before = override_creds(records->cred);
	struct dentry *at = place_of(records, dentry, false, false, NULL);
	bool directory = about->kind == HOSTED_FOLDER;
	int found = RECORD_NONE;

	if (IS_ERR(at)) {
		/* Something on the way is a file here, or is not there. */
		if (at != ERR_PTR(-ENOENT))
			found = PTR_ERR(at);
		goto out;
	}
	if (d_is_positive(at) && d_is_dir(at) == directory)
		found = is_of(at, about->id, about->born);
	if (found) {
		struct inode *inode = d_inode(at);

		record->mode = inode->i_mode & (found == RECORD_WHOLE ? RECORD_MODE(directory) : 0777);
		record->uid = inode->i_uid;
		record->gid = inode->i_gid;
	}
	dput(at);
out:
	revert_creds(before);
	return found;
}

/* Takes away the extended attributes another file left at `at`. */
static int forget_attributes(struct dentry *at)
{
	ssize_t size = vfs_listxattr(at, NULL, 0);
	int error = 0;
	char *names, *name;

	if (size <= 0)
		return size == -EOPNOTSUPP ? 0 : size;
	names = kvmalloc(size, GFP_KERNEL);
	if (!names)
		return -ENOMEM;
	size = vfs_listxattr(at, names, size);
	if (size < 0)
		error = size;
	for (name = names; !error && name < names + size; name += strlen(name) + 1)
		if (strstarts(name, XATTR_USER_PREFIX))
			error = vfs_removexattr(&nop_mnt_idmap, at, name);
	kvfree(names);
	return error;
}

/* The place of the record of `inode`, which `dentry` names, made if it is not there. The caller has `changing`. */
static struct dentry *make_place(struct records *records, struct dentry *dentry, struct inode *inode)
{
	bool directory = S_ISDIR(inode->i_mode);
	char *name = __getname();
	struct dentry *parent, *at;
	int error = 0;

	if (!name)
		return ERR_PTR(-ENOMEM);
	*name = 0;
	parent = place_of(records, dentry, true, true, name);
	if (IS_ERR(parent)) {
		at = parent;
		goto out;
	}
	/* The mount's own folder. */
	if (!*name) {
		at = parent;
		goto out;
	}
	at = step(parent, name, strlen(name), false);
	/* The record is of another kind of file, or of one that has other names, which keep it. */
	if (!IS_ERR(at) && d_is_positive(at) &&
	    (d_is_dir(at) != directory ||
	     (!directory && d_inode(at)->i_nlink > 1 &&
	      is_of(at, inode->i_ino, (long)inode->i_private) != RECORD_WHOLE))) {
		error = bury(records, at);
		dput(at);
		at = error ? ERR_PTR(error) : step(parent, name, strlen(name), false);
	}
	if (IS_ERR(at) || d_is_positive(at))
		goto put;
	dput(at);
	inode_lock_nested(d_inode(parent), I_MUTEX_PARENT);
	at = lookup_one(&nop_mnt_idmap, &QSTR(name), parent);
	if (!IS_ERR(at) && d_is_negative(at)) {
		if (directory) {
			at = vfs_mkdir(&nop_mnt_idmap, d_inode(parent), at, 0700);
		} else {
			error = vfs_create(&nop_mnt_idmap, d_inode(parent), at, 0600, true);
			if (error) {
				dput(at);
				at = ERR_PTR(error);
			}
		}
	}
	inode_unlock(d_inode(parent));
put:
	dput(parent);
out:
	__putname(name);
	return at;
}

static int keep(struct records *records, struct dentry *dentry, struct inode *inode,
		const struct record *record)
{
	struct record_file file = {
		.id = cpu_to_le64(inode->i_ino),
		.born = cpu_to_le64((long)inode->i_private),
	};
	struct iattr change = {
		.ia_valid = ATTR_MODE | ATTR_UID | ATTR_GID,
		.ia_mode = record->mode & RECORD_MODE(S_ISDIR(inode->i_mode)),
		.ia_uid = record->uid,
		.ia_gid = record->gid,
	};
	struct dentry *at = make_place(records, dentry, inode);
	int error = 0;

	if (IS_ERR(at))
		return PTR_ERR(at);
	/*
	 * The mark goes first and comes last: a record that is half written is nobody's, and its
	 * owner is never taken for that of the file that is there now.
	 */
	if (is_of(at, inode->i_ino, (long)inode->i_private) != RECORD_WHOLE) {
		error = vfs_removexattr(&nop_mnt_idmap, at, RECORD_FILE);
		if (!error || error == -ENODATA)
			error = forget_attributes(at);
	}
	if (!error) {
		change.ia_mode |= d_inode(at)->i_mode & S_IFMT;
		inode_lock(d_inode(at));
		error = notify_change(&nop_mnt_idmap, at, &change, NULL);
		inode_unlock(d_inode(at));
	}
	if (!error)
		error = vfs_setxattr(&nop_mnt_idmap, at, RECORD_FILE, &file, sizeof(file), 0);
	dput(at);
	return error;
}

/* Begins a change of the records, which `end` ends. */
static int begin(struct records *records, const struct cred **before)
{
	int error = mnt_want_write(records->mount);

	if (error)
		return error;
	*before = override_creds(records->cred);
	mutex_lock(&records->changing);
	return 0;
}

static void end(struct records *records, const struct cred *before)
{
	mutex_unlock(&records->changing);
	revert_creds(before);
	mnt_drop_write(records->mount);
}

int records_keep(struct records *records, struct dentry *dentry, struct inode *inode,
		 const struct record *record)
{
	const struct cred *before;
	int error = begin(records, &before);

	if (error)
		return error;
	error = keep(records, dentry, inode, record);
	end(records, before);
	return error;
}

int records_drop(struct records *records, struct dentry *dentry)
{
	const struct cred *before;
	struct dentry *at;
	int error = begin(records, &before);

	if (error)
		return error;
	at = place_of(records, dentry, false, false, NULL);
	if (IS_ERR(at)) {
		error = at == ERR_PTR(-ENOENT) ? 0 : PTR_ERR(at);
	} else {
		if (d_is_positive(at) && at != records->names)
			error = bury(records, at);
		dput(at);
	}
	end(records, before);
	return error;
}

int records_move(struct records *records, struct dentry *from, struct dentry *to)
{
	struct dentry *old, *old_parent, *parent, *new, *trap;
	struct renamedata move = {};
	const struct cred *before;
	char *name;
	int error = begin(records, &before);

	if (error)
		return error;
	name = __getname();
	if (!name) {
		error = -ENOMEM;
		goto out;
	}
	*name = 0;
	old = place_of(records, from, false, false, NULL);
	if (old == ERR_PTR(-ENOENT))
		old = NULL;
	if (IS_ERR(old)) {
		error = PTR_ERR(old);
		goto put_name;
	}
	new = place_of(records, to, false, false, NULL);
	if (!IS_ERR(new)) {
		/* What had the name is gone, unless it is the same name in another spelling. */
		if (d_is_positive(new) && new != old)
			error = bury(records, new);
		else if (new == old && old)
			error = 1;
		dput(new);
	} else if (new != ERR_PTR(-ENOENT)) {
		error = PTR_ERR(new);
	}
	if (error || !old || d_is_negative(old)) {
		error = min(error, 0);
		goto put_old;
	}
	parent = place_of(records, to, true, true, name);
	if (IS_ERR(parent)) {
		error = PTR_ERR(parent);
		goto put_old;
	}
	old_parent = dget_parent(old);
	trap = lock_rename(old_parent, parent);
	if (IS_ERR(trap)) {
		error = PTR_ERR(trap);
		goto put_parents;
	}
	new = lookup_one(&nop_mnt_idmap, &QSTR(name), parent);
	if (IS_ERR(new)) {
		error = PTR_ERR(new);
	} else {
		move.mnt_idmap = &nop_mnt_idmap;
		move.old_parent = old_parent;
		move.old_dentry = old;
		move.new_parent = parent;
		move.new_dentry = new;
		if (old->d_parent != old_parent || trap == old || trap == new)
			error = -EINVAL;
		else
			error = vfs_rename(&move);
		dput(new);
	}
	unlock_rename(old_parent, parent);
put_parents:
	dput(old_parent);
	dput(parent);
put_old:
	dput(old);
put_name:
	__putname(name);
out:
	end(records, before);
	return error;
}

int records_link(struct records *records, struct dentry *from, struct dentry *to,
		 struct inode *inode, const struct record *record)
{
	struct dentry *old, *new, *parent;
	const struct cred *before;
	char *name;
	int error = begin(records, &before);

	if (error)
		return error;
	name = __getname();
	if (!name) {
		error = -ENOMEM;
		goto out;
	}
	*name = 0;
	/* One that says no more than the mount does is made too: what changes later is said of both. */
	error = keep(records, from, inode, record);
	if (error)
		goto put_name;
	old = place_of(records, from, false, false, NULL);
	if (IS_ERR(old)) {
		error = PTR_ERR(old);
		goto put_name;
	}
	parent = place_of(records, to, true, true, name);
	if (IS_ERR(parent)) {
		error = PTR_ERR(parent);
		goto put_old;
	}
	/* What an earlier file of that name left. */
	new = step(parent, name, strlen(name), false);
	if (!IS_ERR(new) && d_is_positive(new) && d_inode(new) != d_inode(old))
		error = bury(records, new);
	if (IS_ERR(new))
		error = PTR_ERR(new);
	else
		dput(new);
	if (error)
		goto put_parent;
	inode_lock_nested(d_inode(parent), I_MUTEX_PARENT);
	new = lookup_one(&nop_mnt_idmap, &QSTR(name), parent);
	if (IS_ERR(new)) {
		error = PTR_ERR(new);
	} else {
		if (d_is_negative(new))
			error = vfs_link(old, &nop_mnt_idmap, d_inode(parent), new, NULL);
		dput(new);
	}
	inode_unlock(d_inode(parent));
put_parent:
	dput(parent);
put_old:
	dput(old);
put_name:
	__putname(name);
out:
	end(records, before);
	return error;
}

/* The place of the record of the file `inode`, or -ENODATA when there is none. */
static struct dentry *place_whole(struct records *records, struct dentry *dentry,
				  struct inode *inode)
{
	struct dentry *at = place_of(records, dentry, false, false, NULL);

	if (at == ERR_PTR(-ENOENT))
		return ERR_PTR(-ENODATA);
	if (IS_ERR(at))
		return at;
	if (d_is_negative(at) || d_is_dir(at) != S_ISDIR(inode->i_mode) ||
	    is_of(at, inode->i_ino, (long)inode->i_private) != RECORD_WHOLE) {
		dput(at);
		return ERR_PTR(-ENODATA);
	}
	return at;
}

ssize_t records_get(struct records *records, struct dentry *dentry, struct inode *inode,
		    const char *name, void *value, size_t size)
{
	const struct cred *before = override_creds(records->cred);
	struct dentry *at = place_whole(records, dentry, inode);
	ssize_t answer = PTR_ERR_OR_ZERO(at);

	if (!answer) {
		answer = vfs_getxattr(&nop_mnt_idmap, at, name, value, size);
		dput(at);
	}
	revert_creds(before);
	return answer;
}

int records_set(struct records *records, struct dentry *dentry, struct inode *inode,
		const char *name, const void *value, size_t size, int flags)
{
	const struct record record = {
		.uid = inode->i_uid,
		.gid = inode->i_gid,
		.mode = inode->i_mode,
	};
	const struct cred *before;
	struct dentry *at;
	int error = begin(records, &before);

	if (error)
		return error;
	at = place_whole(records, dentry, inode);
	if (at == ERR_PTR(-ENODATA) && value) {
		error = keep(records, dentry, inode, &record);
		at = error ? ERR_PTR(error) : place_whole(records, dentry, inode);
	}
	if (IS_ERR(at)) {
		error = PTR_ERR(at);
	} else {
		error = value ? vfs_setxattr(&nop_mnt_idmap, at, name, value, size, flags) :
				vfs_removexattr(&nop_mnt_idmap, at, name);
		dput(at);
	}
	end(records, before);
	return error;
}

ssize_t records_list(struct records *records, struct dentry *dentry, struct inode *inode,
		     char *names, size_t size)
{
	const struct cred *before = override_creds(records->cred);
	struct dentry *at = place_whole(records, dentry, inode);
	ssize_t whole, done = 0;
	char *all = NULL, *name;

	if (IS_ERR(at)) {
		done = at == ERR_PTR(-ENODATA) ? 0 : PTR_ERR(at);
		goto out;
	}
	whole = vfs_listxattr(at, NULL, 0);
	if (whole > 0) {
		all = kvmalloc(whole, GFP_KERNEL);
		whole = all ? vfs_listxattr(at, all, whole) : -ENOMEM;
	}
	dput(at);
	if (whole < 0) {
		done = whole;
		goto out;
	}
	for (name = all; name < all + whole; name += strlen(name) + 1) {
		size_t length = strlen(name) + 1;

		if (!strstarts(name, XATTR_USER_PREFIX))
			continue;
		if (size && done + length > size) {
			done = -ERANGE;
			break;
		}
		if (size)
			memcpy(names + done, name, length);
		done += length;
	}
out:
	kvfree(all);
	revert_creds(before);
	return done;
}

struct records *records_open(const char *where)
{
	struct records *records = kzalloc(sizeof(*records), GFP_KERNEL);
	const struct cred *before;
	struct path path;
	int error;

	if (!records)
		return ERR_PTR(-ENOMEM);
	mutex_init(&records->changing);
	error = kern_path(where, LOOKUP_FOLLOW | LOOKUP_DIRECTORY, &path);
	if (error)
		goto free;
	/* Nothing mounted over it or beside it later changes what is found here. */
	records->mount = clone_private_mount(&path);
	path_put(&path);
	if (IS_ERR(records->mount)) {
		error = PTR_ERR(records->mount);
		goto free;
	}
	records->cred = prepare_kernel_cred(&init_task);
	if (!records->cred) {
		error = -ENOMEM;
		goto unmount;
	}
	error = mnt_want_write(records->mount);
	if (error)
		goto forget;
	before = override_creds(records->cred);
	records->names = step(records->mount->mnt_root, "names", 5, true);
	records->gone = step(records->mount->mnt_root, "gone", 4, true);
	revert_creds(before);
	mnt_drop_write(records->mount);
	error = PTR_ERR_OR_ZERO(records->names) ?: PTR_ERR_OR_ZERO(records->gone);
	if (!error && d_is_dir(records->names) && d_is_dir(records->gone))
		return records;
	error = error ?: -ENOTDIR;
	if (!IS_ERR(records->names))
		dput(records->names);
	if (!IS_ERR(records->gone))
		dput(records->gone);
forget:
	put_cred(records->cred);
unmount:
	kern_unmount(records->mount);
free:
	kfree(records);
	return ERR_PTR(error);
}

void records_close(struct records *records)
{
	if (!records)
		return;
	utf8_unload(records->letters);
	dput(records->names);
	dput(records->gone);
	put_cred(records->cred);
	kern_unmount(records->mount);
	kfree(records);
}

bool records_are_same(const struct records *one, const struct records *other)
{
	return one == other || (one && other && one->names == other->names);
}

void records_fold(struct records *records)
{
	struct unicode_map *letters = utf8_load(UTF8_LATEST);

	if (IS_ERR(letters))
		pr_warn("hosted: no table of letters: a record is found by one spelling alone\n");
	else
		records->letters = letters;
}

int records_depth(const struct records *records)
{
	return records->names->d_sb->s_stack_depth + 1;
}
