// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * /proc/cpuinfo: the host's own processor. The kernel runs as a host program, so `cpuid` here
 * answers as the host processor answers any program, and that is what each processor's entry
 * says, in the form x86 Linux gives it.
 *
 * The names of the features are x86's own: the build makes them from the pinned kernel's
 * arch/x86 feature list with its own script, the way x86 does (cpu_x86_64.c has the bits).
 */

#include <linux/cpumask.h>
#include <linux/init.h>
#include <linux/seq_file.h>
#include <linux/string.h>
#include <linux/types.h>

#include <asm/cpu_x86_64.h>

extern const char * const x86_cap_flags[NCAPINTS * 32];

static int hosted_show_cpuinfo(struct seq_file *m, void *v)
{
	unsigned int cpu = (unsigned long)v - 1, family, model, word, bit;
	u32 out[4], vendor[4] = { 0 };
	char name[49] = { 0 };

	hosted_cpuid(0, 0, out);
	vendor[0] = out[HOSTED_EBX];
	vendor[1] = out[HOSTED_EDX];
	vendor[2] = out[HOSTED_ECX];

	hosted_cpuid(1, 0, out);
	family = (out[HOSTED_EAX] >> 8) & 0xf;
	model = (out[HOSTED_EAX] >> 4) & 0xf;
	if (family == 0xf)
		family += (out[HOSTED_EAX] >> 20) & 0xff;
	if (family >= 6)
		model += ((out[HOSTED_EAX] >> 16) & 0xf) << 4;

	seq_printf(m, "processor\t: %u\n", cpu);
	seq_printf(m, "vendor_id\t: %s\n", (char *)vendor);
	seq_printf(m, "cpu family\t: %u\n", family);
	seq_printf(m, "model\t\t: %u\n", model);
	if (hosted_highest(0x80000004) >= 0x80000004) {
		for (word = 0; word < 3; word++)
			hosted_cpuid(0x80000002 + word, 0, (u32 *)name + 4 * word);
		seq_printf(m, "model name\t: %s\n", strim(name));
	}
	seq_printf(m, "stepping\t: %u\n", out[HOSTED_EAX] & 0xf);

	seq_puts(m, "flags\t\t:");
	for (word = 0; word < NCAPINTS; word++) {
		u32 has;

		if (!hosted_cpu_word(word, &has))
			continue;
		for (bit = 0; bit < 32; bit++) {
			const char *flag = x86_cap_flags[word * 32 + bit];

			if (flag && (has & (1u << bit)))
				seq_printf(m, " %s", flag);
		}
	}
	seq_puts(m, "\n\n");
	return 0;
}

/* Each online processor in turn; the position is its number, the value one more than it. */
static void *hosted_cpuinfo_start(struct seq_file *m, loff_t *pos)
{
	*pos = cpumask_next(*pos - 1, cpu_online_mask);
	return *pos < nr_cpu_ids ? (void *)(unsigned long)(*pos + 1) : NULL;
}

static void *hosted_cpuinfo_next(struct seq_file *m, void *v, loff_t *pos)
{
	(*pos)++;
	return hosted_cpuinfo_start(m, pos);
}

static void hosted_cpuinfo_stop(struct seq_file *m, void *v)
{
}

const struct seq_operations cpuinfo_op = {
	.start	= hosted_cpuinfo_start,
	.next	= hosted_cpuinfo_next,
	.stop	= hosted_cpuinfo_stop,
	.show	= hosted_show_cpuinfo,
};
