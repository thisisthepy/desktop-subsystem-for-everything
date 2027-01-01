/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_OWN_H
#define _ASM_HOSTED_OWN_H

#include <linux/errno.h>
#include <linux/types.h>

/* Whether the bytes of the page at `page` are in a process's memory: see mm/own.c. */
bool hosted_page_elsewhere(const void *page);

/* hosted_page_here() from where nothing may sleep: false when the host has no memory for it. */
bool hosted_page_bring(const void *page);
/* How often that had a piece made ready that was closed, or never was ready. */
unsigned long hosted_pieces_again(void);

/*
 * Has the host copy the page at `from`, whose bytes are in the running process's memory, to the
 * one at `to`, which is new and that process's own as well, where the task fills such pages.
 * False when it does not, or the page is for something else: the caller copies then.
 */
bool hosted_page_filled(void *to, const void *from);
/*
 * In a program's compartment: the next page of the piece that its process has room for (mm/own.c), for
 * hosted_page_filled_here(). NULL for none.
 */
struct page *hosted_page_of_room(void);
/*
 * As hosted_page_filled(), with what the program has at its address `from`, which is `page` of the kernel's memory,
 * and by the kernel's code in the compartment alone. False, with the new page as it was, where that is not to be
 * had so.
 */
bool hosted_page_filled_here(void *to, unsigned long from, const void *page);
/* Whether the task fills such a page by copying `count` bytes to `to`. */
bool hosted_page_fills(const void *to, unsigned long count);
/*
 * The task took the page at `page` to fill it so. It is new, and nothing is behind it in the kernel's memory:
 * whoever writes to it there has it brought first.
 */
void hosted_page_to_fill(void *page);

/*
 * Whether the bytes of the page at `page` went with the process that had them, which the host or its
 * user can end at any time. hosted_page_elsewhere() says then that the page is not the kernel's, and
 * what is in it is nothing it held, also after hosted_page_here(). A page of a file of hosted_data has
 * its bytes in the host's file as well, and is lost until somebody fills it (hosted_data_again()).
 * What a program had for itself is nowhere else: such a page, which the children of that program
 * may still map, is lost until it is free, and who touches it or has the kernel read it is told.
 */
bool hosted_page_lost(const void *page);
/* The page at `page` holds what it is to hold again. */
void hosted_page_found(const void *page);
/*
 * The bytes of a program's own page are lost, and the kernel copies it to the page at `to`: when it
 * moves the page, that one is lost in its place. False when it copies for another reason.
 */
bool hosted_page_lost_too(void *to);
/* 0 when the page at `page`, which the caller holds, has its bytes, or has them again. May sleep. */
int hosted_page_again(const void *page);

/* Copies of a whole page where the bytes are, for copy_mc_to_kernel(): see mm/own.c. */
bool hosted_page_copied(void *to, const void *from);
void hosted_page_copied_from(const void *from);

struct mm_struct;
struct page;
struct scatterlist;

/*
 * Gives the host back what it keeps of who has the pages of the `count` free blocks in `list`,
 * which the caller has to itself. May sleep: see mm/own.c.
 */
void hosted_owners_give_back(struct scatterlist *list, unsigned int count);

/* How many parts of the entries of who has a page the host holds memory for. */
unsigned long hosted_owners_there(void);

#ifdef CONFIG_HOSTED_DOOR
/*
 * For the kernel's code in a compartment (mm/queue.c), of a page that its program has in its tables:
 *
 *  - hosted_page_may_go() whether one of the next two may do for it. It touches all that they do.
 *  - hosted_page_goes() that the new page is the process's of the host's space `space` from here on, at
 *    `guest` (hosted_owner_goes()). What the kernel's memory held there goes back to the host with
 *    hosted_pages_behind().
 *  - hosted_page_stays() whether it is the process's there already, and stays so (hosted_owner_stays()).
 */
bool hosted_page_may_go(unsigned long at, unsigned long space, unsigned long guest);
bool hosted_page_goes(unsigned long at, unsigned long space, unsigned long guest);
bool hosted_page_stays(unsigned long at, unsigned long space, unsigned long guest);
/*
 * The current task's thread left its compartment, whatever for: the host has back what the kernel's memory
 * holds of the pages that the kernel's code gave the process there. In the kernel's process.
 */
void hosted_pages_behind(void);
#else
static inline void hosted_pages_behind(void) { }
#endif

#ifdef CONFIG_HOSTED_DATA
/*
 * Whether the page at `page`, which a process maps or the caller holds, is one of the cache of a
 * file of hosted_data (fs/data.c): what is in it is for the processes that map it alone.
 */
bool hosted_data_page(const void *page);
/*
 * Reads the page at `page`, which the caller holds and has not locked, from the host's file when
 * its bytes are lost. May sleep. 0 when they are there, or when the page left the file.
 */
int hosted_data_again(const void *page);
/* Puts them into the page at `to` instead. The caller may have the page at `page` locked. */
int hosted_data_copy(void *to, const void *page);
#else
static inline bool hosted_data_page(const void *page)
{
	return false;
}
static inline int hosted_data_again(const void *page)
{
	return 0;
}
static inline int hosted_data_copy(void *to, const void *page)
{
	return -EIO;
}
#endif

/*
 * The kernel is done with the page at `page` of its memory, which processes have in theirs: the
 * host does not count it as the kernel's process's any more, until the kernel touches it again.
 */
void hosted_page_rest(const void *page);

/*
 * Whether the bytes of the page at `page` are in the memory of another process than that of
 * `mm`: a page of a file's cache that `mm` maps as well has to be in the kernel's memory first.
 */
bool hosted_page_elsewhere_for(const void *page, struct mm_struct *mm);

/*
 * Reads or writes (FOLL_WRITE) the `len` bytes from `address` on, no further than the end of that
 * page, where the process of `mm` has them. How many that were: 0 where the page is not in a
 * process's memory, or the kernel's own way (get_user_pages) is to say what is wrong with it.
 */
int hosted_remote_bytes(struct mm_struct *mm, unsigned long address, void *buf, int len,
			unsigned int gup_flags);

/* Lets go of the pieces of memory that held pages of `mm` alone, as it ends: see mm/own.c. */
void hosted_own_pieces_end(struct mm_struct *mm);
/*
 * Gives back the pages that no touch of the process of `mm` took of its piece of new ones (mm/own.c), and the
 * room the process has for them. `ending`: the process goes, and its room with it. May not be called with a
 * lock that is taken with interrupts off.
 */
void hosted_room_ends(struct mm_struct *mm, bool ending);
/*
 * As the process of `mm` takes the piece from page `pfn` on, none of whose pages is given yet: what is known of its
 * room there is of a time before, when it had the same piece.
 */
void hosted_room_anew(struct mm_struct *mm, unsigned long pfn);

/* Lets go of the pages of `mm` that were lent and still held, as it ends: see mm/own.c. */
void hosted_held_end(struct mm_struct *mm);

/*
 * The calling task looks again at the pages it lent the kernel that were held still when it last
 * returned to its program. For kernel/guest.c, after the program ran, when home_left says so.
 */
void hosted_look_home(void);
/* The calling task ends, and leaves that to another thread of its process. */
void hosted_look_home_end(void);
/*
 * Before the current process has a driver of the host's use memory by its address: from then on
 * a page of the process's never serves another while the driver may hold it. See mm/own.c.
 */
int hosted_space_held(void);

/*
 * For the test of mm/away.c, in a kernel with CONFIG_HOSTED_TEST_MEMORY: the page, which the caller
 * has, is a new one of a process's.
 */
void hosted_own_test_new(void *page);

/*
 * Has the run hold new pages that lie side by side for its next ones, `most` at the most, without waiting
 * for any. False when there are no two that do.
 */
struct hosted_run;
bool hosted_run_takes(struct hosted_run *run, unsigned long most);
/*
 * The same with pages for memory that processes share, which are the kernel's and read as zeros. On a host
 * that empties memory for all (empties_for_all) none of them takes memory before it is touched.
 */
bool hosted_run_takes_shared(struct hosted_run *run, unsigned long most);

#endif
