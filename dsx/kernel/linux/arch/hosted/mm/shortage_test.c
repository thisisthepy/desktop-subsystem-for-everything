// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr2_the_kernel_drops_files_nobody_used_lately_when_the_hosts_memory_is_short
 *
 * A file of the test's own has pages in memory that were read once, and as many that were used
 * again. When the host says that its memory began to be short, most of the first go and most of the
 * second stay, a page that was changed stays, and the free memory goes back in the round that
 * follows at once.
 *
 * nfr2_a_host_that_is_short_by_turns_has_nothing_taken_for_little
 *
 * The host is about as full as it says that it is short with, and says so again and again. Once there is
 * little left to take, the few pages of a file that are read then stay, and no pass over the free
 * pages follows, however often it says so. When a program read more meanwhile, that goes the next time.
 *
 * nfr2_a_guest_nobody_looks_at_drops_the_files_nothing_used_since
 *
 * Then the host says that nobody looks. A guest that keeps files keeps them. One that was started to
 * let go of them keeps those that were used since the last time, however often that is. What was not
 * used since the last word goes in the one pass that comes some time after it, but not when a new
 * word came as that was due. The changed page stays, and so does one that somebody holds.
 *
 * nfr1_a_guest_nobody_looks_at_drops_the_names_nothing_used_since
 *
 * A guest that was started to let go of names alone drops the name and the inode of a file that was
 * looked at once, keeps those of one that was looked at again until the next word, and keeps every
 * page of a file. One that was not started so keeps them all.
 *
 * nfr1_a_guest_nobody_looks_at_drops_the_blocks_of_disks_nothing_used_since
 *
 * The same guest lets go of the blocks that a file system read of its disk: those that were used stay
 * until the next word, and go when nothing used them since. One that somebody holds stays, and so
 * does one that was changed.
 */

#include <linux/anon_inodes.h>
#include <linux/blkdev.h>
#include <linux/dcache.h>
#include <linux/err.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/irqflags.h>
#include <linux/mount.h>
#include <linux/namei.h>
#include <linux/pagemap.h>
#include <linux/sizes.h>
#include <linux/slab.h>
#include <linux/stringhash.h>
#include <linux/swap.h>

#include <asm/host.h>
#include <asm/report.h>

/* Of each kind. */
#define PAGES	((unsigned long)(SZ_8M >> PAGE_SHIFT))
/* The page that was changed: one of those read once. */
#define CHANGED	(PAGES / 2)
/* What a command reads of it: the first pages. */
#define USED	(PAGES / 4)

static const struct file_operations no_operations;

/* As a read of page `at` leaves it. */
static bool __init read_one(struct address_space *mapping, pgoff_t at)
{
	struct folio *folio = filemap_alloc_folio(GFP_KERNEL, 0);

	if (!folio)
		return false;
	if (filemap_add_folio(mapping, folio, at, GFP_KERNEL)) {
		folio_put(folio);
		return false;
	}
	folio_zero_range(folio, 0, PAGE_SIZE);
	folio_mark_uptodate(folio);
	if (at == CHANGED)
		folio_set_dirty(folio);
	folio_unlock(folio);
	folio_put(folio);
	return true;
}

/* As two more uses of it do. */
static void __init use_again(struct address_space *mapping, pgoff_t at)
{
	struct folio *folio = filemap_get_folio(mapping, at);

	if (IS_ERR(folio))
		return;
	folio_mark_accessed(folio);
	folio_mark_accessed(folio);
	folio_put(folio);
}

static unsigned long __init there(struct address_space *mapping, pgoff_t from, unsigned long count)
{
	unsigned long found = 0;
	struct folio *folio;
	pgoff_t at;

	for (at = from; at < from + count; at++) {
		folio = filemap_get_folio(mapping, at);
		if (IS_ERR(folio))
			continue;
		found++;
		folio_put(folio);
	}
	return found;
}

/* As when the host says that nobody looks: with interrupts off. How many pages are there then. */
static unsigned long __init nobody_looks(struct address_space *mapping)
{
	local_irq_disable();
	hosted_let_go_interrupt();
	local_irq_enable();
	hosted_let_go_test_wait();
	return there(mapping, 0, 2 * PAGES);
}

static void __init use(struct address_space *mapping, unsigned long count)
{
	pgoff_t at;

	for (at = 0; at < count; at++)
		read_one(mapping, at);
	for (at = 0; at < count; at++) {
		struct folio *folio = filemap_get_folio(mapping, at);

		if (IS_ERR(folio))
			continue;
		folio_mark_accessed(folio);
		folio_put(folio);
	}
}

static void __init let_go_test(struct address_space *mapping)
{
	unsigned long had, kept, first, again, moved, later, last, passes, told;
	bool files = hosted_let_go_test_files(false), changed, waits;
	struct folio *held;

	/* What a command reads: some pages that were there and some that were not. */
	use(mapping, USED);
	had = there(mapping, 0, 2 * PAGES);
	kept = nobody_looks(mapping);
	waits = !hosted_let_go_test_waits();

	hosted_let_go_test_files(true);
	hosted_report_round_now();
	passes = hosted_small_passes();
	nobody_looks(mapping);
	first = there(mapping, 0, USED);
	/* The same command again and again finds its pages, and nothing else is left. */
	use(mapping, USED);
	again = nobody_looks(mapping);
	/* The last pass was due as that word came. It is still to come. */
	hosted_let_go_test_last(true);
	moved = there(mapping, 0, 2 * PAGES);
	waits &= hosted_let_go_test_waits();
	/* It comes as another shell is open, which used half of the pages, and none follows it. */
	use(mapping, USED / 2);
	held = filemap_get_folio(mapping, USED - 1);
	hosted_let_go_test_last(false);
	later = there(mapping, 0, 2 * PAGES);
	waits &= !hosted_let_go_test_waits();
	/* The next word has one follow again. */
	last = nobody_looks(mapping);
	waits &= hosted_let_go_test_waits();
	changed = there(mapping, CHANGED, 1);
	hosted_let_go_test_files(false);
	hosted_let_go_test_files(files);
	hosted_report_round_now();
	told = hosted_small_passes();
	/* The changed page is among all but the first count. */
	pr_info("hosted_let_go: %s: of %lu pages %lu stayed as the host said that nobody looks; where files go too, all %lu of %lu that were used stayed, %lu when they were used again, %lu as the last pass was moved on, %lu after it with half used, and %lu at the next word, the changed one %s; the last pass waited %s (passes %lu, then %lu)\n",
		!IS_ERR(held) && had > USED && kept == had && first == USED && again == USED + 1 &&
				moved == again && later == USED / 2 + 2 && last == 2 && changed &&
				waits && told > passes ?
			"PASSED" : "FAILED",
		had, kept, first, USED, again, moved, later, last, changed ? "too" : "not",
		waits ? "when it should" : "when it should not, or did not", passes, told);
	if (!IS_ERR(held))
		folio_put(held);
}

/* Looks `name` up as a program does, and lets go of it. The number of its inode, 0 without one. */
static unsigned long __init look(struct vfsmount *mount, const char *name)
{
	unsigned long number;
	struct path path;

	if (vfs_path_lookup(mount->mnt_root, mount, name, 0, &path))
		return 0;
	number = d_inode(path.dentry)->i_ino;
	path_put(&path);
	return number;
}

/* Whether the kernel still has `name`. To ask is a use of it. */
static bool __init has_name(struct vfsmount *mount, const char *name)
{
	struct qstr wanted = QSTR_INIT(name, strlen(name));
	struct dentry *found;

	wanted.hash = full_name_hash(mount->mnt_root, wanted.name, wanted.len);
	found = d_lookup(mount->mnt_root, &wanted);
	if (!found)
		return false;
	dput(found);
	return true;
}

static bool __init has_inode(struct vfsmount *mount, unsigned long number)
{
	struct inode *found = ilookup(mount->mnt_sb, number);

	if (!found)
		return false;
	iput(found);
	return true;
}

static void __init names_test(struct address_space *mapping)
{
	bool files = hosted_let_go_test_files(false), names = hosted_let_go_test_names(false);
	bool kept, went, inode_went, used_stayed, used_went, waits = true, last_went = true;
	struct file_system_type *type = get_fs_type("sysfs");
	unsigned long once, twice, had, left;
	unsigned int more;
	struct vfsmount *mount;

	mount = type ? kern_mount(type) : ERR_PTR(-ENODEV);
	if (IS_ERR(mount)) {
		pr_info("hosted_let_go_names: FAILED: no file system to look at files in\n");
		goto out;
	}
	had = there(mapping, 0, 2 * PAGES);

	look(mount, "devices");
	nobody_looks(mapping);
	kept = has_name(mount, "devices");

	hosted_let_go_test_names(true);
	/* Whatever was used before has lost its mark, and then gone. */
	nobody_looks(mapping);
	nobody_looks(mapping);
	once = look(mount, "devices");
	twice = look(mount, "kernel");
	look(mount, "kernel");
	nobody_looks(mapping);
	went = !has_name(mount, "devices");
	inode_went = !has_inode(mount, once);
	/* This was a use of it, whose mark goes at the first word. */
	used_stayed = has_name(mount, "kernel");
	nobody_looks(mapping);
	left = nobody_looks(mapping);
	used_went = !has_name(mount, "kernel");

	/* Where files go too, a name that was used has one more pass come, with no page of a file left. */
	hosted_let_go_test_names(false);
	invalidate_mapping_pages(mapping, 0, -1);
	hosted_let_go_test_files(true);
	/* All of them are looked at, whether their number is odd or even. */
	for (more = 0; more < 2; more++) {
		look(mount, "devices");
		look(mount, "devices");
		if (more) {
			look(mount, "kernel");
			look(mount, "kernel");
		}
		nobody_looks(mapping);
		waits &= hosted_let_go_test_waits();
		hosted_let_go_test_last(false);
		last_went &= !has_name(mount, "devices") && !has_name(mount, "kernel");
	}
	hosted_let_go_test_files(false);

	pr_info("hosted_let_go_names: %s: as the host said that nobody looks, a name %s; where names go, one that was looked at once %s and its inode %s, one that was looked at again %s and %s when nothing used it since, and %lu of %lu pages of a file stayed; where files go too, a last pass %s for a name and it %s\n",
		kept && once && twice && went && inode_went && used_stayed && used_went && waits &&
				last_went &&
				had && left == had ?
			"PASSED" : "FAILED",
		kept ? "stayed" : "went", went ? "went" : "stayed", inode_went ? "went" : "stayed",
		used_stayed ? "stayed" : "went", used_went ? "went" : "stayed", left, had,
		waits ? "came" : "did not come", last_went ? "went" : "stayed");
	kern_unmount(mount);
out:
	if (type)
		put_filesystem(type);
	hosted_let_go_test_names(names);
	hosted_let_go_test_files(files);
}

/* `mapping` is the cache of the disk that a mounted file system says it is on. */
static void __init blocks_test(struct address_space *mapping)
{
	bool files = hosted_let_go_test_files(false), names = hosted_let_go_test_names(true);
	struct block_device *disk = kzalloc(sizeof(*disk), GFP_KERNEL);
	struct file_system_type *type = get_fs_type("sysfs");
	unsigned long used = 0, left = 0;
	struct block_device *had = NULL;
	struct folio *held = NULL;
	bool changed = false;
	struct vfsmount *mount;

	mount = type ? kern_mount(type) : ERR_PTR(-ENODEV);
	if (IS_ERR(mount) || !disk)
		goto out;
	disk->bd_mapping = mapping;
	had = mount->mnt_sb->s_bdev;
	mount->mnt_sb->s_bdev = disk;

	read_one(mapping, CHANGED);
	use(mapping, USED);
	nobody_looks(mapping);
	used = there(mapping, 0, USED);
	held = filemap_get_folio(mapping, USED - 1);
	left = nobody_looks(mapping);
	changed = there(mapping, CHANGED, 1);
	mount->mnt_sb->s_bdev = had;
out:
	pr_info("hosted_let_go_blocks: %s: of %lu pages of a disk's blocks that were used %lu stayed as the host said that nobody looks, and %lu pages at the next word, the changed one %s\n",
		!IS_ERR_OR_NULL(held) && used == USED && left == 2 && changed ? "PASSED" : "FAILED",
		USED, used, left, changed ? "too" : "not");
	if (!IS_ERR_OR_NULL(held))
		folio_put(held);
	if (!IS_ERR(mount))
		kern_unmount(mount);
	if (type)
		put_filesystem(type);
	kfree(disk);
	hosted_let_go_test_names(names);
	hosted_let_go_test_files(files);
}

/* The host's memory begins to be short once more: with interrupts off. */
static void __init short_again(void)
{
	local_irq_disable();
	hosted_shortage();
	local_irq_enable();
	hosted_shortage_test_wait();
	/* What it asked for is over, if it asked for any. */
	hosted_report_round_now();
}

/* How often the host says so with little to take, and until there is little. */
#define TURNS	5
#define SETTLES	20

static void __init turns_test(struct address_space *mapping)
{
	unsigned long worth = hosted_shortage_worth(), few = worth / 4, stayed = 0, more = 0;
	unsigned long before, passes = 0, left, left_before, first;
	unsigned int at, tries;
	bool quiet = false;

	invalidate_mapping_pages(mapping, 0, -1);
	/* Something else in the kernel may have made enough to take meanwhile, so it is tried a few times. */
	for (tries = 0; tries < 5 && !quiet; tries++) {
		for (at = 0; at < SETTLES; at++) {
			hosted_small_test_shortages(&before, &left_before);
			short_again();
			hosted_small_test_shortages(&passes, &left);
			if (passes == before)
				break;
		}
		first = 4 * PAGES + tries * PAGES;
		for (at = 0; at < few; at++)
			read_one(mapping, first + at);
		lru_add_drain_all();
		for (at = 0; at < TURNS; at++)
			short_again();
		hosted_small_test_shortages(&passes, &left);
		stayed = there(mapping, first, few);
		quiet = passes == before && left == left_before + TURNS + 1 && stayed == few;
	}
	/* Twice what is worth it, read once. */
	for (at = 0; at < 2 * worth; at++)
		read_one(mapping, 16 * PAGES + at);
	lru_add_drain_all();
	short_again();
	more = there(mapping, 16 * PAGES, 2 * worth);
	hosted_small_test_shortages(&before, &left);
	pr_info("hosted_shortage_turns: %s: as the host was short %u times more, %lu of %lu pages of a file stayed and %lu passes followed; of %lu read then %lu stayed at the next time, with %lu passes\n",
		quiet && more <= worth && before > passes ? "PASSED" : "FAILED", TURNS, stayed, few,
		passes, 2 * worth, more, before);
	invalidate_mapping_pages(mapping, 0, -1);
}

static int __init shortage_test(void)
{
	unsigned long passes, once, again, had, changed, told, read = 0;
	struct address_space *mapping;
	struct inode *inode;
	struct file *file;
	pgoff_t at;

	file = anon_inode_create_getfile("hosted_shortage", &no_operations, NULL, O_RDWR, NULL);
	if (IS_ERR(file))
		return PTR_ERR(file);
	/* An inode like those of files on a disk: its file system knows it. */
	inode = new_inode(file_inode(file)->i_sb);
	fput(file);
	if (!inode)
		return -ENOMEM;
	mapping = inode->i_mapping;
	for (at = 0; at < 2 * PAGES; at++)
		read += read_one(mapping, at);
	lru_add_drain_all();
	for (at = PAGES; at < 2 * PAGES; at++)
		use_again(mapping, at);
	lru_add_drain_all();
	/* Whatever asked for a pass until now has had it. */
	hosted_report_round_now();
	passes = hosted_small_passes();
	had = there(mapping, 0, 2 * PAGES);

	/* As when the host says so: with interrupts off. */
	local_irq_disable();
	hosted_shortage();
	local_irq_enable();
	hosted_shortage_test_wait();

	once = there(mapping, 0, PAGES);
	again = there(mapping, PAGES, PAGES);
	changed = there(mapping, CHANGED, 1);
	/* The round comes by itself. This waits for its end. */
	hosted_report_round_now();
	told = hosted_small_passes();
	pr_info("hosted_shortage: %s: of %lu pages of a file, half of them used again, %lu that were read once stayed and %lu of the others, the changed one %s (passes %lu, then %lu)\n",
		read == 2 * PAGES && had == read && once <= PAGES / 4 && again >= PAGES / 4 * 3 &&
				changed && told > passes ?
			"PASSED" : "FAILED",
		had, once, again, changed ? "too" : "not", passes, told);

	let_go_test(mapping);
	names_test(mapping);
	blocks_test(mapping);
	turns_test(mapping);
	iput(inode);
	return 0;
}
late_initcall_sync(shortage_test);
