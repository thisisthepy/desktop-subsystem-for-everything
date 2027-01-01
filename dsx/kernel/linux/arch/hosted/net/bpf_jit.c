// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Where BPF's programs as code of the host's processor are placed, on every processor. The code
 * itself is the processor's (bpf_jit_<cpu>.c).
 *
 * The kernel's code is code of the host process, and so is what this makes. The pages with the
 * code can be read and run, and not written. The kernel writes the code at the pages' other
 * address, where all of its memory is, and the host then brings it to the processors.
 */

#include <linux/bpf.h>
#include <linux/filter.h>
#include <linux/kernel.h>
#include <linux/minmax.h>
#include <linux/mm.h>
#include <linux/random.h>
#include <linux/slab.h>
#include <linux/vmalloc.h>

#include <asm/host.h>
#include <asm/pgtable.h>

#include "bpf_jit.h"

void *bpf_jit_alloc_exec(unsigned long size)
{
	return __vmalloc_node_range(size, 1, VMALLOC_START, VMALLOC_END, GFP_KERNEL,
				    PAGE_READONLY_EXEC, VM_FLUSH_RESET_PERMS, NUMA_NO_NODE,
				    __builtin_return_address(0));
}

void bpf_jit_free_exec(void *addr)
{
	vfree(addr);
}

/* Writes pages of code, at the address where the kernel has all of its memory. */
static void write_code(void *to, const void *from, size_t len)
{
	while (len) {
		size_t part = min_t(size_t, len, PAGE_SIZE - offset_in_page(to));

		memcpy(page_address(vmalloc_to_page(to)) + offset_in_page(to), from, part);
		to += part;
		from += part;
		len -= part;
	}
}

/* Pages for the code, and what will be written there: instructions that no one may run. */
static bool place(struct bpf_jit_kept *kept)
{
#ifdef CONFIG_HOSTED_GRANULE_16K
	/* The host shows code in whole pages of its own, which vmalloc gives here anyway. */
	u32 size = round_up(sizeof(*kept->header) + kept->len + 128, HOSTED_GRANULE);
#else
	u32 size = round_up(sizeof(*kept->header) + kept->len + 128, PAGE_SIZE);
#endif
	u32 hole;

	if (bpf_jit_charge_modmem(size))
		return false;
	kept->copy = kvmalloc(size, GFP_KERNEL);
	kept->header = kept->copy ? bpf_jit_alloc_exec(size) : NULL;
	if (!kept->header) {
		kvfree(kept->copy);
		kept->copy = NULL;
		bpf_jit_uncharge_modmem(size);
		return false;
	}
	memset(kept->copy, HOSTED_JIT_FILL, size);
	kept->copy->size = size;
	/* Where it begins in the first page is not told. */
	hole = min_t(u32, size - (kept->len + sizeof(*kept->header)),
		     PAGE_SIZE - sizeof(*kept->header));
	kept->place = round_up(sizeof(*kept->header) +
			       get_random_u32_below(hole - (HOSTED_JIT_ALIGN - 1)), HOSTED_JIT_ALIGN);
	return true;
}

static void forget(struct bpf_prog *prog)
{
	struct bpf_jit_kept *kept = prog->aux->jit_data;

	if (!kept)
		return;
	kvfree(kept->copy);
	kvfree(kept->start);
	kfree(kept);
	prog->aux->jit_data = NULL;
}

void bpf_jit_free(struct bpf_prog *prog)
{
	if (prog->jited) {
		unsigned long header = (unsigned long)prog->bpf_func & PAGE_MASK;

		forget(prog);
		bpf_jit_binary_free((void *)header);
		WARN_ON_ONCE(!bpf_prog_kallsyms_verify_off(prog));
	}
	bpf_prog_unlock_free(prog);
}

/*
 * Makes the code of `prog`. The kernel asks twice for a program of several functions: at the
 * first time no function knows where the others are.
 */
static bool compile(struct bpf_prog *prog)
{
	struct bpf_jit_kept *kept = prog->aux->jit_data;
	struct jit jit = { .prog = prog, .placed = kept };

	if (!kept) {
		kept = kzalloc(sizeof(*kept), GFP_KERNEL);
		if (!kept)
			return false;
		prog->aux->jit_data = kept;
		kept->start = kvcalloc(prog->len + 1, sizeof(*kept->start), GFP_KERNEL);
		if (!kept->start)
			return false;
		jit.start = kept->start;
		if (!hosted_jit_program(&jit))
			return false;
		kept->len = jit.at;
		if (!place(kept))
			return false;
	}
	jit.start = kept->start;
	jit.out = (u8 *)kept->copy + kept->place;
	if (!hosted_jit_program(&jit) || WARN_ON_ONCE(jit.at != kept->len))
		return false;
	write_code(kept->header, kept->copy, kept->copy->size);
	/* The processors fetch the code where it runs, which they may have fetched before. */
	hosted_host->code_written((unsigned long)kept->header, kept->copy->size);
	if (bpf_jit_enable > 1)
		bpf_jit_dump(prog->len, kept->len, 2, jit.out);

	prog->bpf_func = (void *)kept->header + kept->place;
	prog->jited = 1;
	prog->jited_len = kept->len;
	if (!prog->is_func || jit.placed) {
		bpf_prog_fill_jited_linfo(prog, kept->start + 1);
		forget(prog);
	}
	return true;
}

struct bpf_prog *bpf_int_jit_compile(struct bpf_prog *prog)
{
	struct bpf_prog *blinded, *given = prog;

	if (!prog->jit_requested)
		return prog;
	/* The same program with its constants hidden, where the administrator asks for that. */
	blinded = bpf_jit_blind_constants(prog);
	if (IS_ERR(blinded))
		return prog;
	prog = blinded;
	if (!compile(prog)) {
		struct bpf_jit_kept *kept = prog->aux->jit_data;

		if (kept && kept->header) {
			u32 size = kept->copy->size;

			bpf_jit_free_exec(kept->header);
			bpf_jit_uncharge_modmem(size);
			/* Until its code was there, the program had the interpreter's entry. */
			if (prog->jited) {
				prog->bpf_func = NULL;
				prog->jited = 0;
				prog->jited_len = 0;
			}
		}
		forget(prog);
		prog = given;
	}
	if (blinded != given)
		bpf_jit_prog_release_other(prog, prog == given ? blinded : given);
	return prog;
}
