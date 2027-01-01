# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
always-$(KBUILD_BUILTIN) := vmlinux.lds

obj-y := setup.o process.o time.o irq.o end.o ptrace.o guest.o ran.o syscall.o syscall_table.o \
	 pass.o pass_here.o device.o nvidia.o limits.o look.o ending.o
obj-$(CONFIG_CFS_BANDWIDTH) += quota.o
obj-$(CONFIG_PSI) += pressure.o
obj-$(CONFIG_HOSTED_TEST_PRESSURE) += pressure_test.o
obj-$(CONFIG_HOSTED_TEST_APART) += apart_test.o
obj-$(CONFIG_HOSTED_TEST_SPENT) += spent.o waits.o
obj-$(CONFIG_HOSTED_TEST_ANSWERS) += answers.o
obj-$(CONFIG_TTY) += console.o
obj-$(CONFIG_SMP) += smp.o
obj-$(CONFIG_HOSTED_LOCK_WAIT) += lock_wait.o
obj-$(CONFIG_HOSTED_TEST_LOCK_WAIT) += lock_wait_test.o
obj-$(CONFIG_HOSTED_DOOR) += carries.o
obj-$(CONFIG_HOSTED_TEST_ONE_PROCESSOR) += one_processor.o
# The compile check builds these files in a kernel without their options too.
CFLAGS_quota.o := -DCONFIG_CFS_BANDWIDTH=1
CFLAGS_lock_wait.o := -DCONFIG_HOSTED_LOCK_WAIT=1
CFLAGS_lock_wait_test.o := -DCONFIG_HOSTED_LOCK_WAIT=1
CFLAGS_one_processor.o := -DCONFIG_HOSTED_LOCK_WAIT=1 -DCONFIG_HOSTED_TEST_ONE_PROCESSOR=1
CFLAGS_waits.o := -DCONFIG_HOSTED_TEST_SPENT=1
CFLAGS_answers.o := -DCONFIG_HOSTED_TEST_ANSWERS=1
obj-$(CONFIG_HOSTED_TEST_COSTS) += costs_test.o
obj-$(CONFIG_CGROUPS) += freeze.o
obj-$(CONFIG_HW_RANDOM) += hwrng.o
obj-$(CONFIG_HOSTED_MEMFD_ASHMEM) += memfd_ashmem.o
obj-$(CONFIG_HOSTED_LAST_LINES) += last_lines.o
obj-$(CONFIG_HOSTED_PROGRAM_NAMES) += program.o
obj-$(CONFIG_HOSTED_TEST_PROGRAM_NAMES) += program_test.o
obj-$(CONFIG_PERF_EVENTS) += callchain.o
obj-$(CONFIG_HOSTED_FENCE) += fence.o
obj-$(CONFIG_HOSTED_RENDER_NODE) += render_node.o
obj-$(CONFIG_HOSTED_VECTORS) += vectors.o
ifeq ($(CONFIG_DRM)$(CONFIG_TRACING),yy)
obj-y += drm_trace.o
obj-$(CONFIG_HOSTED_TEST_MEMORY) += drm_trace_test.o
endif

# What the host's processor is: its registers, how a task's stack is switched and an interrupt
# taken, its signal frames, its breakpoints, and what /proc/cpuinfo says of it.
cpu-$(CONFIG_HOSTED_X86_64) := x86_64
cpu-$(CONFIG_HOSTED_ARM64) := arm64
cpu := $(cpu-y)

# What the kernel's own code is made of: the same processor's, or WebAssembly, whose guest is
# ARM64's (HOSTED_WASM in Kconfig).
ifdef CONFIG_HOSTED_WASM
code := wasm
obj-y += host_wasm.o wide_wasm.o
$(obj)/host_wasm.o: $(obj)/host-calls.h

# A function of WebAssembly that the host has is one the kernel names: one for each call of the
# host's table.
quiet_cmd_host_calls = GEN     $@
      cmd_host_calls = $(AWK) -f $(src)/host_calls_wasm.awk $< > $@

$(obj)/host-calls.h: $(src)/../include/asm/host_table.h $(src)/host_calls_wasm.awk FORCE
	$(call if_changed,host_calls)
targets += host-calls.h
else
code := $(cpu)
obj-y += interrupt_$(code).o
endif

obj-y += switch_$(code).o process_$(cpu).o guest_$(cpu).o signal_$(cpu).o ptrace_$(cpu).o
ifdef CONFIG_HOSTED_WASM
obj-y += stacktrace_wasm.o
else
obj-y += stacktrace.o
endif
obj-$(CONFIG_PROC_FS) += cpuinfo_$(cpu).o
obj-$(CONFIG_PERF_EVENTS) += perf_regs_$(cpu).o
obj-$(CONFIG_HAVE_HW_BREAKPOINT) += hw_breakpoint_$(cpu).o
obj-$(CONFIG_UPROBES) += uprobes.o uprobes_$(cpu).o
obj-$(CONFIG_HOSTED_X86_64) += syscall_x86_64.o
obj-$(CONFIG_HOSTED_DOOR) += door.o door_$(cpu).o inside_$(cpu).o
obj-$(CONFIG_HOSTED_ARM64) += cpu_arm64.o abi_arm64.o
ifdef CONFIG_HOSTED_VECTORS
obj-$(CONFIG_HOSTED_ARM64) += vectors_arm64.o
endif

ifdef CONFIG_HOSTED_X86_64
obj-y += cpu_x86_64.o
obj-$(CONFIG_PROC_FS) += capflags.o
obj-$(CONFIG_UPROBES) += instructions_x86_64.o

# The names /proc/cpuinfo gives the processor's features are x86's: its own script makes them
# from its own list, in the pinned kernel, as x86's build does. All three files take the list's
# numbers (NCAPINTS and the features) from that list.
x86 := $(srctree)/arch/x86
CFLAGS_cpuinfo_x86_64.o := -include $(x86)/include/asm/cpufeatures.h
CFLAGS_cpu_x86_64.o := -include $(x86)/include/asm/cpufeatures.h
CFLAGS_capflags.o := -include $(x86)/include/asm/cpufeatures.h

quiet_cmd_mkcapflags = MKCAP   $@
      cmd_mkcapflags = $(CONFIG_SHELL) $(x86)/kernel/cpu/mkcapflags.sh $@ $^

$(obj)/capflags.c: $(x86)/include/asm/cpufeatures.h $(x86)/include/asm/vmxfeatures.h $(x86)/kernel/cpu/mkcapflags.sh FORCE
	$(call if_changed,mkcapflags)
targets += capflags.c

# Which parts an instruction has, x86's reader of them says. Its table is made from its own list
# by its own script, and it finds x86's headers where this architecture has none of that name.
CFLAGS_uprobes_x86_64.o := -I$(x86)/include
CFLAGS_instructions_x86_64.o := -I$(x86)/include -I$(obj)

quiet_cmd_inat_tables = GEN     $@
      cmd_inat_tables = $(AWK) -f $(x86)/tools/gen-insn-attr-x86.awk $(x86)/lib/x86-opcode-map.txt > $@

$(obj)/inat-tables.c: $(x86)/tools/gen-insn-attr-x86.awk $(x86)/lib/x86-opcode-map.txt FORCE
	$(call if_changed,inat_tables)
$(obj)/instructions_x86_64.o: $(obj)/inat-tables.c
targets += inat-tables.c
endif
