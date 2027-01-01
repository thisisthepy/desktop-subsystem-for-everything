# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
#
# The vDSO: a small shared library that the kernel puts into every program's memory, so that
# reading the time takes no system call. Its code is the kernel's own (lib/vdso), with what this
# architecture adds (vgettimeofday.c, asm/vdso/gettimeofday.h). It is linked by itself, and the
# kernel carries the result as data (image.S).

include $(srctree)/lib/vdso/Makefile.include

obj-y := vma.o image.o

in-vdso := vgettimeofday.o note.o
in-vdso-$(CONFIG_HOSTED_ARM64) := sigreturn_arm64.o
in-vdso += $(in-vdso-y)

targets += $(in-vdso) vdso.lds vdso.so.dbg vdso.so offsets.h

# It runs in a program, not in the kernel, so nothing of the kernel's is called from it: no
# tracer, no checks of the kernel's.
not-in-vdso := $(CC_FLAGS_FTRACE) $(CC_FLAGS_LTO) $(CC_FLAGS_CFI) $(CC_FLAGS_SCS) \
	       $(RANDSTRUCT_CFLAGS) $(KSTACK_ERASE_CFLAGS) $(GCC_PLUGINS_CFLAGS) \
	       $(HOSTED_BRANCHES_CFLAGS)

CFLAGS_REMOVE_vgettimeofday.o := $(not-in-vdso) -Os -fsanitize=thread
# A debugger or a program that throws an exception walks the stack through it by its unwind
# tables.
CFLAGS_vgettimeofday.o := -O2 -fPIC -fasynchronous-unwind-tables -fno-stack-protector \
			  -fno-omit-frame-pointer -fno-builtin -fno-common \
			  -DDISABLE_BRANCH_PROFILING -DBUILD_VDSO \
			  -include $(c-gettimeofday-y)
AFLAGS_note.o := -DBUILD_VDSO
AFLAGS_sigreturn_arm64.o := -DBUILD_VDSO

# A browser's kernel is WebAssembly, and its programs are ARM64's. So the vDSO is built like the one of
# an ARM64 host's kernel (the Makefile of this architecture has these options).
ifdef CONFIG_HOSTED_WASM
vdso-target := --target=aarch64-linux-gnu -march=armv8-a
CFLAGS_REMOVE_vgettimeofday.o += -matomics -mbulk-memory -mmutable-globals -msign-ext
CFLAGS_vgettimeofday.o += $(vdso-target) -mgeneral-regs-only -mno-outline-atomics \
			  -ffixed-x18 -ffixed-x15 -include $(srctree)/include/linux/hidden.h
AFLAGS_note.o += $(vdso-target)
AFLAGS_sigreturn_arm64.o += $(vdso-target)
$(obj)/vdso.so.dbg: private override LD := $(subst wasm-ld,ld.lld,$(LD))
$(obj)/vdso.so.dbg: private KBUILD_LDFLAGS := $(filter-out -mwasm64,$(KBUILD_LDFLAGS)) -m aarch64elf
endif

LDFLAGS_vdso.so.dbg := -shared -soname=linux-vdso.so.1 -Bsymbolic --no-undefined \
		       --hash-style=both --build-id=sha1 --eh-frame-hdr \
		       -z max-page-size=4096 -z noexecstack -T

quiet_cmd_vdso_link = LD      $@
      cmd_vdso_link = $(cmd_ld); $(cmd_vdso_check)

$(obj)/vdso.so.dbg: $(obj)/vdso.lds $(addprefix $(obj)/,$(in-vdso)) FORCE
	$(call if_changed,vdso_link)

OBJCOPYFLAGS_vdso.so := -S
$(obj)/vdso.so: $(obj)/vdso.so.dbg FORCE
	$(call if_changed,objcopy)

$(obj)/image.o: $(obj)/vdso.so

# Where the kernel has a signal's handler return to is a place inside it.
quiet_cmd_vdso_offsets = GEN     $@
      cmd_vdso_offsets = $(NM) $< | sed -n \
		's/^\([0-9a-f]*\) . HOSTED_VDSO_\([a-z_]*\)$$/\#define HOSTED_VDSO_\2 0x\1UL/p' > $@

$(obj)/offsets.h: $(obj)/vdso.so.dbg FORCE
	$(call if_changed,vdso_offsets)

CFLAGS_vma.o := -I$(obj)
$(obj)/vma.o: $(obj)/offsets.h
