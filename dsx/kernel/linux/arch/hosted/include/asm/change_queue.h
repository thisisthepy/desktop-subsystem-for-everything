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
 * Its word, 0 when it is free and nobody sleeps for it:
 *
 *   bits 0 to 13   the processor that has it, plus 1
 *   bit 14         somebody waits awake, and takes it as soon as it is free: who lets go of it wakes nobody
 *   bit 15         somebody has a place among those that wait
 *   bits 16 to 29  the processor that gets it next, plus 1, or with bit 31 how often it was taken since the one
 *                  that has waited longest is that
 *
 * To wake a thread takes a hundred times as long as most locks are held for. So a lock that is let go of is free
 * for whoever comes first, and one that waits awake is as a rule the first. Were it given to one that sleeps,
 * everybody would wait for that one to wake, come to sleep meanwhile, and be woken in turn each: with many
 * threads on one lock nobody would ever wait awake again.
 *
 * One that begins to sleep has a place on the host, which it keeps until it has the lock, also while an interrupt
 * has it awake. The one that has waited longest is woken where nobody waits awake, and once as the lock was taken
 * HOSTED_LOCK_WAKES times since. After HOSTED_LOCK_PASSES times it is made the next, asleep or not, and gets the
 * lock without its being free between. Only who has the lock does that. So a processor with a place that A others
 * are before is passed by (A + 1) * HOSTED_LOCK_PASSES times at most.
 *
 * Bit 15 is taken away by the last one that has a place, as it has the lock. One that set it and has the lock
 * before it got a place looks as well whether anybody has one. So it is gone once nobody waits.
 *
 * Bit 14 is set only beside bit 15, by one that waits awake. Whoever takes the lock takes it away, and who set it
 * does before it sleeps. It may be gone too early, and somebody is woken for nothing then. While it is there
 * somebody is awake who takes it away. Should the host keep that one from running just as the lock is free,
 * whoever comes takes the lock, and one that sleeps looks again at the next interrupt.
 *
 * Both changes of the word, taking it and letting go of it, may be done twice by the same processor
 * with nothing lost, as the process whose thread did the first may end before it knew. One that was
 * seen free and has this processor's number was taken by it. One that has another number, or none,
 * was let go of. A lock that this processor had already is seen taken, and is never taken twice. The
 * bits that somebody waits are changed by instructions that may be done twice as well.
 *
 * Order: both are full barriers. x86-64's locked instruction is one, and on ARM64 the kernel's own
 * exchange has one on each side.
 */

#define HOSTED_LOCK_OWNER	0x3fffU
#define HOSTED_LOCK_AWAKE	0x4000U
#define HOSTED_LOCK_SLEEPS	0x8000U
#define HOSTED_LOCK_NEXT	16
#define HOSTED_LOCK_COUNTS	0x80000000U
#define HOSTED_LOCK_NUMBER	0x3fffU

#define HOSTED_LOCK_WAKES	16U
#define HOSTED_LOCK_PASSES	64U

/* What lock_got() of the host's table says beside a number: who asked had waited longest. */
#define HOSTED_LOCK_FIRST	(1UL << 31)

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
/* One that waits for a lock looks so often while the same processor has it, and so often in all. */
#define HOSTED_LOCK_SAME	(2 * HOSTED_LOCK_LOOKS)
#define HOSTED_LOCK_MOST	(8 * HOSTED_LOCK_LOOKS)

/* The most pages whose entries the kernel's code changes at once, with the lock of the queue held. */
#define HOSTED_QUEUE_ENTRIES	512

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
	/*
	 * How many were queued up to the last one that the process has to apply before its code goes on. Those
	 * behind it say what the kernel's code did in the process's page tables by itself (HOSTED_CHANGE_NOTED):
	 * the process only notes them, in their turn, when it comes to it.
	 */
	unsigned long needed;
	/*
	 * How many were queued up to the last one with which the kernel's code gave pages of the process's own
	 * back (HOSTED_CHANGE_DROP) or has one copied (HOSTED_CHANGE_COPY). Until that is applied the host reads and
	 * writes none in the process.
	 */
	unsigned long dropped;
	/*
	 * How often a thread of the process began to run in the compartment, and how often one was done with that:
	 * the host counts both. And how often the kernel's code took something from the process's tables there by
	 * itself, for a thread that was not in there then: its processor forgets the tables before it runs again. The
	 * host counts nobody where the kernel's code has no way to the tables. The last word is the kernel's: how many
	 * pages the process is to give back that no thread leaves the compartment for (hosted_queue_gone()).
	 */
	unsigned long entered, left, took, owed;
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
/* The process's own pages at that place are free: their memory is the host's again. They are nowhere by then. */
#define HOSTED_CHANGE_DROP	(1UL << 12)
/* The process's own page at `at`, which is new, holds what its own page at `guest` of the kernel's memory does then. */
#define HOSTED_CHANGE_COPY	(1UL << 17)
/* What is there is not written any more. */
#define HOSTED_CHANGE_READ_ONLY	(1UL << 16)
/*
 * With HOSTED_CHANGE_MAP and HOSTED_CHANGE_OWN: the pages are in the process's tables already, which the
 * kernel's code wrote (hosted_queue_at_once(), hosted_queue_written()). With HOSTED_CHANGE_READ_ONLY: the tables
 * say that too, and by itself that nothing is there (hosted_queue_takes()).
 */
#define HOSTED_CHANGE_NOTED	(1UL << 19)
/*
 * The process has room for the whole piece of the kernel's memory that its own page at `at` is in, and
 * says so in the entry of that page, which is at `guest`. Room takes no memory.
 */
#define HOSTED_CHANGE_WHOLE	(1UL << 20)
/* With it: the process is to have memory for the pages of the piece behind that one, which it touches next. */
#define HOSTED_CHANGE_FILLED	(1UL << 21)
/* How large such a piece is, the least that a host gives room for at once. */
#define HOSTED_WHOLE_SHIFT	16
/* Nothing is there any more. */
#define HOSTED_CHANGE_NOTHING	0UL

/*
 * In the compartment, and the part of this that each processor has its own way for: the entry that the program's
 * tables have at `beside`, where the process said that it has room for the whole piece of the page there, and that
 * page is read and written. An entry for any other page of the piece is as many bytes further on. 0 for none.
 */
unsigned long hosted_entry_of_room(unsigned long beside);
/*
 * The same way: has the program's tables have `entry` for `guest`, where they have nothing. False, with nothing
 * done, where they have something, where a table is missing, and outside of the compartment.
 */
bool hosted_entry_new(unsigned long guest, unsigned long entry);
/*
 * As above: has the program write to the page that its tables have at `guest`, which it could only read, or could
 * write already. False, with nothing done, where they have none or one whose bytes may be run, and outside of the
 * compartment.
 */
bool hosted_entry_written(unsigned long guest);
/*
 * As above: has the program write to nothing at `guest`, whatever its tables have there. False, with nothing done,
 * outside of the compartment. A processor may remember the entry as it was.
 */
bool hosted_entry_unwritten(unsigned long guest);
/* As that: has the program's tables have nothing for `guest`. */
bool hosted_entry_taken(unsigned long guest);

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

/* One that is free while others wait is not taken here. */
HOSTED_INLINE int hosted_lock_try_first(unsigned int *word, unsigned int me)
{
	unsigned int had;

	if (hosted_lock_seen(word))
		return 0;
	had = hosted_lock_exchange(word, 0, me);
	return !had || (had & HOSTED_LOCK_OWNER) == me;
}

/* The lock is another processor's, or others wait for it. */
void hosted_spin_lock_slow(unsigned int *word);
/* Others wait for the lock, or did: whether this processor has it now. */
int hosted_spin_try_slow(unsigned int *word);
/* Letting go of the lock found `had` in its word, which is more than that this processor has it. */
void hosted_spin_unlock_slow(unsigned int *word, unsigned int had);

/*
 * It takes any lock that nobody has. Some of the kernel's code only ever tries, again and again, and one that others
 * sleep for may be free for as long as it takes the host to wake them.
 */
HOSTED_INLINE int hosted_lock_try(unsigned int *word, unsigned int me)
{
	unsigned int seen = hosted_lock_seen(word);

	if (seen & HOSTED_LOCK_OWNER)
		return 0;
	return __builtin_expect(!seen, 1) ? hosted_lock_try_first(word, me) : hosted_spin_try_slow(word);
}

HOSTED_INLINE void hosted_lock_take(unsigned int *word, unsigned int me)
{
	if (__builtin_expect(!hosted_lock_try_first(word, me), 0))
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
 * be woken, and again as it was woken. It does so for longer while the lock goes from one to the next.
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

/* Who gets the lock next, plus 1, and 0 where the word names nobody. */
HOSTED_INLINE unsigned int hosted_lock_next(unsigned int word)
{
	return word & HOSTED_LOCK_COUNTS ? 0 : word >> HOSTED_LOCK_NEXT;
}

/* How often it was taken since the one that has waited longest is that. */
HOSTED_INLINE unsigned int hosted_lock_passed(unsigned int word)
{
	return word & HOSTED_LOCK_COUNTS ? word >> HOSTED_LOCK_NEXT & HOSTED_LOCK_NUMBER : 0;
}

/*
 * This processor has the lock, and the word says that somebody waits. It gives back its place, if it has one, and
 * names the next one where that was passed by often enough. Beside it only those that wait change the word: they
 * say that they do.
 */
HOSTED_STATIC void HOSTED_LOCK_CODE hosted_lock_settle(unsigned int *word, bool given)
{
	unsigned int me = hosted_lock_me, seen, new;
	unsigned long said = HOSTED_HOST->lock_got(word);
	unsigned int next = said & HOSTED_LOCK_NUMBER;

	do {
		seen = hosted_lock_seen(word);
		if (!next)
			new = me;
		/* It may have said itself that it waits awake. */
		else if (given)
			new = me | HOSTED_LOCK_SLEEPS;
		else if (said & HOSTED_LOCK_FIRST)
			new = me | (seen & (HOSTED_LOCK_AWAKE | HOSTED_LOCK_SLEEPS));
		else if (hosted_lock_passed(seen) >= HOSTED_LOCK_PASSES)
			new = me | (seen & (HOSTED_LOCK_AWAKE | HOSTED_LOCK_SLEEPS)) |
			      next << HOSTED_LOCK_NEXT;
		else
			return;
	} while (hosted_lock_exchange(word, seen, new) != seen);
	/*
	 * One that got its place since may have set the bit before it was taken away here. One that gets
	 * its place after this looks at the word again before it sleeps.
	 */
	if (!next && HOSTED_HOST->lock_got(word))
		hosted_lock_sleeps(word);
}

/*
 * Takes the lock, which was free as its word was `seen`, with `place` where this processor has one. `asked` says that
 * it set the bit that somebody waits. False where another one was faster.
 */
HOSTED_STATIC bool HOSTED_LOCK_CODE hosted_lock_takes_free(unsigned int *word, unsigned int seen, bool place,
							   bool asked)
{
	unsigned int sleeps = place ? HOSTED_LOCK_SLEEPS : seen & HOSTED_LOCK_SLEEPS;
	unsigned int passed = hosted_lock_passed(seen) + 1, me = hosted_lock_me, new = me | sleeps, had;

	if (passed > HOSTED_LOCK_PASSES)
		passed = HOSTED_LOCK_PASSES;
	if (sleeps)
		new |= HOSTED_LOCK_COUNTS | passed << HOSTED_LOCK_NEXT;
	had = hosted_lock_exchange(word, seen, new);
	if (had != seen && (had & HOSTED_LOCK_OWNER) != me)
		return 0;
	if (sleeps && (place || asked || passed == HOSTED_LOCK_PASSES))
		hosted_lock_settle(word, 0);
	return 1;
}

int HOSTED_LOCK_CODE hosted_spin_try_slow(unsigned int *word)
{
	unsigned int seen;

	/* Those that wait may change what else the word says at any time. */
	while (!((seen = hosted_lock_seen(word)) & HOSTED_LOCK_OWNER))
		if (hosted_lock_takes_free(word, seen, 0, 0))
			return 1;
	return 0;
}

void HOSTED_LOCK_CODE hosted_spin_lock_slow(unsigned int *word)
{
	unsigned int me = hosted_lock_me, same = 0, looks = 0, last = 0;
	bool place = 0, mine = 0, asked = 0;

	for (;;) {
		unsigned int seen = hosted_lock_seen(word);
		unsigned int owner = seen & HOSTED_LOCK_OWNER;

		/* It was given to this processor. Without a place it had the lock before, and waits. */
		if (place && owner == me) {
			hosted_lock_barrier();
			hosted_lock_settle(word, 1);
			return;
		}
		if (!owner) {
			if (hosted_lock_takes_free(word, seen, place, asked))
				return;
			continue;
		}
		if (owner != last) {
			last = owner;
			same = 0;
		}
		if (same < HOSTED_LOCK_SAME && looks < HOSTED_LOCK_MOST) {
			if ((seen & (HOSTED_LOCK_AWAKE | HOSTED_LOCK_SLEEPS)) == HOSTED_LOCK_SLEEPS) {
				/* Before it is there: the thread may end between the two. */
				mine = 1;
				hosted_lock_exchange(word, seen, seen | HOSTED_LOCK_AWAKE);
			}
			same++;
			looks++;
			HOSTED_PAUSE();
			continue;
		}
		if (mine && (seen & HOSTED_LOCK_AWAKE)) {
			if (hosted_lock_exchange(word, seen, seen & ~HOSTED_LOCK_AWAKE) == seen)
				mine = 0;
			continue;
		}
		if (!(seen & HOSTED_LOCK_SLEEPS)) {
			asked = 1;
			hosted_lock_sleeps(word);
			continue;
		}
		hosted_lock_sleep(word, seen, owner, owner == me ? 0 : HOSTED_WAIT_PLACE);
		place = owner != me;
		same = 0;
		looks = 0;
	}
}

void HOSTED_LOCK_CODE hosted_spin_unlock_slow(unsigned int *word, unsigned int had)
{
	unsigned int me = hosted_lock_me;

	while ((had & HOSTED_LOCK_OWNER) == me) {
		unsigned int next = hosted_lock_next(had);
		unsigned int new = next ? next | (had & (HOSTED_LOCK_AWAKE | HOSTED_LOCK_SLEEPS)) :
					  had & ~HOSTED_LOCK_OWNER;
		unsigned int seen = hosted_lock_exchange(word, had, new);

		if (seen == had) {
			if (next)
				hosted_lock_wake(word, next);
			else if (!(had & HOSTED_LOCK_AWAKE) || hosted_lock_passed(had) == HOSTED_LOCK_WAKES)
				hosted_lock_wake(word, HOSTED_KICK_LONGEST);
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
	if (flags & (HOSTED_CHANGE_DROP | HOSTED_CHANGE_COPY))
		__atomic_store_n(&queue->dropped, written + 1, __ATOMIC_RELEASE);
	/* Behind the count: what has to be applied is there to be taken. */
	if (!(flags & HOSTED_CHANGE_NOTED))
		__atomic_store_n(&queue->needed, written + 1, __ATOMIC_RELEASE);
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

/* A page of the process's own that went to it by the queue, with the piece it is in (HOSTED_CHANGE_WHOLE). */
struct hosted_beside {
	/* Where it is in the kernel's memory, and in the process's. */
	unsigned long at, guest;
	/*
	 * What hosted_entry_of_room() said of it once, or 0. The process keeps the room for as long as the kernel gives
	 * pages of the piece, whatever becomes of that one page.
	 */
	unsigned long entry;
};

/*
 * As hosted_queue_new(), for new pages of the piece that `beside` is in, none of which the process ever had:
 * the kernel's code puts them into the program's tables itself, and the process notes that later. Nobody leaves
 * the compartment for it, and the pages take memory as the program touches them. `lost` says whether the tables
 * had no room there, so that it has to be asked for again; that page goes by the queue.
 *
 * It does so only while the process has nothing left to apply. What it applies may take away what is at `guest`
 * now, or the table that has its entry, and has every thread forget the way there. All that is queued needs the
 * lock, so none of it is queued before this is done, and the notes are in their turn before it.
 */
HOSTED_STATIC unsigned long hosted_queue_at_once(struct hosted_queue *queue, unsigned long space,
						 unsigned long guest, unsigned long pages, unsigned long at,
						 unsigned int access, struct hosted_beside *beside,
						 bool *lost)
{
	unsigned long done = 0;

	hosted_lock_take(&queue->turn, hosted_lock_me);
	while (done < pages && !*lost && HOSTED_LOAD(queue->open) &&
	       HOSTED_LOAD(queue->open) != HOSTED_QUEUE_OFFERS) {
		unsigned long written = HOSTED_LOAD(queue->written);
		unsigned long applied = __atomic_load_n(&queue->applied, __ATOMIC_ACQUIRE);
		unsigned long one = at + (done << PAGE_SHIFT), there = guest + (done << PAGE_SHIFT);
		unsigned long flags = access | HOSTED_CHANGE_MAP | HOSTED_CHANGE_OWN |
				      (one >> PAGE_SHIFT) << HOSTED_CHANGE_SLOT;

		/* Half of the queue is for what cannot wait. */
		if ((long)(applied - HOSTED_LOAD(queue->needed)) < 0 ||
		    written - applied >= HOSTED_LOAD(queue->capacity) / 2 ||
		    !hosted_page_goes(one, space, there))
			break;
		if (!beside->entry)
			beside->entry = hosted_entry_of_room(beside->guest);
		if (beside->entry && hosted_entry_new(there, beside->entry + (one - beside->at)))
			flags |= HOSTED_CHANGE_NOTED;
		else
			*lost = 1;
		hosted_queue_put(queue, written, there, 1, one, flags);
		done++;
	}
	hosted_lock_let_go(&queue->turn, hosted_lock_me);
	return done;
}

/*
 * As hosted_queue_new(), for pages that the process has at `guest` already and is to write to as well as read: the
 * kernel's code changes their entries itself, and the process notes that later. Nobody is to forget anything for
 * it: a processor that remembers the entry as it was comes with a fault, and has forgotten it by that.
 *
 * As in hosted_queue_at_once() the process has nothing left to apply then: so what is at `guest` is what it was
 * told of last, which is this page. It is noted also where the entry says so already. The thread may have ended
 * between the two before, and the process has to know of each page that can be written.
 */
HOSTED_STATIC unsigned long hosted_queue_written(struct hosted_queue *queue, unsigned long space,
						 unsigned long guest, unsigned long pages, unsigned long at,
						 unsigned int access)
{
	unsigned long written, applied, done = 0;

	hosted_lock_take(&queue->turn, hosted_lock_me);
	written = HOSTED_LOAD(queue->written);
	applied = __atomic_load_n(&queue->applied, __ATOMIC_ACQUIRE);
	if (HOSTED_LOAD(queue->open) && HOSTED_LOAD(queue->open) != HOSTED_QUEUE_OFFERS &&
	    (long)(applied - HOSTED_LOAD(queue->needed)) >= 0 &&
	    written - applied < HOSTED_LOAD(queue->capacity) / 2) {
		while (done < pages && hosted_page_stays(at + (done << PAGE_SHIFT), space,
							 guest + (done << PAGE_SHIFT)) &&
		       hosted_entry_written(guest + (done << PAGE_SHIFT)))
			done++;
		if (done)
			hosted_queue_put(queue, written, guest, done, at,
					 access | HOSTED_CHANGE_MAP | HOSTED_CHANGE_OWN |
						 HOSTED_CHANGE_NOTED |
						 (at >> PAGE_SHIFT) << HOSTED_CHANGE_SLOT);
	}
	hosted_lock_let_go(&queue->turn, hosted_lock_me);
	return done;
}

/*
 * Has the process have room for the piece of the page at `at`, which was queued to be at `guest`, and with `fill`
 * memory for the pages behind it.
 */
HOSTED_STATIC bool hosted_queue_whole(struct hosted_queue *queue, unsigned long guest, unsigned long at,
				      bool fill)
{
	unsigned long written;
	bool done;

	hosted_lock_take(&queue->turn, hosted_lock_me);
	written = HOSTED_LOAD(queue->written);
	done = HOSTED_LOAD(queue->open) != HOSTED_QUEUE_OFFERS && hosted_queue_has_room(queue, written);
	if (done)
		hosted_queue_put(queue, written, guest, 1, at,
				 HOSTED_CHANGE_WHOLE | (fill ? HOSTED_CHANGE_FILLED : 0) |
					 (at >> PAGE_SHIFT) << HOSTED_CHANGE_SLOT);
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

/*
 * Whether no thread is in the compartment but this one. One that begins to run after this looked finds what was
 * counted in `took` before, and its processor forgets the tables first.
 */
HOSTED_STATIC bool hosted_queue_alone(const struct hosted_queue *queue)
{
	unsigned long left = __atomic_load_n(&queue->left, __ATOMIC_ACQUIRE);

	return __atomic_load_n(&queue->entered, __ATOMIC_ACQUIRE) - left == 1;
}

/*
 * As hosted_queue_no_writes() and, with `all`, as hosted_queue_nothing(), where this thread is the only one in the
 * compartment: the kernel's code changes the entries itself, and the process notes that later. The caller has this
 * processor forget them before anybody uses the program's memory.
 *
 * False when the process has to do it, as when somebody came meanwhile, also one that left again: the host's thread
 * takes some entries out for a while and counts as one that came. What is out looks as if it was gone, and comes
 * back. So nothing is noted then. The process takes the whole range, whatever its tables say of it, and finds in
 * `took` that its processors have to forget.
 */
HOSTED_STATIC bool hosted_queue_takes(struct hosted_queue *queue, unsigned long guest,
				      unsigned long pages, bool all)
{
	unsigned long written, applied, entered, at = 0;
	bool done = 0;

	if (pages > HOSTED_QUEUE_ENTRIES)
		return 0;
	hosted_lock_take(&queue->turn, hosted_lock_me);
	written = HOSTED_LOAD(queue->written);
	applied = __atomic_load_n(&queue->applied, __ATOMIC_ACQUIRE);
	entered = __atomic_load_n(&queue->entered, __ATOMIC_ACQUIRE);
	/* As in hosted_queue_at_once(). */
	if (HOSTED_LOAD(queue->open) && HOSTED_LOAD(queue->open) != HOSTED_QUEUE_OFFERS &&
	    (long)(applied - HOSTED_LOAD(queue->needed)) >= 0 &&
	    written - applied < HOSTED_LOAD(queue->capacity) / 2 && hosted_queue_alone(queue)) {
		while (at < pages && (all ? hosted_entry_taken(guest + (at << PAGE_SHIFT)) :
					    hosted_entry_unwritten(guest + (at << PAGE_SHIFT))))
			at++;
		/* Written as a value, by whoever has the lock alone. */
		HOSTED_STORE(queue->took, HOSTED_LOAD(queue->took) + 1);
		hosted_lock_barrier();
		done = at == pages && hosted_queue_alone(queue) &&
		       __atomic_load_n(&queue->entered, __ATOMIC_ACQUIRE) == entered;
		if (done)
			hosted_queue_put(queue, written, guest, pages, 0,
					 (all ? HOSTED_CHANGE_NOTHING : HOSTED_CHANGE_READ_ONLY) |
						 HOSTED_CHANGE_NOTED);
	}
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

/*
 * The most pages, 64 KiB, that a process has for the host and that its thread goes on with in its program. They go
 * back with the next thing that a thread leaves the compartment for, as each does that is to wait. No page of them
 * comes to the program meanwhile but behind that: only one of a piece that it had none of gets there without
 * (hosted_queue_at_once()).
 */
#define HOSTED_QUEUE_OWED	16

/*
 * Has the process give the host back its own `pages` pages from `at`, which nothing leads to once what was
 * queued before is applied. For pages whose place goes by their number alone. The caller has them to itself
 * until their entries say that they are the kernel's again. False when there is no room for that.
 */
HOSTED_STATIC bool hosted_queue_gone(struct hosted_queue *queue, unsigned long at, unsigned long pages)
{
	unsigned long written;
	bool done;

	hosted_lock_take(&queue->turn, hosted_lock_me);
	written = HOSTED_LOAD(queue->written);
	done = HOSTED_LOAD(queue->open) != HOSTED_QUEUE_OFFERS && hosted_queue_has_room(queue, written);
	if (done) {
		unsigned long applied = __atomic_load_n(&queue->applied, __ATOMIC_ACQUIRE), owed = pages, noted = 0;

		if ((long)(HOSTED_LOAD(queue->dropped) - applied) > 0)
			owed += HOSTED_LOAD(queue->owed);
		/* Where the thread has to leave for something else, it goes with that. */
		if (owed <= HOSTED_QUEUE_OWED && (long)(HOSTED_LOAD(queue->needed) - applied) <= 0 &&
		    written - applied < HOSTED_LOAD(queue->capacity) / 2)
			noted = HOSTED_CHANGE_NOTED;
		HOSTED_STORE(queue->owed, owed);
		hosted_queue_put(queue, written, 0, pages, at,
				 HOSTED_CHANGE_DROP | noted | (at >> PAGE_SHIFT) << HOSTED_CHANGE_SLOT);
	}
	hosted_lock_let_go(&queue->turn, hosted_lock_me);
	return done;
}

/*
 * Has the process fill its own page at `at`, which is new and nowhere yet, with its own page at `from`: both as
 * bytes of the kernel's memory. False when there is no room for that.
 */
HOSTED_STATIC bool hosted_queue_copied(struct hosted_queue *queue, unsigned long at, unsigned long from)
{
	unsigned long written;
	bool done;

	hosted_lock_take(&queue->turn, hosted_lock_me);
	written = HOSTED_LOAD(queue->written);
	done = HOSTED_LOAD(queue->open) != HOSTED_QUEUE_OFFERS && hosted_queue_has_room(queue, written);
	if (done)
		hosted_queue_put(queue, written, from, 1, at, HOSTED_CHANGE_COPY);
	hosted_lock_let_go(&queue->turn, hosted_lock_me);
	return done;
}

/*
 * Whether the process has changes to apply that were queued so far, before its code goes on. What it only has to
 * note waits for those.
 */
HOSTED_INLINE bool hosted_queue_behind(const struct hosted_queue *queue)
{
	return HOSTED_LOAD(queue->open) &&
	       (long)(HOSTED_LOAD(queue->needed) - HOSTED_LOAD(queue->applied)) > 0;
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
 * Whether the page whose entry is `owner` is one of the process of `space` that the kernel's code may give back
 * by itself (hosted_queue_gone()). The caller has the page to itself: nobody else holds it, or can come to.
 *
 * The host may be about to take back what the kernel's memory holds of a page that is a process's. It has the
 * entry say EMPTY only after it did, and does so with none that says it already. So with the mark there, the page
 * may be anything else at once. Of one that a driver holds, or that is in both memories, the host has more to do.
 */
HOSTED_STATIC bool hosted_owner_leaves(const struct hosted_owner *owner, unsigned long space)
{
	return HOSTED_LOAD(owner->space) == space &&
	       (HOSTED_LOAD(owner->guest) &
		(HOSTED_PAGE_EMPTY | HOSTED_PAGE_DOUBLE | HOSTED_PAGE_HELD)) == HOSTED_PAGE_EMPTY;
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
	/* Nobody writes to it there from here on, whatever comes to be behind the pages beside it. */
	if (!hosted_part_ready(at))
		says |= HOSTED_PAGE_EMPTY;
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
