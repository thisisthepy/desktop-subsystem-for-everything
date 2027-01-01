/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * What the parts of hosted_data share (data.c, plain.c, handles.c).
 */
#ifndef _HOSTED_DATA_INODE_H
#define _HOSTED_DATA_INODE_H

#include <linux/atomic.h>
#include <linux/dcache.h>
#include <linux/fs.h>
#include <linux/list.h>
#include <linux/mutex.h>
#include <linux/spinlock.h>
#include <linux/workqueue.h>

#include "given.h"
#include "limit.h"
#include "locked.h"
#include "shown.h"
#include "taken.h"

struct checkpoint;
struct cred;
struct data_release;
struct hosted_about;
struct order;
struct vfsmount;

struct data_fs {
	/* The ext4, mounted for this file system alone, and the folder of it that is the root. */
	struct vfsmount *lower_mnt;
	struct super_block *lower_sb;
	/* What the ext4's own mount is called. */
	char *devname;
	/* The host's folder and the path in it of the files with what files hold. */
	unsigned long folder;
	char *folder_name;
	char *contents;
	/* Whoever mounted it: what ext4 is told after the fact is told as them. */
	const struct cred *creds;
	/* Host files that are to be emptied or cut, once ext4's disk has what let go of them. */
	spinlock_t lock;
	struct list_head releases;
	struct work_struct release_work;
	/* ext4's disk is to have it now, and not when its journal gets to it. */
	bool hurry;
	/* How many times it gave the host room back. */
	unsigned long let_go;
	/* How many bytes of the host's volume all of it comes to. */
	atomic64_t coming;
	/* Those of them that wait for the end of a checkpoint: release_work's own. */
	struct list_head held;
	/* The file system is being taken away: they wait no longer, and the host's files stay. */
	bool closing;
	/* The kernel ends, and the ext4 may not be written any more: what waits stays as it is. */
	bool ended;
	/* What the host's files were as a checkpoint of the ext4 began: NULL when it has none. */
	struct checkpoint *checkpoint;
	/* A remount says that the checkpoint is committed. */
	bool commits;
	/* How many times the host's files were read. */
	atomic_long_t reads;
	/* And how many of the reads went straight into a program's memory, or past the host's cache (plain). */
	atomic_long_t straight;
	atomic_long_t past;
	/* What has the host's disk have a file before ext4's has what is said of it, and how many it had so. */
	struct order *order;
	atomic_long_t ordered;
	/* What is let go of as a key goes. */
	struct locked locked;
	/* How many pages wait for the rest of what is written there (data_part_waits()). */
	atomic_long_t parts;
	/* How large the host's disk was as the ext4 last grew to it, and what grows it. */
	unsigned long volume;
	struct work_struct grow_work;
	/* Whether a write found no room in the ext4. */
	bool full;
	/* The room of the host's volume that files were given. */
	struct taken taken;
	/* What of it they were given that the host has free: they have not written it yet. */
	struct given given;
	/*
	 * How much of a file the host keeps the room of until one call clears the whole of it, or 0. The
	 * host says so as it clears something: -1 before that.
	 */
	long as_one;
	/* What files hold is in the host's cache as it is, and only the host counts its room (plain.c). */
	bool plain;
	/* The files that programs may have written to in their memory since they were last synced (plain). */
	struct list_head written;
	/* The most that they may take of the host's disk (plain). */
	struct limit limit;
};

struct data_inode {
	struct inode vfs;
	/* ext4's inode. */
	struct inode *lower;
	/* Holds what follows still while it is read or changed. */
	struct mutex host_lock;
	/* The host's open file, 0 while none is open. */
	unsigned long host;
	/* The same open through the host's cache, for parts of pages: 0 until one is written. */
	unsigned long through;
	/* The same open past the host's cache, for large reads that ask for that: 0 until one does (plain). */
	unsigned long direct;
	/* How long the host's file is, once it was opened, with what is being written at its end. */
	loff_t host_end;
	bool known;
	/* The host's file past the page of the end holds nothing that a file held. */
	bool tail_clean;
	/* Written since the host's file last went to the host's disk. */
	bool unsynced;
	/* Made here: its host file may still hold what an earlier file of the number did. */
	bool fresh;
	/* ext4 may lack room under part of what the file holds: room is asked for each write. */
	bool holes;
	/* The file was cut to nothing, and nobody has closed it since. */
	bool emptied;
	/* fs-verity is being turned on. */
	bool verity_busy;
	/* The host's file has fs-verity's tree after the end, also in a kernel without fs-verity. */
	bool tree;
	/* The file was looked at for pages that a crash left without the host's room, and has some. */
	bool looked, stale;
	/* Bytes that ext4 has room for, from the start, when the file has no holes. */
	loff_t allocated;
	/* The length that ext4 has. */
	loff_t durable;
	/*
	 * Up to here the host was given all that the file held: only what was written there since may be in
	 * the kernel's cache alone. It is what holds for the file since it was cut the last time, and how often
	 * it was cut says whether what somebody saw is of that file.
	 */
	loff_t reached;
	unsigned long cuts;
	/* Files open with it. */
	atomic_t opens;
	/* Work items that cut its host file, which is not closed meanwhile (data_trim()). */
	atomic_t trims;
	/* Its pages that wait for the rest of what is written there. */
	atomic_t parts;
	/*
	 * Whoever last opened it to write, whose open ext4 allowed: ext4 is given the file's length
	 * as them when no caller is at hand (writeback). The mounter is init, which the policy does
	 * not let open a service's files to write.
	 */
	const struct cred *writer;
	bool appends;		/* that writer opened the file to append */
	/* The cut of its host file that waits for the end of a checkpoint: release_work's own. */
	struct data_release *held;
	/* ext4's transaction with the last cut, if there were `cuts`. */
	unsigned int cut;
	/* What of `coming` the host's file has after its end. */
	u64 coming;
	/* The rest is of a plain file: what programs have in their memory of it, */
	struct shown_file shown;
	/* its place in the list of files that were written there, */
	struct list_head written;
	/* and what ext4 says of the room its host's file has (PLAIN_*). */
	u8 mark;
	/* and what is counted of it for the limit. */
	struct limit_file limit;
};

static inline struct data_inode *DI(struct inode *inode)
{
	return container_of(inode, struct data_inode, vfs);
}

/*
 * Whether `inode` is this file system's for ext4's `lower`, which has its number. One that goes has let go of
 * ext4's before it is done (data_evict_inode()). It is found all the same, and who looks waits until it is gone:
 * a second one for the file would lose what the first still puts away by the number.
 */
static inline bool data_is_over(struct inode *inode, const struct inode *lower)
{
	const struct inode *has = READ_ONCE(DI(inode)->lower);

	return has ? has == lower : inode->i_ino == lower->i_ino;
}

static inline struct data_fs *FS(struct super_block *sb)
{
	return sb->s_fs_info;
}

/* ext4's dentry behind one of this file system's: NULL for a name that has no file any more. */
static inline struct dentry *data_lower(const struct dentry *dentry)
{
	return READ_ONCE(dentry->d_fsdata);
}

/* ext4's dentry of `inode`, held: dput() lets go. */
struct dentry *data_lower_alias(struct inode *inode);
void data_copy_attr(struct inode *inode);
int data_permission(struct mnt_idmap *idmap, struct inode *inode, int mask);
/* This file system's inode for ext4's `lower`, held, or NULL when it has none. */
struct inode *data_over(struct super_block *sb, struct inode *lower);
/* This file system's inode for ext4's at `lower`, held. */
struct inode *data_inode_get(struct super_block *sb, struct dentry *lower);

/* What each of these does is said where it is, in data.c. */
long data_host(struct inode *inode, bool make);
long data_open_host(struct data_fs *fs, unsigned long ino, struct hosted_about *about, bool make,
		    unsigned int how);
long data_end_host(struct data_inode *di, unsigned long host, loff_t end);
long data_sync_host(struct data_inode *di);
long data_clear(struct inode *inode, unsigned long host, loff_t pos, loff_t length);
bool data_cut_waits(struct data_inode *di);
void data_hurry(struct data_fs *fs);
void data_queue(struct data_fs *fs, struct inode *gone, struct inode *inode, bool cut, loff_t end,
		unsigned int change, u64 bytes);
u64 data_comes(struct data_fs *fs, unsigned long ino, u64 blocks, u64 less, u64 most);
int data_lower_size(struct inode *inode, loff_t size, const struct cred *cred, bool appends, bool cut,
		    struct file *by);
int data_commit(struct inode *inode);
int data_modified(struct inode *inode, struct file *lower);
int data_adds(struct super_block *sb);
void data_host_idle(struct inode *inode);
void data_rest_ends(struct inode *inode, loff_t pos, loff_t end);
bool data_again(struct data_fs *fs, long *answer, unsigned long seen, bool *waited);
int data_open(struct inode *inode, struct file *file);
int data_release(struct inode *inode, struct file *file);
int data_fsync(struct file *file, loff_t start, loff_t end, int datasync);
long data_ioctl(struct file *file, unsigned int cmd, unsigned long arg);

/*
 * What `ask` returns, which needs room, or changes what a checkpoint keeps: it is done again when some room
 * came back meanwhile, or the checkpoint had to begin first.
 */
#define DATA_ASK(sb, ask) ({						\
	struct data_fs *asked = FS(sb);					\
	bool waited = false;						\
	unsigned long seen;						\
	long answer;							\
									\
	do {								\
		seen = READ_ONCE(asked->let_go);			\
		answer = (ask);						\
	} while (data_again(asked, &answer, seen, &waited));		\
	answer;								\
})

#endif
