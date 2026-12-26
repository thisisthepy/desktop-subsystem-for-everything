// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The kernel's own use of the processor's vector registers, as its code for AES makes.
 *
 * The kernel is compiled without them, so no code of it that is interrupted or switched away from has a
 * value there. What has to be right is the rest:
 *
 * - A program's vector registers are in its compartment, or on a Linux host in its process, and nobody but
 *   the program changes them. So this code never runs there: in a compartment the call goes on in the
 *   kernel's process first. Nothing of the program's is kept and given back, for a signal, a fork and
 *   ptrace nothing changes, and what the kernel leaves in the registers, such as a key, is where no
 *   program looks. The way out could not be taken in the middle, as a thread that leaves its compartment
 *   does so at any instruction, with the general registers alone.
 * - In the kernel's process the registers are the host thread's, which is the processor. Code of the host's
 *   uses them as any program does, and an interrupt calls the host. So interrupts are off here, which also
 *   keeps the task on its processor. Each use is of a page of data at the most, some microseconds.
 * - The host's code that entered the kernel may count on the registers that a function of the host's
 *   architecture keeps for whoever calls it. On ARM64 those are the lower halves of v8 to v15, which are
 *   given back. On x86-64 no function keeps any for the kernel's convention of calls, and the host's
 *   compiler knows that.
 *
 * Code that does not use them pays nothing.
 */

#include <linux/bug.h>
#include <linux/export.h>
#include <linux/irqflags.h>
#include <linux/ktime.h>
#include <linux/minmax.h>
#include <linux/percpu.h>
#include <linux/preempt.h>

#include <asm/door.h>
#include <asm/inside.h>
#include <asm/vectors.h>

struct vectors {
	unsigned long flags;
	bool used;
#ifdef CONFIG_HOSTED_ARM64
	u64 kept[8];
#endif
#ifdef CONFIG_HOSTED_COUNTS_VECTORS
	u64 began;
	struct hosted_vectors_use use;
#endif
};

static DEFINE_PER_CPU(struct vectors, vectors);

#ifdef CONFIG_HOSTED_ARM64
/* vectors_arm64.S */
asmlinkage void hosted_vectors_keep(u64 *to);
asmlinkage void hosted_vectors_give_back(const u64 *from);
#endif

/*
 * Whoever asks has another way in C, which costs less for a few blocks than to go out of a compartment. An
 * interrupt never finds the registers in use, as interrupts are off then.
 */
bool hosted_vectors_usable(void)
{
	return !in_nmi() && !hosted_is_inside() && !this_cpu_read(vectors.used);
}
EXPORT_SYMBOL(hosted_vectors_usable);

void hosted_vectors_begin(void)
{
	bool left = hosted_is_inside();
	struct vectors *own;
	unsigned long flags;

	if (left)
		hosted_go_outside();
	local_irq_save(flags);
	own = this_cpu_ptr(&vectors);
	WARN_ON_ONCE(own->used);
	own->used = true;
	own->flags = flags;
#ifdef CONFIG_HOSTED_ARM64
	hosted_vectors_keep(own->kept);
#endif
#ifdef CONFIG_HOSTED_COUNTS_VECTORS
	own->use.left += left;
	own->began = ktime_get_mono_fast_ns();
#endif
}
EXPORT_SYMBOL(hosted_vectors_begin);

void hosted_vectors_end(void)
{
	struct vectors *own = this_cpu_ptr(&vectors);
	unsigned long flags = own->flags;

#ifdef CONFIG_HOSTED_COUNTS_VECTORS
	own->use.times++;
	own->use.longest = max(own->use.longest, ktime_get_mono_fast_ns() - own->began);
#endif
#ifdef CONFIG_HOSTED_ARM64
	hosted_vectors_give_back(own->kept);
#endif
	own->used = false;
	local_irq_restore(flags);
}
EXPORT_SYMBOL(hosted_vectors_end);

#ifdef CONFIG_HOSTED_COUNTS_VECTORS
void hosted_vectors_used(struct hosted_vectors_use *use)
{
	unsigned int cpu;

	*use = (struct hosted_vectors_use){};
	for_each_possible_cpu(cpu) {
		const struct hosted_vectors_use *one = &per_cpu(vectors, cpu).use;

		use->times += READ_ONCE(one->times);
		use->left += READ_ONCE(one->left);
		use->longest = max(use->longest, READ_ONCE(one->longest));
	}
}
#endif
