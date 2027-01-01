/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * Parts of the kernel that have no trace events. The kernel makes its records of every event as it starts, and
 * XFS and Btrfs have some 800 of them, for file systems that begin only once a disk with one is mounted
 * (fs/later.c). The Makefile has the compiler read this before any file, and the build names the part that the
 * file is of (__KBUILD_MODNAME, which is kmod_<name>; KBUILD_MODNAME is a string). Only a name that is here
 * brings the comma that puts the 1 in the second place, as IS_ENABLED() has it, so any other is 0, also one
 * with dots in it.
 */
#ifndef _ASM_HOSTED_UNTRACED_H
#define _ASM_HOSTED_UNTRACED_H

#define HOSTED_UNTRACED_kmod_xfs	0,
#define HOSTED_UNTRACED_kmod_btrfs	0,

#define __HOSTED_SECOND(first, second, ...)	second
#define ___HOSTED_UNTRACED(found)	__HOSTED_SECOND(found 1, 0)
#define __HOSTED_UNTRACED(part)		___HOSTED_UNTRACED(HOSTED_UNTRACED_##part)
#define _HOSTED_UNTRACED(part)		__HOSTED_UNTRACED(part)

#ifdef __KBUILD_MODNAME
#if _HOSTED_UNTRACED(__KBUILD_MODNAME)
#define NOTRACE
#endif

/*
 * lib/raid6, which Btrfs brings, lists its x86 routines wherever the compiler makes x86-64 code, and builds them
 * only with CONFIG_X86. It leaves them out for User Mode Linux, which has the processor and not the option, as
 * this kernel does. Its routines in plain C are used then.
 */
#define HOSTED_PLAIN_kmod_raid6_pq	0,
#define __HOSTED_PLAIN(part)		___HOSTED_UNTRACED(HOSTED_PLAIN_##part)
#define _HOSTED_PLAIN(part)		__HOSTED_PLAIN(part)
#if _HOSTED_PLAIN(__KBUILD_MODNAME)
#define __arch_um__
#endif
#endif

#endif
