/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _HOSTED_CALLS_TEST_H
#define _HOSTED_CALLS_TEST_H

#include <linux/kconfig.h>

/*
 * Whether a file of /data that was cut and grows again waits for ext4's journal first, as it once did: a
 * program has it so to compare the two on one computer (calls_test.c). Never in a kernel for users.
 */
bool data_test_waits(void);

/*
 * Whether the host's files that wait for ext4's disk to have what let go of them are to be left as they are, as
 * when the kernel ends just before their turn.
 */
bool data_test_keeps(void);

/*
 * What came of a fault in a file of /data that a program mapped: its page was read, or was in the cache and
 * had to be brought first; and before that of the look at the pages around it: one was in another's memory, so
 * that none was mapped, or the page of the fault was not there, or it was mapped with those around it. And with no
 * fault as well: a page whose bytes went with the program that had them was read again.
 */
enum data_way { WAY_READ, WAY_BROUGHT, WAY_ELSEWHERE, WAY_ABSENT, WAY_AROUND, WAY_AGAIN, WAY_DRAINED, WAYS };
void data_test_ways(enum data_way way);

static inline void data_test_way(enum data_way way)
{
	if (IS_ENABLED(CONFIG_HOSTED_TEST_DATA_CALLS))
		data_test_ways(way);
}

/* Says in the kernel's log how often the host's files were opened, made and closed since the start. */
void data_test_say(void);

/* How many pages of all files may wait for the rest of what is written there: `most`, or few for a test. */
long data_test_parts(long most);

#endif
