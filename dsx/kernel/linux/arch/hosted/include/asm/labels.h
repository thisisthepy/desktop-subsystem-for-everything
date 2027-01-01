/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef __ASM_HOSTED_LABELS_H
#define __ASM_HOSTED_LABELS_H

/*
 * Before the kernel starts its security modules: SELinux and AppArmor may both be at work. It is there
 * with CONFIG_HOSTED_SELINUX_AND_APPARMOR.
 */
void hosted_labels_start(void);

#endif
