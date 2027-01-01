/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * What the parts of the file system of a host's folder share.
 */
#ifndef _HOSTED_FOLDER_H
#define _HOSTED_FOLDER_H

#include <linux/fs.h>

#include "records.h"
#include "shown.h"

struct folder_inode {
	struct inode inode;
	/* What programs have in their memory of the file (pages.c). */
	struct shown_file shown;
	/* The mode that it has without a record. */
	umode_t mode;
	/* The guest has a record of the file, as it was read or written last (records.c). */
	bool recorded;
	/* The host lets nobody write the file. */
	bool read_only;
	struct record record;
};

static inline struct folder_inode *folder_inode(struct inode *inode)
{
	return container_of(inode, struct folder_inode, inode);
}

#endif
