/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_VECTORS_H
#define _ASM_HOSTED_VECTORS_H

#include <linux/types.h>

/*
 * The processor's vector registers for code of the kernel's own (kernel/vectors.c). What is between the
 * two calls has them for itself, with interrupts off, and does not sleep. It is to be short: no more than
 * a page of data at a time.
 */
void hosted_vectors_begin(void);
void hosted_vectors_end(void);
/* Whether this code may begin that here. */
bool hosted_vectors_usable(void);

/* How long interrupts were off at most, in nanoseconds, and how often it was begun, in a kernel that counts. */
struct hosted_vectors_use {
	u64 times;
	u64 longest;
	/* How often a call went out of its program's compartment for it. */
	u64 left;
};
void hosted_vectors_used(struct hosted_vectors_use *use);

#endif
