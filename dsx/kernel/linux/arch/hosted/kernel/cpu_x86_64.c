// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What the host's processor can do. The kernel runs as a host program, so `cpuid` answers here as it does
 * any program. Each of x86's words of features (asm/cpufeatures.h) is one register of one of its leaves; the
 * words Linux fills itself, from what it learns while it runs, have nothing to come from here.
 */

#include <linux/array_size.h>
#include <linux/bits.h>
#include <linux/types.h>

#include <asm/cpu_x86_64.h>

void hosted_cpuid(u32 leaf, u32 subleaf, u32 out[4])
{
	asm volatile("cpuid"
		     : "=a"(out[HOSTED_EAX]), "=b"(out[HOSTED_EBX]), "=c"(out[HOSTED_ECX]),
		       "=d"(out[HOSTED_EDX])
		     : "a"(leaf), "c"(subleaf));
}

/* Where each of x86's words of features comes from. A leaf of 0 marks a word Linux fills. */
static const struct {
	u32 leaf;
	u32 subleaf;
	u8 reg;
} hosted_words[NCAPINTS] = {
	[0]  = { 0x00000001, 0, HOSTED_EDX },
	[1]  = { 0x80000001, 0, HOSTED_EDX },
	[2]  = { 0x80860001, 0, HOSTED_EDX },
	[4]  = { 0x00000001, 0, HOSTED_ECX },
	[5]  = { 0xc0000001, 0, HOSTED_EDX },
	[6]  = { 0x80000001, 0, HOSTED_ECX },
	[9]  = { 0x00000007, 0, HOSTED_EBX },
	[10] = { 0x0000000d, 1, HOSTED_EAX },
	[12] = { 0x00000007, 1, HOSTED_EAX },
	[13] = { 0x80000008, 0, HOSTED_EBX },
	[14] = { 0x00000006, 0, HOSTED_EAX },
	[15] = { 0x8000000a, 0, HOSTED_EDX },
	[16] = { 0x00000007, 0, HOSTED_ECX },
	[17] = { 0x80000007, 0, HOSTED_EBX },
	[18] = { 0x00000007, 0, HOSTED_EDX },
	[19] = { 0x8000001f, 0, HOSTED_EAX },
	[20] = { 0x80000021, 0, HOSTED_EAX },
};

/*
 * The highest leaf of the range a leaf is in, or 0 when the processor has no such range.
 * Asking past the highest leaf gives another leaf's answer, so a word is read only below it.
 */
u32 hosted_highest(u32 leaf)
{
	u32 base = leaf & 0xffff0000, out[4];

	hosted_cpuid(base, 0, out);
	if (base && (out[HOSTED_EAX] & 0xffff0000) != base)
		return 0;
	return out[HOSTED_EAX];
}

bool hosted_cpu_word(unsigned int word, u32 *bits)
{
	u32 leaf = word < NCAPINTS ? hosted_words[word].leaf : 0, out[4];

	if (!leaf || hosted_highest(leaf) < leaf)
		return false;
	hosted_cpuid(leaf, hosted_words[word].subleaf, out);
	*bits = out[hosted_words[word].reg];
	return true;
}

bool hosted_cpu_keeps(u64 parts)
{
	u32 has, low, high;

	if (!hosted_cpu_word(X86_FEATURE_OSXSAVE / 32, &has) || !(has & BIT(X86_FEATURE_OSXSAVE % 32)))
		return false;
	asm volatile("xgetbv" : "=a"(low), "=d"(high) : "c"(0));
	return !(~((u64)high << 32 | low) & parts);
}

/*
 * The processors of Intel's that run slower for a while once they used vectors of 512 bits, as x86's Linux
 * lists them (zmm_exclusion_list): Skylake-X, Ice Lake and Tiger Lake.
 */
static bool slows_for_long_vectors(void)
{
	static const u8 models[] = { 0x55, 0x6a, 0x6c, 0x7d, 0x7e, 0x8c, 0x8d, 0x9d };
	unsigned int i, model;
	u32 out[4];

	hosted_cpuid(0, 0, out);
	/* "GenuineIntel" */
	if (out[HOSTED_EBX] != 0x756e6547 || out[HOSTED_EDX] != 0x49656e69 || out[HOSTED_ECX] != 0x6c65746e)
		return false;
	hosted_cpuid(1, 0, out);
	if (((out[HOSTED_EAX] >> 8) & 0xf) != 6)
		return false;
	model = ((out[HOSTED_EAX] >> 4) & 0xf) | ((out[HOSTED_EAX] >> 12) & 0xf0);
	for (i = 0; i < ARRAY_SIZE(models); i++)
		if (models[i] == model)
			return true;
	return false;
}

/* What the registers have to be for a feature that is about longer ones: SSE's, AVX's, and AVX-512's. */
#define PARTS_AVX	(BIT_ULL(1) | BIT_ULL(2))
#define PARTS_AVX512	(PARTS_AVX | BIT_ULL(5) | BIT_ULL(6) | BIT_ULL(7))

bool hosted_cpu_has(unsigned int number)
{
	u32 has;

	switch (number) {
	case X86_FEATURE_PREFER_YMM:
		return slows_for_long_vectors();
	case X86_FEATURE_AVX:
	case X86_FEATURE_AVX2:
	case X86_FEATURE_VAES:
	case X86_FEATURE_VPCLMULQDQ:
		if (!hosted_cpu_keeps(PARTS_AVX))
			return false;
		break;
	case X86_FEATURE_AVX512BW:
	case X86_FEATURE_AVX512VL:
		if (!hosted_cpu_keeps(PARTS_AVX512))
			return false;
		break;
	}
	return hosted_cpu_word(number / 32, &has) && has & BIT(number % 32);
}
