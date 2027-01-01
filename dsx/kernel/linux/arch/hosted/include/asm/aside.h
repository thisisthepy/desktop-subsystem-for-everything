/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_ASIDE_H
#define _ASM_HOSTED_ASIDE_H

/* A call of the host's, HOSTED_ASIDE_*, and what it returned. Those that return nothing leave 0. */
struct hosted_aside {
	unsigned long what;
	unsigned long at;
	unsigned long length;
	unsigned long result;
};

/* As many as are worth one trip. */
#define HOSTED_ASIDES	32

/*
 * Makes the `count` calls at `calls`, one after another. The task sleeps until they are made, where they may
 * wait for a guest process (mm/aside.c).
 */
void hosted_aside(struct hosted_aside *calls, unsigned int count);

/* One of them, and what it returned. */
static inline unsigned long hosted_aside_one(unsigned long what, unsigned long at, unsigned long length)
{
	struct hosted_aside call = { .what = what, .at = at, .length = length };

	hosted_aside(&call, 1);
	return call.result;
}

#endif
