/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_UACCESS_H
#define _ASM_HOSTED_UACCESS_H

#include <linux/compiler.h>
#include <linux/types.h>

/*
 * A guest process's memory is not in the kernel's address space: it is in the process's
 * compartment. The kernel reaches it through the pages its own tables record for the
 * process, so every access to user memory is one of these two copies.
 */
unsigned long __must_check raw_copy_from_user(void *to, const void __user *from,
					      unsigned long count);
unsigned long __must_check raw_copy_to_user(void __user *to, const void *from,
					    unsigned long count);

#define __clear_user __clear_user
unsigned long __must_check __clear_user(void __user *to, unsigned long count);

/*
 * The current process used `address` in the way `access` says (HOSTED_ACCESS_*), and the page
 * was not there for that: have the kernel bring it, and attach it. 0 when it is there now;
 * -EFAULT when the process has no memory there, -EACCES when it may not use it so, -EIO when
 * what backs the memory could not give the page, -ENOMEM when the kernel had no memory for it.
 *
 * `own` says that the process's own code used it, not the kernel on its behalf. A wait for the
 * page then ends when the process has a signal to take, with 0 as if the page had come: the
 * code uses it once more after the signal's handler.
 */
int hosted_user_fault(unsigned long address, unsigned int access, bool own);
/*
 * The first page of the `count` bytes from `address`, whole pages of which the kernel is to write some for the
 * current task's program, that is not there and would be a new one of the program's own. 0 when there is
 * none, or when the first that is not there is anything else. May wait.
 */
unsigned long hosted_user_new_page(unsigned long address, unsigned long count);

/* Whether the page at `address`, which the process has in its tables, can be read. */
bool hosted_page_readable(unsigned long address);
/*
 * Has the page at `address`, if the process has it in its tables and its bytes are lost
 * (hosted_page_lost()), hold them again: 1 when it does now, 0 when there was nothing to do, or
 * an error. The caller holds the lock of the address space.
 */
int hosted_user_page_again(unsigned long address);

/* Copies memory of the kernel that may not be there: 0, or -EFAULT (mm/maccess.c). */
int hosted_try_copy(void *to, const void *from, unsigned long count);
/* Puts `new` in the word if it holds `*old`; what it held goes to `*old`. 0, or -EFAULT. */
int hosted_try_cmpxchg(u32 *word, u32 *old, u32 new);
extern const char hosted_try_begin[], hosted_try_end[], hosted_try_failed[];

/*
 * The kernel copies a page for a process that writes it with this. The page may be in the
 * memory of another process, or of this one (mm/own.c). It may be a host file's, which the host
 * reads from the disk then, and cannot when the disk is gone.
 */
unsigned long __must_check hosted_copy_mc(void *to, const void *from, size_t count);
static inline unsigned long __must_check copy_mc_to_kernel(void *to, const void *from,
							   size_t count)
{
	return hosted_copy_mc(to, from, count);
}
#define copy_mc_to_kernel copy_mc_to_kernel

/*
 * The kernel's own memory is not a process's: without these two, the kernel would look for
 * its own address in the current process's tables.
 */
#define __get_kernel_nofault(to, from, type, failed)			\
do {									\
	if (hosted_try_copy((to), (from), sizeof(type)))		\
		goto failed;						\
} while (0)

#define __put_kernel_nofault(to, from, type, failed)			\
do {									\
	if (hosted_try_copy((to), (from), sizeof(type)))		\
		goto failed;						\
} while (0)

#ifdef CONFIG_HOSTED_ARM64
#include <asm/processor.h>

/*
 * An ARM64 processor ignores the top byte of a program's addresses (TBI), where a program may keep
 * a tag. The kernel finds the memory without it: the address with bit 55 copied into the top
 * byte, which leaves the kernel's own addresses as they are.
 */
#define untagged_addr(addr)	({					\
	u64 __addr = (__force u64)(addr);				\
									\
	__addr &= (u64)((s64)(__addr << 8) >> 8);			\
	(__force __typeof__(addr))__addr;				\
})

/*
 * Whether the current task's system calls may be given tagged addresses: a program that said so
 * (PR_TAGGED_ADDR_ENABLE), and a kernel thread, which works for programs that may have.
 */
bool hosted_tagged_ok(void);

#define __access_ok __access_ok
static inline int __access_ok(const void __user *ptr, unsigned long size)
{
	unsigned long address = (unsigned long)ptr;

	if (hosted_tagged_ok())
		address = untagged_addr(address);
	return size <= TASK_SIZE_MAX && address <= TASK_SIZE_MAX - size;
}
#endif

#include <asm-generic/uaccess.h>

#endif
