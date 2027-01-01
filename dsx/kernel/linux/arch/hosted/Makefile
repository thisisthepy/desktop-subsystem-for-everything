# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
#
# The kernel is built as code of the host's own processor, x86-64 or ARM64, that the host process
# loads and calls (HOSTED_ARM64 in Kconfig says which), or as WebAssembly that a browser does
# (HOSTED_WASM).
#
# It never runs in an interrupt handler of the processor itself, so nothing below a stack
# pointer is safe from an interrupt the host process delivers: no red zone.
#
# The host process puts the kernel wherever its address space has room, which differs from
# host to host and from run to run, so the kernel is position independent and the host
# process applies its relocations. Every symbol is hidden, so that the compiler reaches the
# kernel's own data relative to the instruction and not through a table.
#
# Only the general registers: a kernel thread then has no vector or floating point state for
# a switch to save.

KBUILD_DEFCONFIG := hosted_defconfig

ifdef CONFIG_HOSTED_WASM
# WebAssembly keeps the addresses of its calls and its local values out of memory, so nothing
# above applies. Memory is shared with the Workers of other processors and of the host, which
# needs its atomic operations, and copies are its own instruction for them. What the compiler has
# no WebAssembly for, asm/compiler_wasm.h gives before any header asks. That it is the WebAssembly of
# 64 bits is in the compiler's target, and the linker is told.
#
# The module is linked by dsx/kernel/linux/wasm/link.py, which passes on LDFLAGS_vmlinux's --wrap
# options below and nothing else of them.
KBUILD_CFLAGS += -matomics -mbulk-memory -mmutable-globals -msign-ext
KBUILD_CFLAGS += -include $(srctree)/arch/hosted/include/asm/compiler_wasm.h
KBUILD_LDFLAGS += -mwasm64
LDFLAGS_vmlinux :=

# What link.py links: the kernel's objects, the linker script, and the version, which the kernel's
# own link compiles at its end in the same way. They are asked for by one name, because a name that
# ends in .a, .o or .lds makes the kernel's build look for a single file in the folders below, and
# vmlinux.a is in none.
PHONY += link_wasm_parts
link_wasm_parts: vmlinux.a arch/$(SRCARCH)/kernel/vmlinux.lds
	$(Q)$(MAKE) $(build)=init init/version-timestamp.o
else
KBUILD_CFLAGS += -mgeneral-regs-only
KBUILD_CFLAGS += -fPIE -include $(srctree)/include/linux/hidden.h
LDFLAGS_vmlinux := -pie --no-dynamic-linker -z norelro
endif

# UTS_MACHINE is the processor's name that uname tells programs, as Linux has it for that
# processor. Without it they would be told the name of this folder. What runs on the kernel of
# WebAssembly is ARM64's programs.
ifdef CONFIG_HOSTED_WASM
UTS_MACHINE := aarch64
else ifdef CONFIG_HOSTED_ARM64
UTS_MACHINE := aarch64
# Code every ARM64 processor runs, the first of them included: atomic operations are the
# exclusive loads and stores, inline and not calls into a library.
#
# x18 is the host's: Windows keeps the thread's own block in it, and macOS reserves it. The
# kernel's code runs on the host's threads, so it never uses it. x15 carries the address an
# interrupt of the kernel's code returns to (kernel/interrupt_arm64.S), so no code keeps a value
# there either.
KBUILD_CFLAGS += -march=armv8-a -mno-outline-atomics -ffixed-x18 -ffixed-x15
KBUILD_LDFLAGS += -m aarch64elf
else
UTS_MACHINE := x86_64
KBUILD_CFLAGS += -m64 -mno-red-zone
# Every indirect branch and every return is a jump to a function that the host picks for its processor,
# in lib/branches_x86_64.S. What runs in a program is built without them (vdso/Makefile).
HOSTED_BRANCHES_CFLAGS := -mretpoline-external-thunk -mfunction-return=thunk-extern
export HOSTED_BRANCHES_CFLAGS
KBUILD_CFLAGS += $(HOSTED_BRANCHES_CFLAGS)
KBUILD_AFLAGS += -m64
KBUILD_LDFLAGS += -m elf_x86_64
endif

# A kernel that counts what each process has it touch has the compiler call mm/touched.c for every
# access. The calls for the entry and the end of each function say nothing more.
ifdef CONFIG_HOSTED_TOUCHED
KBUILD_CFLAGS += -fsanitize=thread -mllvm -tsan-instrument-func-entry-exit=0 \
		 -mllvm -tsan-distinguish-volatile=1
endif

# The host shows the kernel's code and read-only data from the image file in pieces of 64 KiB,
# so each part lies in the file where it lies in the image, counted in such pieces
# (kernel/vmlinux.lds.S).
LDFLAGS_vmlinux += -z max-page-size=0x10000

# The list of the kernel's own symbols holds the kernel's address among its read-only data, which
# the linker refuses to leave to the host unless it is told that the host fills such places in too.
# The host does. Only a kernel with that list is told so (memory allocation profiling asks for it):
# in any other, an address in read-only data is still a fault that stops the link.
ifdef CONFIG_KALLSYMS
LDFLAGS_vmlinux += -z notext
endif

# File systems that begin as the first disk with one is mounted (fs/later.c). Those have no trace events.
ifdef CONFIG_HOSTED_LATER
LDFLAGS_vmlinux += --wrap=get_fs_type --wrap=proc_create_single_data
KBUILD_CFLAGS += -include $(srctree)/arch/hosted/include/asm/untraced.h
endif

# Show every symbol that is missing, not the first twenty: one run then names all of them.
LDFLAGS_vmlinux += --error-limit=0

# The kernel answers one question about its addresses without asking the socket's own functions.
# Who calls the one that answers gets ours instead, __wrap_dev_ifconf() in net/network.c.
LDFLAGS_vmlinux += --wrap=dev_ifconf

# The kernel's rtnetlink answers who asks for its links, or for its IPv4 or IPv6 addresses alone,
# in functions of its own. The call that begins such an answer, and the one that goes through what
# a program sent it, come to net/network.c first, which adds the host's networks to the answer.
LDFLAGS_vmlinux += --wrap=__netlink_dump_start --wrap=netlink_rcv_skb

# Where a packet goes that came to the guest is the kernel's to say. What it has no way for goes on
# over the host, and who asks for the way gets that then (net/forward.c).
LDFLAGS_vmlinux += --wrap=ip_route_input_noref --wrap=ip6_route_input

# Rules about packets ask the kernel whether an address is this computer's own. The host's are, and
# the kernel has them on no device (net/network.c).
LDFLAGS_vmlinux += --wrap=inet_dev_addr_type --wrap=inet_addr_type_dev_table --wrap=__nf_ip6_route

# Reading and writing another process's memory reaches a page that is that process's own where it
# is, in mm/uaccess.c, rather than bringing it into the kernel's memory for good.
LDFLAGS_vmlinux += --wrap=access_remote_vm --wrap=access_process_vm
# So do the two calls that programs have for it, in mm/process_vm.c.
ifdef CONFIG_CROSS_MEMORY_ATTACH
LDFLAGS_vmlinux += --wrap=sys_process_vm_readv --wrap=sys_process_vm_writev
endif

# A page of a process whose bytes went with another process is refused to who takes hold of it to
# read it, in mm/own.c, and to who has it brought for a futex, in mm/uaccess.c.
LDFLAGS_vmlinux += --wrap=get_user_pages --wrap=get_user_pages_remote \
		   --wrap=get_user_pages_unlocked --wrap=get_user_pages_fast \
		   --wrap=pin_user_pages --wrap=pin_user_pages_remote \
		   --wrap=pin_user_pages_unlocked --wrap=pin_user_pages_fast \
		   --wrap=fixup_user_fault

# A page that the kernel pinned goes back to the process that maps it when the pin ends, in
# mm/own.c, and vmsplice puts copies of a program's pages into a pipe, not the pages.
LDFLAGS_vmlinux += --wrap=unpin_user_page --wrap=unpin_user_pages \
		   --wrap=unpin_user_pages_dirty_lock --wrap=unpin_user_page_range_dirty_lock \
		   --wrap=unpin_user_folio --wrap=unpin_folio --wrap=unpin_folios \
		   --wrap=sys_vmsplice

# A limit on processor time is the host's to watch while it runs a process's code by itself: who sets
# one tells kernel/limits.c.
LDFLAGS_vmlinux += --wrap=update_rlimit_cpu --wrap=sys_setitimer --wrap=sys_timer_settime \
		   --wrap=sys_clock_nanosleep --wrap=posix_timer_set_common \
		   --wrap=posixtimer_deliver_signal

# Whoever reads how long a task, a process or a cgroup ran, or how long the processors had nothing to
# do, has what let-go threads ran until then counted first, in kernel/look.c.
LDFLAGS_vmlinux += --wrap=sys_clock_gettime --wrap=sys_getrusage --wrap=sys_times \
		   --wrap=sys_getitimer --wrap=sys_timer_gettime
ifdef CONFIG_PROC_FS
LDFLAGS_vmlinux += --wrap=proc_tid_stat --wrap=proc_tgid_stat --wrap=proc_sched_show_task \
		   --wrap=single_open --wrap=single_open_size \
		   --wrap=get_cpu_idle_time_us --wrap=get_cpu_iowait_time_us
endif
ifdef CONFIG_CGROUPS
LDFLAGS_vmlinux += --wrap=cgroup_base_stat_cputime_show
endif
ifdef CONFIG_TASKSTATS
LDFLAGS_vmlinux += --wrap=genl_register_family
endif
# Pressure is weighed by how long the processors worked: kernel/pressure.c adds what let-go threads
# did before the kernel's monitor or a reader takes it.
ifdef CONFIG_PSI
LDFLAGS_vmlinux += --wrap=kthread_should_stop --wrap=wq_worker_last_func --wrap=psi_show
endif

# What a task that waits in the kernel is doing is asked of the host where its registers are not all
# the kernel's, in kernel/ptrace.c.
LDFLAGS_vmlinux += --wrap=task_current_syscall

# A kernel made to be measured counts what these are called for, in kernel/spent.c.
ifdef CONFIG_HOSTED_TEST_SPENT
LDFLAGS_vmlinux += --wrap=memcpy --wrap=memset --wrap=memmove
endif

# The pages of one folio go to and from a program in one copy, in mm/iter.c.
LDFLAGS_vmlinux += --wrap=copy_page_to_iter --wrap=copy_page_from_iter

# A page that a plain get_user_pages() brought goes home when the task that took it returns to its
# program, in mm/own.c.
LDFLAGS_vmlinux += --wrap=iov_iter_get_pages2 --wrap=iov_iter_get_pages_alloc2

# A page the kernel filled for one process, as that process first maps it, goes into the process's
# memory: its copy of a page of a file, or one userfaultfd brings it. In mm/own.c.
LDFLAGS_vmlinux += --wrap=folio_add_new_anon_rmap

# What userfaultfd copies from one page of a process to another stays in that process's memory, but
# for shared memory's, in mm/own.c.
ifdef CONFIG_USERFAULTFD
LDFLAGS_vmlinux += --wrap=mfill_atomic_copy
ifdef CONFIG_SHMEM
LDFLAGS_vmlinux += --wrap=shmem_mfill_atomic_pte
endif
endif

# The host's process ends as nobody uses its address space any more, not as the last hold on what the
# kernel keeps of it goes, in mm/space.c.
LDFLAGS_vmlinux += --wrap=exit_mmap

ifdef CONFIG_HOSTED_DOOR
# A program ends in the kernel's process and not in its own compartment, in kernel/door.c.
LDFLAGS_vmlinux += --wrap=do_group_exit
endif

ifndef CONFIG_HOSTED_WASM
# What a process brought of shared memory and nobody used goes as the process lets go of it, in mm/walks.c.
LDFLAGS_vmlinux += --wrap=unmap_vmas --wrap=zap_page_range_single_batched
endif

# Who a fault is for, for the copy of a page that it makes, in mm/own.c.
LDFLAGS_vmlinux += --wrap=handle_mm_fault

# A hash table of BPF's takes memory for the elements it has, and who asks for its flags is told those
# it was made with, in net/bpf_maps.c.
ifdef CONFIG_BPF_SYSCALL
LDFLAGS_vmlinux += --wrap=htab_percpu_map_ops --wrap=htab_map_ops --wrap=sys_bpf
endif

# The counters of a firewall's rules take memory for the rules there are, in net/counters.c.
ifdef CONFIG_NETFILTER_XTABLES
LDFLAGS_vmlinux += --wrap=xt_percpu_counter_alloc --wrap=xt_percpu_counter_free
endif

# The trace of the graphics devices is made when its parameter is set, in kernel/drm_trace.c.
ifeq ($(CONFIG_DRM)$(CONFIG_TRACING),yy)
LDFLAGS_vmlinux += --wrap=drm_trace_init --wrap=param_ops_ulong
endif

# A rule of the audit and the name of a label are each one security module's, where two that have labels
# are at work, in security/labels.c.
ifdef CONFIG_HOSTED_SELINUX_AND_APPARMOR
LDFLAGS_vmlinux += --wrap=security_secctx_to_secid
ifdef CONFIG_AUDIT
LDFLAGS_vmlinux += --wrap=security_audit_rule_init --wrap=security_audit_rule_match \
		   --wrap=security_audit_rule_free
endif
endif

# The memory programs are told of is the host's, which counts the memory of every guest process:
# who asks how much there is and how much is free gets the host's figures, in mm/pressure.c.
LDFLAGS_vmlinux += --wrap=si_meminfo --wrap=si_mem_available

# A read of a file on a disk that is a file of the host copies from the host's own pages, which the
# kernel lets go of once it has, in fs/disk.c.
ifdef CONFIG_HOSTED_DISK
# Files there may have pages in common, which the kernel is told as it maps one, in the same file.
LDFLAGS_vmlinux += --wrap=dax_copy_to_iter --wrap=iomap_iter \
		   --wrap=unmap_mapping_pages
# A fault that needs a piece of such a file that is still to come waits without its locks, in fs/pieces.c.
LDFLAGS_vmlinux += --wrap=dax_iomap_fault
# A piece goes only once nobody uses it who found it before, in the same file.
LDFLAGS_vmlinux += --wrap=dax_read_unlock --wrap=dax_break_layout_final
# An ext4 on a disk whose file has holes has the host's room for what it changes before its journal
# says so, and for the journal itself, in fs/room.c.
ifdef CONFIG_EXT4_FS
LDFLAGS_vmlinux += --wrap=jbd2_journal_get_write_access --wrap=jbd2_journal_get_create_access \
		   --wrap=jbd2_journal_load
endif

# The ext4 of /data keeps a file on its list of what a crash leaves undone until the host's file is done
# with too, and that is done first when it is mounted after a crash, in fs/left.c.
ifdef CONFIG_HOSTED_DATA
LDFLAGS_vmlinux += --wrap=ext4_orphan_get --wrap=ext4_orphan_del
endif

# An ext4 or an EROFS in a file on such a disk or of /data, mounted through a loop device or, an
# EROFS, from the file itself, uses the host's own pages of that file, in fs/loop.c.
ifeq ($(CONFIG_BLK_DEV_LOOP)$(CONFIG_EROFS_FS)$(CONFIG_EXT4_FS),yyy)
LDFLAGS_vmlinux += --wrap=get_tree_bdev --wrap=get_tree_bdev_flags --wrap=get_tree_nodev \
		   --wrap=fs_dax_get_by_bdev --wrap=fs_put_dax
# And one that nobody can write has no thread of its own for its writes, and all loop devices have
# one queue, in fs/queue.c.
LDFLAGS_vmlinux += --wrap=alloc_workqueue_noprof --wrap=destroy_workqueue
endif
endif

# What ext4's journal wrote of its own is let go of as its commit is over, in fs/journal.c.
ifeq ($(CONFIG_JBD2),y)
LDFLAGS_vmlinux += --wrap=jbd2_journal_commit_transaction \
		   --wrap=jbd2_journal_get_descriptor_buffer
endif

# The tables whose size follows the memory are sized for what the kernel uses, in mm/init.c.
LDFLAGS_vmlinux += --wrap=alloc_large_system_hash

# An object is not made much larger to begin with a cache line of the processor, in mm/lines.c.
LDFLAGS_vmlinux += --wrap=__kmem_cache_create_args

# The records of the kernel's pages are there only for pages in use, in mm/records.c: it hears of
# the memory the start hands to the allocator, of the blocks the allocator splits, and of who walks
# memory in order or isolates a part of it.
LDFLAGS_vmlinux += --wrap=memblock_free_all --wrap=memblock_free_pages \
		   --wrap=reserve_bootmem_region --wrap=__set_page_guard --wrap=page_init_poison \
		   --wrap=pfn_to_online_page --wrap=__mod_zone_page_state
# SysRq's U makes the file system of /data read-only too, before the one it lies over (kernel/end.c).
LDFLAGS_vmlinux += --wrap=emergency_remount
ifdef CONFIG_HOSTED_TEST_PAGES_USED
# A kernel that is made to be tested says all it knows of the pages where a list of them is wrong (mm/used.c).
LDFLAGS_vmlinux += --wrap=__list_add_valid_or_report --wrap=__list_del_entry_valid_or_report
endif
ifdef CONFIG_MEMORY_ISOLATION
LDFLAGS_vmlinux += --wrap=start_isolate_page_range
endif
ifdef CONFIG_MEMORY_HOTREMOVE
LDFLAGS_vmlinux += --wrap=offline_pages
endif

# A page the host has no memory for never leaves the allocator: every function of it that gives
# pages to other files is mm/refused.c's first, which says there what the list is.
LDFLAGS_vmlinux += --wrap=__alloc_frozen_pages_noprof --wrap=__alloc_pages_noprof \
		   --wrap=__folio_alloc_noprof --wrap=get_free_pages_noprof \
		   --wrap=get_zeroed_page_noprof --wrap=alloc_pages_exact_noprof \
		   --wrap=alloc_pages_exact_nid_noprof --wrap=alloc_pages_bulk_noprof \
		   --wrap=alloc_frozen_pages_nolock_noprof --wrap=alloc_pages_nolock_noprof
ifdef CONFIG_CONTIG_ALLOC
LDFLAGS_vmlinux += --wrap=alloc_contig_range_noprof --wrap=alloc_contig_pages_noprof
endif
ifdef CONFIG_MIGRATION
LDFLAGS_vmlinux += --wrap=migrate_pages
endif

# Free blocks that page reporting takes off the allocator's lists, and puts back, are counted in
# mm/report.c, so that an allocation which finds no memory waits for them.
ifdef CONFIG_PAGE_REPORTING
LDFLAGS_vmlinux += --wrap=__isolate_free_page --wrap=__putback_isolated_page
# Android lets go of a wake lock as the screen goes off: small free blocks go back (mm/small.c).
ifdef CONFIG_PM_WAKELOCKS
LDFLAGS_vmlinux += --wrap=pm_wake_unlock
endif
endif
