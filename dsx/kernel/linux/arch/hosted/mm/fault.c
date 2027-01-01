// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A page of a guest process that is not there for what was done with it.
 */

#include <linux/mm.h>
#include <linux/sched/signal.h>
#include <linux/uaccess.h>

#include <asm/door.h>
#include <asm/host.h>
#include <asm/inside.h>
#include <asm/spent.h>
#include <asm/tlbflush.h>
#include <asm/walks.h>

/*
 * Whether a touch ends with a new page of the program's own, which the kernel's code brings in the
 * program's compartment. Pages of files, those that others have too and those that are elsewhere are
 * brought or copied by the host's part of the kernel's process.
 */
static bool brings_new_page(struct vm_area_struct *vma, unsigned long address, unsigned int access)
{
	return (access & HOSTED_ACCESS_WRITE) && vma_is_anonymous(vma) &&
	       hosted_page_none(vma->vm_mm, address);
}

unsigned long hosted_user_new_page(unsigned long address, unsigned long count)
{
	unsigned long at = address & PAGE_MASK, end = PAGE_ALIGN(address + count), flags;
	struct mm_struct *mm = current->mm;
	struct vm_area_struct *vma;
	bool new;

	if (!mm)
		return 0;
	/* Mostly all are there, and nobody waits for a lock. No table goes while the interrupts are off. */
	local_irq_save(flags);
	while (at < end && !hosted_page_none_now(mm, at))
		at += PAGE_SIZE;
	local_irq_restore(flags);
	if (at >= end)
		return 0;
	mmap_read_lock(mm);
	vma = vma_lookup(mm, at);
	new = vma && vma->vm_flags & VM_WRITE && brings_new_page(vma, at, HOSTED_ACCESS_WRITE);
	mmap_read_unlock(mm);
	return new ? max(at, address) : 0;
}

int hosted_user_fault(unsigned long address, unsigned int access, bool own)
{
	struct mm_struct *mm = current->mm;
	unsigned int flags = FAULT_FLAG_ALLOW_RETRY | FAULT_FLAG_KILLABLE;
	vm_flags_t needs = VM_READ | VM_WRITE | VM_EXEC;
	struct hosted_mapped mapped = { .start = ULONG_MAX };
	struct vm_area_struct *vma;
	bool unused, attached, told, fresh, walks;
	struct hosted_run run;
	vm_fault_t fault;
	int error = -EFAULT, again;
	vm_fault_t major = 0;
	pte_t before;

	if (!mm || faulthandler_disabled())
		return -EFAULT;
	/* A tag in the address (ARM64's top byte) is no part of where the memory is. */
	address = untagged_addr(address);
	if (own)
		flags |= FAULT_FLAG_USER | FAULT_FLAG_INTERRUPTIBLE;
	if (access & HOSTED_ACCESS_WRITE) {
		flags |= FAULT_FLAG_WRITE;
		needs = VM_WRITE;
	} else if (access & HOSTED_ACCESS_EXECUTE) {
		flags |= FAULT_FLAG_INSTRUCTION;
		needs = VM_EXEC;
	}
	for (;;) {
		mmap_read_lock(mm);
		vma = find_vma(mm, address);
		if (!vma)
			break;
		if (vma->vm_start > address) {
			if (!(vma->vm_flags & VM_GROWSDOWN))
				break;
			/* On failure this has already let go of the lock. */
			vma = expand_stack(mm, address);
			if (!vma)
				return -EFAULT;
		}
		error = -EACCES;
		if (!(vma->vm_flags & needs))
			break;
		/* To leave now has nobody wait for what the fault holds, and no part of it is done twice. */
		fresh = own && (brings_new_page(vma, address, access) ||
				hosted_space_has(vma, address, access & HOSTED_ACCESS_WRITE));
		if (own && hosted_is_inside() && !fresh) {
			mmap_read_unlock(mm);
			hosted_go_outside();
			error = -EFAULT;
			continue;
		}
		unused = hosted_page_unused(mm, address);
		attached = hosted_page_attached(mm, address, access);
		before = hosted_page_entry(mm, address);
		current->thread.leaves_large = own && vma_is_anonymous(vma) &&
					      hosted_host->page_owners;
		current->thread.touched = address & PAGE_MASK;
		current->thread.touched_told = false;
		/* A fault that reads a page of a file has the kernel map those around it as well. */
		mapped.around = !(access & HOSTED_ACCESS_WRITE) && vma->vm_ops &&
				vma->vm_ops->map_pages;
		current->thread.mapped = &mapped;
		/* One of a call that names a range is none of a program that walks through its memory. */
		walks = own && (access & HOSTED_ACCESS_WRITE) && !current->thread.run &&
			hosted_page_none(mm, address) && hosted_walk_begins(vma, address, &run);
		if (walks)
			current->thread.run = &run;
		fault = handle_mm_fault(vma, address, flags, NULL);
		current->thread.mapped = NULL;
		/*
		 * The host is told once the lock of the table is free, so that no other thread waits for the
		 * host's call to touch a page near this one. What a fault entered that is tried again is told
		 * of with the rest, and one that is over without the lock of the address space takes it.
		 */
		if (fault & VM_FAULT_COMPLETED && (walks || mapped.start < mapped.end)) {
			mmap_read_lock(mm);
			hosted_space_mapped(mm, &mapped);
			/* So ends each first write to a page of memory that processes share. */
			if (walks) {
				hosted_walk_goes_on_again(mm, address, &run);
				hosted_walk_over(mm, &run, true);
				walks = false;
			}
			mmap_read_unlock(mm);
		} else if (!(fault & (VM_FAULT_COMPLETED | VM_FAULT_RETRY))) {
			hosted_space_mapped(mm, &mapped);
		}
		if (walks && (fault & (VM_FAULT_RETRY | VM_FAULT_ERROR))) {
			hosted_walk_over(mm, &run, !(fault & VM_FAULT_RETRY));
			walks = false;
		}
		current->thread.touched = 0;
		told = current->thread.touched_told;
		current->thread.leaves_large = false;
		/* What had to be read may be there as the page is asked for once more. */
		major |= fault & VM_FAULT_MAJOR;
		if (fault & VM_FAULT_COMPLETED) {
			if (own)
				hosted_spent_touched(before, before, false, false, fault);
			return 0;
		}
		if (fault & VM_FAULT_RETRY) {
			/* The lock is gone; the page is asked for once more. */
			if (fatal_signal_pending(current))
				return -EFAULT;
			if (own && signal_pending(current))
				return 0;
			flags |= FAULT_FLAG_TRIED;
			error = -EFAULT;
			continue;
		}
		if (fault & VM_FAULT_ERROR) {
			if (fault & VM_FAULT_OOM)
				error = -ENOMEM;
			else if (fault & VM_FAULT_SIGSEGV)
				error = -EFAULT;
			else
				error = -EIO;
			break;
		}
		if (own)
			hosted_spent_touched(before, hosted_page_entry(mm, address),
					     vma_is_anonymous(vma), access & HOSTED_ACCESS_WRITE,
					     fault | major);
		/*
		 * The kernel does nothing more for a page its tables already held, so what is
		 * attached is brought in step here whatever it did. Pages around it that the tables
		 * hold and the process has not used are attached with it, or each would cost the
		 * process a fault of its own next.
		 */
		if (unused || ((attached || (access & HOSTED_ACCESS_WRITE) ||
				!hosted_space_shown(vma, address)) &&
			       !hosted_space_given(vma, address, told)))
				hosted_space_around(vma, address,
					    told && hosted_page_attached(mm, address, access));
		if (access & HOSTED_ACCESS_WRITE)
			hosted_space_alone(vma, address);
		else if (own && mapped.around && !unused && !attached)
			hosted_space_further(vma, address);
		if (walks) {
			hosted_walk_goes_on(vma, address, &run);
			hosted_walk_over(mm, &run, true);
		}
		/*
		 * A page that the tables held may be one whose bytes went with another process, as with
		 * the one this was forked from. The host shows it to nobody before it is read again.
		 */
		again = unused || attached ? hosted_user_page_again(address) : 0;
		if (again > 0)
			hosted_space_sync(mm, address & PAGE_MASK, (address & PAGE_MASK) + PAGE_SIZE);
		mmap_read_unlock(mm);
		if (again < 0)
			return again == -ENOMEM ? again : -EIO;
		/*
		 * A page that was attached already is touched in vain when another thread had
		 * it attached just now, and also when the host cannot read it: it is a file's,
		 * and the disk is gone. Then it would be touched in vain for ever.
		 */
		return attached && !hosted_page_readable(address) ? -EIO : 0;
	}
	mmap_read_unlock(mm);
	return error;
}
