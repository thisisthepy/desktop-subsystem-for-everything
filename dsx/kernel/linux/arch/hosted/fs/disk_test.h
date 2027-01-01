/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * nfr4_a_disk_is_the_same_to_both_of_its_ciphers
 *
 * A disk of the guest's is encrypted by the kernel's library until the crypto API is there, and by that from
 * then on (disk_quicken()). What one wrote the other reads, or the user's data is lost:
 *
 * - A page is encrypted to bytes that are written down here, by both. They were made apart from the kernel, as
 *   encrypt-disk.py makes a disk, from a key of the host's, the disk's name and the page's number: also of
 *   numbers that do not fit 32 bits.
 * - Several pages at once are encrypted by either to the same bytes, and are read by the other. A page that
 *   was never written stays zeros.
 * - So are those of threads that are in the middle of it as the disk changes over.
 * - The first pages of a real disk, where the kernel has one, are the same before and after that, also read
 *   in pieces smaller than a page. Less than a page of it is refused, as the rest of the page would be
 *   missing to the cipher.
 *
 * It is a part of disk.c, whose functions nobody else has.
 */

#include <linux/hex.h>
#include <linux/kthread.h>
#include <linux/wait.h>

#define TEST_PAGES	(BOUNCE_SIZE >> PAGE_SHIFT)
#define TEST_THREADS	4
#define TEST_ROUNDS	20

/* The first and the last block of a page whose bytes are test_byte(), as they are on the disk "data". */
static const struct {
	u64 page;
	const char *first, *last;
} test_known[] __initconst = {
	{ 0, "c72d87cef30beb8ad2e61c5f6fccd829",
	  "29adaa6e5f5f2019f124979ae7b21c8c" },
	{ 1, "10336efc4bae79caa755fced8fd6c03a",
	  "c1376bcbd55e46ecbad06cf3a795e27b" },
	{ 0xffffffff, "4def8939fee677e52d2153b5afd725dc",
	  "ab8aff158d2b338890698586c360046d" },
	{ 0x100000000, "d12c5e53d96995f8fa6e6b2dca25d6d3",
	  "c06bfa7920b4cbaa895b3997548440e3" },
	{ 0x100000001, "5167f05427aa79dc8dff69a063c6efad",
	  "049fad2f972f5935388de413d89cda24" },
	{ 0x10000000003, "baf710bfbbec8a540957c0fe7c58456b",
	  "0f1cfaac129de5c588f8a3bb110f33b6" },
};

static const char *test_wrong;

static u8 test_byte(u64 page, unsigned int at)
{
	return at * 7 + at / 251 + page * 13 + 1;
}

static void test_fill(u8 *bytes, u64 page, unsigned int pages)
{
	unsigned int i, at;

	for (i = 0; i < pages; i++)
		for (at = 0; at < PAGE_SIZE; at++)
			bytes[i * PAGE_SIZE + at] = test_byte(page + i, at);
}

static bool test_filled(const u8 *bytes, u64 page, unsigned int pages)
{
	unsigned int i, at;

	for (i = 0; i < pages; i++)
		for (at = 0; at < PAGE_SIZE; at++)
			if (bytes[i * PAGE_SIZE + at] != test_byte(page + i, at))
				return false;
	return true;
}

/* A disk with nothing but its keys, which are those of the disk "data" for a secret of the test's own. */
static struct disk *__init test_disk(void)
{
	struct disk *disk = kzalloc(sizeof(*disk), GFP_KERNEL);
	u8 secret[HOSTED_DISK_KEY];
	unsigned int i;

	if (!disk)
		return NULL;
	for (i = 0; i < sizeof(secret); i++)
		secret[i] = i * 5 + 2;
	strscpy(disk->name, "data", DISK_NAME_LEN);
	disk->cipher = disk_cipher_of(disk->name, secret);
	if (!IS_ERR(disk->cipher))
		return disk;
	kfree(disk);
	return NULL;
}

static void __init test_quicken(struct disk *disk)
{
	mutex_lock(&disks_lock);
	disk_quicken(disk);
	mutex_unlock(&disks_lock);
}

static void __init test_disk_ends(struct disk *disk)
{
	if (!disk)
		return;
	if (disk->quick)
		crypto_free_sync_skcipher(disk->quick);
	kfree_sensitive(disk->cipher);
	kfree(disk);
}

static const char *__init test_answers(struct disk *disk, u8 *bytes)
{
	u8 first[AES_BLOCK_SIZE], last[AES_BLOCK_SIZE];
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(test_known); i++) {
		u64 page = test_known[i].page;

		if (hex2bin(first, test_known[i].first, sizeof(first)) ||
		    hex2bin(last, test_known[i].last, sizeof(last)))
			return "what is written down is no block";
		test_fill(bytes, page, 1);
		if (disk_crypt(disk, bytes, page << PAGE_SHIFT, PAGE_SIZE, true))
			return "a page was not encrypted";
		if (memcmp(bytes, first, sizeof(first)) ||
		    memcmp(bytes + PAGE_SIZE - sizeof(last), last, sizeof(last)))
			return disk->quick ? "the crypto API encrypts a page to other bytes than those written down" :
					     "the library encrypts a page to other bytes than those written down";
		if (disk_crypt(disk, bytes, page << PAGE_SHIFT, PAGE_SIZE, false) ||
		    !test_filled(bytes, page, 1))
			return "a page is not what it was after it was decrypted";
	}
	return NULL;
}

/* What `one` writes is what `other` writes, and `other` reads it. */
static const char *__init test_both(struct disk *one, struct disk *other, u8 *bytes, u8 *others)
{
	/* From the first page, over the end of 32 bits of pages, and over that of 32 bits of bytes. */
	static const u64 froms[] __initconst = { 0, 1, 0xfffffff8, 0x100000000, 0xffff8 };
	unsigned long length = TEST_PAGES * PAGE_SIZE;
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(froms); i++) {
		u64 at = froms[i] << PAGE_SHIFT;

		test_fill(bytes, froms[i], TEST_PAGES);
		test_fill(others, froms[i], TEST_PAGES);
		if (disk_crypt(one, bytes, at, length, true) || disk_crypt(other, others, at, length, true))
			return "pages were not encrypted";
		if (memcmp(bytes, others, length))
			return "several pages are encrypted to other bytes by the one than by the other";
		/* As a page is that nobody wrote yet. */
		memset(bytes + PAGE_SIZE, 0, PAGE_SIZE);
		if (disk_crypt(other, bytes, at, length, false))
			return "pages were not decrypted";
		if (memchr_inv(bytes + PAGE_SIZE, 0, PAGE_SIZE))
			return "a page that was never written is not zeros";
		if (!test_filled(bytes, froms[i], 1) ||
		    !test_filled(bytes + 2 * PAGE_SIZE, froms[i] + 2, TEST_PAGES - 2))
			return "one does not read what the other wrote";
	}
	return NULL;
}

/* Threads that write and read while their disk changes over. */
static struct disk *test_changes, *test_stays;
static atomic_t test_passes, test_within, test_there;
static DECLARE_WAIT_QUEUE_HEAD(test_waits);
static bool test_over;

static int test_thread(void *data)
{
	unsigned long length = TEST_PAGES * PAGE_SIZE;
	u64 page = 0xfffffff8 + (unsigned long)data * TEST_PAGES;
	u8 *bytes = (u8 *)__get_free_pages(GFP_KERNEL, BOUNCE_ORDER);
	bool writes = false;

	while (bytes && !READ_ONCE(test_over)) {
		int error;

		writes = !writes;
		test_fill(bytes, page, TEST_PAGES);
		/* The one that changes writes what the other reads, and the other way round. */
		error = writes ? 0 : disk_crypt(test_stays, bytes, page << PAGE_SHIFT, length, true);
		atomic_inc(&test_within);
		error = error ?: disk_crypt(test_changes, bytes, page << PAGE_SHIFT, length, writes);
		atomic_dec(&test_within);
		if (writes)
			error = error ?: disk_crypt(test_stays, bytes, page << PAGE_SHIFT, length, false);
		if (error || !test_filled(bytes, page, TEST_PAGES))
			WRITE_ONCE(test_wrong, "pages were lost as their disk changed over");
		atomic_inc(&test_passes);
		wake_up(&test_waits);
		cond_resched();
	}
	if (!bytes)
		WRITE_ONCE(test_wrong, "there was no memory");
	free_pages((unsigned long)bytes, BOUNCE_ORDER);
	atomic_dec(&test_there);
	wake_up(&test_waits);
	return 0;
}

/* Every thread has gone through `more` passes on average, or there is nobody or no need to wait for. */
static void __init test_go_on(unsigned int more)
{
	int until = atomic_read(&test_passes) + more * TEST_THREADS;

	wait_event(test_waits, atomic_read(&test_passes) >= until || READ_ONCE(test_wrong) ||
			       !atomic_read(&test_there));
}

/* How many calls were under way as their disk changed over, of all rounds. */
static unsigned int __init test_change(void)
{
	unsigned int round, met = 0;
	unsigned long i;

	for (round = 0; round < TEST_ROUNDS && !test_wrong; round++) {
		test_changes = test_disk();
		if (!test_changes) {
			test_wrong = "there was no memory";
			break;
		}
		WRITE_ONCE(test_over, false);
		for (i = 0; i < TEST_THREADS; i++) {
			struct task_struct *task;

			atomic_inc(&test_there);
			task = kthread_run(test_thread, (void *)i, "disk_test/%lu", i);
			if (IS_ERR(task)) {
				atomic_dec(&test_there);
				WRITE_ONCE(test_wrong, "there was no thread");
			}
		}
		test_go_on(2);
		met += atomic_read(&test_within);
		test_quicken(test_changes);
		test_go_on(2);
		WRITE_ONCE(test_over, true);
		wait_event(test_waits, !atomic_read(&test_there));
		test_disk_ends(test_changes);
	}
	return met;
}

/* -------- the first pages of a real disk -------- */

static u8 *test_before __initdata;

/* Reads them as a file system does, with `pieces` into parts of pages. */
static int __init test_read(struct disk *disk, u8 *bytes, bool pieces)
{
	static const unsigned int parts[] __initconst = { 512, 1024, PAGE_SIZE - 1536 };
	struct bio *bio = bio_alloc(disk->gendisk->part0, TEST_PAGES * ARRAY_SIZE(parts), REQ_OP_READ,
				    GFP_KERNEL);
	unsigned int i, part;
	int error;

	for (i = 0; i < TEST_PAGES; i++) {
		struct page *page = virt_to_page(bytes + i * PAGE_SIZE);
		unsigned int at = 0;

		if (!pieces) {
			__bio_add_page(bio, page, PAGE_SIZE, 0);
			continue;
		}
		for (part = 0; part < ARRAY_SIZE(parts); at += parts[part++])
			__bio_add_page(bio, page, parts[part], at);
	}
	error = submit_bio_wait(bio);
	bio_put(bio);
	return error;
}

/* Whether a bio for the second sector alone is refused. */
static bool __init test_refuses_less(struct disk *disk, u8 *bytes)
{
	struct bio *bio = bio_alloc(disk->gendisk->part0, 1, REQ_OP_READ, GFP_KERNEL);
	int error;

	bio->bi_iter.bi_sector = 1;
	__bio_add_page(bio, virt_to_page(bytes), SECTOR_SIZE, 0);
	error = submit_bio_wait(bio);
	bio_put(bio);
	return error == -EINVAL;
}

static struct disk *__init test_real(void)
{
	struct disk *disk;

	list_for_each_entry(disk, &disks, among)
		if (disk->cipher && get_capacity(disk->gendisk) >= TEST_PAGES << (PAGE_SHIFT - SECTOR_SHIFT))
			return disk;
	return NULL;
}

/* Before any disk changes over. */
static void __init disk_test_begins(void)
{
	struct disk *disk = test_real();

	if (!disk)
		return;
	test_before = (u8 *)__get_free_pages(GFP_KERNEL, BOUNCE_ORDER);
	if (disk->quick || !test_before || test_read(disk, test_before, false))
		test_wrong = "a disk was not read before it changed over";
}

static const char *__init test_reads(u8 *bytes)
{
	struct disk *disk = test_real();
	int pieces;

	if (!disk)
		return NULL;
	if (!memchr_inv(test_before, 0, TEST_PAGES * PAGE_SIZE))
		return "the disk has nothing in its first pages";
	for (pieces = 0; pieces < 2; pieces++) {
		memset(bytes, 0xa5, TEST_PAGES * PAGE_SIZE);
		if (test_read(disk, bytes, pieces))
			return "a disk was not read after it changed over";
		if (memcmp(bytes, test_before, TEST_PAGES * PAGE_SIZE))
			return "a disk reads differently after it changed over";
	}
	if (!test_refuses_less(disk, bytes))
		return "a part of an encrypted page was read";
	return NULL;
}

/* After those that are there did. */
static void __init disk_test(void)
{
	u8 *bytes = (u8 *)__get_free_pages(GFP_KERNEL, BOUNCE_ORDER);
	u8 *others = (u8 *)__get_free_pages(GFP_KERNEL, BOUNCE_ORDER);
	struct disk *quick = test_disk();
	unsigned int met = 0;

	test_stays = test_disk();
	if (!bytes || !others || !quick || !test_stays)
		test_wrong = "there was no memory";
	if (!test_wrong)
		test_wrong = test_answers(quick, bytes);
	if (!test_wrong)
		test_quicken(quick);
	/* Without the instructions there is one way alone. */
	if (!test_wrong && quick->quick) {
		test_wrong = test_answers(quick, bytes);
		if (!test_wrong)
			test_wrong = test_both(quick, test_stays, bytes, others);
		if (!test_wrong)
			test_wrong = test_both(test_stays, quick, bytes, others);
		if (!test_wrong)
			met = test_change();
	}
	if (!test_wrong)
		test_wrong = test_reads(bytes);
	pr_info("the ciphers: %u calls were under way as their disk changed over, %s is read by %s\n", met,
		test_real() ? test_real()->name : "no disk",
		quick && quick->quick ? crypto_skcipher_driver_name(&quick->quick->base) : "the library alone");
	pr_info("the ciphers: %s: %s\n", test_wrong ? "FAILED" : "PASSED",
		test_wrong ?: "what is on a disk is the same to both");
	free_pages((unsigned long)test_before, BOUNCE_ORDER);
	free_pages((unsigned long)bytes, BOUNCE_ORDER);
	free_pages((unsigned long)others, BOUNCE_ORDER);
	test_disk_ends(test_stays);
	test_disk_ends(quick);
}
