# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
obj-$(CONFIG_NET) += link.o link_file.o
# The test is the same file with a test at its end.
ifdef CONFIG_HOSTED_TEST_GRAPHICS_MEMORY
obj-y += graphics_memory_test.o
else
obj-$(CONFIG_NET) += graphics_memory.o
endif
# Only with af_unix built in: the interrupt calls it.
ifeq ($(CONFIG_UNIX),y)
obj-y += reach.o
endif
obj-$(CONFIG_INET) += socket.o datagram.o echo.o groups.o names.o network.o packet.o \
			forward.o forward_tcp.o
obj-$(CONFIG_INET_DIAG) += diag.o
obj-$(CONFIG_HOSTED_TEST_BPF) += bpf_test.o
# Maps of BPF's that take memory for what is in them.
ifdef CONFIG_BPF_SYSCALL
obj-y += bpf_maps.o
obj-$(CONFIG_HOSTED_TEST_BPF) += bpf_maps_test.o
endif
# Counters of a firewall's rules that take memory for the rules there are.
ifdef CONFIG_NETFILTER_XTABLES
obj-y += counters.o
obj-$(CONFIG_HOSTED_TEST_MEMORY) += counters_test.o
endif
# BPF's programs as code of the host's processor.
ifdef CONFIG_BPF_JIT
obj-y += bpf_jit.o
obj-$(CONFIG_HOSTED_X86_64) += bpf_jit_x86_64.o
obj-$(CONFIG_HOSTED_ARM64) += bpf_jit_arm64.o
endif
