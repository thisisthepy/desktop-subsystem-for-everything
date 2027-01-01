/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_HOST_H
#define _ASM_HOSTED_HOST_H

/*
 * What the host process gives the kernel when it starts it. The kernel is code of the host's
 * processor in the calling convention Linux has there (System V on x86-64, AAPCS64 on ARM64)
 * whatever the host's operating system is, so every call here is such a call that the host
 * process answers.
 */

/* Who has a page of the kernel's memory: struct hosted_owner and HOSTED_PAGE_*. */
#include <asm/change_queue.h>

/* Why a guest thread left its code. */
struct hosted_left {
	unsigned long reason;
	/*
	 * HOSTED_LEFT_MEMORY: the address that was touched. HOSTED_LEFT_FAULT on x86-64 with the
	 * debug exception (1): what the processor says of it, as the bits of DR6 (0 when it said
	 * nothing). HOSTED_LEFT_FAULT on ARM64: the address the exception was about (FAR), or 0.
	 */
	unsigned long address;
	/*
	 * HOSTED_LEFT_MEMORY: HOSTED_ACCESS_* of the touch. HOSTED_LEFT_FAULT: the vector on x86-64,
	 * the syndrome (ESR) on ARM64. HOSTED_LEFT_BROKEN: what the call returned, and `address`
	 * holds its number.
	 */
	unsigned long detail;
	/*
	 * HOSTED_LEFT_BROKEN with -ERESTART_RESTARTBLOCK: the moment the thread waits on a futex
	 * until, in nanoseconds on the host's clock the call names. 0 otherwise.
	 */
	unsigned long until;
};

#define HOSTED_LEFT_SYSCALL	1UL
/* The code touched an address in a way nothing attached there allows. */
#define HOSTED_LEFT_MEMORY	2UL
/* The processor raised an exception. */
#define HOSTED_LEFT_FAULT	3UL
#define HOSTED_LEFT_INTERRUPT	4UL
/* The host cannot run the thread any more. */
#define HOSTED_LEFT_GONE	5UL
/*
 * The host's kernel broke off a call it carried out for the thread itself, to give the thread
 * to the kernel (kernel/pass.c). The registers stand after the call's instruction.
 */
#define HOSTED_LEFT_BROKEN	6UL
/*
 * The host let the thread go: its code, and the calls the host's kernel carries out for it, run
 * on the host with no processor of the kernel's. The task waits until the thread asks for
 * something (guest_wait), and runs it again then, which brings what it asked.
 */
#define HOSTED_LEFT_AWAY	7UL
/*
 * An interrupt waits, and the thread runs on meanwhile: the kernel comes back to it with the next
 * guest_run, or lets it go with that, before it asks anything of the thread.
 */
#define HOSTED_LEFT_RUNS_ON	8UL
/*
 * The kernel's code that ran for the thread in its compartment left it in the middle of a call, with
 * its registers in the thread's struct hosted_door. `detail` is not 0 when its interrupts were on: the
 * host turned them off.
 */
#define HOSTED_LEFT_INSIDE	9UL

/*
 * How guest_run runs the thread: with the registers given, and with the processor near it until it
 * asks for something, on a host that would let it go otherwise.
 */
#define HOSTED_RUN_SET		1UL
#define HOSTED_RUN_NEAR		2UL

/*
 * What guest_registers says: every register is there, or the call of a thread that was let go, or
 * none, as somebody else runs the thread or asks about it.
 */
#define HOSTED_REGISTERS_ALL	1UL
#define HOSTED_REGISTERS_WAITS	2UL
#define HOSTED_REGISTERS_HELD	3UL

/* What guest_wait says: the host keeps the task from now on, the thread asked, or it kept it. */
#define HOSTED_WAIT_KEPT	0UL
#define HOSTED_WAIT_ASKED	1UL
#define HOSTED_WAIT_HELD	2UL

/*
 * What space_wait waits for: the threads that pass_narrow took out of their code have left it, or so few
 * of those that were closed are still there that the process may have a new one.
 */
#define HOSTED_SPACE_OUT	0UL
#define HOSTED_SPACE_LEFT	1UL

/* The calls that memory_aside makes. */
#define HOSTED_ASIDE_MEMORY_FREE	0UL
#define HOSTED_ASIDE_MEMORY_RETIRE	1UL
#define HOSTED_ASIDE_KERNEL_FREE	2UL
#define HOSTED_ASIDE_KERNEL_APART	3UL
#define HOSTED_ASIDE_PIECES_AWAY	4UL
#define HOSTED_ASIDE_OWNERS_FREE	5UL

/*
 * The calls on a passed descriptor that the host's kernel carries out (pass_file,
 * pass_rights): reads and writes of a stream, reads and writes at a place the call names,
 * fsync and fdatasync, and the device requests allowed one by one (pass_command).
 */
#define HOSTED_PASS_READ	1UL
#define HOSTED_PASS_WRITE	2UL
#define HOSTED_PASS_READ_AT	4UL
#define HOSTED_PASS_WRITE_AT	8UL
#define HOSTED_PASS_SYNC	16UL
#define HOSTED_PASS_IOCTL	32UL

/*
 * What pass_narrow sends here besides the calls it names: every call, or on that thread those
 * that name a time on the monotonic clock (reading it, and waiting on a futex until a time).
 */
#define HOSTED_NARROW_ALL	1UL
#define HOSTED_NARROW_MONOTONIC	2UL

/*
 * What the host says of a file. The id and the moment it was made name it while it exists. A
 * host that never gives an id twice says 0 for the moment.
 */
struct hosted_about {
	unsigned long id;
	/* When it was made, read and changed, in nanoseconds since 1970. */
	long born;
	long read;
	long changed;
	unsigned long size;
	/* HOSTED_FILE, HOSTED_FOLDER or HOSTED_LINK. */
	unsigned int kind;
	unsigned int links;
	/* 1 when the host lets nobody write it. */
	unsigned int read_only;
	/* The host finds a file by other spellings of its name too. */
	unsigned int folds;
	/*
	 * What a Linux of the host's user (WSL) wrote beside the file: HOSTED_MODE_GIVEN and the bits of its mode, or
	 * HOSTED_MODE_LOOKED alone for nothing. 0 says nothing: nobody looked.
	 */
	unsigned int mode;
	unsigned int rest;
};

#define HOSTED_MODE_GIVEN	(1U << 16)
#define HOSTED_MODE_LOOKED	(1U << 17)

#define HOSTED_FILE	1U
#define HOSTED_FOLDER	2U
/* Only in a folder of which file_links was said. */
#define HOSTED_LINK	3U

/* What a file is opened to do (file_open), either or both, and the place of its end. */
#define HOSTED_READ	1UL
#define HOSTED_WRITE	2UL
/*
 * With both: read and written past the host's cache, in whole sectors at their places. With HOSTED_READ alone:
 * read so, in whole pages.
 */
#define HOSTED_DIRECT	4UL
/* With both: the file is this kernel's alone, as every one that is written HOSTED_DIRECT is. */
#define HOSTED_OWN	8UL
/*
 * With HOSTED_READ, or with both: somebody else's disk, which a program of the host lends. The bytes are those of the
 * disk that the file holds, in whole sectors of that (file_sector).
 */
#define HOSTED_DISK	16UL
#define HOSTED_END	(~0UL)
/* A place in the kernel's memory that is read into (file_read_parts). */
struct hosted_part {
	void *at;
	unsigned long length;
};

/* A time that is to stay as it is (file_set_times). */
#define HOSTED_STAYS	LONG_MIN

/* A name in a folder (file_list). The next one begins at the multiple of 8 after it. */
struct hosted_name {
	unsigned long id;
	unsigned int kind;
	unsigned int length;
	char name[];
};

/* An address of the network: four bytes of an IPv4 address, or sixteen. */
struct hosted_address {
	unsigned char bytes[16];
	unsigned int scope;
	unsigned short port;
	unsigned short ipv6;
};

/*
 * An echo request of ICMP that goes through the host, or what came back for one. The host makes
 * the request's header itself and has no socket for it, so the guest says the parts it numbers.
 */
struct hosted_echo {
	struct hosted_address peer;	/* where it goes, or who answered or told of an error */
	struct hosted_address target;	/* where the request that came back went */
	unsigned short sequence;	/* the request's, as the program numbered it */
	unsigned char ttl;		/* hops it may take, or the answer had left (0: unsaid) */
	unsigned char tos;
	unsigned char dont_fragment;
	unsigned char type;		/* of the answer, as ICMP or ICMPv6 has it */
	unsigned char code;
	unsigned char options_length;	/* how many bytes of `options` are IPv4's options */
	unsigned int info;		/* what an error says more: the size that fits, or 0 */
	/*
	 * How many bytes the requests of the socket that wait for their answers may keep: the
	 * socket's send buffer, as its program set it. A request waits until its answer comes, or
	 * until its socket is closed or its requests keep more than that: the oldest are given up
	 * on then, and a send never fails for it.
	 */
	unsigned int room;
	/* The options of IPv4 of the request, or of its answer, as the header has them. */
	unsigned char options[40];
};

/*
 * An address of the host's on one of its networks. The network has the number `index` with the
 * host and is called `name` in the guest.
 */
struct hosted_network {
	unsigned char bytes[16];
	unsigned int index;
	unsigned int mtu;
	unsigned char prefix;	/* how many bits of it its neighbours share */
	unsigned char ipv6;
	unsigned short flags;	/* HOSTED_NETWORK_* */
	char name[16];
};

#define HOSTED_NETWORK_TEMPORARY	1	/* made up for a while */
#define HOSTED_NETWORK_DEPRECATED	2	/* not for new connections */

/* HOSTED_REGISTERS and HOSTED_DEBUG_WORDS are the processor's. */
#ifdef CONFIG_HOSTED_ARM64
#include <asm/processor_arm64.h>
#else
#include <asm/processor_x86_64.h>
#endif

/*
 * The table itself: every value and call the host gives, in the order they lie in memory. It is
 * generated from dsx/kernel/host_table.calls, as the host's side is.
 */
#include <asm/host_table.h>

/* How many bytes the key of a disk is (disk_key). */
#define HOSTED_DISK_KEY	32

/* A piece of the kernel's memory, which the host gives a process as a whole. */
#define HOSTED_PIECE_SHIFT	16

#define HOSTED_WORD_CMPXCHG	16UL
/* Reads the word as the process sees it, writing nothing. */
#define HOSTED_WORD_LOAD	17UL

/* The pieces memory is shared with the host in: as many bytes as the host maps at a time. */
#define HOSTED_SHARE_PIECE	(64UL << 10)

#define HOSTED_LINK_BYTES	1UL	/* some came and wait */
#define HOSTED_LINK_SPACE	2UL	/* more can be sent */
#define HOSTED_LINK_MADE	4UL	/* the program answered */
#define HOSTED_LINK_ENDED	8UL	/* no more come than wait */
#define HOSTED_LINK_BROKEN	16UL	/* what is sent goes nowhere */

/* How a socket for datagrams is to have its address. */
#define HOSTED_DATAGRAM_EXACT	1	/* with that port, or not at all */
#define HOSTED_DATAGRAM_SHARED	2	/* others that want it so too may have the same */
#define HOSTED_DATAGRAM_V6ONLY	4	/* one for IPv6 is not for IPv4 as well */
#define HOSTED_DATAGRAM_SERVES	8	/* the program chose the port, for others to know it */

/*
 * A call that takes a socket of the program's process says -(HOSTED_SOCKET_WANTED + its kind) while
 * there is none (socket_get). It is no error number: those end at 4095.
 */
#define HOSTED_SOCKET_WANTED	8192L
#define HOSTED_SOCKET_IPV6	1UL
#define HOSTED_SOCKET_DATAGRAMS	2UL
#define HOSTED_SOCKET_ECHOES	4UL	/* for echo requests, and neither UDP nor TCP */
/*
 * Where a call takes several, from these bits on: how many for IPv4 and how many for IPv6, 12 bits
 * each. HOSTED_SOCKET_IPV6 says nothing then. The kernel hands them back as they are.
 */
#define HOSTED_SOCKET_COUNT4	4
#define HOSTED_SOCKET_COUNT6	16

/* What a socket is for that forwards what others send (forward_open). */
#define HOSTED_FORWARD_CONNECTION	0UL
#define HOSTED_FORWARD_DATAGRAMS	1UL
#define HOSTED_FORWARD_ECHOES		2UL

/* What can be set of a connection that leaves the computer. */
#define HOSTED_SOCKET_NODELAY	1UL	/* 1 sends small pieces at once */
#define HOSTED_SOCKET_KEEPALIVE	2UL	/* HOSTED_KEEPALIVE(), or 0 for never */
#define HOSTED_SOCKET_RESET	3UL	/* closing it breaks the connection off */
#define HOSTED_SOCKET_WHOLE	4UL	/* 1 never sends a datagram in pieces */
#define HOSTED_SOCKET_BROADCAST	5UL	/* 1 may send to everybody on a network */
/*
 * Asks after so many quiet seconds whether the other side is there, again after `again` seconds
 * without an answer, and takes it for gone after so many questions.
 */
#define HOSTED_KEEPALIVE(quiet, again, questions)	((unsigned long)(u32)(quiet) | \
	(unsigned long)min_t(u32, again, U16_MAX) << 32 | \
	(unsigned long)min_t(u32, questions, U8_MAX) << 48)
/*
 * How datagrams to a group go, for IPv4 and for IPv6: the host's network, 0 for the one it
 * chooses, from bit 32 on how many networks they cross at most, and bit 40 when the members on
 * this computer get them too.
 */
#define HOSTED_SOCKET_GROUPS4	6UL
#define HOSTED_SOCKET_GROUPS6	7UL
#define HOSTED_GROUPS_HOPS	32
#define HOSTED_GROUPS_HERE	(1UL << 40)

#define HOSTED_ASKS_TICK	1	/* the word of timer_asks for a tick's length */
#define HOSTED_ASKS_FIRST	8	/* processor 0's word of timer_asks */
/*
 * How many words timer_asks has, and where those begin that say whether a processor sleeps, and those that say what
 * a program's thread waits for that sleeps in its place: the number for hosted_ring(), 0 where none may.
 */
#define HOSTED_ASKS_COUNT(processors)	(HOSTED_ASKS_FIRST + 4 * (processors))
#define HOSTED_ASKS_SLEEPS(processors)	(HOSTED_ASKS_FIRST + 2 * (processors))
#define HOSTED_ASKS_NEARS(processors)	(HOSTED_ASKS_FIRST + 3 * (processors))

#define HOSTED_ACCESS_READ	1U
#define HOSTED_ACCESS_WRITE	2U
#define HOSTED_ACCESS_EXECUTE	4U
/* With them in hosted_left.detail: the host had no memory for a page of the process. */
#define HOSTED_ACCESS_REFUSED	8U

#define HOSTED_IRQ_TIMER	1UL
/* What one processor asks of another (interrupt_send). */
#define HOSTED_IRQ_RESCHEDULE	2UL
#define HOSTED_IRQ_CALL		4UL
#define HOSTED_IRQ_STOP		8UL
/* Bytes for the console wait at the host (input). Only the first processor gets it. */
#define HOSTED_IRQ_INPUT	16UL
/* A processor's own work for when it takes interrupts. It sets the bit itself. */
#define HOSTED_IRQ_WORK		32UL
/* Connections are in another state (link_news). Only the first processor gets it. */
#define HOSTED_IRQ_LINK		64UL
/* The host asks the kernel to power off. Only the first processor gets it. */
#define HOSTED_IRQ_POWER	128UL
/* The kernel is to write what it holds and end by itself. Only the first processor gets it. */
#define HOSTED_IRQ_END		262144UL
/*
 * The host has other addresses (networks), or sockets wait for a process to be found
 * (sockets_wanted). Only the first processor gets it.
 */
#define HOSTED_IRQ_NETWORK	256UL
/* A watch of the host's memory pressure fired (pressure_news). Only the first processor gets it. */
#define HOSTED_IRQ_PRESSURE	512UL
/* The one of them that no program made: the host's memory began to be short (mm/shortage.c). */
#define HOSTED_PRESSURE_SHORT	0UL
/* An object of the host's GPU is ready (device_news). Only the first processor gets it. */
#define HOSTED_IRQ_DEVICE	1024UL
/* A thread that was let go asked for something (guests_woken). Only the first processor gets it. */
#define HOSTED_IRQ_GUEST	2048UL
/* The computer goes to sleep, or woke (counter_state). Only the first processor gets it. */
#define HOSTED_IRQ_CLOCK	4096UL
/* The host asks what the guest's memory is (mm/census.c). Only the first processor gets it. */
#define HOSTED_IRQ_CENSUS	16384UL
/* The guest's programs are to rest, or to go on (frozen). Only the first processor gets it. */
#define HOSTED_IRQ_FREEZE	8192UL
/* A guest process is gone, after the host refused memory. Only the first processor gets it. */
#define HOSTED_IRQ_ROOM		32768UL
/* Nobody looks at the guest any more (mm/small.c). Only the first processor gets it. */
#define HOSTED_IRQ_LET_GO	65536UL
/* Queues of closed spaces are the kernel's again (queues_free). Only the first processor gets it. */
#define HOSTED_IRQ_QUEUE	131072UL
/* The host knows more of its programs (space_program). Only the first processor gets it. */
#define HOSTED_IRQ_PROGRAM	524288UL
/* Processes are gone whose programs are not over (spaces_gone). Only the first processor gets it. */
#define HOSTED_IRQ_GONE		1048576UL
/* A piece of a file came, or did not (file_ready). Only the first processor gets it. */
#define HOSTED_IRQ_PIECES	2097152UL
/* The host wants pieces of a file to go (file_goes). Only the first processor gets it. */
#define HOSTED_IRQ_GOES		4194304UL
/*
 * The host wants to know what every task waits for (hosted_tasks_interrupt()). Only the first processor gets it, and
 * only a kernel made to be measured answers.
 */
#define HOSTED_IRQ_TASKS	8388608UL
/* In a number that file_goes gives: the piece stays when a program has it in its memory. */
#define HOSTED_PIECE_UNUSED	(1UL << 63)
/* How a program waits for a piece that cannot come now (file_waits). */
#define HOSTED_WAITS_TERMINAL	1UL
#define HOSTED_WAITS_BEGINS	2UL
#define HOSTED_WAITS_ENDS	4UL

/*
 * What a process is to the user (space_state): the one they work with, one that works out of sight, one
 * that does nothing and is only kept, one that works for every other and shows nothing itself, one
 * they notice beside the first, and one that has windows of which they see none and hear nothing. A guest
 * that says nothing else of its processes says this one.
 */
#define HOSTED_STATE_FRONT	0UL
#define HOSTED_STATE_BACKGROUND	1UL
#define HOSTED_STATE_CACHED	2UL
#define HOSTED_STATE_UNSEEN	3UL
#define HOSTED_STATE_NOTICED	4UL
#define HOSTED_STATE_AWAY	5UL

/* In counter_state: the counter is not to be used, as while the computer goes to sleep. */
#define HOSTED_COUNTER_RESTS	(1UL << 32)

/* The code the kernel halts with when it panicked. */
#define HOSTED_HALT_PANIC	2
/* The code it halts with when the guest asked to start again, and not to be off. */
#define HOSTED_HALT_RESTART	7

/*
 * The last lines of a boot, in memory the program that started this kernel holds too
 * (last_lines). Before the start: the last boot's, `console` bytes of its console and then
 * `programs` bytes its programs wrote, and `written` is HOSTED_NONE_WRITTEN. From when the kernel
 * took those: a ring its programs write, `written` bytes since the start.
 */
#define HOSTED_NONE_WRITTEN	(~0ULL)
struct hosted_last_lines {
	__u64 written;
	__u32 console;
	__u32 programs;
	char text[(64 << 10) - 16];
};

extern const struct hosted_host *hosted_host;
#define HOSTED_HOST	hosted_host	/* as asm/change_queue.h names it */

/*
 * Stop the kernel at a part of the architecture that is not written yet, and say which. A
 * part that is missing never returns as if it had worked.
 */
/* The timer ran out: called with interrupts off, inside irq_enter(). */
void hosted_timer_interrupt(void);
/* Before the first use of the scheduler's clock. */
void hosted_clock_begins(void);

/* Looks whether the processor's counter may be used (HOSTED_IRQ_CLOCK). */
void hosted_clock_interrupt(void);

/* Gives the calling processor, `cpu`, its timer. */
void hosted_timer_start(unsigned int cpu);

/* The calling processor stops for good, as another one asked: its thread leaves the kernel. */
void hosted_stop_this_cpu(void) __attribute__((noreturn));

/* Stops the other processors, then ends the kernel with `code`. */
void hosted_halt(int code) __attribute__((noreturn));

void hosted_not_yet(const char *what) __attribute__((noreturn));

struct console;
struct tty_driver;

/* The terminal behind the kernel's console, for /dev/console. NULL until it is made. */
struct tty_driver *hosted_console_device(struct console *console, int *index);

/* Wakes those who wait for connections the host has news of (HOSTED_IRQ_LINK). */
#ifdef CONFIG_NET
void hosted_link_interrupt(void);
#else
static inline void hosted_link_interrupt(void)
{
}
#endif

/* Has the host asked again for its addresses and for sockets that lack one (HOSTED_IRQ_NETWORK). */
#ifdef CONFIG_INET
void hosted_network_interrupt(void);
#else
static inline void hosted_network_interrupt(void)
{
}
#endif

/* Wakes those who wait on the host's memory pressure (HOSTED_IRQ_PRESSURE). */
#ifdef CONFIG_PROC_FS
void hosted_pressure_interrupt(void);
#else
static inline void hosted_pressure_interrupt(void)
{
}
#endif

/* The host's memory began to be short, which it says once each time (mm/shortage.c). */
#ifdef CONFIG_PAGE_REPORTING
void hosted_shortage(void);
#else
static inline void hosted_shortage(void)
{
}
#endif

/* Has the host told what the guest's memory is (HOSTED_IRQ_CENSUS). */
void hosted_census_interrupt(void);

/* Has the free memory that no report tells of go back to the host (HOSTED_IRQ_LET_GO). */
#ifdef CONFIG_PAGE_REPORTING
void hosted_let_go_interrupt(void);
#else
static inline void hosted_let_go_interrupt(void)
{
}
#endif

/* How many bytes of the kernel's memory programs of the host share now (net/link.c). */
#ifdef CONFIG_NET
unsigned long hosted_link_lent(void);
#else
static inline unsigned long hosted_link_lent(void)
{
	return 0;
}
#endif

/* How many pages of files of the host programs have in their memory now (fs/places.c). */
#ifdef CONFIG_HOSTED_WASM
static inline unsigned long hosted_places_mapped(void)
{
	return 0;
}
#else
unsigned long hosted_places_mapped(void);
#endif

/* Wakes those who wait on objects of the host's GPU (HOSTED_IRQ_DEVICE). */
void hosted_device_interrupt(void);

/* Has the kernel write what it holds and power off (HOSTED_IRQ_END, kernel/end.c). */
void hosted_end_now(void);

/* Has the guest's programs rest, or go on (HOSTED_IRQ_FREEZE). */
#ifdef CONFIG_CGROUPS
void hosted_freeze_interrupt(void);
#else
static inline void hosted_freeze_interrupt(void)
{
}
#endif

/* Wakes the tasks whose threads were let go and asked for something (HOSTED_IRQ_GUEST). */
void hosted_guest_interrupt(void);

/* Takes back the queues whose processes ended (HOSTED_IRQ_QUEUE, mm/space.c). */
void hosted_queue_interrupt(void);

/* Ends the programs whose processes something of the host's ended (HOSTED_IRQ_GONE, mm/space.c). */
void hosted_gone_interrupt(void);
#ifdef CONFIG_HOSTED_DISK
/* In fs/pieces.c. */
void hosted_pieces_interrupt(void);
/* Says what files that come `mm`, which nobody has any more, had in its memory. */
void hosted_pieces_exit(struct mm_struct *mm);
void hosted_goes_interrupt(void);
/*
 * Nobody looks at the guest any more: the pieces go of files of the host that no program has a page of, and the
 * records of their pages. Says how many went. May wait.
 */
unsigned long hosted_pieces_rest(void);

/*
 * As the host's calls of these names. When its volume is full, pieces of files that can come again go first, and
 * the call is made again: it fails only once nothing of that is left. May wait.
 */
long hosted_file_write(unsigned long open, unsigned long at, const char *bytes, unsigned long length);
long hosted_file_reserve(unsigned long open, unsigned long at, unsigned long length);
long hosted_file_fill(unsigned long open, unsigned long at, unsigned long length);
long hosted_file_skip(unsigned long open, unsigned long from, unsigned long at, unsigned long length);
long hosted_file_make(unsigned long folder, const char *path, unsigned long length, unsigned long kind,
		      struct hosted_about *about);
/* The same for `call(of)`, which needs `bytes` where the host's folder `folder` is. */
long hosted_with_room(unsigned long folder, u64 bytes, long (*call)(void *), void *of);
#else
static inline void hosted_pieces_interrupt(void)
{
}

static inline void hosted_pieces_exit(struct mm_struct *mm)
{
}

static inline void hosted_goes_interrupt(void)
{
}

static inline unsigned long hosted_pieces_rest(void)
{
	return 0;
}

#define hosted_file_write	hosted_host->file_write
#define hosted_file_reserve	hosted_host->file_reserve
#define hosted_file_fill	hosted_host->file_fill
#define hosted_file_skip	hosted_host->file_skip
#define hosted_file_make	hosted_host->file_make

static inline long hosted_with_room(unsigned long folder, u64 bytes, long (*call)(void *), void *of)
{
	return call(of);
}
#endif
/* The host's process of `task`'s program, whose space is `space`, is gone. */
void hosted_say_gone(struct task_struct *task, unsigned long space);

/* Takes the bytes the host has for the console into its terminal (HOSTED_IRQ_INPUT). */
#ifdef CONFIG_TTY
void hosted_console_input(void);
#else
static inline void hosted_console_input(void)
{
}
#endif

#endif
