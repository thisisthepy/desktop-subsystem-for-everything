/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _HOSTED_BPF_JIT_H
#define _HOSTED_BPF_JIT_H

/*
 * BPF's programs as code of the host's processor: what the code of each processor
 * (bpf_jit_<cpu>.c) and the way the code is placed (bpf_jit.c) share.
 */

#include <linux/types.h>

struct bpf_prog;
struct bpf_binary_header;

struct jit {
	const struct bpf_prog *prog;
	/* Where the code is written, or nothing while it is only measured. */
	u8 *out;
	/* How many bytes there are so far. */
	u32 at;
	/* Where the code of each instruction begins, and at the end what leaves the program. */
	u32 *start;
	/* Each function of the program has its address now. */
	bool placed;
};

/* What is kept of a program between the two times the kernel asks for its code. */
struct bpf_jit_kept {
	u32 *start;
	struct bpf_binary_header *header;
	struct bpf_binary_header *copy;
	/* Where the code begins after the header's start, and its bytes. */
	u32 place;
	u32 len;
};

/*
 * Writes the whole program at jit->out, or measures it while that is NULL: false when it has
 * something that only the interpreter knows. What an instruction becomes never depends on an
 * address, so both times give the same length.
 */
bool hosted_jit_program(struct jit *jit);

/* What the code begins at a multiple of. There are 128 bytes to spare for it. */
#define HOSTED_JIT_ALIGN	64

/* What fills the pages around the code: an instruction that stops whoever runs it. */
#ifdef CONFIG_HOSTED_ARM64
#define HOSTED_JIT_FILL		0x00
#else
#define HOSTED_JIT_FILL		0xcc
#endif

#endif
