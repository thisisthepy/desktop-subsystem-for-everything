// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Disks that are files of the host.
 *
 * Each is a file in one of the folders the host shares, named on the kernel's command line:
 *
 *   hosted_disk=<name>=<folder>/<path of the file in it>
 *
 * and is the block device <name>, to be read only. What a file system reads to know its files goes through the
 * kernel's cache, as for any disk. The files themselves need not: the disk gives a file system
 * that asks (DAX) the host's own pages of the file, so a program that maps or reads one uses
 * the one copy that the host's cache has, as with the files of a shared folder.
 *
 * The host shows the pages 64 KiB at a time, when the first of them is asked for, and they stay
 * shown: nobody says when the last use of one is over, and the memory is the host's cache, which
 * it takes back without asking. What stays is the records of the pages. A page that the kernel
 * itself only read, for a program's read(), it lets go of as it is done with it, since a host may
 * count it as this process's for as long as it does not (dax_copy_to_iter).
 *
 * What such a file holds may come to the host only once it is read here, a piece at a time (pieces.c).
 *
 * A disk the guest may write is named with hosted_disk_writable= in the same way. It has no DAX:
 * what is written goes to the host's file, and has reached the host's disk when a flush returns.
 * What hosted_disk_grows=<name> names of these, once for each, grows while it is used, with its last part, when the
 * host's volume is larger than it is (hosted_disk_grow()).
 * Its file has holes, and the host's volume may have no room for them when they are written, so the
 * file systems on such a disk are kept whole on a volume that is full (room.c).
 * What the guest says it has no use for any more (a discard) is zeros then, and takes no room on
 * the host's disk, also when it says so of a few blocks at a time (room_rest()). Its file is read and
 * written past the host's cache, in whole pages, so what the kernel's cache has of it is in memory
 * once. The host then has each write wait for its disk, however small, so small writes that a file
 * system submits together and that are beside each other go to the host as one (disk_gather()).
 *
 * When the host has a key for such a disk (disk_key), every page of it is encrypted on the
 * host's disk (AES-256-XTS, the page's number the tweak, with a key made for the disk from the
 * host's), so nothing a file system keeps there, names and sizes included, is plain text on the
 * host. A page that is all zeros on the host's disk was never written, or was discarded, and
 * reads as zeros.
 *
 * With hosted_disk_later on the command line disks also come and go while the kernel runs, as a
 * guest needs that starts and ends whole systems. The device "hosted" has two files then:
 *
 *   echo "read <name>=<folder>/<path>" > /sys/devices/platform/hosted/add
 *   echo "<name>" > /sys/devices/platform/hosted/remove
 *
 * where "write" adds a disk the guest may write and "grow" one that grows as well. "attach" and
 * "attach-read" add a disk that is somebody else's: the file of an image, in whatever format the
 * host knows, or a device of the host's (HOSTED_DISK). It has the sectors that it was made with, since
 * the places of its partitions are counted in them, no key and no DAX. A disk that is
 * removed is gone as if it had never been there: the host shows nothing of its file any more and
 * has it closed when the write returns, so the host may move or delete it. One that somebody still
 * uses is not removed (-EBUSY). Only a program with CAP_SYS_ADMIN outside every PID namespace may
 * write there: the root of a system in the guest has its own files and no disk of another's.
 */

#define pr_fmt(fmt) "hosted_disk: " fmt

#include <crypto/aes.h>
#include <crypto/b128ops.h>
#include <crypto/gf128mul.h>
#include <crypto/sha2.h>
#include <crypto/skcipher.h>
#include <linux/bio.h>
#include <linux/blkdev.h>
#include <linux/capability.h>
#include <linux/dax.h>
#include <linux/err.h>
#include <linux/file.h>
#include <linux/init.h>
#include <linux/iomap.h>
#include <linux/list.h>
#include <linux/mutex.h>
#include <linux/pid_namespace.h>
#include <linux/platform_device.h>
#include <linux/scatterlist.h>
#include <linux/sizes.h>
#include <linux/slab.h>
#include <linux/sort.h>
#include <linux/string.h>
#include <linux/unaligned.h>
#include <linux/workqueue.h>

#include <asm/host.h>
#include <asm/spent.h>

#include <../block/blk.h>

#include "bow.h"
#include "dax-offsets.h"
#include "grow.h"
#include "loop.h"
#include "pieces.h"
#include "places.h"
#include "room.h"

struct disk {
	/* The host's number for the open file. */
	unsigned long open;
	/*
	 * The file is read and written in pieces of so many bytes: a page, or a sector of a disk that is only read or
	 * is somebody else's. The disk's logical blocks are as large, so nobody asks for less.
	 */
	unsigned int unit;
	bool foreign;
	/* Its pages, for a disk that is only read. */
	struct pieces pieces;
	/* The keys of every page (data, tweaks), NULL for a disk the host has no key for. */
	struct crypto_aes_ctx *cipher;
	/* The same with the processor's instructions, once the kernel has them for that (disk_quicken()). */
	struct crypto_sync_skcipher *quick;
	/* The room its file has on the host's volume, for a disk that grows with that, or NULL. */
	struct room *room;
	/* The block device's name, for what the kernel's log says of it. */
	char name[DISK_NAME_LEN];
	/* The block device, and what gives a file system the host's own pages of it, or NULL. */
	struct gendisk *gendisk;
	struct dax_device *dax;
	/* The disk is being removed: nobody opens it any more. Changed with its open_mutex held. */
	bool leaving;
	/* Its place among all disks. */
	struct list_head among;
};

/* All disks, and who adds or removes one holds the lock. */
static LIST_HEAD(disks);
static DEFINE_MUTEX(disks_lock);

/* The most bytes one call moves through pages of its own. */
#define BOUNCE_ORDER	4
#define BOUNCE_SIZE	(PAGE_SIZE << BOUNCE_ORDER)

static long disk_direct_access(struct dax_device *dax, pgoff_t page, long count,
			       enum dax_access_mode mode, void **address, unsigned long *pfn)
{
	struct disk *disk = dax_get_private(dax);

	return disk ? pieces_access(&disk->pieces, page, address, pfn) : -ENXIO;
}

/*
 * Copies `bytes` bytes at `address`, in the host's own pages of a disk, for a read of a file there
 * (--wrap in the Makefile), and lets go of each page whose end it reached. The page that a read
 * ends inside of is likely the next one's too: it goes when that reaches its end.
 */
size_t __real_dax_copy_to_iter(struct dax_device *dax, pgoff_t page, void *address, size_t bytes,
			       struct iov_iter *to);
size_t __wrap_dax_copy_to_iter(struct dax_device *dax, pgoff_t page, void *address, size_t bytes,
			       struct iov_iter *to);
size_t __wrap_dax_copy_to_iter(struct dax_device *dax, pgoff_t page, void *address, size_t bytes,
			       struct iov_iter *to)
{
	size_t copied = __real_dax_copy_to_iter(dax, page, address, bytes, to);
	unsigned long first = (unsigned long)address & PAGE_MASK;
	unsigned long end = ((unsigned long)address + copied) & PAGE_MASK;

	if (end > first)
		hosted_host->file_rest(__pa(first), end - first);
	return copied;
}

/*
 * Files that are only read may have a page in common: a file system keeps equal blocks once, and
 * a file in a file of the disk (loop.c) has its pages from there. The kernel's records of a page
 * name one file, unless its file system says, as a program's page fault is answered, that others
 * may have the page too. Then it counts them, and it does so where the fault brings the page into
 * the file. It would also take a page that the file has already from every program that maps it
 * there, so it is told only when the file does not have it yet (--wrap in the Makefile).
 */
int __real_iomap_iter(struct iomap_iter *iter, const struct iomap_ops *operations);
int __wrap_iomap_iter(struct iomap_iter *iter, const struct iomap_ops *operations);
int __wrap_iomap_iter(struct iomap_iter *iter, const struct iomap_ops *operations)
{
	int more = __real_iomap_iter(iter, operations);
	void *entry;

	if (more <= 0 || !(iter->flags & IOMAP_DAX))
		return more;
	/* A file in a file of the disk has the holes of that one too. */
	hosted_loop_holes(iter);
	if (!(iter->flags & IOMAP_FAULT) || iter->iomap.type != IOMAP_MAPPED ||
	    !sb_rdonly(iter->inode->i_sb))
		return more;
	/* The one who answers the fault has the entry locked: it stays as it is until then. */
	entry = xa_load(&iter->inode->i_mapping->i_pages, iter->pos >> PAGE_SHIFT);
	if (!entry || (xa_to_value(entry) & (DAX_ENTRY_ZERO | DAX_ENTRY_EMPTY)))
		iter->iomap.flags |= IOMAP_F_SHARED;
	return more;
}

/*
 * As it brings a page into a file that others may have too, fs/dax.c first takes the page from every
 * program that maps it there (--wrap in the Makefile). The file did not have it until now: its entry
 * says so (empty), and whoever maps a page of a file has it from an entry that names it. So there
 * is nobody to take it from. Looking for them all the same is dear: it goes through every mapping
 * of the file in every program, and while it is in a program where another thread takes pages away
 * as well, the memory manager can no longer tell which pages are concerned. The host is then told
 * of all of that program's memory again, for one page that nobody had.
 */
void __real_unmap_mapping_pages(struct address_space *mapping, pgoff_t start, pgoff_t count,
				bool even_cows);
void __wrap_unmap_mapping_pages(struct address_space *mapping, pgoff_t start, pgoff_t count,
				bool even_cows);
void __wrap_unmap_mapping_pages(struct address_space *mapping, pgoff_t start, pgoff_t count,
				bool even_cows)
{
	if (count == 1 && !even_cows && dax_mapping(mapping)) {
		void *entry = xa_load(&mapping->i_pages, start);

		if (xa_is_value(entry) && (xa_to_value(entry) & DAX_ENTRY_EMPTY))
			return;
	}
	__real_unmap_mapping_pages(mapping, start, count, even_cows);
}

static int disk_zero_page_range(struct dax_device *dax, pgoff_t page, size_t count)
{
	return -EROFS;
}

static const struct dax_operations disk_dax_operations = {
	.direct_access		= disk_direct_access,
	.zero_page_range	= disk_zero_page_range,
};

/*
 * Encrypts or decrypts the `length` bytes at `bytes`, whole pages from byte `at` of the disk:
 * AES-256-XTS, each page a unit whose number is its tweak. The kernel's AES library does it until the
 * crypto API's algorithms are there, which come later in the start than the first disks.
 */
static int disk_crypt_quickly(struct crypto_sync_skcipher *quick, char *bytes, unsigned long page,
			      bool encrypt)
{
	SYNC_SKCIPHER_REQUEST_ON_STACK(request, quick);
	__le64 place[AES_BLOCK_SIZE / sizeof(__le64)] = { cpu_to_le64(page) };
	struct scatterlist list;

	skcipher_request_set_callback(request, 0, NULL, NULL);
	sg_init_one(&list, bytes, PAGE_SIZE);
	skcipher_request_set_crypt(request, &list, &list, PAGE_SIZE, place);
	return encrypt ? crypto_skcipher_encrypt(request) : crypto_skcipher_decrypt(request);
}

static int disk_crypt(struct disk *disk, char *bytes, unsigned long at, unsigned long length,
		      bool encrypt)
{
	struct crypto_sync_skcipher *quick = smp_load_acquire(&disk->quick);
	unsigned long done, offset;

	for (done = 0; done < length; done += PAGE_SIZE) {
		u8 first[AES_BLOCK_SIZE] = {};
		u64 began = hosted_spent_now();
		le128 tweak;

		/* Never written, or discarded: zeros, as a disk without a key has them. */
		if (!encrypt && !memchr_inv(bytes + done, 0, PAGE_SIZE))
			continue;
		if (quick) {
			int error = disk_crypt_quickly(quick, bytes + done, (at + done) >> PAGE_SHIFT,
						       encrypt);

			if (error)
				return error;
			hosted_spent_ciphered(encrypt ? HOSTED_SPENT_DISK_WRITTEN : HOSTED_SPENT_DISK_READ,
					      began);
			continue;
		}
		put_unaligned_le64((at + done) >> PAGE_SHIFT, first);
		aes_encrypt(&disk->cipher[1], first, first);
		memcpy(&tweak, first, sizeof(tweak));
		for (offset = 0; offset < PAGE_SIZE; offset += AES_BLOCK_SIZE) {
			le128 *block = (le128 *)(bytes + done + offset);

			le128_xor(block, block, &tweak);
			if (encrypt)
				aes_encrypt(&disk->cipher[0], (u8 *)block, (u8 *)block);
			else
				aes_decrypt(&disk->cipher[0], (u8 *)block, (u8 *)block);
			le128_xor(block, block, &tweak);
			gf128mul_x_ble(&tweak, &tweak);
		}
		memzero_explicit(&tweak, sizeof(tweak));
		hosted_spent_ciphered(encrypt ? HOSTED_SPENT_DISK_WRITTEN : HOSTED_SPENT_DISK_READ, began);
	}
	return 0;
}

/* Moves `length` bytes, whole units of the disk, between `bytes` and the disk's file at byte `at`. */
static int disk_move(struct disk *disk, char *bytes, unsigned long at, unsigned long length,
		     bool write)
{
	unsigned long done = 0, some, whole;
	long moved;

	do {
		unsigned long open = disk->open;
		u64 from = at + done;

		some = length - done;
		if (disk->room)
			some = room_find(disk->room, from, some, &open, &from);
		if (write)
			moved = hosted_file_write(open, from, bytes + done, some);
		else
			moved = hosted_host->file_read(open, from, bytes + done, some);
		/* The host's volume was full after some of it: the next call says so. */
		whole = moved > 0 ? round_down((unsigned long)moved, disk->unit) : 0;
		done += whole;
		/* Only after a call that got further is there another. */
	} while (done < length && whole && (whole == some || write));
	if (done == length)
		return 0;
	/* A user's disk has a way out (room.c), and another's user hears of it. */
	if (write && (moved >= 0 || moved == -ENOSPC || moved == -EDQUOT))
		return -ENOSPC;
	/* The bio fails as a whole: no part of it is taken as read or written. */
	pr_err_ratelimited("%s: %s %lu bytes at byte %lu of its file moved %ld\n", disk->name,
			   write ? "writing" : "reading", length, at, moved);
	return moved < 0 ? moved : -EIO;
}

/*
 * Whether every piece of `bio` begins at a page and is whole pages: the host's file then moves
 * them itself, past its cache. Of somebody else's disk whole sectors are enough, wherever they begin.
 */
static bool disk_whole_units(struct disk *disk, struct bio *bio)
{
	struct bvec_iter iter;
	struct bio_vec part;

	bio_for_each_bvec(part, bio, iter)
		if (!IS_ALIGNED(part.bv_len, disk->unit) ||
		    (!disk->foreign && !PAGE_ALIGNED(bvec_virt(&part))))
			return false;
	return true;
}

/*
 * Moves the bytes of `bio` between its pages and the disk's file through pages of this call's
 * own: what is written to a disk with a key is encrypted there, and pieces that are not whole
 * pages are put together there.
 */
static int disk_bounce(struct disk *disk, struct bio *bio, bool write)
{
	unsigned long at = bio->bi_iter.bi_sector << SECTOR_SHIFT;
	unsigned long left = bio->bi_iter.bi_size;
	struct bvec_iter iter = bio->bi_iter;
	unsigned int order = BOUNCE_ORDER;
	struct page *pages;
	char *bounce;
	int error = 0;

	pages = alloc_pages(GFP_NOIO | __GFP_NORETRY | __GFP_NOWARN, order);
	if (!pages) {
		order = 0;
		pages = alloc_page(GFP_NOIO);
		if (!pages)
			return -ENOMEM;
	}
	bounce = page_address(pages);
	while (!error && left) {
		unsigned long length = min(left, PAGE_SIZE << order), done;

		if (!write) {
			error = disk_move(disk, bounce, at, length, false);
			if (!error && disk->cipher)
				error = disk_crypt(disk, bounce, at, length, false);
			if (error)
				break;
		}
		for (done = 0; done < length;) {
			struct bio_vec part = bio_iter_iovec(bio, iter);
			unsigned int some = min_t(unsigned long, part.bv_len, length - done);

			if (write)
				memcpy(bounce + done, bvec_virt(&part), some);
			else
				memcpy(bvec_virt(&part), bounce + done, some);
			bio_advance_iter_single(bio, &iter, some);
			done += some;
		}
		if (write) {
			if (disk->cipher)
				error = disk_crypt(disk, bounce, at, length, true);
			if (!error)
				error = disk_move(disk, bounce, at, length, true);
		}
		at += length;
		left -= length;
	}
	__free_pages(pages, order);
	return error;
}

/* Moves the bytes of `bio` between its pages and the disk's file. Returns an error or 0. */
static int disk_transfer(struct disk *disk, struct bio *bio, bool write)
{
	unsigned long at = bio->bi_iter.bi_sector << SECTOR_SHIFT;
	struct bvec_iter iter;
	struct bio_vec part;

	/* What is written to a disk with a key goes through pages of its own, encrypted. */
	if ((write && disk->cipher) || !disk_whole_units(disk, bio))
		return disk_bounce(disk, bio, write);
	bio_for_each_bvec(part, bio, iter) {
		char *bytes = bvec_virt(&part);
		int error = disk_move(disk, bytes, at, part.bv_len, write);

		if (!error && disk->cipher)
			error = disk_crypt(disk, bytes, at, part.bv_len, false);
		if (error)
			return error;
		at += part.bv_len;
	}
	return 0;
}

/*
 * The keys of the disk `name`, made for it from the host's `secret`, which is forgotten: one for the data and one
 * for the tweaks.
 */
static struct crypto_aes_ctx *disk_cipher_of(const char *name, u8 secret[HOSTED_DISK_KEY])
{
	struct crypto_aes_ctx *cipher;
	u8 key[SHA512_DIGEST_SIZE];
	int error;

	/* Two AES-256 keys, for this disk alone. */
	hmac_sha512_usingrawkey(secret, HOSTED_DISK_KEY, name, strlen(name), key);
	memzero_explicit(secret, HOSTED_DISK_KEY);
	cipher = kmalloc_array(2, sizeof(*cipher), GFP_KERNEL);
	error = -ENOMEM;
	if (cipher) {
		error = aes_expandkey(&cipher[0], key, AES_KEYSIZE_256);
		if (!error)
			error = aes_expandkey(&cipher[1], key + AES_KEYSIZE_256, AES_KEYSIZE_256);
	}
	memzero_explicit(key, sizeof(key));
	if (error) {
		kfree_sensitive(cipher);
		return ERR_PTR(error);
	}
	return cipher;
}

/* The same with the secret the host has for the disk. NULL when it has none. */
static struct crypto_aes_ctx *disk_cipher(const char *name)
{
	u8 secret[HOSTED_DISK_KEY];
	long answer = hosted_host->disk_key(name, strlen(name), secret);

	if (answer == -ENOENT)
		return NULL;
	return answer ? ERR_PTR(answer) : disk_cipher_of(name, secret);
}

/* Whether every algorithm that is built in is there. */
static bool disks_quick;

#ifdef CONFIG_HOSTED_AES
/*
 * Has the crypto API do what is encrypted on the disk from here on. A page is the same in both ways. Without the
 * memory for it the disk goes on as it is. Called with disks_lock held.
 */
static void disk_quicken(struct disk *disk)
{
	struct crypto_sync_skcipher *quick;
	u8 key[2 * AES_KEYSIZE_256];
	unsigned int i, half;
	int error;

	if (!disk->cipher || disk->quick)
		return;
	quick = crypto_alloc_sync_skcipher("xts(aes)", 0, 0);
	if (IS_ERR(quick)) {
		/* A processor without the instructions, for which nobody has more than the library does. */
		if (PTR_ERR(quick) != -ENOENT)
			pr_warn("%s: encrypted by the kernel's library alone (%ld)\n", disk->name,
				PTR_ERR(quick));
		return;
	}
	/* The first words of what a key is made into are the key. */
	for (half = 0; half < 2; half++)
		for (i = 0; i < AES_KEYSIZE_256 / sizeof(u32); i++)
			put_unaligned_le32(disk->cipher[half].key_enc[i],
					   key + half * AES_KEYSIZE_256 + i * sizeof(u32));
	error = crypto_sync_skcipher_setkey(quick, key, sizeof(key));
	memzero_explicit(key, sizeof(key));
	if (error) {
		pr_warn("%s: encrypted by the kernel's library alone (%d)\n", disk->name, error);
		crypto_free_sync_skcipher(quick);
		return;
	}
	/* Who reads or writes the disk now may still do it the other way. */
	smp_store_release(&disk->quick, quick);
}
#else
static void disk_quicken(struct disk *disk)
{
}
#endif

/* Whether the host's file has only holes in the `length` bytes from byte `at`: they are zeros without room. */
static bool disk_holes(struct disk *disk, u64 at, u64 length)
{
	unsigned long past = 0;
	long hole = hosted_host->file_hole(disk->open, at, length, &past);

	return hole >= 0 && hole == at && past >= at + length;
}

/*
 * Writes zeros over the `length` bytes from byte `at`, whole pages in one piece of the host's or in two.
 * What is a hole stays one.
 */
static int disk_zeros(struct disk *disk, u64 at, u64 length)
{
	unsigned int order = get_order(min_t(u64, length, PAGE_SIZE << BOUNCE_ORDER));
	u64 end = at + length;
	struct page *pages;
	int error = 0;

	pages = alloc_pages(GFP_NOIO | __GFP_NORETRY | __GFP_NOWARN | __GFP_ZERO, order);
	if (!pages) {
		order = 0;
		pages = ZERO_PAGE(0);
	}
	while (!error && at < end) {
		u64 next = min(end, round_down(at, (u64)SZ_64K) + SZ_64K);

		if (disk_holes(disk, at, next - at)) {
			at = next;
			continue;
		}
		for (; !error && at < next; at += min_t(u64, next - at, PAGE_SIZE << order)) {
			unsigned long some = min_t(u64, next - at, PAGE_SIZE << order);
			long put = hosted_file_write(disk->open, at, page_address(pages), some);

			if (put != some)
				error = put < 0 ? put : -EIO;
		}
	}
	if (pages != ZERO_PAGE(0))
		__free_pages(pages, order);
	return error;
}

/*
 * Has the `length` bytes from byte `at` be zeros, and the host have back what room it gives back for that.
 * With `rests` it is told whether the ends of them are left for room_rest().
 *
 * Most of what ext4 lets go of on /data's disk is where a file had its bytes, and those were never here but
 * in a file of the host's own (data.c). There is nothing to clear there, and the host says so at once. A
 * part of a piece that the host gives back only as a whole gets zeros as any write does: clearing it
 * gives nothing back, and takes the host several times as long.
 */
static int disk_let_go(struct disk *disk, u64 at, u64 length, bool *rests)
{
	bool zeros;
	long error;

	*rests = !disk_holes(disk, at, length);
	/* When they cannot be written, as on a full volume, clearing them is still right. */
	zeros = !*rests || (!room_has_piece(at, length) && !disk_zeros(disk, at, length));
	if (!zeros) {
		error = hosted_host->file_clear(disk->open, at, length);
		if (error < 0)
			return error;
	}
	return disk->room ? room_clear(disk->room, at, length) : 0;
}

/*
 * Does what `bio` asks of a disk whose room is looked after. A write that finds the host's volume
 * full has its pieces moved beside the disk, and is made once more.
 */
static int disk_change_kept(struct disk *disk, struct bio *bio)
{
	u64 at = bio->bi_iter.bi_sector << SECTOR_SHIFT, length = bio->bi_iter.bi_size;
	bool rests = false;
	int error;

	if (bio_op(bio) != REQ_OP_WRITE) {
		if (!length)
			return 0;
		room_use_begin(disk->room);
		error = disk_let_go(disk, at, length, &rests);
		room_use_end(disk->room);
		room_gone(disk->room, at, length);
		if (!error && rests)
			room_rest(disk->room, bio->bi_bdev, at, length);
		return error;
	}
	room_use_begin(disk->room);
	error = disk_transfer(disk, bio, true);
	room_use_end(disk->room);
	if (error != -ENOSPC)
		return error;
	error = room_have(disk->room, at, length, get_capacity(bio->bi_bdev->bd_disk) << SECTOR_SHIFT,
			  true);
	if (error)
		return error;
	room_use_begin(disk->room);
	error = disk_transfer(disk, bio, true);
	room_use_end(disk->room);
	return error;
}

/* Does what `bio` asks of the disk's file. Returns an error or 0. */
static int disk_change(struct disk *disk, struct bio *bio)
{
	bool rests;

	if (disk->room)
		return disk_change_kept(disk, bio);
	if (bio_op(bio) == REQ_OP_WRITE)
		return disk_transfer(disk, bio, true);
	if (!bio->bi_iter.bi_size)
		return 0;
	return disk_let_go(disk, bio->bi_iter.bi_sector << SECTOR_SHIFT, bio->bi_iter.bi_size, &rests);
}

/* Reads what `bio` asks for. */
static int disk_read(struct disk *disk, struct bio *bio)
{
	u64 at = bio->bi_iter.bi_sector << SECTOR_SHIFT, length = bio->bi_iter.bi_size;
	int error;

	/* Between the two they may have gone again. */
	do {
		error = pieces_ready(&disk->pieces, at, length);
		if (!error)
			error = pieces_use(&disk->pieces, at, length);
	} while (error == -EAGAIN);
	if (error)
		return error;
	if (disk->room)
		room_use_begin(disk->room);
	error = disk_transfer(disk, bio, false);
	if (disk->room)
		room_use_end(disk->room);
	pieces_use_end(&disk->pieces);
	return error;
}

/* What was written to the disk is on the host's when it returns. */
static int disk_sync(struct disk *disk)
{
	int error = hosted_host->file_sync(disk->open);

	return error || !disk->room ? error : room_sync(disk->room);
}

/* Small writes that whoever submitted them has more of, or will wait for (struct blk_plug). */
#define GATHERED 128
struct gathered {
	struct blk_plug_cb plug;
	struct work_struct work;
	unsigned int count;
	struct bio *bios[GATHERED];
};

/*
 * Writes `count` bios, each of which begins where the one before it ends, with as few calls as there are
 * bounces in them. Returns an error, with some of them written, or 0.
 */
static int disk_write_together(struct disk *disk, struct bio **bios, unsigned int count)
{
	unsigned long at = bios[0]->bi_iter.bi_sector << SECTOR_SHIFT;
	unsigned long filled = 0;
	struct page *pages;
	unsigned int i;
	char *bounce;
	int error = 0;

	pages = alloc_pages(GFP_NOIO | __GFP_NORETRY | __GFP_NOWARN, BOUNCE_ORDER);
	if (!pages)
		return -ENOMEM;
	bounce = page_address(pages);
	if (disk->room)
		room_use_begin(disk->room);
	for (i = 0; !error && i < count; i++) {
		struct bvec_iter iter = bios[i]->bi_iter;

		while (!error && iter.bi_size) {
			struct bio_vec part = bio_iter_iovec(bios[i], iter);
			unsigned int some = min_t(unsigned long, part.bv_len, BOUNCE_SIZE - filled);

			memcpy(bounce + filled, bvec_virt(&part), some);
			bio_advance_iter_single(bios[i], &iter, some);
			filled += some;
			if (filled < BOUNCE_SIZE && (iter.bi_size || i + 1 < count))
				continue;
			if (disk->cipher)
				error = disk_crypt(disk, bounce, at, filled, true);
			if (!error)
				error = disk_move(disk, bounce, at, filled, true);
			at += filled;
			filled = 0;
		}
	}
	if (disk->room)
		room_use_end(disk->room);
	__free_pages(pages, BOUNCE_ORDER);
	return error;
}

static int disk_is_before(const void *one, const void *other)
{
	sector_t first = (*(struct bio *const *)one)->bi_iter.bi_sector;
	sector_t second = (*(struct bio *const *)other)->bi_iter.bi_sector;

	return first < second ? -1 : first > second;
}

/* Writes what was gathered, and says so of each. */
static void disk_write_gathered(struct gathered *all)
{
	struct disk *disk = all->plug.data;
	unsigned int from, to, i;

	sort(all->bios, all->count, sizeof(all->bios[0]), disk_is_before, NULL);
	for (from = 0; from < all->count; from = to) {
		bool together;

		for (to = from + 1; to < all->count; to++)
			if (bio_end_sector(all->bios[to - 1]) != all->bios[to]->bi_iter.bi_sector)
				break;
		together = to - from > 1 && !disk_write_together(disk, all->bios + from, to - from);
		/*
		 * When that failed each has its own answer, and its own way to room on a full volume.
		 * The disk may be gone as soon as the last of all is done.
		 */
		for (i = from; i < to; i++) {
			int error = together ? 0 : disk_change(disk, all->bios[i]);

			all->bios[i]->bi_status = errno_to_blk_status(error);
			bio_endio(all->bios[i]);
		}
	}
	kfree(all);
}

static void disk_write_later(struct work_struct *work)
{
	disk_write_gathered(container_of(work, struct gathered, work));
}

/* Whoever submitted them has no more, or is about to sleep and may not do so here. */
static void disk_unplug(struct blk_plug_cb *plug, bool from_schedule)
{
	struct gathered *all = container_of(plug, struct gathered, plug);

	if (!from_schedule) {
		disk_write_gathered(all);
		return;
	}
	INIT_WORK(&all->work, disk_write_later);
	kblockd_schedule_work(&all->work);
}

/*
 * Keeps `bio` until its submitter has submitted all it has, when it says that there is more (blk_start_plug())
 * and the write is small. A journal's transaction is many blocks, one after the other, each submitted
 * alone. A flush is of what was done before it, and none of these are.
 */
static bool disk_gather(struct disk *disk, struct bio *bio)
{
	struct blk_plug_cb *plug;
	struct gathered *all;

	if ((bio->bi_opf & (REQ_PREFLUSH | REQ_FUA)) || !bio->bi_iter.bi_size ||
	    bio->bi_iter.bi_size >= BOUNCE_SIZE)
		return false;
	plug = blk_check_plugged(disk_unplug, disk, sizeof(*all));
	if (!plug)
		return false;
	all = container_of(plug, struct gathered, plug);
	all->bios[all->count++] = bio;
	if (all->count == GATHERED) {
		list_del(&plug->list);
		disk_write_gathered(all);
	}
	return true;
}

static void disk_submit(struct bio *bio)
{
	struct disk *disk = bio->bi_bdev->bd_disk->private_data;
	int error = 0;

	/*
	 * A part of a unit cannot be read or written alone: a page of a disk with a key is encrypted as a whole. The
	 * block layer looks at that for programs and file systems, and not for who makes a bio itself.
	 */
	if (bio->bi_iter.bi_size &&
	    !IS_ALIGNED((u64)bio->bi_iter.bi_sector << SECTOR_SHIFT | bio->bi_iter.bi_size, disk->unit)) {
		bio->bi_status = BLK_STS_INVAL;
		bio_endio(bio);
		return;
	}

	if (bio_op(bio) == REQ_OP_WRITE && disk_gather(disk, bio))
		return;

	switch (bio_op(bio)) {
	case REQ_OP_READ:
		error = disk_read(disk, bio);
		break;
	case REQ_OP_WRITE:
	case REQ_OP_DISCARD:
	case REQ_OP_WRITE_ZEROES:
		/* What was written before this is to be on the disk first, when it says so. */
		if (bio->bi_opf & REQ_PREFLUSH)
			error = disk_sync(disk);
		if (!error)
			error = disk_change(disk, bio);
		if (!error && (bio->bi_opf & REQ_FUA))
			error = disk_sync(disk);
		break;
	default:
		error = -EOPNOTSUPP;
	}
	/* A host's disk that is full is told as that, and not as a broken one. */
	bio->bi_status = errno_to_blk_status(error);
	bio_endio(bio);
}

static int disk_open(struct gendisk *gendisk, blk_mode_t mode)
{
	struct disk *disk = gendisk->private_data;

	return disk->leaving ? -ENXIO : 0;
}

static const struct block_device_operations disk_operations = {
	.open		= disk_open,
	.submit_bio	= disk_submit,
};

struct room *hosted_disk_room(struct block_device *bdev)
{
	struct gendisk *gendisk = bdev->bd_disk;

	if (gendisk->fops != &disk_operations)
		gendisk = hosted_bow_under(bdev)->bd_disk;
	return gendisk->fops == &disk_operations ? ((struct disk *)gendisk->private_data)->room : NULL;
}

int hosted_disk_grow(struct block_device *bdev, u64 bytes)
{
	struct gendisk *gendisk = bdev->bd_disk;
	struct disk *disk = gendisk->private_data;
	static DEFINE_MUTEX(growing);
	sector_t now, wanted = round_down(bytes, SZ_1M) >> SECTOR_SHIFT;
	bool grew = false;
	int error = 0;

	/*
	 * Not one with dm-bow on it, whose ext4 may go back to what it was: dm-bow is as long as the disk
	 * was when it was laid there.
	 */
	if (gendisk->fops != &disk_operations || !disk->room)
		return -ENODEV;
	mutex_lock(&growing);
	now = get_capacity(gendisk);
	if (wanted > now) {
		error = hosted_host->file_resize(disk->open, wanted << SECTOR_SHIFT);
		if (error) {
			pr_err("%s: its file does not grow from %llu to %llu bytes: %d\n", disk->name,
			       now << SECTOR_SHIFT, wanted << SECTOR_SHIFT, error);
			goto unlock;
		}
		set_capacity_and_notify(gendisk, wanted);
		now = wanted;
		grew = true;
	}
	/* A part whose disk grew when the part could not is grown now. */
	if (bdev_is_partition(bdev) && bdev->bd_start_sect + bdev_nr_sectors(bdev) < now) {
		error = bdev_resize_partition(gendisk, bdev_partno(bdev), bdev->bd_start_sect,
					      now - bdev->bd_start_sect);
		if (error)
			pr_err("%s: its part %u does not grow with it: %d\n", disk->name,
			       bdev_partno(bdev), error);
		else
			grew = true;
	}
unlock:
	mutex_unlock(&growing);
	return error ?: grew;
}

/* Opens the file that `path` names: a folder, a '/' and the file's path in it. */
static int file_find(const char *path, unsigned long how, struct hosted_about *about,
		     unsigned long *open)
{
	const char *inside = strchr(path, '/');
	long answer;

	if (!inside)
		return -EINVAL;
	answer = hosted_host->folder_find(path, inside - path);
	if (answer < 0)
		return answer;
	answer = hosted_host->file_open(answer, inside, strlen(inside), how, about, open);
	if (answer)
		return answer;
	if (about->kind != HOSTED_FILE || about->size < PAGE_SIZE) {
		hosted_host->file_close(*open);
		return -EINVAL;
	}
	return 0;
}

/* Lets go of the host's file of a disk that no block device is of any more. */
static void disk_end(struct disk *disk)
{
	pieces_end(&disk->pieces);
	room_end(disk->room);
	if (disk->quick)
		crypto_free_sync_skcipher(disk->quick);
	kfree_sensitive(disk->cipher);
	hosted_host->file_close(disk->open);
	kfree(disk);
}

/* With disks_lock held. */
static struct disk *disk_named(const char *name)
{
	struct disk *disk;

	list_for_each_entry(disk, &disks, among)
		if (!strcmp(disk->name, name))
			return disk;
	return NULL;
}

/* With disks_lock held. */
static int disk_add(struct device *parent, const char *name, const char *path, bool writable,
		    bool grows, bool foreign)
{
	struct queue_limits limits = {
		.physical_block_size	= PAGE_SIZE,
		.features		= BLK_FEAT_SYNCHRONOUS,
	};
	struct dax_device *dax = NULL;
	struct hosted_about about;
	struct gendisk *gendisk;
	struct disk *disk;
	unsigned long how;
	int error;

	if (!*name || strlen(name) >= DISK_NAME_LEN || strchr(name, '/'))
		return -EINVAL;
	if (disk_named(name))
		return -EEXIST;
	disk = kzalloc(sizeof(*disk), GFP_KERNEL);
	if (!disk)
		return -ENOMEM;
	strscpy(disk->name, name, DISK_NAME_LEN);
	if (foreign)
		how = writable ? HOSTED_READ | HOSTED_WRITE | HOSTED_DISK : HOSTED_READ | HOSTED_DISK;
	else
		how = writable ? HOSTED_READ | HOSTED_WRITE | HOSTED_DIRECT : HOSTED_READ;
	error = file_find(path, how, &about, &disk->open);
	if (error) {
		kfree(disk);
		return error;
	}
	disk->foreign = foreign;
	/* One that is only read goes through the host's cache, which gives any part of the file. */
	disk->unit = writable ? PAGE_SIZE : SECTOR_SIZE;
	pieces_start(&disk->pieces, disk->open, about.size >> PAGE_SHIFT, disk->name);
	if (foreign) {
		long sector = hosted_host->file_sector(disk->open);

		if (sector < SECTOR_SIZE || sector > PAGE_SIZE || !is_power_of_2(sector)) {
			error = sector < 0 ? sector : -EINVAL;
			goto end;
		}
		disk->unit = sector;
		limits.logical_block_size = sector;
		limits.dma_alignment = sector - 1;
		if (writable)
			limits.features |= BLK_FEAT_WRITE_CACHE | BLK_FEAT_FUA;
	} else if (!writable) {
		/* What it holds may come only as it is read. */
		long come;

		error = pieces_go_again(&disk->pieces);
		if (error)
			goto end;
		come = hosted_host->file_comes(disk->open);

		if (come < 0) {
			error = come;
			goto end;
		}
		if (come)
			error = pieces_come(&disk->pieces);
		if (error)
			goto end;
	}
	if (foreign) {
		/* It is read and written as whoever made it has it. */
	} else if (writable) {
		disk->cipher = disk_cipher(name);
		if (IS_ERR(disk->cipher)) {
			error = PTR_ERR(disk->cipher);
			disk->cipher = NULL;
			goto end;
		}
		/* The host's file is moved in whole pages, past its cache. */
		limits.logical_block_size = PAGE_SIZE;
		limits.dma_alignment = PAGE_SIZE - 1;
		limits.features |= BLK_FEAT_WRITE_CACHE | BLK_FEAT_FUA;
		limits.max_hw_discard_sectors = UINT_MAX >> SECTOR_SHIFT;
		limits.max_write_zeroes_sectors = UINT_MAX >> SECTOR_SHIFT;
		/* A file system need not tell of less: a host may keep the room of it. */
		limits.discard_granularity = SZ_64K;
		if (grows) {
			disk->room = room_start(disk->name, path, disk->open);
			if (IS_ERR(disk->room)) {
				error = PTR_ERR(disk->room);
				disk->room = NULL;
				goto end;
			}
		}
	} else if (places_exist()) {
		dax = alloc_dax(disk, &disk_dax_operations);
		if (IS_ERR(dax)) {
			error = PTR_ERR(dax);
			goto end;
		}
		limits.features |= BLK_FEAT_DAX;
	}
	gendisk = blk_alloc_disk(&limits, NUMA_NO_NODE);
	if (IS_ERR(gendisk)) {
		error = PTR_ERR(gendisk);
		goto undax;
	}
	gendisk->fops = &disk_operations;
	gendisk->private_data = disk;
	strscpy(gendisk->disk_name, name, DISK_NAME_LEN);
	/* What is left after the last whole page is no part of the disk, unless that is somebody else's. */
	set_capacity(gendisk, foreign ? about.size >> SECTOR_SHIFT :
				        disk->pieces.pages << (PAGE_SHIFT - SECTOR_SHIFT));
	set_disk_ro(gendisk, !writable);
	if (dax) {
		error = dax_add_host(dax, gendisk);
		if (error)
			goto put;
	}
	disk->gendisk = gendisk;
	disk->dax = dax;
	error = device_add_disk(parent, gendisk, NULL);
	if (!error) {
		list_add_tail(&disk->among, &disks);
		if (disks_quick)
			disk_quicken(disk);
		return 0;
	}
	if (dax)
		dax_remove_host(gendisk);
put:
	put_disk(gendisk);
undax:
	if (dax) {
		kill_dax(dax);
		put_dax(dax);
	}
end:
	disk_end(disk);
	return error;
}

/* Removes the disk `name` when nobody uses it. With disks_lock held. */
static int disk_remove(const char *name)
{
	struct disk *disk = disk_named(name);
	struct gendisk *gendisk;

	if (!disk)
		return -ENOENT;
	gendisk = disk->gendisk;
	/* A part of it that is open, or a disk that is laid on it, is counted here as well. */
	mutex_lock(&gendisk->open_mutex);
	disk->leaving = !disk_openers(gendisk);
	mutex_unlock(&gendisk->open_mutex);
	if (!disk->leaving)
		return -EBUSY;
	list_del(&disk->among);
	/* What was written went to the host's file as the last who had it open closed it. */
	del_gendisk(gendisk);
	/* Somebody else's disk may be pulled out of the computer next: it has all of it by then. */
	if (disk->foreign && !get_disk_ro(gendisk)) {
		int error = disk_sync(disk);

		if (error)
			pr_err("%s: what was written last may not be on it: %d\n", disk->name, error);
	}
	if (disk->dax) {
		dax_remove_host(gendisk);
		kill_dax(disk->dax);
		put_dax(disk->dax);
	}
	disk_end(disk);
	put_disk(gendisk);
	return 0;
}

/* What the command line asks for. It is kept as long as the kernel runs. */
#define MOST_DISKS	32
static struct {
	char *text;
	bool writable;
} asked[MOST_DISKS] __initdata;
static unsigned int asked_count __initdata;

static void __init ask(char *text, bool writable)
{
	if (asked_count == MOST_DISKS) {
		pr_err("%s: there are %u disks already\n", text, MOST_DISKS);
		return;
	}
	asked[asked_count].text = text;
	asked[asked_count++].writable = writable;
}

static int __init disk_ask(char *text)
{
	ask(text, false);
	return 1;
}
__setup("hosted_disk=", disk_ask);

static int __init writable_ask(char *text)
{
	ask(text, true);
	return 1;
}
__setup("hosted_disk_writable=", writable_ask);

/* The writable disks that grow with the host's volume, and whose room there is looked after. */
static char *growing[MOST_DISKS] __initdata;
static unsigned int growing_count __initdata;

static int __init grows_ask(char *text)
{
	if (growing_count == MOST_DISKS)
		pr_err("%s: there are %u disks that grow already\n", text, MOST_DISKS);
	else
		growing[growing_count++] = text;
	return 1;
}
__setup("hosted_disk_grows=", grows_ask);

static bool __init disk_grows(const char *name)
{
	unsigned int number;

	for (number = 0; number < growing_count; number++)
		if (!strcmp(name, growing[number]))
			return true;
	return false;
}

/* Whether disks may come and go while the kernel runs. */
static bool later __initdata;

static int __init later_ask(char *text)
{
	later = true;
	return 1;
}
__setup("hosted_disk_later", later_ask);

/*
 * What a system in the guest calls its root has the capability too, and that system's files may be
 * on a disk of its own: it is in a PID namespace, and this is not for it.
 */
static bool may_change_disks(void)
{
	return capable(CAP_SYS_ADMIN) && task_active_pid_ns(current) == &init_pid_ns;
}

static ssize_t add_store(struct device *device, struct device_attribute *attribute,
			 const char *text, size_t length)
{
	char *own, *path, *kind, *name;
	bool grows, foreign, only_read;
	int error = -EINVAL;

	if (!may_change_disks())
		return -EPERM;
	own = kstrndup(text, length, GFP_KERNEL);
	if (!own)
		return -ENOMEM;
	path = own;
	/* A path may have a space at its end: only the line's end is taken away. */
	strreplace(path, '\n', 0);
	kind = strsep(&path, " ");
	name = strsep(&path, "=");
	grows = !strcmp(kind, "grow");
	only_read = !strcmp(kind, "read") || !strcmp(kind, "attach-read");
	foreign = !strcmp(kind, "attach") || !strcmp(kind, "attach-read");
	if (path && (grows || only_read || foreign || !strcmp(kind, "write"))) {
		mutex_lock(&disks_lock);
		error = disk_add(device, name, path, !only_read, grows, foreign);
		mutex_unlock(&disks_lock);
	}
	kfree(own);
	return error ?: length;
}
static DEVICE_ATTR_WO(add);

static ssize_t remove_store(struct device *device, struct device_attribute *attribute,
			    const char *text, size_t length)
{
	char name[DISK_NAME_LEN + 1];
	int error;

	if (!may_change_disks())
		return -EPERM;
	if (strscpy(name, text) < 0)
		return -EINVAL;
	strreplace(name, '\n', 0);
	/*
	 * A program that has ended has closed its files, and the kernel's own work may not have
	 * done its part yet: a file that one of its threads let go of last.
	 */
	flush_delayed_fput();
	mutex_lock(&disks_lock);
	error = disk_remove(name);
	mutex_unlock(&disks_lock);
	return error ?: length;
}
static DEVICE_ATTR_WO(remove);

static struct attribute *later_attrs[] = {
	&dev_attr_add.attr,
	&dev_attr_remove.attr,
	NULL,
};
ATTRIBUTE_GROUPS(later);

static int __init disks_init(void)
{
	struct platform_device *parent;
	unsigned int number;

	if (!asked_count && !later)
		return 0;
	/* The device all of them are under: a guest can tell the host's disks by it. */
	parent = platform_device_register_simple("hosted", PLATFORM_DEVID_NONE, NULL, 0);
	if (IS_ERR(parent))
		return PTR_ERR(parent);
	mutex_lock(&disks_lock);
	for (number = 0; number < asked_count; number++) {
		char *path = asked[number].text;
		char *name = strsep(&path, "=");
		int error = -EINVAL;

		if (path)
			error = disk_add(&parent->dev, name, path, asked[number].writable,
					 asked[number].writable && disk_grows(name), false);
		if (error)
			pr_err("%s: no disk of %s: %d\n", name, path ?: "nothing", error);
	}
	mutex_unlock(&disks_lock);
	return later ? device_add_groups(&parent->dev, later_groups) : 0;
}
device_initcall(disks_init);

#ifdef CONFIG_HOSTED_TEST_AES
#include "disk_test.h"
#else
static void __init disk_test_begins(void)
{
}

static void __init disk_test(void)
{
}
#endif

static int __init disks_quicken(void)
{
	struct disk *disk;

	disk_test_begins();
	mutex_lock(&disks_lock);
	disks_quick = true;
	list_for_each_entry(disk, &disks, among)
		disk_quicken(disk);
	mutex_unlock(&disks_lock);
	disk_test();
	return 0;
}
late_initcall_sync(disks_quicken);
