/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_CHANGE_QUEUE_H
#define _ASM_HOSTED_CHANGE_QUEUE_H

/*
 * What a kernel and the host write together while the kernel's code runs in a program's compartment: the
 * queue of what the program's process is to change in its memory, the lock both take for it, and who has
 * a new page. The host's side is dsx/memory/changes.rs, dsx/kernel/lock_wait.rs and
 * dsx/kernel/owners.rs.
 *
 * Every kernel of the core uses this one file, so it includes nothing and asks for nothing but `bool`
 * and what is named here. Linux's own locks are made of the lock below (asm/lock_wait.h).
 *
 * A file that is to have more than the words and the short ways defines, before it includes this:
 *
 *   HOSTED_LOCK_CODE     the two functions of the lock that wait and wake, where a kernel has them once.
 *                        Its value is what the kernel puts before such a function.
 *   HOSTED_QUEUE_CODE    putting a change into the queue, on x86-64 and ARM64
 *   HOSTED_OWNERS_CODE   the entries of who has a page
 *
 * and for them, in the kernel's own words:
 *
 *   HOSTED_HOST          its pointer to the host's table (struct hosted_host, asm/host_table.h)
 *   HOSTED_THIS_CPU      the number of this processor, for the lock and the queue
 *   HOSTED_IRQS_ON       whether this processor takes interrupts, for the lock
 *   HOSTED_PAUSE()       what a loop does that waits awake for a moment, for the lock
 *   PAGE_SHIFT           the size of a page, for the queue and the entries
 */

#define HOSTED_INLINE	static __inline__ __attribute__((__always_inline__, __unused__))
#define HOSTED_STATIC	static __attribute__((__unused__))

#define HOSTED_LOAD(word)		(*(const volatile __typeof__(word) *)&(word))
#define HOSTED_STORE(word, value)	(*(volatile __typeof__(word) *)&(word) = (value))

/*
 * A lock whose waiters sleep on the host.
 *
 * A processor of the kernel is a host thread, and the kernel's code may run in the process of the
 * program that called it. The host may then keep a holder from running for as long as it likes: the
 * user suspends the process, or it has a low priority on a busy computer. So a lock says which
 * processor has it, a waiter has the host run that one, and sleeps until the lock is let go of.
 *
 * Its word, 0 when it is free:
 *
 *   bits 0 to 13   the processor that has it, plus 1
 *   bit 15         somebody has a place among those that wait: who lets go of it wakes
 *   bits 16 to 29  the processor that gets it next, plus 1
 *
 * One that begins to sleep has a place on the host, which it keeps until it has the lock, also while
 * an interrupt has it awake. A lock that is let go of goes to the processor that gets it next, without
 * being free between. Otherwise it is free, the bit that somebody waits stays, and the one of those
 * that sleep which has waited longest is woken. Another one may be faster. But whoever takes a lock
 * that was free while somebody has a place makes the one that has waited longest the next, asleep or
 * not. Only who has the lock does that, or takes the bit away, so nobody else is in its way.
 *
 * So of two that get the lock one after the other, one had waited longest. A processor with a place,
 * and with the bit in the word, that A others are before is passed by 2 * A + 1 times at most: by each
 * of the A and by one that was faster before it, and by one that is faster before its own turn. One
 * that is the next already is among the A. Each other processor is before it once at most, as its next
 * place is behind.
 *
 * Both changes of the word, taking it and letting go of it, may be done twice by the same processor
 * with nothing lost, as the process whose thread did the first may end before it knew. One that was
 * seen free and has this processor's number was taken by it. One that has another number, or none,
 * was let go of. A lock that this processor had already is seen taken, and is never taken twice. The
 * bit that somebody waits is set by an instruction that may be done twice as well.
 *
 * Order: both are full barriers. x86-64's locked instruction is one, and on ARM64 the kernel's own
 * exchange has one on each side.
 */

#define HOSTED_LOCK_OWNER	0x3fffU
#define HOSTED_LOCK_SLEEPS	0x8000U
#define HOSTED_LOCK_NEXT	16

/* What lock_wait() of the host's table is told: the processor takes interrupts, and it has a place. */
#define HOSTED_WAIT_INTERRUPTS	1UL
#define HOSTED_WAIT_PLACE	2UL

/* Which sleepers lock_kick() of the host's table wakes, but for the number of one, plus 1. */
#define HOSTED_KICK_LONGEST	0UL
#define HOSTED_KICK_ALL		(~0UL)

/* How often a waiter looks before it sleeps: about as long as sleeping and being woken takes. */
#ifdef __aarch64__
#define HOSTED_LOCK_LOOKS	1024
#else
#define HOSTED_LOCK_LOOKS	128
#endif

/*
 * The queue of what a program's process is to change in its memory. The host's part of the kernel's
 * process writes it, and the kernel's code in the program's compartment writes the simplest changes
 * itself, without leaving: new pages that the process has for itself, which is what most faults end
 * with, and that pages are not written any more. Both do so under the same lock, and the host has this
 * very structure.
 *
 * A new page's entry says whose it is before the change is queued, so whoever wants its bytes back asks
 * the process for them, by a change of its own. That one waits for the lock of the queue, and is behind
 * this one.
 *
 * The thread may be stopped or ended at any instruction here. Whoever waits for the lock then has the
 * host run it, or go on with what it was at. All that is written here may be written a second time with
 * nothing lost: the entry has what was meant for it, the record is nobody else's before the count says
 * so, and the count is written as a value.
 */
struct hosted_change {
	unsigned long guest;
	unsigned long pages;
	unsigned long at;
	unsigned long flags;
};

struct hosted_queue {
	/* How many changes were queued since the queue was made, and how many of them are applied. */
	unsigned long written;
	unsigned long applied;
	/* The lock's word. Whoever queues has it, on both sides. */
	unsigned int turn;
	/*
	 * Whether a change that is queued here is behind every one before, and somebody reads it: 0 when
	 * not. With HOSTED_QUEUE_OFFERS new pages go to places that the host names (struct hosted_offers).
	 */
	unsigned int open;
	/* How many changes there is room for. */
	unsigned long capacity;
	struct hosted_change changes[];
};

#define HOSTED_QUEUE_OFFERS	2

/*
 * On a host whose processes have their own pages side by side, wherever there is room, the next places for
 * new ones, right behind the queue's changes. They are numbers alone: nothing is kept for them. The kernel
 * takes them from the first on, under the queue's lock, and leaves in each what page went there. The host
 * notes those as it has the lock next, and offers others.
 */
#define HOSTED_OFFERS	64

struct hosted_offers {
	/* How many of them the kernel took. */
	unsigned long taken;
	/* The place, in pages, plus 1, and 0 for none. Once taken, the byte of the kernel's memory. */
	unsigned long places[HOSTED_OFFERS];
};

/* What a change is: pages that the process gets, as asm/host.h has the access. */
#define HOSTED_CHANGE_MAP	(1UL << 8)
/* They are the process's own, at this place of its own memory, in pages. */
#define HOSTED_CHANGE_OWN	(1UL << 10)
#define HOSTED_CHANGE_SLOT	32
/* What is there is not written any more. */
#define HOSTED_CHANGE_READ_ONLY	(1UL << 16)
/* Nothing is there any more. */
#define HOSTED_CHANGE_NOTHING	0UL

/*
 * Where the bytes of one page of the kernel's memory are. `space` is 0 when they are there, or
 * the host's number for the address space whose process has them in its own memory (which is one
 * less than what the kernel calls the space by, where 0 is no space), or
 * HOSTED_PAGE_NEW when they are zeros that nobody has written anywhere, or HOSTED_PAGE_LOST when
 * they were in the memory of a process that is gone, and nobody has them. No process is shown such
 * a page. The kernel writes HOSTED_PAGE_NEW, for a page it has just taken for a process, and 0
 * once it has put bytes into a page that had lost its own; `guest` is the host's to use.
 */
struct hosted_owner {
	unsigned long space;
	unsigned long guest;
};

#define HOSTED_PAGE_NEW		(~0UL)
#define HOSTED_PAGE_LOST	(~1UL)
/* A bit of `guest`: a driver of the host's may hold the kernel's page (device_holds). */
#define HOSTED_PAGE_HELD	1UL
/* Another: the process may have the page, its own, in the kernel's memory. The host marks it. */
#define HOSTED_PAGE_DOUBLE	2UL
/*
 * Two more of them. The kernel's page holds nothing: the host has no memory behind it, and it reads as
 * zeros. And it held nothing when the kernel took it for something: whoever has the page and knows that
 * nobody wrote there since may take it for one that holds nothing. A page with neither may hold
 * something.
 */
#define HOSTED_PAGE_EMPTY	4UL
#define HOSTED_PAGE_UNWRITTEN	8UL
/* What page_owners_there says of a part that is not there, of whose pages each may be held so. */
#define HOSTED_OWNERS_HELD	3

#define HOSTED_READY_SHIFT	16	/* a part of memory_ready */

#endif /* _ASM_HOSTED_CHANGE_QUEUE_H */

#if (defined(__x86_64__) || defined(HOSTED_LOCK_EXCHANGE)) && !defined(_ASM_HOSTED_LOCK)
#define _ASM_HOSTED_LOCK

/*
 * Puts `new` in the word if it has `old`, and gives what it had: HOSTED_LOCK_EXCHANGE(word, old, new).
 * Has the word say that somebody waits: HOSTED_LOCK_SET_SLEEPS(word). What finishes the work of a
 * thread that ended knows either instruction by its mark, and does it once more. On ARM64 the kernel
 * defines both, with its own atomic operations, before it includes this for a lock.
 */
#ifdef __x86_64__
HOSTED_INLINE unsigned int hosted_lock_exchange(unsigned int *word, unsigned int old, unsigned int new)
{
	__asm__ volatile("lock cmpxchgl %2, %1 # kept: twice"
			 : "+a" (old), "+m" (*word)
			 : "r" (new)
			 : "cc", "memory");
	return old;
}

HOSTED_INLINE void hosted_lock_sleeps(unsigned int *word)
{
	__asm__ volatile("lock orl %1, %0 # kept: twice"
			 : "+m" (*word)
			 : "ir" (HOSTED_LOCK_SLEEPS)
			 : "cc", "memory");
}

#define hosted_lock_barrier()	__asm__ volatile("mfence" : : : "memory")
#else
/* Functions, so that `new` is there before the barrier that the exchange begins with. */
HOSTED_INLINE unsigned int hosted_lock_exchange(unsigned int *word, unsigned int old, unsigned int new)
{
	return HOSTED_LOCK_EXCHANGE(word, old, new);
}

HOSTED_INLINE void hosted_lock_sleeps(unsigned int *word)
{
	HOSTED_LOCK_SET_SLEEPS(word);
}

#ifdef __wasm__
/* A browser's kernel runs on WebAssembly's own fence. */
#define hosted_lock_barrier()	__atomic_thread_fence(__ATOMIC_SEQ_CST)
#else
#define hosted_lock_barrier()	__asm__ volatile("dmb ish" : : : "memory")
#endif
#endif

HOSTED_INLINE unsigned int hosted_lock_seen(const unsigned int *word)
{
	return __atomic_load_n(word, __ATOMIC_RELAXED);
}

/*
 * This processor, as the word has it: `me` below.
 */
#define hosted_lock_me	((unsigned int)HOSTED_THIS_CPU + 1)

/*
 * One that is free while others wait is not taken here: they come first, or who waits with them.
 */
HOSTED_INLINE int hosted_lock_try(unsigned int *word, unsigned int me)
{
	unsigned int had;

	if (hosted_lock_seen(word))
		return 0;
	had = hosted_lock_exchange(word, 0, me);
	return !had || (had & HOSTED_LOCK_OWNER) == me;
}

/* The lock is another processor's, or others wait for it. */
void hosted_spin_lock_slow(unsigned int *word);
/* Letting go of the lock found `had` in its word, which is more than that this processor has it. */
void hosted_spin_unlock_slow(unsigned int *word, unsigned int had);

HOSTED_INLINE void hosted_lock_take(unsigned int *word, unsigned int me)
{
	if (__builtin_expect(!hosted_lock_try(word, me), 0))
		hosted_spin_lock_slow(word);
}

HOSTED_INLINE void hosted_lock_let_go(unsigned int *word, unsigned int me)
{
	unsigned int had = hosted_lock_exchange(word, me, 0);

	if (__builtin_expect(had != me, 0))
		hosted_spin_unlock_slow(word, had);
}

#endif /* The lock's short ways. */

#if defined(HOSTED_LOCK_CODE) && !defined(_ASM_HOSTED_LOCK_CODE)
#define _ASM_HOSTED_LOCK_CODE

/*
 * All sleeping is in the kernel's own process: the call to the host leaves the program's process by
 * itself. So one that ends takes no waiter with it, only a holder, whose work the kernel's process
 * then finishes.
 *
 * A waiter waits awake for a moment first, as most locks are held for less than it takes to sleep and
 * be woken. It does not when another one sleeps already: then the lock was held for that long.
 */

HOSTED_STATIC void HOSTED_LOCK_CODE hosted_lock_sleep(const unsigned int *word, unsigned int value,
						      unsigned int holder, unsigned long place)
{
	HOSTED_HOST->lock_wait(word, value, holder,
			       (HOSTED_IRQS_ON ? HOSTED_WAIT_INTERRUPTS : 0) | place);
}

HOSTED_STATIC void HOSTED_LOCK_CODE hosted_lock_wake(const unsigned int *word, unsigned long who)
{
	HOSTED_HOST->lock_kick(word, who);
}

/* Gives back this processor's place, if it has one. The one that has waited longest, plus 1, or 0. */
HOSTED_STATIC unsigned int HOSTED_LOCK_CODE hosted_lock_longest(const unsigned int *word)
{
	return HOSTED_HOST->lock_got(word);
}

/*
 * This processor has the lock, and the word says that somebody waits. Nobody but it makes a processor
 * the next or takes that bit away, so neither exchange finds another word.
 */
HOSTED_STATIC void HOSTED_LOCK_CODE hosted_lock_settle(unsigned int *word, bool given)
{
	unsigned int mine = hosted_lock_me | HOSTED_LOCK_SLEEPS, next = hosted_lock_longest(word);

	if (next) {
		/* After one that was given it, one that is faster may have it once. */
		if (!given)
			hosted_lock_exchange(word, mine, mine | next << HOSTED_LOCK_NEXT);
		return;
	}
	/*
	 * One that got its place since may have set the bit before it was taken away here. One that gets
	 * its place after this looks at the word again before it sleeps.
	 */
	hosted_lock_exchange(word, mine, hosted_lock_me);
	if (hosted_lock_longest(word))
		hosted_lock_sleeps(word);
}

void HOSTED_LOCK_CODE hosted_spin_lock_slow(unsigned int *word)
{
	unsigned int me = hosted_lock_me, looks = 0;
	bool place = 0;

	for (;;) {
		unsigned int seen = hosted_lock_seen(word), sleeps, had;
		unsigned int owner = seen & HOSTED_LOCK_OWNER;

		/* It was given to this processor. Without a place it had the lock before, and waits. */
		if (place && owner == me) {
			hosted_lock_barrier();
			hosted_lock_settle(word, 1);
			return;
		}
		if (!owner) {
			sleeps = place ? HOSTED_LOCK_SLEEPS : seen & HOSTED_LOCK_SLEEPS;
			had = hosted_lock_exchange(word, seen, me | sleeps);
			if (had != seen && (had & HOSTED_LOCK_OWNER) != me)
				continue;
			if (sleeps)
				hosted_lock_settle(word, 0);
			return;
		}
		if (!(seen & HOSTED_LOCK_SLEEPS)) {
			if (!place && looks < HOSTED_LOCK_LOOKS) {
				looks++;
				HOSTED_PAUSE();
			} else {
				hosted_lock_sleeps(word);
			}
			continue;
		}
		hosted_lock_sleep(word, seen, owner, owner == me ? 0 : HOSTED_WAIT_PLACE);
		place = owner != me;
	}
}

void HOSTED_LOCK_CODE hosted_spin_unlock_slow(unsigned int *word, unsigned int had)
{
	unsigned int me = hosted_lock_me;

	while ((had & HOSTED_LOCK_OWNER) == me) {
		unsigned int next = had >> HOSTED_LOCK_NEXT;
		unsigned int seen = hosted_lock_exchange(word, had, next | (had & HOSTED_LOCK_SLEEPS));

		if (seen == had) {
			hosted_lock_wake(word, next ? next : HOSTED_KICK_LONGEST);
			return;
		}
		had = seen;
	}
	/*
	 * It was let go of before, by a thread that ended and may not have woken anybody. Whoever is
	 * woken for nothing looks at the word and sleeps again.
	 */
	hosted_lock_wake(word, HOSTED_KICK_ALL);
}

#endif /* HOSTED_LOCK_CODE */

#if defined(HOSTED_QUEUE_CODE) && !defined(__wasm__) && !defined(_ASM_HOSTED_QUEUE_CODE)
#define _ASM_HOSTED_QUEUE_CODE

/* In its lock: whether the queue takes one more change than the `written` that were queued so far. */
HOSTED_STATIC bool hosted_queue_has_room(const struct hosted_queue *queue, unsigned long written)
{
	unsigned long applied;

	if (!HOSTED_LOAD(queue->open))
		return 0;
	applied = __atomic_load_n(&queue->applied, __ATOMIC_ACQUIRE);
	return written - applied < HOSTED_LOAD(queue->capacity);
}

/* In its lock: puts that one into the queue, behind the `written` that were queued so far. */
HOSTED_STATIC void hosted_queue_put(struct hosted_queue *queue, unsigned long written,
				    unsigned long guest, unsigned long pages, unsigned long at,
				    unsigned long flags)
{
	struct hosted_change *change = &queue->changes[written % HOSTED_LOAD(queue->capacity)];

	HOSTED_STORE(change->guest, guest);
	HOSTED_STORE(change->pages, pages);
	HOSTED_STORE(change->at, at);
	HOSTED_STORE(change->flags, flags);
	/* Whoever sees the count finds the change. */
	__atomic_store_n(&queue->written, written + 1, __ATOMIC_RELEASE);
}

/*
 * The new page at `at` of the kernel's memory is the process's of the host's space `space` from here on,
 * at `guest`: the kernel has this function where it has the entries, made of hosted_owner_goes().
 */
bool hosted_page_goes(unsigned long at, unsigned long space, unsigned long guest);
/* Whether the process has it there already, made of hosted_owner_stays(). In the lock. */
bool hosted_page_stays(unsigned long at, unsigned long space, unsigned long guest);

/*
 * As hosted_queue_new(), where the host offers the places. Each change has as many pages as lie side by side
 * there. In the lock.
 */
HOSTED_STATIC unsigned long hosted_queue_offered(struct hosted_queue *queue, unsigned long space,
						 unsigned long guest, unsigned long pages,
						 unsigned long at, unsigned long flags)
{
	struct hosted_offers *offers =
		(struct hosted_offers *)&queue->changes[HOSTED_LOAD(queue->capacity)];
	unsigned long done = 0;

	while (done < pages) {
		unsigned long written = HOSTED_LOAD(queue->written);
		unsigned long first = HOSTED_LOAD(offers->taken), taken = first, place;
		unsigned long begins = done << PAGE_SHIFT;

		if (first >= HOSTED_OFFERS || !hosted_queue_has_room(queue, written))
			break;
		place = HOSTED_LOAD(offers->places[first]);
		if (!place)
			break;
		while (done < pages && taken < HOSTED_OFFERS &&
		       HOSTED_LOAD(offers->places[taken]) == place + (taken - first) &&
		       hosted_page_goes(at + (done << PAGE_SHIFT), space, guest + (done << PAGE_SHIFT))) {
			HOSTED_STORE(offers->places[taken], at + (done << PAGE_SHIFT));
			taken++;
			done++;
		}
		if (taken == first)
			break;
		HOSTED_STORE(offers->taken, taken);
		hosted_queue_put(queue, written, guest + begins, taken - first, at + begins,
				 flags | (place - 1) << HOSTED_CHANGE_SLOT);
	}
	return done;
}

/*
 * Has the process get the first of the `pages` pages from `at` at `guest`, as `access` says, and returns
 * how many. They are new ones, or its own there already, for which only what may be done with them
 * changes. The kernel does this and the next with interrupts off, and with a word of its own
 * that says it may have the lock (door.turn).
 */
HOSTED_INLINE unsigned long hosted_queue_new(struct hosted_queue *queue, unsigned long space,
					     unsigned long guest, unsigned long pages,
					     unsigned long at, unsigned int access)
{
	unsigned long written, done = 0;

	hosted_lock_take(&queue->turn, hosted_lock_me);
	written = HOSTED_LOAD(queue->written);
	if (HOSTED_LOAD(queue->open) == HOSTED_QUEUE_OFFERS) {
		done = hosted_queue_offered(queue, space, guest, pages, at,
					    access | HOSTED_CHANGE_MAP | HOSTED_CHANGE_OWN);
	} else if (hosted_queue_has_room(queue, written)) {
		while (done < pages) {
			unsigned long one = at + (done << PAGE_SHIFT), there = guest + (done << PAGE_SHIFT);

			if (!hosted_page_goes(one, space, there) && !hosted_page_stays(one, space, there))
				break;
			done++;
		}
		if (done)
			hosted_queue_put(queue, written, guest, done, at,
					 access | HOSTED_CHANGE_MAP | HOSTED_CHANGE_OWN |
						 (at >> PAGE_SHIFT) << HOSTED_CHANGE_SLOT);
	}
	hosted_lock_let_go(&queue->turn, hosted_lock_me);
	return done;
}

/*
 * Has the process do what `flags` says to the `pages` pages from `guest`. False when there is no room for
 * that.
 */
HOSTED_INLINE bool hosted_queue_range(struct hosted_queue *queue, unsigned long guest,
				      unsigned long pages, unsigned long flags)
{
	unsigned long written;
	bool done;

	hosted_lock_take(&queue->turn, hosted_lock_me);
	written = HOSTED_LOAD(queue->written);
	done = hosted_queue_has_room(queue, written);
	if (done)
		hosted_queue_put(queue, written, guest, pages, 0, flags);
	hosted_lock_let_go(&queue->turn, hosted_lock_me);
	return done;
}

/* Has the process write nothing in the `pages` pages from `guest` any more, as hosted_queue_range(). */
HOSTED_INLINE bool hosted_queue_no_writes(struct hosted_queue *queue, unsigned long guest,
					  unsigned long pages)
{
	return hosted_queue_range(queue, guest, pages, HOSTED_CHANGE_READ_ONLY);
}

/* Has the process have nothing in the `pages` pages from `guest` any more, as hosted_queue_range(). */
HOSTED_INLINE bool hosted_queue_nothing(struct hosted_queue *queue, unsigned long guest,
					unsigned long pages)
{
	return hosted_queue_range(queue, guest, pages, HOSTED_CHANGE_NOTHING);
}

/* Whether the process has changes to apply that were queued so far. */
HOSTED_INLINE bool hosted_queue_behind(const struct hosted_queue *queue)
{
	return HOSTED_LOAD(queue->open) && HOSTED_LOAD(queue->applied) != HOSTED_LOAD(queue->written);
}

#endif /* HOSTED_QUEUE_CODE */

#if defined(HOSTED_OWNERS_CODE) && !defined(_ASM_HOSTED_OWNERS_CODE)
#define _ASM_HOSTED_OWNERS_CODE

/* What the host says of the part of its entries that speaks of the page at `at`. */
HOSTED_INLINE unsigned char hosted_owners_say(unsigned long at)
{
	const unsigned char *said = &HOSTED_HOST->page_owners_there[at >> HOSTED_HOST->page_owners_shift];
#ifdef __x86_64__
	unsigned char there = HOSTED_LOAD(*said);

	/* The entries are read after this. */
	__asm__ volatile("" : : : "memory");
	return there;
#else
	return __atomic_load_n(said, __ATOMIC_ACQUIRE);
#endif
}

/*
 * Whether the part of the host's entries that speaks of the page at `at` is there. An entry of
 * another part is not to be touched, not even read: Windows would give memory for it, and the
 * entries of all pages are 126 MiB for 32 GiB.
 */
HOSTED_STATIC bool hosted_owners_part(unsigned long at)
{
	return hosted_owners_say(at) == 1;
}

/*
 * The entry of the page at `at` of the kernel's memory, 0 where the host has none: the page is in
 * the kernel's memory.
 *
 * The part it is in may go as soon as the page is free, and on Windows a read of it then ends the
 * kernel's process. So whoever calls this keeps the page from being freed until it is done with the
 * entry, or keeps the part (page_owners_leave) in a way of the kernel's own.
 */
HOSTED_STATIC struct hosted_owner *hosted_owner_of(unsigned long at)
{
	if (!HOSTED_HOST->page_owners || at >= HOSTED_HOST->memory_size || !hosted_owners_part(at))
		return 0;
	return &HOSTED_HOST->page_owners[at >> PAGE_SHIFT];
}

/* Whether the host has memory behind the part of the kernel's that the page at `at` is in. */
HOSTED_STATIC bool hosted_part_ready(unsigned long at)
{
	const unsigned long *ready = HOSTED_HOST->memory_ready;
	unsigned long part = at >> HOSTED_READY_SHIFT;

	return !ready || (HOSTED_LOAD(ready[part / 64]) >> part % 64 & 1);
}

#ifndef __wasm__
/* Whether the page whose entry is `owner`, with `said` in its second word, is new: nobody wrote to it yet. */
HOSTED_STATIC bool hosted_owner_new(const struct hosted_owner *owner, unsigned long said)
{
	return HOSTED_LOAD(owner->space) == HOSTED_PAGE_NEW && !(said & HOSTED_PAGE_DOUBLE);
}

/*
 * Whether the kernel's memory holds nothing at the new page `at` with `said` in its entry.
 *
 * Memory may come to be behind the part right after this looked, for a page beside this one. Nobody
 * touches this one there, so it takes none then either.
 */
HOSTED_STATIC bool hosted_owner_holds_nothing(unsigned long at, unsigned long said)
{
	return (said & HOSTED_PAGE_EMPTY) || !hosted_part_ready(at);
}

/*
 * Whether the page whose entry is `owner` is one that the process of `space` has at `guest`, and nobody
 * takes it from there. For who has the lock of the process's queue.
 *
 * Who has the bytes come back to the kernel's memory first takes away what the entry says of that holding
 * nothing, and then queues the change, for which it needs the lock. So with the mark there, that change
 * will be behind the one that is queued now.
 */
HOSTED_STATIC bool hosted_owner_stays(const struct hosted_owner *owner, unsigned long space,
				      unsigned long guest)
{
	unsigned long said = HOSTED_LOAD(owner->guest);

	return HOSTED_LOAD(owner->space) == space && said >> PAGE_SHIFT == guest >> PAGE_SHIFT &&
	       (said & (HOSTED_PAGE_EMPTY | HOSTED_PAGE_DOUBLE)) == HOSTED_PAGE_EMPTY;
}

/*
 * The new page at `at` is the process's of the host's space `space` from here on, at `guest`. False
 * when it is no such page.
 *
 * The process gets a page of zeros of its own memory for it, and is never shown the kernel's. That one
 * may hold what it held before (hosted_owner_holds_nothing()): the kernel then has the host take it back
 * (page_behind), or it would be held beside the process's page.
 *
 * The kernel's process may change the entry at the same moment. It writes both words of a new page's
 * entry at once too, so one of the two is first and the other finds that the page is not new.
 */
HOSTED_INLINE bool hosted_owner_goes(unsigned long at, unsigned long space, unsigned long guest)
{
	struct hosted_owner *owner = hosted_owner_of(at);
	unsigned long said, says, had_space, had_guest;

	if (!owner)
		return 0;
	said = HOSTED_LOAD(owner->guest);
	if (!hosted_owner_new(owner, said))
		return 0;
	says = guest | (said & ((1UL << PAGE_SHIFT) - 1));
	had_space = HOSTED_PAGE_NEW;
	had_guest = said;
#ifdef __x86_64__
	__asm__ volatile("lock cmpxchg16b %0 # kept: twice"
			 : "+m" (*owner), "+a" (had_space), "+d" (had_guest)
			 : "b" (space), "c" (says)
			 : "cc", "memory");
#else
	{
		unsigned long new_page = had_space;
		unsigned int again;

		/* What was read is one entry only if the store that follows is done. Otherwise it is not new. */
		__asm__ volatile("1:	ldaxp	%0, %1, %3\n"
				 "	cmp	%0, %4\n"
				 "	ccmp	%1, %5, #0, eq\n"
				 "	b.ne	2f\n"
				 "	stlxp	%w2, %6, %7, %3\n"
				 "	cbnz	%w2, 1b\n"
				 "2:	dmb	ish"
				 : "=&r" (had_space), "=&r" (had_guest), "=&r" (again), "+Q" (*owner)
				 : "r" (new_page), "r" (said), "r" (space), "r" (says)
				 : "cc", "memory");
	}
#endif
	/* Done twice, the second finds what the first wrote. */
	return (had_space == HOSTED_PAGE_NEW && had_guest == said) ||
	       (had_space == space && had_guest == says);
}
#endif

#endif /* HOSTED_OWNERS_CODE */
