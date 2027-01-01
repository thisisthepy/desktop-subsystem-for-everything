// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The host says that nobody looks at the guest any more (HOSTED_IRQ_LET_GO), once each time.
 *
 * The free memory goes back then (small.c). A guest whose files are on a disk of this kernel's own,
 * as a Linux distribution's are, has more than that which nothing uses: every page of a file that a
 * program read and is done with. The host cannot take those, and what read them may never run again.
 * It may also run again at once, as each command of a script does, and the disk is read past the
 * host's cache. So a guest that is started with `hosted_let_go=files` lets go of the pages that
 * nothing used since it last did, by the marks that each use of a page leaves for reclaim:
 *
 *   used since	its marks are taken off, and it stays until the next time
 *   not used	it goes, once the disk has it
 *   mapped		it is a running program's, and is left alone with its marks
 *
 * The inodes and names that nobody holds go by the same rule, by their own marks. An inode that has
 * pages stays with them.
 *
 * What the last program used has to go as well, and that no other program followed is a thing only
 * time can say. So a pass that kept something has one more follow it, LATER, which the host's next
 * word moves on. That one is the last until the host says its word again: at rest nothing here wakes.
 * It may find a shell open, whose files were used since then and stay. When the host's memory is
 * short before, what is left goes at once (shortage.c), since each page that stayed is on the list
 * that goes first.
 *
 * Android's files are the host's to keep, and its own disk is small. What it has much of is names and
 * inodes: of each file that was looked at once, for as long as it runs, since nothing here is ever so
 * short of memory that Linux would drop them. So it is started with `hosted_let_go=names`, and those
 * that nobody holds go by the same rule at each word of the host. So do the blocks of its disks that
 * say where files are: each file system leaves those it read in the cache of its disk, and the host
 * has them as well, in the file that the disk is. The pages of files stay, and with them the inodes
 * that have some, and no pass comes later. A file that is looked at again is read from its folder
 * again.
 *
 * What a file system uses as it is in the host's cache is no page of the kernel's, but a record of it is, and
 * keeps its inode. In either way those go first that no program has in its memory (fs/pieces.c), so that
 * their inodes can go with the others.
 *
 * Each processor keeps a slab of every kind of object that it made, so that it makes and frees the next
 * without a lock, and each kind keeps a few that are empty. They go as well at each word of the host,
 * after the objects did, and come again with the next object that is made.
 */

#include <linux/blkdev.h>
#include <linux/dax.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/ktime.h>
#include <linux/list_lru.h>
#include <linux/memcontrol.h>
#include <linux/mm.h>
#include <linux/mutex.h>
#include <linux/nodemask.h>
#include <linux/pagemap.h>
#include <linux/pagevec.h>
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/shrinker.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/swap.h>
#include <linux/vmstat.h>
#include <linux/workqueue.h>

#include <asm/host.h>
#include <asm/report.h>
#include <asm/walks.h>

#include "../../../fs/internal.h"
#include "../../../mm/internal.h"
#include "../../../mm/slab.h"

/* What can be let go of when memory is short: mm/shrinker.c, which has no header for it. */
extern struct list_head shrinker_list;

static bool files __read_mostly;
static bool names __read_mostly;

/*
 * Linux writes a change of a file to the disk once it is 30 seconds old, and looks for such changes
 * every 5. By now it has written what the last program changed, by itself, and that can go too.
 */
#define LATER	(40 * HZ)

struct pass {
	/* Nobody said anything since the pass before it. */
	bool is_last;
	/* Something may go the next time. */
	bool kept;
	/* How many pages went. */
	unsigned long gone;
	/* What lets go of the names and inodes of a file system when memory is short. */
	unsigned long (*of_file_system)(struct shrinker *it, struct shrink_control *look);
};

static int __init let_go_ask(char *what)
{
	files = !strcmp(what, "files");
	names = !strcmp(what, "names");
	return files || names;
}
__setup("hosted_let_go=", let_go_ask);

/* Whether `folio` was used since this was last asked. The first use marks it, the second more so. */
static bool was_used(struct folio *folio)
{
	bool marked = folio_test_clear_referenced(folio);

	if (!folio_test_active(folio))
		return marked;
	folio_deactivate(folio);
	return true;
}

/* One that is changed, or on its way to the disk, is kept. */
static void drop_unused(struct address_space *mapping, struct pass *pass)
{
	struct folio_batch batch;
	pgoff_t next = 0;
	unsigned int at;

	folio_batch_init(&batch);
	while (filemap_get_folios(mapping, &next, ULONG_MAX, &batch)) {
		for (at = 0; at < folio_batch_count(&batch); at++) {
			struct folio *folio = batch.folios[at];

			/* A file that is only in memory has no other copy. */
			if (folio_mapped(folio) || folio_test_swapbacked(folio))
				continue;
			if (was_used(folio) || !folio_trylock(folio)) {
				pass->kept = true;
				continue;
			}
			/* Nor does one that is held or changed go. */
			if (folio->mapping == mapping) {
				if (mapping_evict_folio(mapping, folio))
					pass->gone++;
				else
					pass->kept = true;
			}
			folio_unlock(folio);
		}
		folio_batch_release(&batch);
		cond_resched();
	}
}

static void drop_file(struct address_space *mapping, struct pass *pass)
{
	/*
	 * Only what the disk has can go. The last pass finds changes that it does not have when the
	 * computer slept meanwhile or the disk is slow: Linux is about to write them, and does now.
	 */
	if (pass->is_last)
		filemap_flush(mapping);
	filemap_fdatawait_keep_errors(mapping);
	drop_unused(mapping, pass);
}

/* Goes through the inodes as drop_pagecache_sb() does. */
static void drop_files(struct super_block *sb, void *pass)
{
	struct inode *inode, *last = NULL;

	spin_lock(&sb->s_inode_list_lock);
	list_for_each_entry(inode, &sb->s_inodes, i_sb_list) {
		spin_lock(&inode->i_lock);
		if ((inode->i_state & (I_FREEING | I_WILL_FREE | I_NEW)) ||
		    (mapping_empty(inode->i_mapping) && !need_resched())) {
			spin_unlock(&inode->i_lock);
			continue;
		}
		__iget(inode);
		spin_unlock(&inode->i_lock);
		spin_unlock(&sb->s_inode_list_lock);

		/* The pages of such a file are the host's (disk.c). */
		if (!dax_mapping(inode->i_mapping))
			drop_file(inode->i_mapping, pass);
		/* The one held keeps the place in the list. */
		iput(last);
		last = inode;

		cond_resched();
		spin_lock(&sb->s_inode_list_lock);
	}
	spin_unlock(&sb->s_inode_list_lock);
	iput(last);
}

/*
 * Whose list is looked at after that of `memcg`, NULL for the first and after the last. A group of programs has
 * lists of its own only where the kernel counts its own memory by group. Where it does not (cgroup.memory=nokmem)
 * all of them have one, which is looked at once: a second look would find no marks left, and what was used would go.
 */
static struct mem_cgroup *next_list(struct mem_cgroup *memcg)
{
	return mem_cgroup_kmem_disabled() ? NULL : mem_cgroup_iter(NULL, memcg, NULL);
}

/*
 * A name holds its inode, which nobody can have used either when its last name went just now. The
 * look above took place before that, and there may be no other.
 */
static void drop_inodes(struct super_block *sb, void *gone)
{
	struct shrink_control look = { .gfp_mask = GFP_KERNEL };
	unsigned long *count = gone;

	for_each_online_node(look.nid) {
		look.memcg = next_list(NULL);
		do {
			look.nr_to_scan = list_lru_shrink_count(&sb->s_inode_lru, &look);
			if (look.nr_to_scan)
				*count += prune_icache_sb(sb, &look);
			cond_resched();
		} while ((look.memcg = next_list(look.memcg)));
	}
}

/* Names, or others, looked at before the lock of their list is let go: nobody waits long for it. */
#define NAMES_AT_ONCE	1024UL

/*
 * The names of one file system, and nothing else that Linux could shrink: each is looked at once, as
 * one that was used goes to the end of the list.
 */
static void drop_names_of(struct super_block *sb, void *gone)
{
	struct shrink_control look = { .gfp_mask = GFP_KERNEL };
	unsigned long *count = gone, left;

	for_each_online_node(look.nid) {
		look.memcg = next_list(NULL);
		do {
			left = list_lru_shrink_count(&sb->s_dentry_lru, &look);
			while (left) {
				look.nr_to_scan = min(left, NAMES_AT_ONCE);
				left -= look.nr_to_scan;
				*count += prune_dcache_sb(sb, &look);
				cond_resched();
			}
		} while ((look.memcg = next_list(look.memcg)));
	}
}

/* What a file system keeps beside names, inodes and pages, and has Linux ask for with those. */
static void drop_own(struct super_block *sb, void *pass)
{
	struct shrink_control look = { .gfp_mask = GFP_KERNEL };

	((struct pass *)pass)->of_file_system = sb->s_shrink->scan_objects;
	if (!sb->s_op->nr_cached_objects)
		return;
	for_each_online_node(look.nid) {
		look.nr_to_scan = sb->s_op->nr_cached_objects(sb, &look);
		if (look.nr_to_scan)
			sb->s_op->free_cached_objects(sb, &look);
		cond_resched();
	}
}

static void drop_objects(struct shrinker *it)
{
	struct shrink_control look = { .gfp_mask = GFP_KERNEL };
	unsigned long left, most = it->batch ?: NAMES_AT_ONCE;

	for_each_online_node(look.nid) {
		look.memcg = next_list(NULL);
		do {
			left = it->count_objects(it, &look);
			if (left == SHRINK_EMPTY)
				left = 0;
			while (left) {
				look.nr_to_scan = look.nr_scanned = min(left, most);
				left -= look.nr_to_scan;
				if (it->scan_objects(it, &look) == SHRINK_STOP)
					break;
				cond_resched();
			}
			if (!(it->flags & SHRINKER_MEMCG_AWARE)) {
				mem_cgroup_iter_break(NULL, look.memcg);
				break;
			}
		} while ((look.memcg = next_list(look.memcg)));
	}
}

/*
 * All else that Linux lets go of when memory is short, each object looked at once. shrink_slab() is not
 * asked: it looks at a part, at none of an odd number that is small, and would look at the names a second
 * time, when those that were used have lost their marks.
 */
static void drop_others(const struct pass *pass)
{
	struct shrinker *it;

	rcu_read_lock();
	list_for_each_entry_rcu(it, &shrinker_list, list) {
		if (it->scan_objects == pass->of_file_system || !shrinker_try_get(it))
			continue;
		/* It stays in the list for as long as it is held. */
		rcu_read_unlock();
		drop_objects(it);
		rcu_read_lock();
		shrinker_put(it);
	}
	rcu_read_unlock();
}

/* Whether a file system has names or inodes that nobody holds. */
static void has_unheld(struct super_block *sb, void *has)
{
	if (list_lru_count(&sb->s_dentry_lru) || list_lru_count(&sb->s_inode_lru))
		*(bool *)has = true;
}

/* What a file system read of its disk to find files. A block that it holds or changed stays. */
static void drop_blocks(struct super_block *sb, void *pass)
{
	if (sb->s_bdev)
		drop_unused(sb->s_bdev->bd_mapping, pass);
}

/*
 * What the slab allocator keeps for the objects that the processors make next. Only a processor that
 * keeps some is woken for it. Says how many pages went.
 */
static unsigned long drop_slabs(void)
{
	unsigned long before, after;
	struct kmem_cache *cache;
	bool counted;

	/* What waits for its readers to be done is freed first, or its slabs would stay. */
	kvfree_rcu_barrier();
	rcu_barrier();
	before = global_node_page_state_pages(NR_SLAB_RECLAIMABLE_B) +
		 global_node_page_state_pages(NR_SLAB_UNRECLAIMABLE_B);
	mutex_lock(&slab_mutex);
	list_for_each_entry(cache, &slab_caches, list) {
		/* It stays in the list for as long as it is held. The allocator's own two are never counted. */
		counted = cache->refcount > 0;
		if (counted)
			cache->refcount++;
		mutex_unlock(&slab_mutex);
		kmem_cache_shrink(cache);
		cond_resched();
		mutex_lock(&slab_mutex);
		if (!counted)
			continue;
		if (cache->refcount == 1) {
			/* Whoever made it was done with it meanwhile. The others go the next time. */
			mutex_unlock(&slab_mutex);
			kmem_cache_destroy(cache);
			goto out;
		}
		cache->refcount--;
	}
	mutex_unlock(&slab_mutex);
out:
	after = global_node_page_state_pages(NR_SLAB_RECLAIMABLE_B) +
		global_node_page_state_pages(NR_SLAB_UNRECLAIMABLE_B);
	return before > after ? before - after : 0;
}

static void drop_only_names(void)
{
	unsigned long gone = 0, inodes = 0;
	struct pass pass = {};
	u64 start;

	hosted_pieces_rest();
	start = ktime_get_ns();
	iterate_supers(drop_names_of, &gone);
	iterate_supers(drop_inodes, &inodes);
	/* A processor's lists hold the blocks that it looked for last, and pages that just came. */
	lru_add_drain_all();
	iterate_supers(drop_blocks, &pass);
	pr_info("hosted_let_go: nobody looks: dropped %lu names, %lu inodes and %lu pages of disks' blocks nothing used, in %llu us\n",
		gone, inodes, pass.gone, (ktime_get_ns() - start) / NSEC_PER_USEC);
	start = ktime_get_ns();
	gone = drop_slabs();
	pr_info("hosted_let_go: %lu pages of slabs that nothing used went, in %llu us\n", gone,
		(ktime_get_ns() - start) / NSEC_PER_USEC);
	/* The pages they were in are free now. */
	hosted_small_let_go();
}

/* One pass at a time. */
static DEFINE_MUTEX(passing);

/* Whether something was kept that may go the next time. */
static bool drop(bool is_last)
{
	struct pass pass = { .is_last = is_last };
	unsigned long gone = 0, inodes = 0;

	hosted_pieces_rest();
	/* Pages that were read just now wait on lists of the processors, which hold them. */
	lru_add_drain_all();
	iterate_supers(drop_files, &pass);
	/* Each name and inode is looked at once: one that was used loses its mark, and one without goes. */
	iterate_supers(drop_names_of, &gone);
	iterate_supers(drop_inodes, &inodes);
	iterate_supers(drop_own, &pass);
	drop_others(&pass);
	/* They lost their marks. The files whose pages are the host's have nothing else here. */
	iterate_supers(has_unheld, &pass.kept);
	/* /proc/vmstat says how often. */
	count_vm_event(DROP_PAGECACHE);
	count_vm_event(DROP_SLAB);
	drop_slabs();
	hosted_small_let_go();
	return pass.kept;
}

static void drop_last(struct work_struct *work);
static DECLARE_DELAYED_WORK(last, drop_last);

static void drop_last(struct work_struct *work)
{
	mutex_lock(&passing);
	/* The host's word came as this one was due, which moved it on: what was just used stays. */
	if (!delayed_work_pending(&last))
		drop(true);
	mutex_unlock(&passing);
}

static void drop_now(struct work_struct *work)
{
	mutex_lock(&passing);
	if (!READ_ONCE(files))
		drop_only_names();
	else if (drop(false))
		mod_delayed_work(system_unbound_wq, &last, LATER);
	else
		cancel_delayed_work(&last);
	mutex_unlock(&passing);
}

static DECLARE_WORK(dropping, drop_now);

/* Asked again before it began, it makes one pass; while it goes on, one more after it. */
void hosted_let_go_interrupt(void)
{
	hosted_walks_let_go();
	if (READ_ONCE(files)) {
		/* First, so that the last one does not come between this and the pass for it. */
		mod_delayed_work(system_unbound_wq, &last, LATER);
		queue_work(system_unbound_wq, &dropping);
	} else if (READ_ONCE(names)) {
		queue_work(system_unbound_wq, &dropping);
	} else {
		hosted_small_let_go();
	}
}

#ifdef CONFIG_HOSTED_TEST_MEMORY
bool hosted_let_go_test_files(bool now)
{
	if (!now)
		cancel_delayed_work_sync(&last);
	return xchg(&files, now);
}

bool hosted_let_go_test_names(bool now)
{
	return xchg(&names, now);
}

void hosted_let_go_test_wait(void)
{
	flush_work(&dropping);
}

bool hosted_let_go_test_waits(void)
{
	return delayed_work_pending(&last);
}

void hosted_let_go_test_last(bool is_moved)
{
	if (is_moved) {
		drop_last(&last.work);
		return;
	}
	mod_delayed_work(system_unbound_wq, &last, 0);
	flush_delayed_work(&last);
}
#endif
