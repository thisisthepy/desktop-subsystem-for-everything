# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
obj-$(CONFIG_HOSTED_X86_64) += memcpy_x86_64.o memset_x86_64.o branches_x86_64.o
ifndef CONFIG_HOSTED_WASM
obj-$(CONFIG_HOSTED_ARM64) += memcpy_arm64.o memset_arm64.o
endif
obj-$(CONFIG_HOSTED_TEST_BYTES) += bytes_test.o

# The kernel's own for ARM64, which includes a header of that architecture that is not here.
AFLAGS_memset_arm64.o := -I$(srctree)/arch/hosted/lib/arm64
