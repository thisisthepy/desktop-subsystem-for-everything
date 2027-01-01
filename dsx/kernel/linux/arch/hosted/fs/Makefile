# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
obj-y := folder.o pages.o records.o
# Behind the memory of a kernel of WebAssembly there is nothing that a file could be shown in.
ifndef CONFIG_HOSTED_WASM
obj-y += places.o
# And no driver of the host's holds a program's memory.
obj-y += straight.o
endif
obj-$(CONFIG_HOSTED_DISK) += disk.o pieces.o room.o
ifeq ($(CONFIG_HOSTED_DISK)$(CONFIG_HOSTED_TEST_MEMORY),yy)
obj-y += marks_test.o rest_test.o
endif
obj-$(CONFIG_HOSTED_LATER) += later.o
obj-$(CONFIG_HOSTED_DATA) += checkpoint.o data.o given.o handles.o left.o locked.o order.o plain.o limit.o taken.o
obj-$(CONFIG_HOSTED_TEST_DATA_CALLS) += calls_test.o
ifeq ($(CONFIG_HOSTED_DATA)$(CONFIG_HOSTED_TEST_MEMORY),yy)
obj-y += gone_test.o taken_test.o
endif
ifeq ($(CONFIG_JBD2),y)
obj-y += journal.o
obj-$(CONFIG_HOSTED_TEST_MEMORY) += journal_test.o
endif
ifeq ($(CONFIG_HOSTED_DISK)$(CONFIG_HOSTED_DATA),yy)
obj-y += grow.o
endif
# Asks dm-bow, which the kernel has only with it built in.
ifeq ($(CONFIG_DM_BOW),y)
obj-y += bow.o
endif

# Numbers that only one of the kernel's own files knows, as asm-offsets.h has them.
ifdef CONFIG_HOSTED_DISK
$(obj)/disk.o $(obj)/pieces.o $(obj)/marks_test.o: $(obj)/dax-offsets.h
$(obj)/dax-offsets.h: $(obj)/dax-offsets.s FORCE
	$(call filechk,offsets,__HOSTED_DAX_OFFSETS_H__)
targets += dax-offsets.s

ifeq ($(CONFIG_BLK_DEV_LOOP)$(CONFIG_EROFS_FS)$(CONFIG_EXT4_FS),yyy)
obj-y += loop.o queue.o replay.o
obj-$(CONFIG_HOSTED_TEST_MEMORY) += queue_test.o
# Asks dm-verity's own functions, which the kernel has only with it built in.
ifeq ($(CONFIG_DM_VERITY),y)
obj-y += checked.o
endif
$(obj)/loop.o: $(obj)/loop-offsets.h
$(obj)/loop-offsets.h: $(obj)/loop-offsets.s FORCE
	$(call filechk,offsets,__HOSTED_LOOP_OFFSETS_H__)
targets += loop-offsets.s
endif
endif
clean-files += dax-offsets.h loop-offsets.h
