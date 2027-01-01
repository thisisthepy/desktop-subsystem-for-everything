# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
obj-y := census.o direct.o init.o fault.o host.o iter.o leave.o own.o pressure.o ranges.o refused.o lines.o space.o tables.o uaccess.o word.o
ifdef CONFIG_HOSTED_WASM
# The kernel's memory is one run of bytes: nothing is mapped in it, and nothing in it faults. So the
# records of all its pages are there from the start (asm/records.h).
obj-y += maccess_wasm.o vmalloc_wasm.o
else
obj-y += maccess.o records.o vmap.o walks.o
obj-$(CONFIG_HOSTED_ARM64) += maccess_arm64.o
endif
obj-$(CONFIG_HOSTED_X86_64) += maccess_x86_64.o places_x86_64.o direct_x86_64.o
ifdef CONFIG_HOSTED_DOOR
obj-y += shown.o
obj-$(CONFIG_HOSTED_ARM64) += direct_arm64.o
obj-$(CONFIG_HOSTED_LOCK_WAIT) += queue.o
endif
obj-$(CONFIG_HOSTED_ARM64) += code_arm64.o
obj-$(CONFIG_HOSTED_TEST_MEMORY) += aside_test.o away_test.o folio_test.o lists_test.o records_test.o report_test.o
obj-$(CONFIG_HOSTED_TEST_SHORTAGE) += shortage_look.o
obj-$(CONFIG_HOSTED_TEST_MEMORY) += refused_test.o lines_test.o let_go_slabs_test.o small_test.o stacks_test.o shortage_test.o table_test.o
obj-$(CONFIG_HOSTED_TEST_MEMORY) += end_test.o leave_test.o move_test.o
obj-$(CONFIG_HOSTED_TEST_MEMORY) += own_test.o iter_test.o entered_test.o
ifdef CONFIG_HOSTED_DOOR
obj-$(CONFIG_HOSTED_TEST_MEMORY) += direct_test.o shown_test.o takes_test.o
endif
ifdef CONFIG_HOSTED_TEST_SPENT
obj-$(CONFIG_HOSTED_TEST_MEMORY) += space_test.o gather_test.o
endif
ifndef CONFIG_HOSTED_WASM
# In WebAssembly nothing faults, and no page is missing.
obj-$(CONFIG_HOSTED_TEST_MEMORY) += word_test.o
endif
obj-$(CONFIG_HOSTED_TEST_PAGE) += page_said_test.o
obj-$(CONFIG_HOSTED_TEST_PAGES_USED) += used.o
CFLAGS_used.o := -DCONFIG_HOSTED_TEST_PAGES_USED=1 -DCONFIG_DEBUG_LIST=1 -DCONFIG_LIST_HARDENED=1
obj-y += aside.o
obj-$(CONFIG_CROSS_MEMORY_ATTACH) += process_vm.o
obj-$(CONFIG_PAGE_REPORTING) += away.o let_go.o lists.o report.o shortage.o small.o stacks.o
obj-$(CONFIG_HOSTED_STATES) += state.o
obj-$(CONFIG_HOSTED_SAID_STATES) += state_said.o
obj-$(CONFIG_HOSTED_TEST_PROCESS_STATES) += state_test.o
# The compile check builds these in a kernel without the option too.
CFLAGS_state_test.o := -DCONFIG_HOSTED_STATES=1
CFLAGS_state_said.o := -DCONFIG_HOSTED_STATES=1
CFLAGS_state.o := -DCONFIG_HOSTED_STATES=1
obj-$(CONFIG_HOSTED_TEST_RESIDENT) += resident.o
ifeq ($(CONFIG_ANDROID_BINDER_IPC),y)
obj-$(CONFIG_HOSTED_PROCESS_STATES) += calls.o
# binder's own headers: its calls and their trace points.
CFLAGS_calls.o := -I$(srctree)/drivers/android
endif
obj-$(CONFIG_HOSTED_TOUCHED) += touched.o
# What the compiler has every access call is not to call itself. The compile check builds this file
# in a kernel without the option too.
CFLAGS_REMOVE_touched.o := -fsanitize=thread
CFLAGS_touched.o := -DCONFIG_HOSTED_TOUCHED=1
# As that.
CFLAGS_resident.o := -DCONFIG_HOSTED_TEST_RESIDENT=1

# What the core's kernels share is compiled once with nothing of this kernel's around it, whenever the
# kernel is built. It is linked into nothing.
quiet_cmd_cc_alone = CC      $@
      cmd_cc_alone = $(CC) $(CLANG_FLAGS) -O2 -ffreestanding -nostdinc -fno-stack-protector \
		     -Wall -Wextra -Werror -Wp,-MMD,$(depfile) -c -o $@ $<

$(obj)/change_queue_alone.o: $(src)/change_queue_alone.c FORCE
	$(call if_changed_dep,cc_alone)
always-$(KBUILD_BUILTIN) += change_queue_alone.o
