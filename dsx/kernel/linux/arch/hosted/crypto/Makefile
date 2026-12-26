# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
#
# AES by the processor's instructions: the pinned kernel's own code for x86-64 and ARM64, as it is. Each
# file here takes one of those in, and the headers in include_<cpu> are what it asks of its architecture.

obj-$(CONFIG_HOSTED_AES) += aes.o

ifdef CONFIG_HOSTED_X86_64
aes-y := aes_x86_64.o aesni_x86_64.o aes_xts_avx_x86_64.o aes_ctr_avx_x86_64.o \
	 aes_gcm_aesni_x86_64.o aes_gcm_avx10_x86_64.o
headers := -I$(srctree)/arch/hosted/crypto/include_x86_64
endif
ifdef CONFIG_HOSTED_ARM64
aes-y := aes_cipher_arm64.o aes_arm64.o aes_ce_core_arm64.o aes_ce_arm64.o
headers := -I$(srctree)/arch/hosted/crypto/include_arm64
endif
ccflags-y := $(headers)
asflags-y := $(headers)
obj-$(CONFIG_HOSTED_TEST_AES) += aes_test.o
ifdef CONFIG_FS_ENCRYPTION
obj-$(CONFIG_HOSTED_AES) += names.o
endif
