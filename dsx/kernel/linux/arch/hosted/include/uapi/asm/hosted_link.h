/* SPDX-License-Identifier: (GPL-2.0-only WITH Linux-syscall-note) OR Apache-2.0 */
/*
 * Connections to programs of the host, for a program of the guest.
 *
 * Each such program has a device, /dev/host-<name>, so who may reach it is decided as for any
 * file. A program opens the device and asks it for a connection. What it gets is the file of a
 * connected stream socket, closed on exec, that does what a stream socket does: send, recv,
 * poll, shutdown and the time limits of SOL_SOCKET.
 *
 * The device itself can be polled: POLLIN while the host takes its program as listening. Once
 * the program went away after the device was opened (a connection it ended or did not take, or
 * it started again), that file says POLLHUP from then on, as a terminal that was hung up does.
 * Who waits for the program to come back opens the device again and waits for POLLIN, which
 * comes when the program says it listens again: nobody needs to try on a timer.
 *
 * Where the program of the host takes memory (one inside the kernel's own process, or one the
 * host names as taking it), the connection also has memory that both sides map, for what is too
 * large to send: the program of the guest maps the socket once, from offset 0, shared, for
 * reading and writing, as long as it wants it to be, up to HOSTED_LINK_SHARED_MOST bytes. It
 * reads as zeros at first, and costs memory only where it is written. What goes there and how
 * the two sides tell each other about it is theirs to agree on. A program in another process
 * hears of the memory before anything else on the connection, so the socket is mapped before
 * anything goes either way on it. ENODEV: the program of the host takes no memory; EBUSY: the
 * socket has its memory already, or has sent or heard something. The memory stays as long as
 * the mapping does, also after the socket is closed. The program of the host keeps what it was
 * given for as long as it wants; the memory is never the guest's again once both sides let go
 * of it.
 *
 * On a Linux host the program of the host can be given a buffer of the GPU: the program of the
 * guest hands the socket its descriptor of the buffer with the bytes that say what it is
 * (HOSTED_LINK_GIVE), and the program of the host receives those bytes with the host's own
 * descriptor of the same buffer, after everything sent before (SCM_RIGHTS over its Unix socket).
 * The guest's descriptor stays the guest's. EBADF: not a buffer of the host's GPU; EOPNOTSUPP:
 * the program of the host takes no descriptor.
 *
 * A program of the host that runs elsewhere can have memory of the guest's program instead: the
 * program of the guest asks the socket to lend it a range of its own addresses
 * (HOSTED_LINK_LEND), and the program of the host maps those very pages, at the same addresses
 * when it has nothing there. The guest's program uses them as before. The pages stay where they
 * are until the program of the host lets go of them or ends, also when the socket is closed or
 * the guest's program unmaps them or ends; the two sides agree over the connection on when that
 * is. The key is two words of chance that the guest's program told the program of the host over
 * the connection before: the memory goes to the program that heard them and to nobody else.
 * EOPNOTSUPP: the program of the host cannot have memory. When it can but is not reached with
 * it, the connection ends.
 *
 * Where a program has a file in its memory, it can lend the file in place of the memory
 * (HOSTED_LINK_LEND_FILE): the program of the host reads that part of the file from the host's
 * disk itself, and nothing of it comes into the memory of the guest's program for that. The
 * kernel answers with `length`, how many bytes from the address on are alike, and whether they
 * are lent: they are when they are a file's as it is and the program may read them. They are not
 * where the program wrote to a mapping of its own, after the end of the file, or in memory
 * that is no file of the host's: the program lends or copies those bytes, and asks again for
 * what is behind them. The loan has the key's words as memory has, and lasts until the program of
 * the host lets go of it.
 */
#ifndef _UAPI_ASM_HOSTED_LINK_H
#define _UAPI_ASM_HOSTED_LINK_H

#include <linux/ioctl.h>
#include <linux/types.h>

/* Returns the file. ECONNREFUSED: the host's program does not answer now. */
#define HOSTED_LINK_CONNECT	_IO('H', 0xd0)

/* The most bytes that go with a buffer. */
#define HOSTED_LINK_GIFT_MOST	248

/* A buffer of the GPU for the program of the host, and what it is told of it. */
struct hosted_link_gift {
	__s32 fd;
	__u32 length;
	__u8 bytes[HOSTED_LINK_GIFT_MOST];
};

/* On the connected socket. Returns 0 once the buffer is on its way to the program. */
#define HOSTED_LINK_GIVE	_IOW('H', 0xd2, struct hosted_link_gift)

/* What a program of the guest lends: whole pages of its own. */
struct hosted_link_loan {
	__u64 address;
	__u64 length;
	__u64 key[2];
	__u64 flags;	/* HOSTED_LINK_LEND_READ or 0 */
};

/* The guest's program cannot write the memory itself, and the program of the host must not. */
#define HOSTED_LINK_LEND_READ	1

/* On the connected socket. Returns 0 once the memory is on its way to the program. */
#define HOSTED_LINK_LEND	_IOW('H', 0xd1, struct hosted_link_loan)

/* What a program of the guest has in its memory of a file. */
struct hosted_link_file {
	__u64 address;
	__u64 length;	/* and the answer: how much of it is alike */
	__u64 key[2];
	__u64 least;	/* fewer bytes than this are not lent */
	__u64 lent;	/* the answer: 1 when it is on its way to the program of the host */
};

/* On the connected socket. Returns 0 with the answers. EFAULT: nothing is at the address. */
#define HOSTED_LINK_LEND_FILE	_IOWR('H', 0xd3, struct hosted_link_file)

/* The most memory a connection shares with the host. */
#define HOSTED_LINK_SHARED_MOST	(256UL << 20)

#endif
