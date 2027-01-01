// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * asm/change_queue.h is for every kernel of the core, so it is compiled here with nothing of Linux's:
 * what is named below is all it may ask for. The kernel's build makes this file and links it into
 * nothing.
 */

#define bool	_Bool

/* What the host's table points to and this has no use for. */
struct hosted_about;
struct hosted_address;
struct hosted_door;
struct hosted_echo;
struct hosted_part;
struct hosted_last_lines;
struct hosted_left;
struct hosted_name;
struct hosted_network;
#include "../include/asm/host_table.h"

static const struct hosted_host *table;
static unsigned long processor, interrupts;

#define HOSTED_HOST	table
#define HOSTED_THIS_CPU	processor
#define HOSTED_IRQS_ON	interrupts
#define HOSTED_PAUSE()	__asm__ volatile("" : : : "memory")
#define PAGE_SHIFT	12

#ifndef __x86_64__
static unsigned int exchange(unsigned int *word, unsigned int old, unsigned int new)
{
	__atomic_compare_exchange_n(word, &old, new, 0, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST);
	return old;
}
#define HOSTED_LOCK_EXCHANGE(word, old, new)	exchange(word, old, new)
#define HOSTED_LOCK_SET_SLEEPS(word)	__atomic_fetch_or(word, HOSTED_LOCK_SLEEPS, __ATOMIC_SEQ_CST)
#endif

/* As a file has it that only wants the words, and then once more with all of the code. */
#include "../include/asm/change_queue.h"
#define HOSTED_LOCK_CODE
#define HOSTED_QUEUE_CODE
#define HOSTED_OWNERS_CODE
#include "../include/asm/change_queue.h"

/* The host has these very structures (dsx/memory/changes.rs, dsx/kernel/owners.rs). */
_Static_assert(sizeof(struct hosted_change) == 32, "four words for each change");
_Static_assert(__builtin_offsetof(struct hosted_queue, turn) == 16, "the lock is behind two counts");
_Static_assert(__builtin_offsetof(struct hosted_queue, open) == 20, "and shares a word with this");
_Static_assert(__builtin_offsetof(struct hosted_queue, changes) == 80, "ten words before the changes");
_Static_assert(sizeof(struct hosted_offers) == 8 + 8 * 64, "a count and a word for each place");
_Static_assert(sizeof(struct hosted_owner) == 16, "two words for each page");

bool alone_lock(unsigned int *word);
bool alone_lock(unsigned int *word)
{
	if (!hosted_lock_try(word, hosted_lock_me))
		hosted_lock_take(word, hosted_lock_me);
	hosted_lock_let_go(word, hosted_lock_me);
	return hosted_lock_seen(word);
}

#ifndef __wasm__
bool hosted_page_goes(unsigned long at, unsigned long space, unsigned long guest)
{
	return hosted_owner_goes(at, space, guest);
}

bool hosted_page_stays(unsigned long at, unsigned long space, unsigned long guest)
{
	const struct hosted_owner *owner = hosted_owner_of(at);

	return owner && (hosted_owner_stays(owner, space, guest) ||
			 (hosted_owner_new(owner, owner->guest) &&
			  hosted_owner_holds_nothing(at, owner->guest)));
}

unsigned long hosted_entry_of_room(unsigned long beside)
{
	return beside;
}

bool hosted_entry_new(unsigned long guest, unsigned long entry)
{
	return guest != entry;
}

bool hosted_entry_taken(unsigned long guest)
{
	return guest;
}

bool hosted_entry_written(unsigned long guest)
{
	return guest;
}

bool hosted_entry_unwritten(unsigned long guest)
{
	return guest;
}

unsigned long alone_at_once(struct hosted_queue *queue);
unsigned long alone_at_once(struct hosted_queue *queue)
{
	struct hosted_beside beside = { 0x2000, 0x1000, 0 };
	bool lost = 0;

	return hosted_queue_whole(queue, 0x1000, 0x2000, 1) +
	       hosted_queue_written(queue, 1, 0x1000, 1, 0x2000, 3) +
	       hosted_queue_at_once(queue, 1, 0x2000, 1, 0x3000, 3, &beside, &lost);
}

unsigned long alone_queue(struct hosted_queue *queue);
unsigned long alone_queue(struct hosted_queue *queue)
{
	unsigned long done = hosted_queue_new(queue, 1, 0x1000, 2, 0x2000, 3);

	return done + hosted_queue_takes(queue, 0x1000, 1, 1) + hosted_queue_no_writes(queue, 0x1000, 1) +
	       hosted_queue_nothing(queue, 0x1000, 1) + hosted_queue_gone(queue, 0x2000, 2) +
	       hosted_queue_copied(queue, 0x3000, 0x2000) + hosted_queue_behind(queue);
}

bool alone_leaves(unsigned long at);
bool alone_leaves(unsigned long at)
{
	const struct hosted_owner *owner = hosted_owner_of(at);

	return owner && hosted_owner_leaves(owner, 1);
}
#else
bool alone_owner(unsigned long at);
bool alone_owner(unsigned long at)
{
	return hosted_owner_of(at) || hosted_part_ready(at);
}
#endif
