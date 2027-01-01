/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * What the guest says of a host's file that the host has no place for (records.c).
 */
#ifndef _HOSTED_RECORDS_H
#define _HOSTED_RECORDS_H

#include <linux/fs.h>

#include <asm/host.h>

struct records;

/* Whose a file is and its mode, without the bits of its kind. */
struct record {
	kuid_t uid;
	kgid_t gid;
	umode_t mode;
};

/* The bits a record may have: a file runs as who runs it, and never as its owner. */
#define RECORD_MODE(directory)	((directory) ? 01777 : 0777)

/* What records_find found: nothing, only a mode, or everything. */
enum { RECORD_NONE, RECORD_MODE_ONLY, RECORD_WHOLE };

/* The records in the folder `where` of the guest. */
struct records *records_open(const char *where);
void records_close(struct records *records);
bool records_are_same(const struct records *one, const struct records *other);
/* The host finds a file by other spellings of its name too. */
void records_fold(struct records *records);
/* How many file systems lie under one that keeps its records here. */
int records_depth(const struct records *records);

int records_find(struct records *records, struct dentry *dentry, const struct hosted_about *about,
		 struct record *record);
/* Keeps `record` of the file `inode` that `dentry` names. */
int records_keep(struct records *records, struct dentry *dentry, struct inode *inode,
		 const struct record *record);
int records_drop(struct records *records, struct dentry *dentry);
int records_move(struct records *records, struct dentry *from, struct dentry *to);
/* Keeps `record` of the file `inode`, which `from` names, by the name `to` as well: one record for both. */
int records_link(struct records *records, struct dentry *from, struct dentry *to,
		 struct inode *inode, const struct record *record);

/* The extended attributes of the file `inode` that `dentry` names. */
ssize_t records_get(struct records *records, struct dentry *dentry, struct inode *inode,
		    const char *name, void *value, size_t size);
int records_set(struct records *records, struct dentry *dentry, struct inode *inode,
		const char *name, const void *value, size_t size, int flags);
ssize_t records_list(struct records *records, struct dentry *dentry, struct inode *inode,
		     char *names, size_t size);

#endif
