// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr4_the_kernels_aes_by_the_processors_instructions_is_the_one_in_c
 *
 * Where the processor has instructions for AES, a page of a file (AES-256-XTS) is encrypted by them, to the
 * very bytes the C code makes and back. So it is while others on the same processor and on the others do the
 * same with other bytes, and interrupts come all the time, from the timer and from the other processors: what
 * one has in the vector registers is nobody else's. Interrupts are never off for long meanwhile.
 *
 * It says what a page takes in both ways, and for how long interrupts were off at most.
 */

#include <crypto/internal/simd.h>
#include <crypto/skcipher.h>

#include <linux/completion.h>
#include <linux/cpu.h>
#include <linux/init.h>
#include <linux/irqflags.h>
#include <linux/kthread.h>
#include <linux/ktime.h>
#include <linux/math64.h>
#include <linux/scatterlist.h>
#include <linux/slab.h>
#include <linux/smp.h>
#include <linux/string.h>

#include "../../../crypto/internal.h"

#include <asm/vectors.h>
#ifdef CONFIG_HOSTED_X86_64
#include "../../x86/include/asm/cpufeatures.h"
#include <asm/cpu_x86_64.h>
#else
#include <asm/elf.h>
#include <asm/hwcap.h>
#endif

#define KEY	64
#define PAGES	2000
#define THREADS	8

/* None of this goes with what is only for the start: a thread is on its way out of here after it said it is done. */
static struct crypto_sync_skcipher *in_c, *quick;
static const char *wrong;

struct one {
	struct page *page, *plain;
	unsigned int number;
	struct completion done;
};

static bool __init has_instructions(void)
{
#ifdef CONFIG_HOSTED_X86_64
	return hosted_cpu_has(X86_FEATURE_AES);
#else
	return hosted_elf_hwcap & HWCAP_AES;
#endif
}

static int crypt(struct crypto_sync_skcipher *with, struct page *page, u64 number, bool encrypts)
{
	SYNC_SKCIPHER_REQUEST_ON_STACK(request, with);
	__le64 place[2] = { cpu_to_le64(number) };
	struct scatterlist list;

	skcipher_request_set_callback(request, 0, NULL, NULL);
	sg_init_table(&list, 1);
	sg_set_page(&list, page, PAGE_SIZE, 0);
	skcipher_request_set_crypt(request, &list, &list, PAGE_SIZE, place);
	return encrypts ? crypto_skcipher_encrypt(request) : crypto_skcipher_decrypt(request);
}

static void nothing(void *unused)
{
}

/* One of those that do it at the same time: there and back, in either order of the two ways. */
static int runs(void *data)
{
	struct one *one = data;
	unsigned int i;

	for (i = 0; i < PAGES && !READ_ONCE(wrong); i++) {
		bool first = (i + one->number) & 1;
		u64 number = (u64)one->number << 32 | i;

		if (crypt(first ? in_c : quick, one->page, number, true))
			WRITE_ONCE(wrong, "a page was not encrypted");
		if (crypt(first ? quick : in_c, one->page, number, false))
			WRITE_ONCE(wrong, "a page was not decrypted");
		if (memcmp(page_address(one->page), page_address(one->plain), PAGE_SIZE))
			WRITE_ONCE(wrong, "a page is not what it was, there and back in two ways");
		/* Whoever is in the middle of a page elsewhere has to take this. */
		if (!(i % 16))
			smp_call_function(nothing, NULL, 0);
		cond_resched();
	}
	complete(&one->done);
	return 0;
}

static void __init at_once(void)
{
	static struct one all[THREADS] __initdata;
	unsigned int i, cpu = cpumask_first(cpu_online_mask), at;

	for (i = 0; i < THREADS; i++) {
		struct one *one = &all[i];
		struct task_struct *task;

		init_completion(&one->done);
		one->number = i;
		one->page = alloc_page(GFP_KERNEL);
		one->plain = alloc_page(GFP_KERNEL);
		if (!one->page || !one->plain) {
			wrong = "there was no memory";
			complete(&one->done);
			continue;
		}
		for (at = 0; at < PAGE_SIZE; at++)
			((u8 *)page_address(one->plain))[at] = at * 7 + i;
		copy_page(page_address(one->page), page_address(one->plain));
		task = kthread_create(runs, one, "aes_test/%u", i);
		if (IS_ERR(task)) {
			wrong = "there was no thread";
			complete(&one->done);
			continue;
		}
		/* Two on each processor, as far as there are any. */
		kthread_bind(task, cpu);
		if (i & 1)
			cpu = cpumask_next_wrap(cpu, cpu_online_mask);
		wake_up_process(task);
	}
	for (i = 0; i < THREADS; i++) {
		wait_for_completion(&all[i].done);
		if (all[i].page)
			__free_page(all[i].page);
		if (all[i].plain)
			__free_page(all[i].plain);
	}
}

static u64 __init page_takes(struct crypto_sync_skcipher *with, struct page *page)
{
	u64 began = ktime_get_ns();
	unsigned int i;

	for (i = 0; i < PAGES; i++) {
		if (crypt(with, page, i, true))
			wrong = "a page was not encrypted";
		cond_resched();
	}
	return div_u64(ktime_get_ns() - began, PAGES);
}

#ifdef CONFIG_CRYPTO_SELFTESTS
static u64 tests_began __initdata;

/* Right before the crypto API begins with the tests of all that was registered, in its own late_initcall(). */
static int __init tests_begin(void)
{
	tests_began = ktime_get_ns();
	return 0;
}
late_initcall(tests_begin);

/* An algorithm that is being tested, held, or NULL. */
static struct crypto_larval *__init is_tested(void)
{
	struct crypto_larval *found = NULL;
	struct crypto_alg *alg;

	down_read(&crypto_alg_sem);
	list_for_each_entry(alg, &crypto_alg_list, cra_list) {
		if (crypto_is_larval(alg) && crypto_is_test_larval((struct crypto_larval *)alg)) {
			found = (struct crypto_larval *)crypto_alg_get(alg);
			break;
		}
	}
	up_read(&crypto_alg_sem);
	return found;
}

/*
 * The crypto API's own tests run in threads. Waits until all are over, however long one takes, and says how long
 * that was. Who asks for an algorithm meanwhile gives it up after a minute, and has nobody use it.
 */
static void __init tests_end(void)
{
	struct crypto_larval *larval;

	while ((larval = is_tested())) {
		wait_for_completion(&larval->completion);
		crypto_alg_put(&larval->alg);
	}
	pr_info("hosted_aes: the crypto API's own tests took %llu ms\n",
		div_u64(ktime_get_ns() - tests_began, NSEC_PER_MSEC));
}
#else
static void __init tests_end(void)
{
}
#endif

static int __init aes_test(void)
{
	bool has = has_instructions();
	struct hosted_vectors_use use;
	struct page *page = NULL;
	const char *name = "";
	u64 took[2] = {};
	unsigned int i;
	u8 key[KEY];

	tests_end();
	for (i = 0; i < KEY; i++)
		key[i] = i * 3 + 1;
	in_c = crypto_alloc_sync_skcipher("xts(ecb(aes-generic))", 0, 0);
	quick = crypto_alloc_sync_skcipher("xts(aes)", 0, 0);
	if (IS_ERR(in_c) || IS_ERR(quick)) {
		wrong = "there is no AES-256-XTS";
	} else if (crypto_sync_skcipher_setkey(in_c, key, KEY) ||
		   crypto_sync_skcipher_setkey(quick, key, KEY)) {
		wrong = "it takes no key";
	} else {
		name = crypto_skcipher_driver_name(&quick->base);
		if (has == !!strstr(name, "generic"))
			wrong = has ? "the processor's instructions are not used" :
				      "instructions are used that the processor does not have";
		at_once();
		page = alloc_page(GFP_KERNEL | __GFP_ZERO);
	}
	if (page) {
		took[0] = page_takes(in_c, page);
		took[1] = page_takes(quick, page);
		__free_page(page);
	}
	hosted_vectors_used(&use);
	if (!wrong && has && !use.times)
		wrong = "nobody used the vector registers";
	pr_info("hosted_aes: a page takes %llu ns in C and %llu ns by %s; interrupts were off for %llu ns at most, in %llu uses\n",
		took[0], took[1], name, use.longest, use.times);
	pr_info("hosted_aes: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "what is encrypted by either way is the same, whatever comes in between");
	if (!IS_ERR(in_c))
		crypto_free_sync_skcipher(in_c);
	if (!IS_ERR(quick))
		crypto_free_sync_skcipher(quick);
	return 0;
}
late_initcall_sync(aes_test);
