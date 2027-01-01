/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * Generated from dsx/kernel/host_table.calls by dsx/kernel/host_table_generate.rs. Do
 * not edit: change host_table.calls, then write this file again with
 * UPDATE_HOST_TABLE=1 cargo test -p dsx-kernel --test host_table.
 */
#ifndef _ASM_HOSTED_HOST_TABLE_H
#define _ASM_HOSTED_HOST_TABLE_H

struct hosted_host {
	/* The kernel's physical memory: where it begins in the host process, and its size. */
	unsigned long memory_base;
	unsigned long memory_size;
	/*
	 * The range of addresses the kernel may map other memory in. The records it keeps of
	 * its pages are there too.
	 */
	unsigned long vmalloc_start;
	unsigned long vmalloc_end;
	/* The kernel's command line. */
	const char *command_line;
	/* Write text where the host process shows the kernel's messages. */
	void (*print)(const char *text, unsigned long length);
	/* End the kernel, and the host process with it. */
	void (*halt)(int code) __attribute__((noreturn));
	/*
	 * The interrupts that wait for each of the kernel's processors: a word each, side by
	 * side from the first processor's, and a bit each in it (HOSTED_IRQ_*). The host process
	 * sets a bit from any of its threads; a processor takes the bits it finds in its own
	 * word and clears them, when it takes interrupts. The kernel starts the processors
	 * after the first (processor_start), and each reads its own word.
	 */
	unsigned long *pending;
	/* Nanoseconds since some moment that does not change, never going back. */
	unsigned long (*clock)(void);
	/*
	 * Set HOSTED_IRQ_TIMER in the calling processor's word once, that many nanoseconds from
	 * now, in place of whatever that processor asked before. 0 asks for nothing. Each
	 * processor is a thread of the host process, and the host knows which one calls.
	 */
	void (*timer)(unsigned long nanoseconds);
	/*
	 * Return when an interrupt waits for the calling processor. It has nothing to run until
	 * then.
	 */
	void (*idle)(void);
	/*
	 * An address space of guest processes, as the host holds it. space_open gives a new,
	 * empty one, or 0 when the host has no room for it; space_close ends one. The kernel
	 * gives each space `queue_pages` zeroed pages of its physical memory from byte
	 * `queue_at`, which are the host's to use while the space lives. space_close returns 1 when
	 * they are the kernel's again, and 0 when the process that has them has yet to end: it may
	 * read and write them until then, and queues_free names them once it did. space_map
	 * puts `pages` pages of the kernel's physical memory from byte `at` at the address
	 * `guest`, in place of whatever was there, for the process to use as `access` says
	 * (HOSTED_ACCESS_*). space_unmap leaves nothing at `guest` for `pages` pages.
	 *
	 * With `shared`, space_close ends a space whose pages another one may have: those whose
	 * bytes are in the process's own memory (page_owners) are brought first.
	 */
	unsigned long (*space_open)(unsigned long queue_at, unsigned long queue_pages);
	unsigned long (*space_close)(unsigned long space, unsigned long shared);
	void (*space_map)(unsigned long space, unsigned long guest, unsigned long pages, unsigned long at, unsigned int access);
	void (*space_unmap)(unsigned long space, unsigned long guest, unsigned long pages);
	/*
	 * A thread of a guest process, as the host runs it. guest_open gives a new one in
	 * `space`, or 0 when the host cannot run one; guest_close ends one. The
	 * host's thread may use its pages of the host's (host_thread_pages) for longer: guest_pages_free says
	 * when it is off them.
	 *
	 * guest_run runs the thread's code until it needs the kernel, and says why in `left`.
	 * `registers` are the thread's, as struct pt_regs and the FS and GS bases after it
	 * (HOSTED_REGISTERS words). With HOSTED_RUN_SET in `how` the thread runs on with exactly
	 * these; without,
	 * it runs on as it stands, with the word at ax as its system call's result if it left
	 * for a system call. When it leaves for a system call, the host writes the number at
	 * orig_ax, the six arguments and ip, and nothing else: guest_registers writes all the
	 * registers when the kernel needs them, and returns 1, or 0 if the thread is gone. The host
	 * never writes orig_ax then, nor cs and ss, which are the kernel's to say. A thread that was
	 * let go (HOSTED_LEFT_AWAY) cannot be asked: guest_registers returns 2 when the host's kernel
	 * carries out a call for it, and writes what it writes when a thread leaves for that call,
	 * and the stack pointer; and 0 when the thread runs its own code. It never waits for a
	 * thread that runs: it returns 3 while a processor runs the thread, or while another call
	 * about the thread is not over.
	 *
	 * guest_run also returns, with HOSTED_LEFT_INTERRUPT, when an interrupt waits: before
	 * the code runs if one waits already, and out of the running code when one arrives.
	 *
	 * A host that lets threads go keeps the processor near the thread with HOSTED_RUN_NEAR, and
	 * without it lets the thread go. An interrupt then leaves the thread to its code
	 * (HOSTED_LEFT_RUNS_ON), and the next guest_run comes back to it or lets it go.
	 *
	 * With HOSTED_LEFT_FAULT, `left` says which exception: on x86-64 its vector in detail, and
	 * for the debug exception (1) DR6's bits in address; on ARM64 its syndrome (ESR) in detail
	 * and the address it was about (FAR) in address, 0 where the exception has none.
	 *
	 * On ARM64 the registers are struct pt_regs (x0 to x30, sp, pc, pstate, orig_x0 and
	 * syscallno), then TPIDR_EL0 and TPIDR2_EL0. The word at x0 takes a system call's result.
	 * When the thread leaves for a system call, the host writes x0 to x5, x8 and pc, and
	 * nothing else: it never writes orig_x0 or syscallno, which are the kernel's to keep.
	 */
	unsigned long (*guest_open)(unsigned long space);
	void (*guest_close)(unsigned long thread);
	void (*guest_run)(unsigned long thread, unsigned long *registers, unsigned long how, struct hosted_left *left);
	unsigned long (*guest_registers)(unsigned long thread, unsigned long *registers);
	/*
	 * The addresses a guest process has, from the first to the one after the last: what
	 * the host's compartments give. The kernel hands out nothing outside them.
	 */
	unsigned long user_start;
	unsigned long user_end;
	/*
	 * A thread's extended state: its floating point and vector registers, as a signal's frame
	 * holds them. On x86-64 that is an XSAVE area in the standard form. On ARM64 it is records
	 * of struct sigcontext's reserved space, one after another, each with its magic and size as
	 * ARM64's Linux writes them: fpsimd_context first, then those of SVE, SME's ZA and ZT, and
	 * FPMR, as the thread has them, and no record of another kind and no end record. Each record's
	 * size is a multiple of 16, and `features` is 0.
	 *
	 * guest_extended writes it into the kernel's memory at physical address `at`, where
	 * `capacity` bytes are free, writes which parts the area has (the bits of XCR0) to
	 * `features`, and returns the area's length: 0 when the thread is gone or the area
	 * does not fit. guest_set_extended replaces the thread's state with the `length` bytes
	 * at `at`, and returns 0, with the thread as it was, when the area is not one the
	 * thread can have.
	 */
	unsigned long (*guest_extended)(unsigned long thread, unsigned long at, unsigned long capacity, unsigned long *features);
	unsigned long (*guest_set_extended)(unsigned long thread, unsigned long at, unsigned long length);
	/*
	 * The kernel's own mappings between vmalloc_start and vmalloc_end. The kernel's code is
	 * code of the host process, so a page the kernel maps there has to be at that address
	 * in the host process. kernel_map puts `pages` pages of the kernel's physical memory
	 * from byte `at` at `address`, in place of whatever was there, and returns 0 when the
	 * host cannot. kernel_unmap leaves nothing at `pages` pages from `address`; pages that
	 * had nothing stay so.
	 */
	unsigned long (*kernel_map)(unsigned long address, unsigned long pages, unsigned long at, unsigned int access);
	void (*kernel_unmap)(unsigned long address, unsigned long pages);
	/*
	 * The kernel's processors. Each is a thread of the host process, and the thread that
	 * entered the kernel is the first. There may be `processors` of them. processor_start
	 * starts processor `processor` on a new thread, which enters the kernel at `entry` with
	 * this table as the first did, and returns 0 when the host cannot. processor_stop ends
	 * the calling processor for good: its thread leaves the kernel. The kernel ends when one
	 * processor halts, and it stops the others first.
	 */
	unsigned long processors;
	unsigned long (*processor_start)(unsigned long processor, unsigned long entry);
	void (*processor_stop)(void) __attribute__((noreturn));
	/*
	 * Set `interrupts` in the word of waiting interrupts of `processor` (pending), and bring
	 * that processor to them: out of its idle wait, or out of the code of a guest thread.
	 */
	void (*interrupt_send)(unsigned long processor, unsigned long interrupts);
	/*
	 * Bytes typed for the kernel's console, in the order they came: up to `capacity` of them
	 * into `buffer`. Returns how many, 0 when none waits. The host sets HOSTED_IRQ_INPUT in
	 * the first processor's word when bytes come, and when the kernel starts with bytes
	 * already waiting.
	 */
	unsigned long (*input)(char *buffer, unsigned long capacity);
	/*
	 * The process whose only thread is `thread` leaves the space `from` for `to`, in which
	 * nothing has run yet: it runs another program. The host may go on with what it has for
	 * the process. The kernel still closes the thread and `from`.
	 */
	void (*space_pass)(unsigned long from, unsigned long to, unsigned long thread);
	/*
	 * Return when every change of `space` before this call holds for all its threads, also
	 * for one whose code runs on another processor. Without it such a thread has the changes
	 * when it next leaves its code. The kernel calls it before it uses pages it took away
	 * for something else.
	 */
	void (*space_settle)(unsigned long space);
	/*
	 * The folders the host shares with the guest, and the files in them, which the host
	 * opens and reads with its own calls. Each call returns a negative error number when it
	 * fails.
	 *
	 * folder_find gives the number of the folder called `name`. A path is the names from
	 * that folder, each after a '/', and '/' is the folder itself. file_look says what is at
	 * a path, and file_open opens it as well to do `how` with it, and writes a number for the open
	 * file to `open`, which holds until file_close. file_about says what the host knows of
	 * an open file now, also when its name is gone.
	 *
	 * file_read reads up to `length` bytes from byte `at` and returns how many: fewer only
	 * where the file ends. file_list writes names of an open folder, from number `from` on
	 * and as many as fit (struct hosted_name), and returns how many bytes they take: 0 after
	 * the last. The host reads the names when `from` is 0 and keeps them until then again.
	 * folder_space says how large the disk is that a path is on and what is free of it, in
	 * bytes.
	 */
	long (*folder_find)(const char *name, unsigned long length);
	long (*folder_space)(unsigned long folder, const char *path, unsigned long length, unsigned long *total, unsigned long *free);
	long (*file_look)(unsigned long folder, const char *path, unsigned long length, struct hosted_about *about);
	long (*file_open)(unsigned long folder, const char *path, unsigned long length, unsigned long how, struct hosted_about *about, unsigned long *open);
	void (*file_close)(unsigned long open);
	long (*file_about)(unsigned long open, struct hosted_about *about);
	long (*file_read)(unsigned long open, unsigned long at, char *bytes, unsigned long length);
	long (*file_list)(unsigned long open, unsigned long from, char *names, unsigned long room);
	/*
	 * When an instruction from `from` up to `to` touches memory that is not there, the
	 * processor goes on at `at`, with what it had in its registers except for the second
	 * argument's (rsi on x86-64, x1 on ARM64), which the host may change. Any other
	 * such touch by the kernel's code ends the kernel. The kernel says it once.
	 */
	void (*fault_continue)(unsigned long from, unsigned long to, unsigned long at);
	/*
	 * Changes to the host's files, which fail as the calls above do.
	 *
	 * file_write writes at byte `at`, or after the last byte of the file when that is
	 * HOSTED_END, and returns how many bytes were written: fewer when the disk is full.
	 * file_resize makes an open file `size` bytes long, and file_sync returns when an open
	 * file, or the names of an open folder, are on the disk.
	 *
	 * file_make makes an empty file or a folder where nothing is. file_remove takes a file's
	 * name away, or an empty folder. file_rename gives what is at `from` the name `to`, and
	 * fails when something has that name already unless `replace`.
	 *
	 * file_set_times sets when a file was read and changed, and file_set_read_only whether
	 * the host lets nobody write it. Both are for the file `id`: when another one has the
	 * name, or none, it is the one that is open to be written. file_is_spelled returns 1 when the last name of the path
	 * is spelled as the host keeps it, and 0 when the host finds a file by it all the same.
	 */
	long (*file_write)(unsigned long open, unsigned long at, const char *bytes, unsigned long length);
	long (*file_resize)(unsigned long open, unsigned long size);
	long (*file_sync)(unsigned long open);
	long (*file_make)(unsigned long folder, const char *path, unsigned long length, unsigned long kind, struct hosted_about *about);
	long (*file_remove)(unsigned long folder, const char *path, unsigned long length, unsigned long kind);
	long (*file_rename)(unsigned long folder, const char *from, unsigned long from_length, const char *to, unsigned long to_length, unsigned long replace);
	long (*file_set_times)(unsigned long folder, const char *path, unsigned long length, unsigned long id, long read, long changed);
	long (*file_set_read_only)(unsigned long folder, const char *path, unsigned long length, unsigned long id, unsigned long on);
	long (*file_is_spelled)(unsigned long folder, const char *path, unsigned long length);
	/*
	 * Keeps room on the disk for `length` bytes of an open file from byte `at` on, and makes
	 * the file that long if it is shorter.
	 */
	long (*file_reserve)(unsigned long open, unsigned long at, unsigned long length);
	/*
	 * How many bytes of addresses follow physical memory, for the pages of files that
	 * programs map. Nothing is there until the host is asked to show a part of a file.
	 */
	unsigned long file_room;
	/*
	 * Shows 64 KiB of an open file from byte `from` at `at`, which counts from the start of
	 * physical memory and is behind it, where nothing is shown: the pages are the host's own
	 * of the file. `file` is any number that is this file's and no other's while some of it
	 * is shown. With `write` the pages may be written, and the file is open for that. Returns
	 * how many bytes are shown, whole pages, fewer where the file ends, and fails as the
	 * calls above do.
	 *
	 * file_hide shows nothing at `at` any more. No address space has a page of it by then.
	 * The host refuses to shorten a file that some of is shown.
	 */
	long (*file_show)(unsigned long open, unsigned long file, unsigned long from, unsigned long at, unsigned long write);
	void (*file_hide)(unsigned long at);
	/*
	 * The kernel has no use for `length` bytes of its memory from byte `at` now, whole pages
	 * that no address space has any more. What is in them is lost, and the host uses their
	 * memory for something else until the kernel touches them again: they have zeros then, or
	 * anything they ever had. Those of a part that is free as a whole have zeros.
	 * A part of 64 KiB that is free as a whole is not ready any more (memory_ready): the host
	 * has back what it set aside for it too, and every guest process lets go of it.
	 * Returns 0 when the host kept them.
	 */
	unsigned long (*memory_free)(unsigned long at, unsigned long length);
	/*
	 * Writes `count` words that nobody can foresee to `words`, from the host's own source of
	 * them. Returns 0, with nothing said of what is in `words`, when the host has none.
	 */
	unsigned long (*random)(unsigned long *words, unsigned long count);
	/*
	 * An entry for each page of the kernel's memory, or NULL on a host that keeps all of
	 * them there. The host may put a page that is HOSTED_PAGE_NEW into the memory of the
	 * process it is mapped for.
	 *
	 * page_bring returns when the bytes of the page at `at` are in the kernel's memory, and
	 * they stay there. When they went with the process that had them, as with one that the host
	 * ended, there are zeros instead and the page's entry says so (HOSTED_PAGE_LOST), as it does
	 * when that was found before the kernel asked. It may be called with any lock held. `thread` is
	 * the guest thread that waits for the calling task, 0 for none: if the page is its process's,
	 * the host asks it, which is sooner done than to wake another one. page_drop says that the `pages`
	 * pages from `at` are free: no address space has them, and their bytes are lost.
	 */
	struct hosted_owner *page_owners;
	void (*page_bring)(unsigned long at, unsigned long thread);
	void (*page_drop)(unsigned long at, unsigned long pages);
	/*
	 * page_behind says that the `count` pages at `pages` were given to processes by the kernel's code in a
	 * compartment, which left in the kernel's memory whatever was there: the host has back what that holds of those
	 * whose bytes are in a process's memory still, and leaves any other as it is.
	 */
	void (*page_behind)(const unsigned long *pages, unsigned long count);
	/*
	 * The first files of the guest, which the kernel unpacks beside those it carries inside
	 * itself: an archive in its memory at physical address `first_files`, where a page begins,
	 * of so many bytes. 0 bytes when there are none.
	 */
	unsigned long first_files;
	unsigned long first_files_size;
	/*
	 * Makes `length` bytes of an open file from byte `at` on zeros, and gives their room on
	 * the host's disk back. The file stays as long as it is. The host gives room back in
	 * pieces of its own size, 64 KiB at most. Returns that size on a host that keeps the room of a
	 * piece until one call clears the whole of it, however many cleared parts of it, and 0 on others.
	 */
	long (*file_clear)(unsigned long open, unsigned long at, unsigned long length);
	/*
	 * Nanoseconds since 1970 began, in UTC, by the clock the host shows its user, or 0 when
	 * that is set before then. Unlike `clock` it moves when the host's clock is set.
	 */
	unsigned long (*wall_clock)(void);
	/*
	 * Which parts of the kernel's memory the host has ready: a bit for each 64 KiB, or NULL on
	 * a host that has all of it ready. memory_commit has the host make `length` bytes from
	 * byte `at` ready, and sets their bits, or returns 0 when it has no memory for some of them. The
	 * kernel does so for what it allocates. A touch of a part that is not ready works too while the
	 * host has memory, but the host reports it on the stack the touch is made on, and takes up to
	 * 12 KiB there.
	 */
	const unsigned long *memory_ready;
	unsigned long (*memory_commit)(unsigned long at, unsigned long length);
	/*
	 * Connections to programs of the host. link_name puts what the guest calls program `index`,
	 * counted from 0, in `name` and returns its length, at most `capacity`, or 0 when there is
	 * no such program. link_open begins a connection to the one of that name and returns the
	 * connection's number, or -ENOENT; link_state says what it is in (HOSTED_LINK_*). link_space says where bytes to be sent go and how many, and link_sent
	 * that so many are there; link_waiting where those that came are, and link_taken that so
	 * many are not needed any more. One caller at a time does either. link_end has the host's
	 * program see the end after what was sent, and link_close that and gives up the number. The
	 * host sets HOSTED_IRQ_LINK in the first processor's word when connections are in another
	 * state, and link_news takes their numbers, up to `capacity`, and returns how many.
	 * None of these waits.
	 */
	unsigned long (*link_name)(unsigned long index, char *name, unsigned long capacity);
	long (*link_open)(const char *name, unsigned long length);
	unsigned long (*link_state)(unsigned long link);
	void *(*link_space)(unsigned long link, unsigned long *length);
	void (*link_sent)(unsigned long link, unsigned long length);
	const void *(*link_waiting)(unsigned long link, unsigned long *length);
	void (*link_taken)(unsigned long link, unsigned long length);
	void (*link_end)(unsigned long link);
	void (*link_close)(unsigned long link);
	unsigned long (*link_news)(unsigned long *links, unsigned long capacity);
	/*
	 * Connections that leave the computer. socket_connect begins a TCP connection to `to`, from
	 * the address `from` unless that is NULL, and returns its number as link_open does, or a
	 * negative error number. The socket is the host's own and one of the process of the guest
	 * thread `thread`, which waits for the calling task: to the host that process reaches the
	 * network with it. socket_here writes this side's address once the connection is made.
	 *
	 * link_error says why a connection ended that did not end well, as a positive error number,
	 * and 0 from then on. link_counts says how many bytes came and were not taken, and how many
	 * were sent and have not gone. link_finish has the other side see the end after what was
	 * sent, and bytes still come. link_set sets one of HOSTED_SOCKET_*. None of these waits.
	 *
	 * The process makes the socket before (socket_get). While the thread has none of the kind that
	 * the call takes, the call does nothing and returns -(HOSTED_SOCKET_WANTED + the kind), which
	 * is no error number. So do datagram_open, socket_bind, socket_listen, socket_accept, echo_open
	 * and echo_send, which take one as well, and datagram_send, datagram_peer and datagram_group, which
	 * do where the guest's socket is one of the host's at each address. Such a one takes several in one
	 * call, and says how many.
	 */
	long (*socket_connect)(unsigned long thread, const struct hosted_address *from, const struct hosted_address *to);
	long (*socket_here)(unsigned long link, struct hosted_address *here);
	long (*link_error)(unsigned long link);
	void (*link_counts)(unsigned long link, unsigned long *came, unsigned long *waits);
	void (*link_finish)(unsigned long link);
	void (*link_set)(unsigned long link, unsigned long which, unsigned long value);
	/*
	 * Datagrams that leave the computer. datagram_open gets a socket as socket_connect does,
	 * at the address `at`, and returns a number as for a connection, or a negative error
	 * number. The host chooses the port when `at` has none. `wanted` is of HOSTED_DATAGRAM_*.
	 * With HOSTED_DATAGRAM_SERVES a rule may say who reaches it at localhost (localhost): then
	 * socket_user, socket_program and socket_listen are called for it once, in that order, and `at`
	 * may be an address of localhost.
	 * socket_here says its address, link_state says HOSTED_LINK_SPACE while the host takes datagrams, link_set and
	 * link_close are as for a connection, and the same interrupt tells of news.
	 *
	 * datagram_peer has datagrams come from one address alone and go there, or from anyone
	 * again with NULL. datagram_send sends one, to the peer when `to` is NULL; -EAGAIN while
	 * the host takes none. datagram_receive takes the next and returns its length, or a negative
	 * error number. Only a call that returned -EAGAIN has the interrupt tell of the next one.
	 *
	 * `thread` is the guest thread that calls, whose process may be asked for sockets of the host's
	 * meanwhile, or 0.
	 */
	long (*datagram_open)(unsigned long thread, const struct hosted_address *at, unsigned long wanted);
	long (*datagram_peer)(unsigned long thread, unsigned long link, const struct hosted_address *to);
	long (*datagram_send)(unsigned long thread, unsigned long link, const struct hosted_address *to, const void *bytes, unsigned long length);
	long (*datagram_receive)(unsigned long link, void *to, unsigned long room, struct hosted_address *from);
	/*
	 * Connections that come in. socket_bind takes the address `at` of the host for a socket of
	 * the process as socket_connect does, with a port the host chooses when it has none, and
	 * returns a number as for a connection, or a negative error number. With `ipv6_alone` the
	 * address that stands for all is not for IPv4 as well. socket_here says the address.
	 * socket_listen lets others connect to it, and the host keeps so many of them.
	 *
	 * link_state says HOSTED_LINK_BYTES while one waits, and the interrupt tells of it.
	 * socket_accept returns its number, a connection's like any other, and writes whose it is.
	 * -EAGAIN when there is none, and -ECONNABORTED when it left again. link_close gives
	 * the address up.
	 */
	long (*socket_bind)(unsigned long thread, const struct hosted_address *at, unsigned long ipv6_alone);
	long (*socket_listen)(unsigned long thread, unsigned long place, unsigned long backlog);
	long (*socket_accept)(unsigned long thread, unsigned long place, struct hosted_address *from);
	/*
	 * The addresses of the host, those it would rather reach the internet by first: as many as
	 * there is `room` for in `to`. Returns how many there are. The host sets HOSTED_IRQ_NETWORK
	 * in the first processor's word when there are others. It waits for no guest process. The kernel
	 * asks sockets_wanted then.
	 */
	unsigned long (*networks)(struct hosted_network *to, unsigned long room);
	/*
	 * The socket for datagrams hears what is sent to the group at the address `group`, on the
	 * host's network of its `scope`, or not any more with `join` 0. 0, or a negative error
	 * number. `thread` is as for datagram_peer.
	 */
	long (*datagram_group)(unsigned long thread, unsigned long link, const struct hosted_address *group, unsigned long join);
	/*
	 * Names are answered by the host, which is asked by the process of the guest thread
	 * `thread`, any one there is. Returns a number as link_open does, for a connection that is
	 * made already, or a negative error number. A DNS message goes over it as over TCP, behind
	 * its length in two bytes, and its answer comes back so: one a program takes in a datagram,
	 * with `datagrams`. The end comes without one when there is no answer.
	 */
	long (*names_open)(unsigned long thread, unsigned long datagrams);
	/*
	 * A connection to the proxy that the process of the guest thread `thread` is, any one
	 * there is, for a program of the guest. Returns a number as link_open does, for a connection
	 * that is made already, or a negative error number. Once the beginning of a request has
	 * been sent over it (a CONNECT, or a request for a whole address), the process finds the
	 * way there as the host's settings have it, and the connection goes there from then on.
	 */
	long (*proxy_open)(unsigned long thread);
	/*
	 * Echo requests of ICMP (IPv4) or ICMPv6 (`ipv6`), which the process of the guest thread
	 * `thread` sends to the host, any one there is. echo_open returns a number as for a
	 * connection, or a negative error number; link_close is as for one, and the same interrupt
	 * tells of news. echo_send sends `length` bytes after the request's header, as `echo` says,
	 * for the guest thread `thread`, whose process opens the host another handle for the socket
	 * when there is to be one: 0, or a negative error number. echo_receive takes what came
	 * back for one into `echo`, and the bytes of an answer into `to`: their length, or a
	 * negative error number. -EAGAIN when nothing is there; only such a call has the interrupt
	 * tell of the next one.
	 */
	long (*echo_open)(unsigned long thread, unsigned long ipv6);
	long (*echo_send)(unsigned long link, unsigned long thread, const struct hosted_echo *echo, const void *bytes, unsigned long length);
	long (*echo_receive)(unsigned long link, struct hosted_echo *echo, void *to, unsigned long room);
	/*
	 * The bytes of a page that one process alone uses, where the host keeps them: in that
	 * process's memory (page_owners). page_reach reads (`write` 0) or writes `length` bytes
	 * at `bytes`, of the kernel's own, from byte `at` of the kernel's memory. It says how many it
	 * did, the first ones, which end with a page when they are not all of them.
	 * page_copy puts a copy of the page at `from` into the page at `to`, which the kernel just
	 * took for the process of the guest thread `thread` alone, in that process's memory: `to` is
	 * its own from then on. With `thread` 0 the copy is for the process whose own page `from`
	 * is (the kernel moves the page), and it returns 1. Both return 0 when the host did not, and the
	 * kernel brings the page and does it itself. Either may be called with any lock held.
	 */
	unsigned long (*page_reach)(unsigned long at, void *bytes, unsigned long length, unsigned long write);
	unsigned long (*page_copy)(unsigned long to, unsigned long from, unsigned long thread);
	/*
	 * page_copy_for is page_copy for the address space `space` (mm->context.space), whose
	 * process does not run now: the child of a fork. The host keeps a copy for a space with no
	 * process yet in mind, and moves it into that process's memory when the process starts;
	 * it returns 0 then, and the kernel makes the copy itself.
	 */
	unsigned long (*page_copy_for)(unsigned long to, unsigned long from, unsigned long space);
	/*
	 * A futex's atomic operation on the word at `address` of the process of the guest thread
	 * `thread`, which waits in the kernel: done by that thread, in the process's own memory,
	 * where a word of a page that is the process's own is. `op` is a FUTEX_OP_* with `operand`,
	 * or HOSTED_WORD_CMPXCHG, which writes `operand` where the word held `expected`. Returns
	 * what the word held before, with bit 32 set; 0 when the thread did not, or the host asks no
	 * thread because the program's own code could keep it from answering, and the kernel
	 * brings the page and does it itself.
	 */
	unsigned long (*user_word)(unsigned long thread, unsigned long address, unsigned long op, unsigned long operand, unsigned long expected);
	/*
	 * The page at `at`, whose bytes are in the kernel's memory, goes into the memory of the
	 * process of the address space `space`, the only one that maps it, at `address`: the kernel
	 * took it to use it and is done. No table maps it meanwhile (a migration entry stands in
	 * for it) and its count is frozen, so nothing touches it while the host waits for the
	 * process to copy it. 0 when the host did not, and the page stays where it is.
	 */
	unsigned long (*page_home)(unsigned long at, unsigned long space, unsigned long address);
	/*
	 * The piece of the kernel's memory at `at` (HOSTED_PIECE_SHIFT) holds pages of the process
	 * of the address space `space` alone, which only that process and the kernel map: the
	 * host counts it as that process's own while no other process was given it. With `space`
	 * 0 it does not any more.
	 */
	void (*piece_own)(unsigned long at, unsigned long space);
	/*
	 * Memory that a connection's two sides both map. link_share has the host map the `count`
	 * pieces of HOSTED_SHARE_PIECE bytes at the physical addresses in `pieces`, one after the
	 * other, for the program of the host that serves connection `link`. 0, or a negative error
	 * number: -EOPNOTSUPP for a program that runs elsewhere and maps nothing of the kernel's. The
	 * pieces are the host's from then on, until it lets go of them: link_shares_gone then puts
	 * `cookie`, as link_share was given it, among those it returns, up to `capacity`, and the
	 * kernel may free the pieces. The host sets HOSTED_IRQ_LINK when there are any.
	 */
	long (*link_share)(unsigned long link, const unsigned long *pieces, unsigned long count, unsigned long cookie);
	unsigned long (*link_shares_gone)(unsigned long *cookies, unsigned long capacity);
	/*
	 * The key of the writable disk `name` (hosted_disk_writable=), HOSTED_DISK_KEY bytes the host
	 * was given for it, put at `key`: 0, or -ENOENT for a disk the host has no key for. The host
	 * forgets the key once it gave it.
	 */
	long (*disk_key)(const char *name, unsigned long length, void *key);
	/*
	 * Where a processor that runs the kernel's own code with interrupts on goes when one waits
	 * for it (kernel/interrupt.S). The host turns its interrupts off, writes the flags and the
	 * address it was at below its stack pointer and its registers as a struct pt_regs below
	 * those, and has it go on at `entry` with the stack pointer at that record. From `on`, the
	 * processor takes interrupts again; `out`, `flags` and `ret` are its last three
	 * instructions. A processor at one of those is not given a second record. The kernel says
	 * it once, before it first takes interrupts.
	 *
	 * On ARM64 the host writes the address 16 bytes below the stack pointer and the record,
	 * with the condition flags in pstate, below that. `out` and `flags` are the same
	 * instruction, from which the address to go on at is still 16 bytes below the stack pointer;
	 * at `ret` it is in x15.
	 */
	void (*interrupt_entry)(unsigned long entry, unsigned long on, unsigned long out, unsigned long flags, unsigned long ret);
	/*
	 * The debug registers of the guest thread `thread`, as the HOSTED_DEBUG_WORDS words at
	 * `registers`: on x86-64 DR0 to DR3, the addresses of its four breakpoints, and DR7, which
	 * of them are on and what each watches; on ARM64 64 words, each breakpoint's value and
	 * control register (DBGBVR<n>_EL1, DBGBCR<n>_EL1) for sixteen, then each watchpoint's
	 * (DBGWVR<n>_EL1, DBGWCR<n>_EL1) for sixteen, in pairs, with those the processor does not
	 * have at 0. The thread has them from its next run on, wherever it runs, and
	 * a thread starts with none. Returns 0, with the thread as it was, when the thread is gone
	 * or its processor does not take the values.
	 */
	unsigned long (*guest_debug)(unsigned long thread, const unsigned long *registers);
	/*
	 * Whether a program of the host is there for the guest to connect to, as far as the host
	 * knows: link_presence says it of program `index`, counted as link_name counts, in a word
	 * whose bit 0 is set while the host takes the program as listening, and whose bits above
	 * count how often it went away. It goes away when a connection to it ends from its side or
	 * is not taken, and is there again when it says it listens again or takes a connection. A
	 * program that runs in this process is always there. link_presence_news takes which
	 * programs' word changed since it was last called: a bit for each by its place, the last
	 * bit for all from there on. The host sets HOSTED_IRQ_LINK when there are any.
	 */
	unsigned long (*link_presence)(unsigned long index);
	unsigned long (*link_presence_news)(void);
	/*
	 * Whether the host's kernel carries out some calls of guest processes itself, once this
	 * kernel checked what they use (a host whose kernel is Linux): 1, or 0 where every call of a
	 * guest process comes here. With 0 the kernel makes none of the pass_ calls below.
	 */
	unsigned long passes;
	/*
	 * The process of guest thread `thread` holds the host's file behind `open` (file_open) at its
	 * descriptor `fd` too, and the host's kernel carries out the calls on it that `rights`
	 * (HOSTED_PASS_*) name, from before the thread runs on. 0, or a negative error number, and
	 * then no call on the descriptor passes.
	 */
	long (*pass_file)(unsigned long thread, unsigned long fd, unsigned long open, unsigned long rights);
	/*
	 * The calls on descriptor `fd` of the process of address space `space` that the host's
	 * kernel carries out from now on: `rights` names them, 0 none. Rights taken away are gone
	 * before this returns, whatever the process's threads are doing.
	 */
	void (*pass_rights)(unsigned long space, unsigned long fd, unsigned long rights);
	/*
	 * The process of guest thread `thread` closes its descriptor `fd` on the host, before the
	 * thread runs on. Its rights were taken away first (pass_rights).
	 */
	void (*pass_close)(unsigned long thread, unsigned long fd);
	/*
	 * The device request `command` on descriptor `fd` of the process of address space `space`,
	 * which has HOSTED_PASS_IOCTL, passes from now on. 0 when the host keeps no more requests for
	 * the process, and the request goes on coming here.
	 */
	unsigned long (*pass_command)(unsigned long space, unsigned long fd, unsigned long command);
	/*
	 * Which calls that may pass the classic BPF program `program`, `length` instructions of 8
	 * bytes as a seccomp filter has them, does not let through whatever their arguments: a bit
	 * for each by its number, in HOSTED_NARROWED_WORDS words at `narrowed`. Returns 1 when that is
	 * all of them, or when the host cannot tell.
	 */
	unsigned long (*pass_judge)(const unsigned long *program, unsigned long length, unsigned long *narrowed);
	/*
	 * Guest thread `thread`, and with `all_threads` every thread of its process, sends the calls
	 * `narrowed` names (HOSTED_NARROWED_WORDS words, as pass_judge says them), and those `ways`
	 * names (HOSTED_NARROW_*), to this kernel from before it runs on. A thread never sends fewer
	 * than it did. Those of the other threads whose code runs are taken out of it, and space_wait says when
	 * they are.
	 */
	void (*pass_narrow)(unsigned long thread, const unsigned long *narrowed, unsigned long ways, unsigned long all_threads);
	/*
	 * How many pages of its own the host has in each guest process, and in it for each thread, 0
	 * for none: where the host's kernel carries out some of a process's calls (passes), the code
	 * that hands its other calls here runs in the process itself, at its addresses. The kernel sets
	 * them aside in the process's memory map, gives the process nothing there, and shows them as
	 * [host] in /proc/<pid>/maps. The host keeps its own pages there whatever space_unmap names.
	 */
	unsigned long host_pages;
	unsigned long host_thread_pages;
	/*
	 * The host's pages of the process of address space `space` are at `address` from now on: in
	 * every program of the process, and in a space made by fork where its maker has them.
	 */
	void (*space_host)(unsigned long space, unsigned long address);
	/*
	 * The host's pages of guest thread `thread` are at `address`, from before it first runs. 1 when
	 * the thread only begins with that: nothing is asked of it then until guest_run says that it is
	 * there, before any of its code runs, with HOSTED_LEFT_AWAY while it is not and then with
	 * HOSTED_LEFT_INTERRUPT. 0 otherwise.
	 */
	unsigned long (*guest_host_pages)(unsigned long thread, unsigned long address);
	/*
	 * The memory of the host as the guest's programs have it: the host counts the memory of the
	 * kernel's process and of every guest process together. Writes, in bytes, all there is (less
	 * where the host's user set a limit), what is free, what a program could have and what they
	 * use, 4 words at `figures`. 1, or 0 when the host tells none and the kernel's own stand.
	 */
	unsigned long (*memory_figures)(unsigned long *figures);
	/*
	 * How long the guest's programs stalled for memory, as /proc/pressure/memory says it: up to
	 * `room` bytes at `to`. How many bytes.
	 */
	unsigned long (*pressure_read)(char *to, unsigned long room);
	/*
	 * Has the host tell when programs stalled for memory `stall` microseconds within a window of
	 * `window`, some of them or, with `full`, all at once. The watch's number, or a negative error
	 * number. The host sets HOSTED_IRQ_PRESSURE in the first processor's word when one fired.
	 */
	long (*pressure_watch)(unsigned long full, unsigned long stall, unsigned long window);
	void (*pressure_unwatch)(unsigned long watch);
	/*
	 * The watches that fired since the kernel last asked, as many as `capacity` at `watches`. How
	 * many; those left over come with the next call. HOSTED_PRESSURE_SHORT among them is no program's:
	 * the host's memory began to be short, which it says once each time.
	 */
	unsigned long (*pressure_news)(unsigned long *watches, unsigned long capacity);
	/*
	 * The host's GPU render nodes that guest processes may use: the minor number of each, as many
	 * as `capacity` at `minors`. How many there are; none where the host's kernel does not carry
	 * out calls of guest processes.
	 */
	unsigned long (*device_find)(unsigned long *minors, unsigned long capacity);
	/*
	 * Opens the host's render node of minor number `minor` for a guest process. The host's number
	 * for the open file, below 2^31, or a negative error number.
	 */
	long (*device_open)(unsigned long minor);
	/* The host forgets its open file or shared object `object`. */
	void (*device_close)(unsigned long object);
	/*
	 * Carries out the device request `command` on the host's open file or shared object `object`,
	 * with its argument of `length` bytes at `argument`, which it reads and writes. A request that
	 * takes a descriptor has the host's number of an object at byte `taken` of the argument; one
	 * that makes a descriptor has the host's number of the object it made at byte `made` after
	 * it; each u64 max where the request has none. The request's result, or a negative error
	 * number.
	 */
	long (*device_command)(unsigned long object, unsigned long command, void *argument, unsigned long length, unsigned long taken, unsigned long made);
	/* As pass_file, for the host's open file or shared object `object`. */
	long (*pass_device)(unsigned long thread, unsigned long fd, unsigned long object, unsigned long rights);
	/*
	 * The process of guest thread `thread` maps `length` bytes of the host's open file or shared
	 * object `object` from `offset` at its `address`, shared, with `access` (HOSTED_ACCESS_*), as
	 * the host's kernel maps that file. The kernel maps no page of its own there. 0, or a negative
	 * error number.
	 */
	long (*device_map)(unsigned long thread, unsigned long address, unsigned long length, unsigned long object, unsigned long offset, unsigned long access);
	/* Moves the position in `object` as lseek. The new position, or a negative error number. */
	long (*device_seek)(unsigned long object, long offset, unsigned long whence);
	/*
	 * Where the kernel's process itself has `length` bytes of the host's open file or shared object
	 * `object` from `offset` on, to read, or with `write` to write as well: for one copy between the
	 * kernel and a device's memory a guest process maps, which has no page of the kernel's. 0 when
	 * the host does not map it. It is there until device_window_close, and a touch of it may fault
	 * as a touch of any memory that may not be there does. Both may be called with any lock held.
	 */
	unsigned long (*device_window)(unsigned long object, unsigned long offset, unsigned long length, unsigned long write);
	void (*device_window_close)(unsigned long address, unsigned long length);
	/*
	 * Which of `events` (POLLIN, POLLPRI, POLLOUT) `object` is ready for now. With `watch`, when it
	 * is ready for none, the host also tells once when it is: it sets HOSTED_IRQ_DEVICE in the
	 * first processor's word, and device_news says which.
	 */
	unsigned long (*device_ready)(unsigned long object, unsigned long events, unsigned long watch);
	/*
	 * The objects that became ready since the kernel last asked, as many as `capacity` at
	 * `objects`. How many; those left over come with the next call.
	 */
	unsigned long (*device_news)(unsigned long *objects, unsigned long capacity);
	/*
	 * What the host's processor is, for a kernel of ARM64: its 64 ID registers (op0 3, op1 0,
	 * CRn 0: MIDR_EL1, MPIDR_EL1, REVIDR_EL1, ID_AA64PFR0_EL1 and the rest), each at the place
	 * CRm * 8 + op2 of the words at `ids`, as the processor has them for a program of the host.
	 * What the host cannot learn of the processor, and a register it does not have, is 0.
	 * Returns how many it wrote: 64 on ARM64, 0 on x86-64, whose processor the kernel asks itself.
	 */
	unsigned long (*processor_ids)(unsigned long *ids);
	/*
	 * The kernel wrote the instructions in the `length` bytes at `at`, of its own memory: a
	 * processor runs them from now on, at that address or at another of the same memory, in the
	 * kernel's code or in a guest process's. On ARM64, whose processors do not see their own writes
	 * in the instructions they fetch, the host brings them in, as a program of the host does for
	 * code it wrote; on x86-64 there is nothing to do.
	 */
	void (*code_written)(unsigned long at, unsigned long length);
	/*
	 * The kernel's task `task` is about to wait for guest thread `thread`, which was let go
	 * (HOSTED_LEFT_AWAY). 1 when the thread has asked for something already, or is gone: the task
	 * runs it again at once. Otherwise the host keeps `task` until the thread asks, then sets
	 * HOSTED_IRQ_GUEST in the first processor's word and guests_woken gives `task` once: 0 when it
	 * keeps `task` from now on, 2 when it kept it already.
	 */
	unsigned long (*guest_wait)(unsigned long thread, unsigned long task);
	/*
	 * The kernel wants guest thread `thread`, which was let go, back before it asks by itself: the
	 * host takes it out of its code, or out of a call the host's kernel makes for it, and it asks.
	 */
	void (*guest_take)(unsigned long thread);
	/*
	 * The tasks whose threads asked since the kernel last called, as many as `capacity` at
	 * `tasks`. How many; those left over come with the next call.
	 */
	unsigned long (*guests_woken)(unsigned long *tasks, unsigned long capacity);
	/*
	 * The process of guest thread `thread` holds the host's open file or shared object `object`
	 * among its own descriptors, for a call device_start has the thread make with it. Its number
	 * there, or a negative error number. It is there until device_drop.
	 */
	long (*device_give)(unsigned long thread, unsigned long object);
	/*
	 * Guest thread `thread`, in a system call the kernel carries out, makes the call `number` with
	 * the 6 `arguments` on the host itself, where its argument points into the process's own
	 * memory. 1 when the thread is let go meanwhile: the kernel's task waits for it with guest_wait,
	 * as for a thread the run let go, then takes the result with device_called. 0 when
	 * device_called waits for it itself. A negative error number when the call was not made.
	 */
	long (*device_start)(unsigned long thread, unsigned long number, const unsigned long *arguments);
	/*
	 * What the call device_start had guest thread `thread` make returned, or a negative error
	 * number. Called once the thread asked.
	 */
	long (*device_called)(unsigned long thread);
	/* The process of guest thread `thread` closes its own descriptor `own`. */
	void (*device_drop)(unsigned long thread, unsigned long own);
	/*
	 * The fence that the host's kernel made at descriptor `fd` of the process of guest thread
	 * `thread`, in a call device_start had the thread make, as the host's object: its number, or a
	 * negative error number when it is no fence there. The process closes its descriptor of it.
	 */
	long (*device_fetch)(unsigned long thread, unsigned long fd);
	/*
	 * A new eventfd of the host's, as an object: a sync object signals it for an eventfd of the
	 * guest's. Its number, or a negative error number.
	 */
	long (*device_eventfd)(void);
	/*
	 * The device requests of the open render node `object` whose arguments may hold descriptors
	 * of fences (its driver's submissions), as many as `capacity` at `commands`. How many.
	 */
	unsigned long (*device_fenced)(unsigned long object, unsigned long *commands, unsigned long capacity);
	/*
	 * Where the request `command` on the open render node `object`, with its argument of `length`
	 * bytes at `argument`, holds descriptors of fences: at `spots`, 4 words, the byte of a
	 * descriptor it takes, the byte where it writes one it makes, and the byte of a pointer and the
	 * byte in what it points at where it writes that instead, each u64 max for none. 0 when it holds
	 * none, 1 when the request is made by the guest's process (its argument points into its
	 * memory), 2 when the kernel carries it out with device_command.
	 */
	unsigned long (*device_fences)(unsigned long object, unsigned long command, const void *argument, unsigned long length, unsigned long *spots);
	/*
	 * What the host says of the device behind its render node `minor`, as text of `capacity` bytes
	 * at most at `text`: a line "device <subsystem> <name>" for the device and each it is part of
	 * that a program reads, outermost first, and after each "attr <name> <value>" for its files and
	 * "event <KEY>=<value>" for its uevent. Its length, or a negative error number.
	 */
	long (*device_facts)(unsigned long minor, char *text, unsigned long capacity);
	/*
	 * The pointer authentication keys of guest thread `thread`, for a kernel of ARM64: the ten words
	 * at `keys` are each key low then high, in the order APIA, APIB, APDA, APDB and APGA, and
	 * `enabled` says which of the first four sign and authenticate pointers, a bit each in that
	 * order (PR_PAC_APIAKEY to PR_PAC_APDBKEY). The thread has them from its next run on. 1, or 0
	 * with the thread as it was when the thread is gone or its processor gives a guest thread no
	 * keys of its own; always 0 on x86-64.
	 */
	unsigned long (*guest_keys)(unsigned long thread, const unsigned long *keys, unsigned long enabled);
	/*
	 * The length in bytes of the SVE vector registers a guest thread's code has, for a kernel of
	 * ARM64: one length for every thread. 0 when a guest thread has no SVE, and on x86-64.
	 */
	unsigned long (*guest_vector_length)(void);
	/*
	 * Has the kernel's code in the `len` bytes of its memory from byte `at` be written as the rest of
	 * its memory is: code it frees once it has started, which runs no more. On a host that never lets
	 * memory be written and run at once, whole pages of the host's. 1, or 0 when the host could not.
	 */
	unsigned long (*code_free)(unsigned long at, unsigned long len);
	/*
	 * Whether the host takes the values of guest_debug at all. A host may let no program set
	 * another's: its threads have no breakpoints then. The first call may wait for the host.
	 */
	unsigned long (*breakpoints)(void);
	/*
	 * Whether the calls of guest thread `thread` that the host's kernel carries out itself may be
	 * passed tagged addresses from its next run on, for a kernel of ARM64: 1 for `on`. 1, or 0 when
	 * the thread is gone. The host's kernel may let no program ask for it: it refuses such an address
	 * in a call it carries out then.
	 */
	unsigned long (*pass_tagged)(unsigned long thread, unsigned long on);
	/*
	 * The process of address space `space` has nothing of a device's memory (device_map) at `address`
	 * for `length` bytes any more. No thread of it reaches that memory once space_settle returned.
	 * Until then the memory stays there whatever space_unmap names.
	 */
	void (*device_unmap)(unsigned long space, unsigned long address, unsigned long length);
	/*
	 * How often in a second the processor's own counter counts (x86-64's time stamp counter, ARM64's
	 * virtual counter), where a guest thread's code reads the counter the host does: the kernel and
	 * the guest's programs then read the time from it, and no program asks the kernel. 0 where the
	 * host cannot vouch for that; the time is then read with `clock`.
	 */
	unsigned long counter_frequency;
	/*
	 * How many counts a guest's program waits after it read the counter, before it goes on with the
	 * time: the counter of a process, with what its processor says it is behind, is behind the host's
	 * by no more than that, however the host placed the two, so no other process, and no processor,
	 * then reads an earlier time. 0 where all read one and the same.
	 */
	unsigned long counter_slack;
	/*
	 * What that counter says now, for a kernel of ARM64: the host's processes read theirs at another
	 * offset. A kernel of x86-64 reads the counter itself.
	 */
	unsigned long (*counter)(void);
	/*
	 * Whether the counter may be used now: in the low 32 bits a number for the time since the
	 * computer last slept, which a processor whose counter was looked at since says of itself (TSC_AUX
	 * on x86-64), and HOSTED_COUNTER_RESTS while it may not: while the computer goes to sleep, and
	 * after a sleep whose number was there before. The host sets HOSTED_IRQ_CLOCK in the first
	 * processor's word when it changes.
	 */
	unsigned long (*counter_state)(void);
	/*
	 * The kernel, and with it every program, reads the time with `clock` since it saw `state`, which
	 * has HOSTED_COUNTER_RESTS. The host holds the computer's sleep for this.
	 */
	void (*counter_left)(unsigned long state);
	/*
	 * How many bytes before the end of the host's pages of a process (host_pages) the host's own
	 * function for the time is there, as its vDSO has it: long (*)(clockid_t, struct timespec *). It
	 * gives the time the host's kernel answers a clock_gettime that passes with. 0 where there is
	 * none.
	 */
	unsigned long host_clock;
	/*
	 * Guest thread `thread`, in a system call the kernel carries out, makes the futex call `number`
	 * with the 6 `arguments` on the host itself, in the queues its passed calls wait in and wake. The
	 * argument `place` is to point at the time `until`, 2 words, seconds and nanoseconds on the
	 * host's clock; with `place` 6 the call is made as it is. It returns as device_start does, and
	 * device_called says what the call returned: a negative error number, that of EINTR when
	 * guest_take ended the wait. Only where some calls pass (passes).
	 */
	long (*futex_start)(unsigned long thread, unsigned long number, const unsigned long *arguments, unsigned long place, const unsigned long *until);
	/*
	 * The process of address space `space`, which no thread was opened in yet, begins registered with
	 * the commands of membarrier() in `barriers` (bit n is command 1 << n), as its maker is.
	 */
	void (*space_barriers)(unsigned long space, unsigned long barriers);
	/*
	 * The kernel's memory from byte `at`, `length` bytes of whole pieces of HOSTED_SHARE_PIECE,
	 * is not what it was any more: a program of the host that was given it keeps what is there,
	 * and nothing of the kernel's goes there again. The host has new memory there, zeros, once the
	 * kernel touches it again (memory_ready). Its contents are left as they are, for whoever holds
	 * them still. The kernel calls it before the pages go back to its allocator.
	 */
	void (*memory_retire)(unsigned long at, unsigned long length);
	/*
	 * Memory for what the kernel uses at addresses of its own alone, as the records of its pages: it
	 * is the host process's, in no piece of the kernel's memory. kernel_own makes the `length` bytes
	 * from `address`, between vmalloc_start and vmalloc_end and where nothing is mapped, addresses of
	 * such memory. The kernel calls it once, before it maps anything. No memory is there yet, and the
	 * host sets nothing aside: kernel_commit has `length` bytes from `address` be there, zeros where
	 * they were not. What is there stays there. kernel_free gives back the memory of `length` bytes that
	 * are there, and what is in them with it: they read as zeros then, or as anything they ever were, and
	 * take memory again once they are written. A touch of what was never there works too, with what memory_ready
	 * says of that. Where memory_ready is NULL all of it is there from kernel_own on. Each returns 0
	 * when the host could not.
	 */
	unsigned long (*kernel_own)(unsigned long address, unsigned long length);
	unsigned long (*kernel_commit)(unsigned long address, unsigned long length);
	unsigned long (*kernel_free)(unsigned long address, unsigned long length);
	/*
	 * The kernel read the `length` bytes, whole pages, of a host file that file_show showed at byte
	 * `at` of its memory, and holds none of them for that: the host has them in its cache alone
	 * again. They stay shown, and are the same when they are next touched.
	 */
	void (*file_rest)(unsigned long at, unsigned long length);
	/*
	 * The program reads the `length` bytes, whole pages, of a host file that file_show showed at byte `at`
	 * of the kernel's memory, one after the other, and touches them next: the host reads those it does not have
	 * in its cache from its disk now, many at once. Nothing changes when it does not.
	 */
	void (*file_soon)(unsigned long at, unsigned long length);
	/*
	 * The program that listens at `place`, a number socket_bind returned, is one of the guest's user
	 * `user`: the host says so to who asks which ports the guest's programs listen on. The kernel
	 * calls it before socket_listen.
	 */
	void (*socket_user)(unsigned long place, unsigned long user);
	/*
	 * The host asked what the guest's memory is (HOSTED_IRQ_CENSUS), and the kernel begins to say it:
	 * what it said before counts no more.
	 */
	void (*census_begin)(void);
	/*
	 * A process of the guest: that of the address space `space`, number `pid`, of the user `user`, which
	 * the kernel ends for its memory as readily as `adjustment` says (oom_score_adj), and its `name`,
	 * `length` bytes, the first word of its command line as it is now.
	 */
	void (*census_process)(unsigned long space, unsigned long pid, unsigned long user, long adjustment, const char *name, unsigned long length);
	/*
	 * Writes to `pages` where the next pages from byte `from` on are, at most `room` of them and in
	 * order, whose bytes are in the memory of a process (page_owners), and returns how many. With fewer
	 * than `room` there are no more.
	 */
	unsigned long (*census_owned)(unsigned long from, unsigned long *pages, unsigned long room);
	/*
	 * That was all. `figures` is `count` words, what the kernel uses its memory for in KiB, in the order
	 * of mm/census.c, or NULL when it could not count.
	 */
	void (*census_done)(const unsigned long *figures, unsigned long count);
	/*
	 * Address space `space` is of a process that is now `state` to the user: HOSTED_STATE_FRONT, as each
	 * begins, or another HOSTED_STATE_*. The host gives its process the priority
	 * that goes with it. The kernel calls it once for each change, also before the process has a
	 * thread, and holds locks meanwhile: the host only sets it.
	 */
	void (*space_state)(unsigned long space, unsigned long state);
	/*
	 * Whether the guest's programs are to rest now: 1 or 0. The host sets HOSTED_IRQ_FREEZE in the first
	 * processor's word when it changes.
	 */
	unsigned long (*frozen)(void);
	/*
	 * The kernel is done with the `length` bytes, whole pages, of its memory at byte `at`, which
	 * guest processes have in theirs: they are not to count as the kernel's process's. What is in
	 * them stays, and the kernel has them again as it next touches them.
	 */
	void (*page_rest)(unsigned long at, unsigned long length);
	/*
	 * Where the memory for the programs' last lines is (struct hosted_last_lines), which the program that
	 * started the kernel's process holds too. 0 without any.
	 */
	unsigned long last_lines;
	/*
	 * The entries at `page_owners` are there by the part, each of which speaks of 1 <<
	 * `page_owners_shift` bytes of the kernel's memory. `page_owners_there` has a byte for each part,
	 * 1 for one that is there. The pages that any other speaks of are the kernel's, and nobody touches
	 * their entries, so that the host needs no memory for them. HOSTED_OWNERS_HELD is one the host had
	 * no memory for as device_holds spoke of a page in it: each of its pages counts as held then.
	 *
	 * page_owners_ready has the part of the page at `at` be there, and returns 0 when the host has
	 * no memory for it. The parts that speak of nothing but the `length` bytes from `at`, which are
	 * free and stay so meanwhile, go in two steps: page_owners_leave has them be there no more for who
	 * looks from then on, and returns how many it was. page_owners_free lets go of their memory, once
	 * nobody of the kernel is at an entry that was there when it looked.
	 */
	unsigned long page_owners_shift;
	const unsigned char *page_owners_there;
	unsigned long (*page_owners_ready)(unsigned long at);
	unsigned long (*page_owners_leave)(unsigned long at, unsigned long length);
	void (*page_owners_free)(unsigned long at, unsigned long length);
	/*
	 * A run of the host's pages (host_thread_pages) that a thread of address space `space` had, closed
	 * with guest_close since, and where nothing of the host's is any more: its address, once, or 0 for
	 * none. The addresses of a closed thread's run stay the host's until it is said here. The host
	 * thread leaves them by itself, and nobody waits for that.
	 */
	unsigned long (*guest_pages_free)(unsigned long space);
	/*
	 * Whether the host would have `length` bytes more for the guest now: 0 when it has not, 1 when it
	 * has, 2 when it has not but a guest process that the kernel let go of has not ended yet, whose
	 * memory comes then. It finds out by asking for them, so what the host's paging file can still
	 * grow by counts. After a refusal (memory_commit, kernel_commit, or 0 or 2 here) the host sets
	 * HOSTED_IRQ_ROOM in the first processor's word whenever a guest process is gone.
	 *
	 * memory_ended says that the kernel ended the program `pid` for want of memory, whose
	 * oom_score_adj is `adj`, and which is called the `length` bytes at `name`: the user can be told
	 * why it closed.
	 */
	unsigned long (*memory_room)(unsigned long length);
	void (*memory_ended)(unsigned long pid, long adj, const char *name, unsigned long length);
	/*
	 * The number of the host's group of processors that the kernel's processor `processor` runs in, below
	 * 65536: 0 for each where the host puts its processors in no groups.
	 */
	unsigned int (*processor_group)(unsigned int processor);
	/*
	 * Gives the program that serves connection `link` the host's own descriptor of the GPU's object
	 * `object`, with the `length` bytes at `bytes`, in one piece after everything sent before. 0, or a
	 * negative error number: -EAGAIN while what was sent before is not on its way, after which the host
	 * sets HOSTED_IRQ_LINK and names the connection in link_news once it is; -EOPNOTSUPP for a program
	 * or a host that takes no descriptor.
	 */
	long (*link_give)(unsigned long link, unsigned long object, const void *bytes, unsigned long length);
	/*
	 * Memory of a guest's program that a program of the host elsewhere uses where it is. link_lend
	 * has the program that serves connection `link` have the `count` pages at the physical addresses
	 * in `pages`, which the guest's program has one after the other from `address` on, and which the
	 * kernel keeps pinned. Only the program that was told the 2 words at `key` is reached with them.
	 * 0, or a negative error number: -EOPNOTSUPP for a program or a host that borrows no memory. The
	 * pages are the program's too from then on, until it lets go of them or ends: link_shares_gone
	 * then gives `cookie`. When the program cannot be reached with them, link_shares_gone gives it
	 * as well, and the connection ends.
	 */
	long (*link_lend)(unsigned long link, unsigned long address, const unsigned long *pages, unsigned long count, const unsigned long *key, unsigned long cookie);
	/*
	 * The nodes of the host's that are no render nodes and that guest processes may use, those of
	 * NVIDIA's driver, as text of `capacity` bytes at most at `text`: a line with the driver's
	 * major version, then for each node a line "<number> <module> <minor> <access> <name>": what
	 * device_open takes for it, the driver's module as /proc/devices names it, its minor number
	 * there, its access in octal, and its path under /dev. The text's length, 0 where there is no
	 * such driver, or a negative error number.
	 */
	long (*device_others)(char *text, unsigned long capacity);
	/*
	 * What that driver says of itself in its file `index` under /proc/driver/nvidia, as text of
	 * `capacity` bytes at most at `text`: a line with the file's path there, then the file. The
	 * text's length, or a negative error number: -ENOENT after the last file.
	 */
	long (*device_note)(unsigned long index, char *text, unsigned long capacity);
	/*
	 * Reads (`write` 0) or writes `length` bytes at `bytes` from `address` of the process of `space`,
	 * in a range device_map mapped there, where device_window gives nothing: a driver that has its
	 * memory for the process that mapped it alone. 1, or 0 when the host did not.
	 */
	unsigned long (*device_reach)(unsigned long space, unsigned long address, void *bytes, unsigned long length, unsigned long write);
	/*
	 * The process of `space` has a driver of the host's use memory by its address, and the driver may
	 * hold more of the process's memory than the kernel knows of, for longer. Said before the first
	 * such request; what the process is given from then on counts too. The `pages` pages at the
	 * physical address `at`, which may be none, are some it has already. The entry of each such page
	 * of the kernel's memory says HOSTED_PAGE_HELD, and page_drop then has what the driver holds leave
	 * the kernel's memory before it returns: the page is another one of the host's from then on.
	 */
	void (*device_holds)(unsigned long space, unsigned long at, unsigned long pages);
	/*
	 * What guest_ran would write at `times` by now for guest thread `thread`, which was let go, also
	 * while it runs on. It takes nothing, and never says more than guest_ran does later. Both are 0 for
	 * a thread that is not away. Only where some calls pass (passes).
	 */
	void (*guest_runs)(unsigned long thread, unsigned long *times);
	/*
	 * The process of `space` may not write what it has in the `pages` pages from `guest` any more.
	 * Every page stays where it is, and none comes where none is. A process that forks has this for
	 * its own pages, wherever each of them lies.
	 */
	void (*space_read_only)(unsigned long space, unsigned long guest, unsigned long pages);
	/*
	 * The nanoseconds guest thread `thread`, which was let go and asked, ran since the kernel last
	 * called, as the host counted them: at `times` those in its own code, then those in the host's
	 * kernel. No processor of the kernel's was with the thread, so no tick found it.
	 */
	void (*guest_ran)(unsigned long thread, unsigned long *times);
	/*
	 * The nanoseconds that the host process of guest thread `thread` ran on the host's processors
	 * until now, all its threads together, as the host counts them: 0 when it is gone. Only where
	 * some calls pass (passes).
	 */
	unsigned long (*guest_clock)(unsigned long thread);
	/*
	 * Has the host set HOSTED_IRQ_GUEST in the first processor's word, and guests_rung give `owner`,
	 * once the host process of guest thread `thread` ran for `at` nanoseconds (guest_clock). It does
	 * so once, and in place of what was asked for `owner` and that process before. With 0 for `at`
	 * it does nothing for `owner` any more. 0, or a negative error number, and then it says nothing.
	 * Only where some calls pass (passes).
	 */
	long (*guest_alarm)(unsigned long thread, unsigned long owner, unsigned long at);
	/*
	 * The owners guest_alarm named whose time came since the kernel last called, as many as
	 * `capacity` at `owners`. How many; those left over come with the next call.
	 */
	unsigned long (*guests_rung)(unsigned long *owners, unsigned long capacity);
	/*
	 * Writes a byte to `held` for each of the `pages` pages of the kernel's memory from byte `at`: 1 when
	 * the host has it in memory for the kernel's process, or for one of the guest's as they said when the
	 * host asked for the census, 0 when nobody touched it since the host gave it,
	 * or the bytes of the page are in the memory of the process that uses it. It touches none of them.
	 */
	void (*memory_held)(unsigned long at, unsigned long pages, void *held);
	/*
	 * Keeps room on the host's disk for what an open file has none for in the `length` bytes from
	 * byte `at` on, which are within the file. What it holds there is as before, and nobody
	 * else may write there meanwhile.
	 */
	long (*file_fill)(unsigned long open, unsigned long at, unsigned long length);
	/*
	 * Says that `length` bytes of an open file are about to be written at byte `at`, past byte `from`,
	 * up to which the file held something. Nothing is written between the two, and the host's disk
	 * has no room for that part. Nobody else writes after `from` until it returns, and the file may be
	 * longer then.
	 */
	long (*file_skip)(unsigned long open, unsigned long from, unsigned long at, unsigned long length);
	/*
	 * The queues of spaces that space_close returned 0 for whose processes are gone since the kernel last
	 * called, by the byte of its memory each begins at (`queue_at` of space_open), as many as `capacity`
	 * at `queues`. How many; those left over come with the next call. The host sets HOSTED_IRQ_QUEUE in
	 * the first processor's word when there are any.
	 */
	unsigned long (*queues_free)(unsigned long *queues, unsigned long capacity);
	/*
	 * Finds the first part of the `length` bytes from byte `at` of an open file that the host's disk has no
	 * room for: a hole, or what is past the file's end. Returns where it begins, and writes where it
	 * ends to `past`: the end of what was asked about, both, when there is none. The host may count what
	 * is beside a hole in pieces of its own size as not in it.
	 */
	long (*file_hole)(unsigned long open, unsigned long at, unsigned long length, unsigned long *past);
	/*
	 * Writes at `text` what the host's thread of `processor` is with and which interrupts wait for it, in
	 * words, for a report of a processor that does not take them. How many bytes, `capacity` at most. It
	 * waits for nothing that processor may hold.
	 */
	unsigned long (*processor_doing)(unsigned long processor, char *text, unsigned long capacity);
	/*
	 * Has the process of the guest thread `thread`, which waits for the calling task, make a socket of
	 * this kind (HOSTED_SOCKET_IPV6 and those after it), or as many as the kind says, for the thread's
	 * next call that takes them. 0
	 * once it is there. 1 when the thread is let go to make it: the kernel's task waits for it with
	 * guest_wait, and calls this again then, as often as it says 1. The process is the program's own,
	 * and may never answer. A negative error number when there is none. One that no call took is closed
	 * when the thread goes on.
	 */
	long (*socket_get)(unsigned long thread, unsigned long kind);
	/*
	 * The kernel's task `task` waits for guest thread `thread` no more, though it asked for nothing: the
	 * task is killed. 1 when the host kept the task until now, which guests_woken does not give then,
	 * and 0 when it did not, or gives it.
	 */
	unsigned long (*guest_unwait)(unsigned long thread, unsigned long task);
	/*
	 * The sockets of the guest's for which a process is to make another of the host's, as many as
	 * `capacity` at `links`: the computer has a new address, and the socket has a socket of the host's
	 * for each (socket_bind, datagram_open). How many; it is called again when that was all there is
	 * room for. The host sets HOSTED_IRQ_NETWORK when there are any after the process that was asked
	 * ended.
	 */
	unsigned long (*sockets_wanted)(unsigned long *links, unsigned long capacity);
	/*
	 * The process of the guest thread `thread`, any one there is, which the kernel knows by `process`,
	 * makes what the socket `link` wants: a program there has it open. Each such process is named, as one
	 * may never answer. This does not wait for it. 0, or -ESRCH when the process is gone.
	 */
	long (*socket_adopt)(unsigned long thread, unsigned long process, unsigned long link);
	/*
	 * Whether a rule of the host's says which of the guest's servers its programs reach at localhost: 1
	 * or 0. With 1 the kernel calls socket_bind, socket_user and socket_listen also for a socket that
	 * listens at 127.0.0.1 or ::1 alone, one after the other. When one of them returns an error for such
	 * a socket, it listens for the guest alone. The same goes for a socket for datagrams whose program
	 * chose the port, with datagram_open and HOSTED_DATAGRAM_SERVES in place of socket_bind.
	 */
	unsigned long localhost;
	/*
	 * The program that listens at `place` is called `program`, `length` bytes, by the kernel, and is in
	 * the control group `group`, `group_length` bytes, right below the root: none of them for one in the
	 * root itself. Where the guest is several systems that share the kernel, each has such a group, and
	 * the user alone (socket_user) does not tell them apart. The kernel calls it before socket_listen.
	 */
	void (*socket_program)(unsigned long place, const char *group, unsigned long group_length, const char *program, unsigned long length);
	/*
	 * The process of `space`, which has no process on the host yet, goes by `name`, `length` bytes that
	 * whoever made it gave. 0 when the host knows which program it runs such a process from, and
	 * guest_open does so then. 1 while it asks for that: it sets HOSTED_IRQ_PROGRAM in the first
	 * processor's word once it knows, and this is called again. A name the host has no program for is no
	 * error: the process runs from the program every other one runs from.
	 */
	unsigned long (*space_program)(unsigned long space, const char *name, unsigned long length);
	/*
	 * The process of the new `space` is to have a process of its own on the host, which guest_open asks
	 * for later. The program of the space `maker` makes it, and it goes by `name`, `length` bytes, none
	 * for one without a name. The host may start that process from now on, while the kernel does the
	 * rest. 1 when it also has one for the next that `maker` makes: the kernel calls space_waits then.
	 * `maker` is 0 for a new program of a process that is there already and cannot go on in the host's.
	 */
	unsigned long (*space_begins)(unsigned long space, unsigned long maker, const char *name, unsigned long length);
	/*
	 * The program of the space `maker` waits for something and has no child: the host lets go of what it
	 * has for the next one, if it still has it. Called with interrupts off, from the scheduler. It waits
	 * for nothing.
	 */
	void (*space_waits)(unsigned long maker);
	/*
	 * The pieces of 64 KiB of the kernel's memory that hold nothing: `count` pairs of words, where one
	 * begins and a bit for each of its pages whose bytes are not the kernel's (page_owners). The kernel
	 * holds those pages, and has the others, which are free, to itself. Each piece of which that is still
	 * so is not ready any more (memory_ready): the host has back what it set aside for it, and the pages
	 * stay whose they are. What page_bring brings into one needs memory_commit first, as in any part that
	 * is not ready. The second word of each that went is 0 then. How many went.
	 */
	unsigned long (*pieces_away)(unsigned long *pieces, unsigned long count);
	/*
	 * No task of the kernel's runs the code of address space `space` any more, and some wait for threads of
	 * it that were let go (guest_wait): the host stops the process for good, and gives those tasks as if
	 * their threads had asked once none of its code runs. The process's memory is there until space_close.
	 * Only where threads are let go (HOSTED_LEFT_AWAY).
	 */
	void (*space_stop)(unsigned long space);
	/*
	 * The kernel's task `task` is about to wait for the threads of address space `space` as `until` says
	 * (HOSTED_SPACE_*), and guests_woken gives it back as for guest_wait, whose answers these are.
	 * space_wait_over says that `task` waits no more all the same: 1 when the host kept it still, and does not
	 * give it any more. Only where threads are let go (HOSTED_LEFT_AWAY); elsewhere there is nothing to wait
	 * for.
	 */
	unsigned long (*space_wait)(unsigned long space, unsigned long until, unsigned long task);
	unsigned long (*space_wait_over)(unsigned long task);
	/*
	 * The page of the kernel's memory at `at` holds zeros for good, and is what the kernel shows a guest
	 * process, to be read, where it reads memory that it never wrote. A host may show it a page of zeros of
	 * its own there. Said once, before any guest process runs.
	 */
	void (*page_of_zeros)(unsigned long at);
	/*
	 * What is in the kernel's `length` bytes from byte `at` is lost, whole pages of its own that no
	 * address space has: the host uses their memory for something else until the kernel touches them
	 * again, and they have zeros then, or anything they ever had. The kernel goes on using the pages, so a part of 64 KiB stays
	 * ready (memory_ready), and no guest process is told. It waits for no process and for no lock of
	 * one, so that the kernel can call it while it holds a spinlock. 0 when the host kept them.
	 */
	unsigned long (*memory_empty)(unsigned long at, unsigned long length);
	/*
	 * Reads `length` bytes from `address` of the process of the guest thread `thread` into `bytes`, when the
	 * thread left all of them with the call it is in, as they were when it made it: 1. 0 when they are not
	 * among those it left, and 2 when it left nothing, or has had a word from the host since. It is for a
	 * page that is the process's own (page_owners) and that the kernel knows may be read. It may be called
	 * with any lock held.
	 */
	unsigned long (*guest_input)(unsigned long thread, unsigned long address, void *bytes, unsigned long length);
	/*
	 * 1 when the kernel's code may run in a program's compartment (guest_inside), with the kernel's
	 * memory at the addresses it has here, and 0 otherwise.
	 */
	unsigned long inside;
	/*
	 * From here on the system calls of the guest thread `thread`, which waits for the calling task, enter
	 * the kernel's code at `enter` in the thread's compartment, with its registers (struct pt_regs) right
	 * below `stack`. `door` is its struct hosted_door. guest_run returns with HOSTED_LEFT_INSIDE when that
	 * code leaves the compartment before it is through. 1, or 0 when the thread is gone: the host ends the
	 * process of one that has no way in, and says so.
	 */
	unsigned long (*guest_inside)(unsigned long thread, unsigned long stack, unsigned long door, unsigned long enter);
	/*
	 * The kernel's processor that calls sleeps for as long as the word at `word` has `value`: a lock that
	 * the processor `holder`, plus 1, has, and 0 when it is not known which. It may return before, and does
	 * for an interrupt, when `how` has 1: the processor takes them. With 2 in `how` it has a place among
	 * those that wait for the lock, from the first call until lock_got. The host has a holder run that is in
	 * a guest process and that the host keeps from it.
	 */
	void (*lock_wait)(const unsigned int *word, unsigned int value, unsigned long holder, unsigned long how);
	/*
	 * Wakes who sleeps for the word at `word` (lock_wait), which was changed: of those that have a place the
	 * one that has waited longest for `who` 0, all that sleep for ~0, and else the processor `who`, minus 1.
	 */
	void (*lock_kick)(const unsigned int *word, unsigned long who);
	/*
	 * The kernel's processor that calls waits awake for something, and cannot say of whom. The host has all
	 * those run that are in guest processes and that the host keeps from it, and may run them first.
	 */
	void (*lock_spun)(void);
	/*
	 * Kernel code in a compartment finds the kernel's own mappings by the tables that begin at byte `tables`
	 * of the kernel's memory: one page for each of the `count` GiB of addresses from `start` on, as the
	 * processor reads tables of that level. Called once, before the first guest process. Where the kernel's
	 * memory begins in every compartment, which the tables name it by, or 0 when a compartment has too few
	 * addresses for it, and the kernel cannot run here.
	 */
	unsigned long (*inside_maps)(unsigned long start, unsigned long count, unsigned long tables);
	/*
	 * Where a processor asks for its timer's interrupt with a word, or NULL: processor n's is the eighth and
	 * n further. It writes when, by the processor's counter (counter_frequency), or 1 for no interrupt, and
	 * then reads the first word: with a time there that is no later it is done, and otherwise it calls
	 * timer. The last thing it asked for, in either way, counts. Behind the processors' words are as many
	 * again, where a processor writes before it asks, in either way, when the tick after that time is, or 0:
	 * the host sleeps no longer than until then once the time found the processor's thread in a program. The
	 * second word is how many counts a tick is. Behind those are as many once more: a processor's is 1 while
	 * it sleeps until an interrupt comes, and the program's process rings it (hosted_ring) once the
	 * interrupt is in `pending`. The words are pages of the kernel's memory that hold nothing else.
	 */
	unsigned long *timer_asks;
	/*
	 * The kernel's processor that calls has the lock at `word`: it has no place among those that wait for it
	 * any more. The processor that has waited longest, plus 1, whether it sleeps or not, or 0 when none has a
	 * place. With bit 31 the one that calls had waited longest until now.
	 */
	unsigned long (*lock_got)(const unsigned int *word);
	/*
	 * Where a processor goes on when an instruction of the kernel's own code, with interrupts on, reads or
	 * writes an address from vmalloc_start up to vmalloc_end that has no memory yet: the kernel brings it, or
	 * ends. The host turns its interrupts off and writes the same record as for an interrupt, at the same
	 * place on the stack the code was on (interrupt_entry). The entry gets what a function of three arguments
	 * does: where the record is, which is the stack pointer too, the address, and 1 for a write or 0 for a
	 * read. It goes back as from an interrupt, and the instruction runs again. The stretch of
	 * fault_continue still goes on where that says. Interrupts off, any other address and an address that the
	 * kernel's code runs at are faults that end the kernel, and so is a stack without room for the record or
	 * for what the host itself writes there. A kernel that has all of its memory there does not call this, and
	 * one that does says it once, before the first such touch.
	 */
	void (*fault_entry)(unsigned long at);
	/*
	 * A socket of the host's for packets that the guest forwards for others: a container's, which has no
	 * socket here. `what` is one of HOSTED_FORWARD_*: a TCP connection to `to`, or a socket that sends
	 * datagrams or echo requests to any address of the kind `to` is. The process of the guest thread
	 * `thread`, any one there is, makes it as for socket_connect. Nothing waits: the number is returned
	 * at once, and link_state says HOSTED_LINK_MADE once the socket is there, or connected, and
	 * HOSTED_LINK_ENDED without that when there is none, with link_error as for socket_connect. The number
	 * is used as those of socket_connect, datagram_open and echo_open, with 0 for the thread of a call
	 * that takes one. The socket is the kernel's process's from then on, whatever becomes of the process
	 * that made it, until link_close. A negative error number at once where `to` is the host's own.
	 */
	long (*forward_open)(unsigned long thread, const struct hosted_address *to, unsigned long what);
	/*
	 * The program of `space` ended by itself, its maker's space is `maker`, and what it could do and saw is
	 * what the maker can and does. The kernel is done with it but for guest_close of its only thread and then
	 * space_close, which follow in this order. 1 when the host keeps the process for the maker's next child,
	 * with nothing of this one left in it. Before a next child that is not like this one the kernel calls
	 * space_waits, and then space_begins.
	 */
	unsigned long (*space_leaves)(unsigned long space, unsigned long maker);
	/*
	 * The guest's sockets that programs of the host connect to through this process. reach_path
	 * puts the path in the guest of socket `index`, counted from 0, at `path`, as much as
	 * `capacity` holds, and returns how many bytes it put; 0 when there is no such socket. reach_came
	 * takes the connections that came to them, up to `capacity`: each one's number in `links`, as
	 * link_open returns one, and its socket's index in `places`. Returns how many. Such a
	 * connection is HOSTED_LINK_MADE already, and what its program sent waits; the kernel connects
	 * it to the guest's socket and closes it with link_close. The host sets HOSTED_IRQ_LINK when
	 * there are any. Over one to a socket that keeps its messages apart, each message goes behind
	 * its length in four bytes, lowest byte first, both ways.
	 */
	unsigned long (*reach_path)(unsigned long index, char *path, unsigned long capacity);
	unsigned long (*reach_came)(unsigned long *links, unsigned long *places, unsigned long capacity);
	/*
	 * Whether a connection to the guest's socket `index`, counted as reach_path counts, drops
	 * messages for the host rather than hold the guest's program back: 1 when it does. Once the
	 * host has no room and the guest's socket has none either, the oldest message that waits goes,
	 * and before the next one the host is given a length whose top bit is set and whose other
	 * bits count the messages that went. 0 for one that drops nothing, and for one that is not
	 * there.
	 */
	unsigned long (*reach_drops)(unsigned long index);
	/*
	 * What file_clear returns for a file that it clears, which the host says before it cleared any: how much of
	 * a file keeps its room until one call clears the whole of it, or 0.
	 */
	unsigned long cleared_as_one;
	/*
	 * 1 where the host writes so much of a touch that found nothing on the stack it was made on that a kernel's
	 * stack may not hold it: Windows, on a processor whose registers take many KiB. The kernel has the host
	 * copy with memory_try then what it is not sure of, and touches nothing of that itself.
	 */
	unsigned long memory_tries;
	/*
	 * Copies `length` bytes in this process from address `from` to address `to`. 1 when all are there, and 0
	 * when some could not be read or written; those before may have been copied then.
	 */
	unsigned long (*memory_try)(unsigned long to, unsigned long from, unsigned long length);
	/*
	 * The spaces that the kernel has not closed and whose processes are gone since it last called, as
	 * something of the host's ended them, as many as `capacity` at `gone`. The kernel ends their programs. How
	 * many; those left over come with the next call. The host sets HOSTED_IRQ_GONE in the first processor's
	 * word when there are any.
	 */
	unsigned long (*spaces_gone)(unsigned long *gone, unsigned long capacity);
	/*
	 * Somebody waits for what the thread has that runs the kernel's code for `processor` in a guest process,
	 * and sleeps without a word on the host: a lock of tasks. 1 when the host kept that thread from running, as
	 * the user suspended its process or it is behind all others: it runs before others then, until it leaves
	 * its compartment, which the kernel has it do as soon as it is through with its call. 0 when no thread of a
	 * guest process runs for the processor, or when nothing is in its way.
	 */
	unsigned long (*processor_run)(unsigned long processor);
	/*
	 * Reads from byte `at` of an open file, as file_read does, into the first of the `count` places at `parts`, then
	 * the next, with one call of the host where it has one for that. How many bytes came: fewer than there is
	 * room for where the file ends, or where the host takes no more at once. A file that is open past the host's
	 * cache only to be read (HOSTED_READ | HOSTED_DIRECT) is read in whole pages into whole pages.
	 */
	long (*file_read_parts)(unsigned long open, unsigned long at, const struct hosted_part *parts, unsigned long count);
	/*
	 * Lends the program that serves connection `link` the `length` bytes from byte `from` of an open file, which the
	 * guest's program has at `address`, to read them itself. How that program knows them is as with link_lend, by
	 * `key`. With `past` the host's disk has all of the file. The file may be closed after this. Fails as link_lend
	 * does.
	 */
	long (*link_lend_file)(unsigned long link, unsigned long open, unsigned long from, unsigned long length, unsigned long address, const unsigned long *key, unsigned long past);
	/*
	 * 1 where what memory_empty takes is gone for every process that has the pages mapped as well, and each page
	 * takes memory again only once one of them touches it, as zeros: a host whose memory for the guest is a file
	 * (Linux). The kernel has pages that processes share read as zeros by it then, and writes none itself.
	 */
	unsigned long empties_for_all;
	/*
	 * Whether the content of an open file comes a piece of 64 KiB at a time, once it is asked for: 1, or 0 when all
	 * of it is there. The kernel asks once, of a file that it opened to be read. Fails as file_read does.
	 *
	 * file_ready says whether the `length` bytes from byte `at` of such a file are there and right, which nothing of
	 * them is read or shown before: 0 when some are asked for now, or 1 and how many pieces the host compared with
	 * their list for it, which it does once for each. The host sets HOSTED_IRQ_PIECES in the first processor's word
	 * whenever a piece came or did not, and the kernel asks again then. `asked` is 0 the first time and is left as it is
	 * after that: a piece that did not come since the first time fails, and one that did not before is asked for anew.
	 * -EAGAIN is as 0, where one of them cannot come now, as the computer has no connection.
	 */
	long (*file_comes)(unsigned long open);
	long (*file_ready)(unsigned long open, unsigned long at, unsigned long length, unsigned long *asked);
	/*
	 * The host wants pieces of a file that comes to go again, since nobody uses them or the user said so.
	 * file_goes gives the numbers of `capacity` of them at most, and how many; with HOSTED_PIECE_UNUSED in it, one that
	 * is to stay when a program has it in its memory. The host sets HOSTED_IRQ_GOES in the first processor's word when
	 * there are some. The kernel says with file_left of each whether it is gone (1): nothing of it is shown, and nobody
	 * reads or shows it again before file_ready says that it is there. Or that somebody uses it (0), and it stays.
	 *
	 * file_used says that a program used piece `piece`: as it is shown first, and with `ends` as a program that had the
	 * file in its memory ends, once a day for each.
	 */
	long (*file_goes)(unsigned long open, unsigned long *pieces, unsigned long capacity);
	void (*file_left)(unsigned long open, unsigned long piece, unsigned long gone);
	void (*file_used)(unsigned long open, unsigned long piece, unsigned long ends);
	/*
	 * The host's volume is full. room_want asks whoever has files that come let some of what nobody uses go, for `bytes`
	 * at least, on the volume of the open file `open`, or of the folder `folder` when `open` is 0. It gives a number, or 0
	 * when there is nothing. room_made says with it whether room was made (1), none could be (-1), or that is not known
	 * yet (0): the host sets HOSTED_IRQ_PIECES once it is.
	 */
	long (*room_want)(unsigned long open, unsigned long folder, unsigned long bytes);
	long (*room_made)(unsigned long number);
	/*
	 * A program waits for a piece of which file_ready said -EAGAIN. `number` is the program's, and `seen` the one that it
	 * has in its own namespace. `how` is HOSTED_WAITS_BEGINS as a thread of it begins to, HOSTED_WAITS_ENDS as it no longer
	 * does, and 0 whenever HOSTED_IRQ_PIECES woke it in between, with HOSTED_WAITS_TERMINAL when the program has a
	 * terminal. `name` ends with a zero and has 16 bytes at the most. 1 when the user has the program ended, or 0.
	 */
	long (*file_waits)(unsigned long open, unsigned long number, unsigned long seen, unsigned long how, const char *name);
	/*
	 * Writes at `text` what is known of the page that the program of `space` has at `address` and the kernel at
	 * byte `at` of its memory: where the host has it, and what was done to it last, the newest at the end. How
	 * many bytes, `capacity` at most. For a test that finds a page without what a program wrote: only a host
	 * that is made to be tested knows anything, and any other writes nothing. The calling task may sleep.
	 */
	unsigned long (*page_said)(unsigned long space, unsigned long address, unsigned long at, char *text, unsigned long capacity);
	/*
	 * 1 where what is in memory that kernel_free takes is undefined (Windows): zeros, what was there, or anything that was
	 * ever there. The kernel gives back what others may look at in two steps then. kernel_apart has no guest process
	 * have the `length` bytes from `address` any more, and leaves them and what is in them to the kernel. kernel_empty
	 * takes their memory, and what is in them, as kernel_free does, and waits for nobody: the kernel calls it under a
	 * spinlock. A process that took them up in between keeps the host from having the memory back until it lets go of
	 * them. Each returns 0 when the host could not.
	 */
	unsigned long kernel_undefined;
	unsigned long (*kernel_apart)(unsigned long address, unsigned long length);
	unsigned long (*kernel_empty)(unsigned long address, unsigned long length);
	/*
	 * 1 where a call that takes the kernel's memory from guest processes may wait for one of them, or for the host to
	 * be done with one that ends, which takes seconds at times. A processor of the kernel's in such a call takes no
	 * interrupts, and others wait for it. The kernel's task then has the host make the call on a thread that is no
	 * processor, and sleeps: memory_aside makes the `count` calls at `calls`, one after another, each of four words
	 * (struct hosted_aside): which call, its two arguments, and room for what it returns. It keeps the task, returns
	 * HOSTED_WAIT_KEPT, writes 1 to `done` once all are made, and gives `task` back then as space_wait does. It uses
	 * nothing of the kernel's after that. HOSTED_WAIT_ASKED: they are made already, and the task is not kept.
	 */
	unsigned long memory_waits;
	unsigned long (*memory_aside)(unsigned long *calls, unsigned long count, unsigned long *done, unsigned long task);
	/*
	 * Not 0 where the thread of a program that sleeps in its compartment may wait there in the place of its processor.
	 * In the words of timer_asks where a processor says that it sleeps it writes 2 then, and who rings that thread
	 * writes 3. What hosted_ring takes for that is in the processor's last word there, where the host writes it: a
	 * thread that waited so before may still take a ring, and the next one has another number then. With 0 none is to
	 * wait so for now. What `carries` is itself hosted_ring takes for who keeps the timers' time: with a time in a word
	 * of timer_asks that is before the first word's.
	 */
	unsigned long carries;
	/*
	 * How many bytes the smallest piece is that an open file is read and written in, which is somebody else's disk
	 * (HOSTED_DISK): that of the disk in the file or of the device. Its bytes are those of the disk, whatever format the
	 * file has, and file_about is not asked of it: what file_open says is its size.
	 */
	long (*file_sector)(unsigned long open);
	/*
	 * Links of the host's folders. file_links says that the guest has those of `folder` as links from now on, and names of
	 * any letters that Linux takes: a link is of the kind HOSTED_LINK, and as large as its text is long. `drives` is where
	 * the guest has the host's drives, for the text of a link to a place on one. It is said before anything of the
	 * folder is asked, and fails with -EBUSY when other drives were said of it. A folder it is not said of has no links:
	 * a name is the file that a link leads to.
	 *
	 * file_link_read writes the text of a link into `room` bytes at `text`, and returns how long it is. file_link_make makes a link
	 * to the text. file_link gives the file at `from` the name `to` as well, which nothing has.
	 */
	long (*file_links)(unsigned long folder, const char *drives, unsigned long length);
	long (*file_link_read)(unsigned long folder, const char *path, unsigned long length, char *text, unsigned long room);
	long (*file_link_make)(unsigned long folder, const char *path, unsigned long length, const char *text, unsigned long text_length, struct hosted_about *about);
	long (*file_link)(unsigned long folder, const char *from, unsigned long from_length, const char *to, unsigned long to_length);
};

#endif
