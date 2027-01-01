/* SPDX-License-Identifier: (GPL-2.0-only WITH Linux-syscall-note) OR Apache-2.0 */
/*
 * Names for the pictures a program of the host draws, on the render node that stands for it.
 *
 * Programs of the guest hand each other a picture as a dma-buf. One of the host's renderer is not in
 * the guest's memory, so its dma-buf has none: it is a name. Its inode is the same in every process
 * and never used again, and it has the size its picture would have, as whoever is handed one asks for
 * that before anything else. Nothing of it can be mapped, by a program or a device.
 *
 * HOSTED_PICTURE_MAKE makes one of `size` bytes, as `fd`, closed on exec, with a key drawn for it.
 * HOSTED_PICTURE_LOOK says the size and the key of the one that `fd` is, and EINVAL for any other
 * dma-buf. So whoever was handed the descriptor knows the key, and nobody else does.
 */
#ifndef _UAPI_ASM_HOSTED_PICTURE_H
#define _UAPI_ASM_HOSTED_PICTURE_H

#include <drm/drm.h>
#include <linux/types.h>

struct hosted_picture {
	__u64 size;
	__s32 fd;
	__u32 flags;	/* 0 */
	__u8 key[16];
};

#define DRM_IOCTL_HOSTED_PICTURE_MAKE	DRM_IOWR(DRM_COMMAND_BASE, struct hosted_picture)
#define DRM_IOCTL_HOSTED_PICTURE_LOOK	DRM_IOWR(DRM_COMMAND_BASE + 1, struct hosted_picture)

#endif
