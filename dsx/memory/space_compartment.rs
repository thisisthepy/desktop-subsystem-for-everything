//! An address space on a host with compartments (Windows, macOS): the process attaches the pages
//! to its compartment, from memory of its own. Nothing here names a host's calls: the pool, the
//! views of files and the process's own pages do.
//!
//! Other threads of the process may run their code meanwhile. They are told to forget what was
//! taken away once for all the changes that come together, and before anything that relies on
//! it.
//!
//! Pages of a host file are attached from views of the file that the address space makes when
//! it needs them and lets go of with their last attached page.
//!
//! The process's own pages have their place in addresses as many as the pool has bytes, where
//! each change says ([`Change::MapOwn`]): on Windows the page the kernel has at byte `at` of the
//! pool is at byte `at` of them, on macOS the pages lie side by side from the first. They stay
//! while they are not attached.
//!
//! The pages of the pool that the process does reach are in pieces of the pool it was given
//! ([`Change::Give`]), each memory of its own to the compartment, until it lets go of them
//! ([`Change::Take`]). On Windows it names those it has no page of any more
//! ([`AddressSpace::tell_idle`]), and the kernel takes them back unless a change on its way
//! reaches them. On macOS it keeps each until the kernel is done with it: the host counts a piece's
//! pages once, whoever maps them.

use super::{Attach, Change, Memory, Run, Runs, Source, Step};
#[cfg(windows)]
use crate::file::Held;
use crate::file::{View, SHOWN};
use crate::gone::Gone;
use crate::own::Own;
use crate::refusal::is_refusal;
#[cfg(windows)]
use crate::Changes;
use crate::{Pool, PAGE, VIEW, WHOLE};
use std::borrow::Borrow;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(windows)]
use std::ops::Bound;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// Which view of a file: the file, where the view begins in it, and whether it may be written.
type ViewKey = (u32, u64, bool);

/// The parts of a file's pages that are each in one view: the view, where the part begins in
/// the file, and its bytes.
fn parts(file: u32, run: Run) -> impl Iterator<Item = (ViewKey, u64, u64)> {
    let end = run.at + run.pages * PAGE;
    let mut at = run.at;
    std::iter::from_fn(move || {
        let view = at - at % SHOWN;
        let part = (view + SHOWN).min(end) - at;
        let here = (at < end).then_some(((file, view, run.access.write), at, part));
        at += part;
        here
    })
}

/// How far [`AddressSpace::rest_files`] or [`AddressSpace::held_files`] came.
#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
pub struct FilesTo(ViewKey);

/// The memory of the view that `key` names.
fn shown(view: &View, key: ViewKey) -> Memory {
    Memory {
        base: view.base(),
        len: view.span(),
        write: key.2,
    }
}

/// Drops `views`, each once `to` has released it. One that `to` cannot release stays mapped until
/// the process ends, and the first failure is returned once the others are gone.
fn unview<T: Attach>(
    to: &T,
    views: impl IntoIterator<Item = (ViewKey, View)>,
) -> Result<(), T::Error> {
    let mut done = Ok(());
    for (key, view) in views {
        match to.release(shown(&view, key)) {
            Ok(()) => to.host(Step::Unview, || drop(view)),
            Err(why) => {
                std::mem::forget(view);
                done = done.and(Err(why));
            }
        }
    }
    done
}

/// Pages of the process's own that are to be there and attached: changes that come one behind the other, for
/// which the host is asked together ([`AddressSpace::make`]).
#[derive(Default)]
struct Making(Vec<Made>);

struct Made {
    guest: u64,
    run: Run,
    /// The page was copied just before, and the host has given its memory.
    there: bool,
    /// The kernel wants room for the whole piece of the page at `guest` ([`Change::Whole`]).
    /// With `true` the pages behind it are to be in memory.
    whole: Option<bool>,
}

/// What is attached to one compartment, and from where.
pub struct AddressSpace {
    pool: Arc<Pool>,
    // The process's own pages. Where the kernel's process reaches them, they are here from the
    // start and stay when the process goes on with another program: the kernel may have put a
    // page there that this process was told nothing of yet. `None` only where nobody else
    // reaches them, until the process has its first: no place holds anything then.
    own: Option<Own>,
    // By guest address, the ranges that are attached now.
    runs: Runs,
    // The views of files that pages are attached from, each with how many.
    views: BTreeMap<ViewKey, (View, u64)>,
    // What was attached went, or may be written no more, and no thread was told yet either.
    left: bool,
    // The host had no memory for a page of the process's own, which was left out.
    refused: bool,
    // The page of its own that the last change made a copy, which is there: only until the next change.
    copied: Option<u64>,
    // How many pages of each piece of the pool are attached. A piece none of whose pages are
    // is no part of the compartment.
    in_pieces: BTreeMap<u64, u64>,
    // The pieces to name to the kernel once no page of them is attached: those that a change
    // reached or left since they were last looked at ([`AddressSpace::tell_idle`]).
    #[cfg(windows)]
    changed: BTreeSet<u64>,
    // The pieces that the kernel's code uses here ([`Change::Give`]), which are not named.
    #[cfg(windows)]
    stay: BTreeSet<u64>,
    // Those of them that came since this was last asked, each with its pages that are in memory
    // ([`AddressSpace::came`]).
    #[cfg(windows)]
    came: Vec<(u64, u16)>,
    // The pieces that the program had a page of that it might write, or that a page of its own was brought
    // to: something of the program's may be there also once nothing is attached, and once the process goes on
    // with another program. Until the piece goes ([`AddressSpace::empty`]).
    #[cfg(windows)]
    wrote: BTreeSet<u64>,
}

/// The places for a process's own pages, made before its address space (macOS).
#[cfg(target_os = "macos")]
pub struct OwnPages(Own);

#[cfg(target_os = "macos")]
impl OwnPages {
    /// Places for the own pages of a process of a pool of `len` bytes, in `entry`, which the
    /// kernel's process made for them ([`crate::peer::meet`]). This process owns them from now on.
    /// None holds a page yet.
    pub fn of(entry: u32, len: u64) -> std::io::Result<Self> {
        Own::given(entry, len).map(Self)
    }
}

impl AddressSpace {
    /// An empty address space over `pool`.
    pub fn new(pool: Arc<Pool>) -> Self {
        Self::over(pool, None)
    }

    /// An empty address space over `pool`, whose own pages are at `own_at` when the kernel's
    /// process reserved addresses for them there ([`crate::Peer::reserve`]), as many as the pool
    /// has bytes. It reads and writes them there for the kernel, also before this address space
    /// was told of any.
    #[cfg(windows)]
    pub fn with_own(pool: Arc<Pool>, own_at: Option<u64>) -> Self {
        let own = own_at.map(|at| Own::given(at, pool.len()));
        Self::over(pool, own)
    }

    fn over(pool: Arc<Pool>, own: Option<Own>) -> Self {
        Self {
            #[cfg(windows)]
            changed: pool.given().into_iter().collect(),
            #[cfg(windows)]
            stay: BTreeSet::new(),
            #[cfg(windows)]
            came: Vec::new(),
            #[cfg(windows)]
            wrote: BTreeSet::new(),
            pool,
            own,
            runs: Runs::default(),
            views: BTreeMap::new(),
            left: false,
            refused: false,
            copied: None,
            in_pieces: BTreeMap::new(),
        }
    }

    /// The pieces that came for the kernel's code since this was last asked ([`Change::Give`]), each by
    /// where it is with a bit for each of its pages that was in memory. Whoever has the compartment take
    /// them up does so before anything else is applied, as a piece may go again.
    #[cfg(windows)]
    pub fn came(&mut self) -> Vec<(u64, u16)> {
        std::mem::take(&mut self.came)
    }

    /// Whether the host had no memory for a page of the process's own since this was last asked.
    /// Such a page is not attached, and nothing else is there in its place: the process's touch
    /// of it reaches the kernel, which makes room and maps it again.
    pub fn take_refused(&mut self) -> bool {
        std::mem::take(&mut self.refused)
    }

    /// Counts the pages of the pool in `run` as attached, or as attached no more.
    fn count(&mut self, run: Run, attached: bool) {
        if run.from != Source::Pool {
            return;
        }
        let end = run.at + run.pages * PAGE;
        let mut at = run.at;
        while at < end {
            let piece = at - at % VIEW;
            let pages = ((piece + VIEW).min(end) - at) / PAGE;
            let count = self.in_pieces.entry(piece).or_default();
            if attached {
                *count += pages;
            } else {
                *count = count.saturating_sub(pages);
                if *count == 0 {
                    self.in_pieces.remove(&piece);
                }
            }
            at = piece + VIEW;
        }
    }

    /// Lets go of the pieces of the pool that `runs` were in, where no page of them is attached
    /// any more: the compartment releases them, and the kernel is to hear of them.
    fn idle<T: Attach>(&mut self, to: &T, runs: &[(u64, Run)]) -> Result<(), T::Error> {
        let mut idle = BTreeSet::new();
        for (_, run) in runs.iter().filter(|(_, run)| run.from == Source::Pool) {
            let mut at = run.at - run.at % VIEW;
            while at < run.at + run.pages * PAGE {
                if !self.in_pieces.contains_key(&at) {
                    idle.insert(at);
                }
                at += VIEW;
            }
        }
        for piece in idle {
            // It is there for the kernel's code whether a page of it is attached or not.
            #[cfg(windows)]
            if self.stay.contains(&piece) {
                continue;
            }
            to.release(Memory {
                base: self.pool.address(piece),
                len: self.pool.piece_len(piece),
                write: true,
            })?;
            #[cfg(windows)]
            self.changed.insert(piece);
        }
        Ok(())
    }

    /// Names to the kernel, through `changes`, the pieces of the pool that this process was given
    /// and has no page of after the changes it applied. It keeps them until the kernel has it let
    /// go of them ([`Change::Take`]): a change that uses one again may be on its way. Returns how
    /// many it named.
    ///
    /// For whoever applied `changes`, before anyone applies more.
    #[cfg(windows)]
    pub fn tell_idle(&mut self, changes: &Changes) -> u64 {
        let mut named = 0;
        let (pool, in_pieces, stay) = (&self.pool, &self.in_pieces, &self.stay);
        self.changed.retain(|&piece| {
            if in_pieces.contains_key(&piece) || stay.contains(&piece) || !pool.has_given(piece) {
                // Looked at again when its last page goes, or when it is given again.
                return false;
            }
            // One that a queue is read in is idle once the queue is another, and one there was no
            // room for is named the next time.
            let told = !pool.is_pinned(piece) && changes.tell_idle(piece);
            named += u64::from(told);
            !told
        });
        named
    }

    /// Has the pieces that hold the `len` bytes from `at` looked at by [`AddressSpace::tell_idle`].
    #[cfg(windows)]
    fn look_at(&mut self, at: u64, len: u64) {
        let pieces = (at - at % VIEW..at + len).step_by(VIEW as usize);
        self.changed.extend(pieces);
    }

    /// Notes that the `len` bytes of the pool from `at` have something of the program's from here on.
    #[cfg(windows)]
    fn writes(&mut self, at: u64, len: u64) {
        for piece in (at - at % VIEW..at + len).step_by(VIEW as usize) {
            self.wrote.insert(piece);
        }
    }

    /// Attaches `run`, whose views are there.
    fn attach<T: Attach>(&self, to: &T, start: u64, run: Run) -> Result<(), T::Error> {
        let len = run.pages * PAGE;
        match run.from {
            // SAFETY: the pages are inside the pool, which this address space keeps alive,
            // and the pool's view does not move.
            Source::Pool => {
                // Each piece of the pool is memory of its own, which the process was given.
                let mut done = 0;
                while done < len {
                    let at = run.at + done;
                    let piece = at - at % VIEW;
                    let here = (piece + VIEW - at).min(len - done);
                    let memory = Memory {
                        base: self.pool.address(piece),
                        len: self.pool.piece_len(piece),
                        write: true,
                    };
                    // SAFETY: the piece is mapped here until the process lets go of it, which
                    // detaches its pages first.
                    unsafe { to.attach(start + done, memory, at - piece, here, run.access) }?;
                    done += here;
                }
                Ok(())
            }
            Source::Own => {
                let Some(own) = &self.own else {
                    return Err(std::io::Error::other("the process has no pages of its own").into());
                };
                // SAFETY: the pages were made when the run was, and stay until the kernel drops
                // them or has them brought, which detaches them first.
                unsafe { to.attach(start, own.memory(), run.at, len, run.access) }
            }
            Source::File(file) => {
                for (key, at, len) in parts(file, run) {
                    let view = shown(&self.views[&key].0, key);
                    // SAFETY: the bytes are inside the view, which was checked when its pages
                    // were counted, and which is kept until its last page is detached.
                    unsafe {
                        to.attach(start + (at - run.at), view, at - key.1, len, run.access)?;
                    }
                }
                Ok(())
            }
        }
    }

    /// Where the page at `guest` is in what it comes from (the pool, or a file), and the access,
    /// if a page is there.
    /// Where in this process the 4 bytes at `guest` are, when a page the process may write is
    /// attached there and they are aligned: in the pool, in its own memory, or in a view of a
    /// file.
    pub fn word(&self, guest: u64, write: bool) -> Option<*mut u32> {
        if guest % 4 != 0 {
            return None;
        }
        let (start, run) = self.runs.holding(guest)?;
        if write && !run.access.write {
            return None;
        }
        let at = run.at + (guest - start);
        let address = match run.from {
            Source::Pool => self.pool.address(at),
            Source::Own => self.own.as_ref()?.address(at),
            Source::File(file) => {
                let (view, _) = self.views.get(&(file, at - at % SHOWN, run.access.write))?;
                view.base().wrapping_add((at % SHOWN) as usize)
            }
        };
        Some(address.cast())
    }

    pub fn lookup(&self, guest: u64) -> Option<(u64, crate::Access)> {
        self.runs.lookup(guest)
    }

    /// Reads the words from `guest` on into `words`, when all of them are in pages of the process's own
    /// memory that it may read. `false` otherwise, and some of `words` may be written then. The
    /// process's code may write them meanwhile, as it may while anybody reads its memory.
    pub fn own_words(&self, guest: u64, words: &mut [u32]) -> bool {
        let Some(own) = &self.own else { return false };
        if guest % 4 != 0 {
            return false;
        }
        let mut guest = guest;
        let mut words = words;
        while !words.is_empty() {
            let Some((start, run)) = self.runs.holding(guest) else {
                return false;
            };
            if run.from != Source::Own || !run.access.read {
                return false;
            }
            let there = (start + run.pages * PAGE - guest) / 4;
            let (now, rest) = words.split_at_mut(words.len().min(there as usize));
            let from = own.address(run.at + (guest - start)).cast::<AtomicU32>();
            for (at, word) in now.iter_mut().enumerate() {
                // SAFETY: the word is aligned, in a page of the run, which is attached for reading for as
                // long as the address space is held, and an atomic is valid for any bytes.
                *word = unsafe { &*from.add(at) }.load(Ordering::Relaxed);
            }
            let Some(next) = guest.checked_add(4 * now.len() as u64) else {
                return rest.is_empty();
            };
            guest = next;
            words = rest;
        }
        true
    }

    /// How many pages are attached.
    pub fn pages(&self) -> u64 {
        self.runs.pages()
    }

    /// How many ranges the attached pages lie in: each is a record this process keeps.
    pub fn ranges(&self) -> usize {
        self.runs.count()
    }

    /// How many bytes of this process's memory the records of them take.
    pub fn range_bytes(&self) -> usize {
        self.runs.bytes()
    }

    /// How many views of files this process has.
    pub fn file_views(&self) -> usize {
        self.views.len()
    }

    /// Has the process hold no pages of the next few views of files it only reads, those after
    /// `done`, and says how far it came. `None` once there are no more.
    ///
    /// Such a page is in the host's cache of the file with or without this process, and to the
    /// host it is memory in use for as long as a process holds it. A process comes to hold more
    /// than it touches: pages are taken up in the compartment as they are attached, with those
    /// around them. Each page that is touched again costs its thread one fault, some 12 us in a
    /// compartment that stands, and none can be measured in one that was just made. So this is for a
    /// process that rests, or whose guest is done with what it did.
    ///
    /// A few at a time, since [`VIEW`] bytes take about 15 us and whoever applies changes waits. What a
    /// process wrote stays held: the host would write it to its disk sooner.
    #[cfg(windows)]
    pub fn rest_files(&self, done: Option<FilesTo>) -> Option<FilesTo> {
        let mut last = None;
        for (key, view) in self.next_views(done) {
            if !key.2 {
                view.rest();
            }
            last = Some(FilesTo(key));
        }
        last
    }

    /// Adds to `held` the pages the process holds of the next few views of files, those after
    /// `done`, and says how far it came. `None` once there are no more.
    #[cfg(windows)]
    pub fn held_files(&self, done: Option<FilesTo>, held: &mut Vec<Held>) -> Option<FilesTo> {
        let few: Vec<(ViewKey, &View)> = self.next_views(done).collect();
        // No further than each view goes: what lies behind a short one is something else.
        let (places, bases): (Vec<(u32, u64)>, Vec<*const u8>) = (few.iter())
            .flat_map(|&((file, at, _), view)| {
                (0..view.len()).step_by(VIEW as usize).map(move |part| {
                    let base = view.base().cast_const().wrapping_add(part as usize);
                    ((file, at + part), base)
                })
            })
            .unzip();
        for (&(file, at), pages) in places.iter().zip(crate::held::held(&bases)) {
            if pages != 0 {
                held.push(Held { file, at, pages });
            }
        }
        few.last().map(|&(key, _)| FilesTo(key))
    }

    /// The next few views of files after `done`.
    #[cfg(windows)]
    fn next_views(&self, done: Option<FilesTo>) -> impl Iterator<Item = (ViewKey, &View)> {
        let after = match done {
            Some(FilesTo(key)) => Bound::Excluded(key),
            None => Bound::Unbounded,
        };
        (self.views.range((after, Bound::Unbounded)))
            .take(crate::held::FEW / (SHOWN / VIEW) as usize)
            .map(|(&key, (view, _))| (key, view))
    }

    /// Applies the kernel's changes, in order, to the compartment `to`.
    ///
    /// A mapping over pages that are attached replaces them. Pages the mapping finds already
    /// there, with the same access, stay as they are. When this returns, no thread of the
    /// process reaches what the changes took away.
    ///
    /// # Panics
    ///
    /// When a change is not in whole pages or names pages outside the pool. The kernel's
    /// process sends neither, so the queue it came from is broken and the process cannot go
    /// on.
    pub fn apply<T: Attach>(
        &mut self,
        to: &T,
        changes: impl IntoIterator<Item = impl Borrow<Change>>,
    ) -> Result<(), T::Error> {
        self.apply_after(to, changes, &|| ())
    }

    /// As [`AddressSpace::apply`], and calls `asked` as soon as all of the changes hold for each thread
    /// whose code begins to run from then on. Those that ran already are waited for after that. It is
    /// not called when the host had no memory for a page: the threads hear of that first.
    pub fn apply_after<T: Attach>(
        &mut self,
        to: &T,
        changes: impl IntoIterator<Item = impl Borrow<Change>>,
        asked: &dyn Fn(),
    ) -> Result<(), T::Error> {
        // Pages of its own the kernel let go of, one after the other: they leave together.
        let mut gone = Gone::default();
        let mut making = Making::default();
        // The pages may have gone with everything else since the last pass.
        self.copied = None;
        // The kernel's code writes no entry while one of these is to be applied.
        let mut waited_for = false;
        for change in changes {
            let change = *change.borrow();
            waited_for |= !change.is_note() && !matches!(change, Change::Drop { .. });
            let copied = self.copied.take();
            // The process maps pages of the pool alone, and is given pieces of all that the kernel has.
            change.check(match change {
                Change::Give { .. } | Change::Take { .. } => self.pool.inside_len(),
                _ => self.pool.len(),
            });
            // Until something else comes, the host is asked for all of them at once.
            if !matches!(change, Change::MapOwn { .. } | Change::Whole { .. }) {
                self.make(to, &mut making, &mut gone)?;
            }
            // The place of one that went may be used again by these alone. Past all others the pages wait, so
            // that the threads are told once for all that a call took away.
            let again = match change {
                Change::MapOwn { own, pages, .. }
                | Change::Noted { own, pages, .. }
                | Change::Bring { own, pages, .. }
                | Change::Home { own, pages, .. } => gone.holds(own, pages * PAGE),
                Change::Whole { own, .. } => gone.holds(own - own % WHOLE, WHOLE),
                Change::Copy { at, from } => gone.holds(at, PAGE) || gone.holds(from, PAGE),
                _ => false,
            };
            if again {
                self.make(to, &mut making, &mut gone)?;
                self.drop_own(to, &mut gone)?;
            }
            match change {
                Change::Map {
                    guest,
                    pages,
                    at,
                    access,
                } => {
                    let from = Source::Pool;
                    self.put(
                        to,
                        guest,
                        Run {
                            pages,
                            from,
                            at,
                            access,
                        },
                    )?;
                }
                Change::MapFile {
                    guest,
                    pages,
                    file,
                    at,
                    access,
                } => {
                    let from = Source::File(file);
                    self.put(
                        to,
                        guest,
                        Run {
                            pages,
                            from,
                            at,
                            access,
                        },
                    )?;
                }
                Change::MapOwn {
                    guest,
                    pages,
                    own,
                    access,
                    ..
                } => {
                    // Nearly always the page that was copied just before, and the host has given its memory.
                    making.0.push(Made {
                        guest,
                        run: Run {
                            pages,
                            from: Source::Own,
                            at: own,
                            access,
                        },
                        there: copied == Some(own) && pages == 1,
                        whole: None,
                    });
                }
                Change::Noted {
                    guest,
                    pages,
                    own,
                    access,
                    ..
                } => self.note(to, guest, (pages, own), access),
                Change::Whole {
                    guest, own, filled, ..
                } => match making.0.last_mut() {
                    // Nearly always the page that is mapped just before.
                    Some(last) if (last.guest, last.run.at, last.run.pages) == (guest, own, 1) => {
                        last.whole = Some(filled);
                    }
                    _ => {
                        self.make(to, &mut making, &mut gone)?;
                        self.make_whole(to, guest, own, filled)?;
                    }
                },
                Change::Bring {
                    guest,
                    pages,
                    at,
                    own,
                } => self.bring(to, guest, pages, at, own)?,
                Change::Home {
                    guest,
                    pages,
                    at,
                    own,
                } => self.home(to, guest, pages, at, own)?,
                Change::Drop { pages, own: at, .. } => gone.add(at, pages * PAGE),
                #[cfg_attr(not(windows), allow(unused_variables))]
                Change::Give {
                    at,
                    handle,
                    stays,
                    there,
                } => {
                    // SAFETY: the kernel's process made the handle for this process alone.
                    #[cfg(windows)]
                    to.host(Step::Give, || unsafe {
                        self.pool.give(at, handle as usize)
                    })?;
                    #[cfg(windows)]
                    match stays {
                        true => {
                            self.stay.insert(at);
                            if there != 0 {
                                self.came.push((at, there));
                            }
                        }
                        false => self.look_at(at, 1),
                    }
                    // The number the piece came as.
                    #[cfg(target_os = "macos")]
                    self.pool.give(at, handle)?;
                }
                Change::Take { at } => {
                    let memory = Memory {
                        base: self.pool.address(at),
                        len: self.pool.piece_len(at),
                        write: true,
                    };
                    to.release(memory)?;
                    self.in_pieces.remove(&at);
                    #[cfg(windows)]
                    self.stay.remove(&at);
                    #[cfg(windows)]
                    self.wrote.remove(&at);
                    #[cfg(windows)]
                    self.came.retain(|one| one.0 != at);
                    #[cfg(windows)]
                    to.host(Step::Take, || self.pool.take(at))?;
                    #[cfg(target_os = "macos")]
                    self.pool.take(at)?;
                }
                Change::Copy { at, from } => {
                    #[cfg(windows)]
                    self.copy(to, at, from)?;
                    // Where the pages are in slots, the change does not say in which.
                    #[cfg(not(windows))]
                    panic!(
                        "the kernel's process copies the page at {from:#x} to the one at {at:#x} \
                         on this host itself"
                    );
                }
                Change::Unmap { guest, pages } => self.take(to, guest, pages)?,
                Change::ReadOnly { guest, pages } => self.read_only(to, guest, pages, false)?,
                Change::Unwritten { guest, pages } => self.read_only(to, guest, pages, true)?,
                Change::Taken { guest, pages } => {
                    let gone = self.forget(guest, pages);
                    // Another thread may have come while the kernel's code did it.
                    self.left |= !gone.is_empty();
                    for (start, run) in &gone {
                        to.taken(*start, run.pages * PAGE);
                    }
                    self.leave(to, gone)?;
                }
            }
        }
        self.make(to, &mut making, &mut gone)?;
        self.drop_own(to, &mut gone)?;
        if waited_for {
            to.tidy();
        }
        self.left = false;
        let refused = self.refused;
        to.settle_after(&|| {
            if !refused {
                asked();
            }
        })
    }

    /// Has the pages of `making` be there, none of which is at a place in `gone`, attaches each in the order
    /// they came, and empties the list. The host is asked once for all that lie side by side, which takes it
    /// as long as for one, and with a page for the rest of its piece where the kernel wants that.
    ///
    /// Where the host has no memory for them together, it is asked for each by itself, once it has back what
    /// is in `gone`.
    fn make<T: Attach>(
        &mut self,
        to: &T,
        making: &mut Making,
        gone: &mut Gone,
    ) -> Result<(), T::Error> {
        if making.0.is_empty() {
            return Ok(());
        }
        let len = self.pool.len();
        let mut wanted = Gone::default();
        for one in making.0.iter().filter(|one| !one.there) {
            for (_, run) in self.runs.differing(one.guest, one.run) {
                wanted.add(run.at, run.pages * PAGE);
            }
        }
        for one in making.0.iter().filter(|one| one.whole.is_some()) {
            let first = one.run.at - one.run.at % WHOLE;
            wanted.add(first, WHOLE.min(len - first));
        }
        let own = self.own_pages()?;
        let mut there = true;
        for (at, len) in wanted.all() {
            match to.host(Step::Make, || own.have(at, len)) {
                Err(why) if is_refusal(&why) => {
                    there = false;
                    break;
                }
                done => done?,
            }
        }
        if !there {
            self.drop_own(to, gone)?;
        }
        for one in making.0.drain(..) {
            self.put_there(to, one.guest, one.run, there || one.there)?;
            match one.whole {
                Some(fill) if there => to.has_room(one.guest, fill),
                Some(fill) => self.make_whole(to, one.guest, one.run.at, fill)?,
                None => {}
            }
        }
        Ok(())
    }

    /// Gives the host back the process's own pages at `gone`, and empties the list.
    ///
    /// No thread knows the way to any of them when this returns, so their places may be used again at once.
    fn drop_own<T: Attach>(&mut self, to: &T, gone: &mut Gone) -> Result<(), T::Error> {
        // A page may be one the kernel put there and never mapped: a copy for this process that
        // turned out not to be needed. With no places made yet, nobody put one there.
        if self.left && !gone.is_empty() {
            // What led to them may have gone just before. A thread that still knows the way may touch one until
            // it has forgotten, and is not to find it without memory.
            self.settle(to)?;
        }
        if let Some(own) = &self.own {
            for (at, len) in gone.all() {
                to.host(Step::Drop, || own.drop_pages(at, len))?;
            }
        }
        gone.clear();
        Ok(())
    }

    /// Has every thread of the process forget what was taken away.
    fn settle<T: Attach>(&mut self, to: &T) -> Result<(), T::Error> {
        self.left = false;
        to.settle()
    }

    /// Copies the process's own page at `from` to the one at `at`, which the kernel let nobody have
    /// yet.
    #[cfg(windows)]
    fn copy<T: Attach>(&mut self, to: &T, at: u64, from: u64) -> Result<(), T::Error> {
        // A thread that still knew the way to a page that was at this place before would write into
        // the copy, and one that could still write to the page that is copied would tear it.
        if self.left {
            self.settle(to)?;
        }
        let own = self.own_pages()?;
        // The kernel had the host give memory for the copy before it asked for it.
        to.host(Step::Make, || own.have(at, PAGE))?;
        // A page the process was told of and never touched is zeros, and may have no memory.
        let zeros = match to.host(Step::Make, || own.have(from, PAGE)) {
            Err(why) if is_refusal(&why) => true,
            done => done.map(|()| false)?,
        };
        let copy = own.address(at);
        // SAFETY: each is a whole page of the process's own that is there, and they are two. The
        // copy is attached nowhere. A page of zeros is not read.
        unsafe {
            match zeros {
                true => copy.write_bytes(0, PAGE as usize),
                false => std::ptr::copy_nonoverlapping(own.address(from), copy, PAGE as usize),
            }
        }
        self.copied = Some(at);
        Ok(())
    }

    /// Moves the process's own pages at `place` of its own memory into the pool at `at`. Those
    /// that are attached are at `guest`.
    fn bring<T: Attach>(
        &mut self,
        to: &T,
        guest: u64,
        pages: u64,
        at: u64,
        place: u64,
    ) -> Result<(), T::Error> {
        let Some(own) = &self.own else {
            return Err(std::io::Error::other("the process has no pages of its own").into());
        };
        let len = pages * PAGE;
        // A page the process was told of and never had attached is zeros. The host may have no
        // memory for one, and then the zeros are written where they are to go: it is the only
        // kind of page that takes any here.
        let mut zeros = BTreeSet::new();
        match to.host(Step::Make, || own.have(place, len)) {
            Err(why) if is_refusal(&why) => {
                for page in 0..pages {
                    match own.have(place + page * PAGE, PAGE) {
                        Err(why) if is_refusal(&why) => zeros.insert(page),
                        done => done.map(|()| false)?,
                    };
                }
            }
            done => done?,
        }
        let attached: Vec<(u64, Run)> = self
            .attached(guest, pages)
            .into_iter()
            .filter(|(start, run)| run.from == Source::Own && run.at == place + (start - guest))
            .collect();
        // Detached first, so that no thread of the process writes to what is copied.
        for &(start, run) in &attached {
            self.take(to, start, run.pages)?;
        }
        self.settle(to)?;
        if let Some(own) = &self.own {
            for page in 0..pages {
                let copy = self.pool.address(at + page * PAGE);
                // SAFETY: each is a whole page that is there, one in the pool and one not, and
                // nothing is attached to write to them meanwhile. A page of zeros is not read.
                unsafe {
                    if zeros.contains(&page) {
                        copy.write_bytes(0, PAGE as usize);
                    } else {
                        std::ptr::copy_nonoverlapping(
                            own.address(place + page * PAGE),
                            copy,
                            PAGE as usize,
                        );
                    }
                }
            }
            to.host(Step::Drop, || own.drop_pages(place, len))?;
            // The copy made this process hold the pool's pages. It holds those it attaches.
            to.host(Step::LetGo, || self.pool.let_go(at, len));
        }
        for (start, run) in attached {
            let from = Source::Pool;
            let at = at + (start - guest);
            self.put(to, start, Run { from, at, ..run })?;
        }
        // A piece may have been given for the copy alone.
        #[cfg(windows)]
        {
            self.look_at(at, len);
            self.writes(at, len);
        }
        Ok(())
    }

    /// Moves the pool's pages at `at` into the process's own memory at `place`. Those that are
    /// attached from the pool at `guest` are attached from its own memory after.
    ///
    /// The pages a process alone uses may come home before it had any of its own, so the
    /// addresses for them are made here as for a first page of its own.
    fn home<T: Attach>(
        &mut self,
        to: &T,
        guest: u64,
        pages: u64,
        at: u64,
        place: u64,
    ) -> Result<(), T::Error> {
        let len = pages * PAGE;
        let own = self.own_pages()?;
        to.host(Step::Make, || own.have(place, len))?;
        let attached: Vec<(u64, Run)> = self
            .attached(guest, pages)
            .into_iter()
            .filter(|(start, run)| run.from == Source::Pool && run.at == at + (start - guest))
            .collect();
        // Detached first, so that no thread of the process writes to what is copied.
        for &(start, run) in &attached {
            self.take(to, start, run.pages)?;
        }
        self.settle(to)?;
        if let Some(own) = &self.own {
            // SAFETY: both are `len` bytes of whole pages that are there, one in the pool and
            // one not, and nothing is attached to write to them meanwhile.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.pool.address(at),
                    own.address(place),
                    len as usize,
                );
            }
        }
        // A piece may have been given for the copy alone.
        #[cfg(windows)]
        self.look_at(at, len);
        for (start, run) in attached {
            let from = Source::Own;
            let at = place + (start - guest);
            self.put(to, start, Run { from, at, ..run })?;
        }
        Ok(())
    }

    /// The addresses for the process's own pages, made the first time it has one.
    fn own_pages(&mut self) -> std::io::Result<&Own> {
        Ok(match &mut self.own {
            Some(own) => own,
            none => none.insert(Own::beside(self.pool.len())?),
        })
    }

    /// An empty address space over pool, whose own pages are own (macOS): the kernel's
    /// process, which reaches them too, made their memory.
    #[cfg(target_os = "macos")]
    pub fn with_own_pages(pool: Arc<Pool>, own: OwnPages) -> Self {
        Self::over(pool, Some(own.0))
    }

    /// Attaches what of `wanted` is not at `guest` yet.
    fn put<T: Attach>(&mut self, to: &T, guest: u64, wanted: Run) -> Result<(), T::Error> {
        self.put_there(to, guest, wanted, false)
    }

    /// As [`AddressSpace::put`]. With `there` the host has given the memory for pages of the process's own.
    fn put_there<T: Attach>(
        &mut self,
        to: &T,
        guest: u64,
        wanted: Run,
        there: bool,
    ) -> Result<(), T::Error> {
        let differing = self.differing(guest, wanted);
        if differing.is_empty() {
            to.host(Step::Same, || ());
        }
        for (start, run) in differing {
            match run.from {
                Source::Pool =>
                {
                    #[cfg(windows)]
                    if run.access.write {
                        self.writes(run.at, run.pages * PAGE);
                    }
                }
                Source::Own => {
                    // A page may be there again at a place where one went: every thread forgot the
                    // way to that one before it went ([`AddressSpace::drop_own`]).
                    let own = self.own_pages()?;
                    let made = match there {
                        true => Ok(()),
                        false => to.host(Step::Make, || own.have(run.at, run.pages * PAGE)),
                    };
                    match made {
                        Err(why) if is_refusal(&why) => {
                            self.refused = true;
                            self.take(to, start, run.pages)?;
                            continue;
                        }
                        done => done?,
                    }
                }
                Source::File(file) => {
                    for (key, at, len) in parts(file, run) {
                        self.view(to, key, at - key.1, len)?;
                    }
                }
            }
            self.attach(to, start, run)?;
            let mut gone = self.forget(start, run.pages);
            self.left |= !gone.is_empty();
            self.runs.add(start, run);
            self.count(run, true);
            // A page of the pool that is there with another access is not gone.
            let moved = |from: u64, was: &Run| was.at != run.at + (from - start);
            gone.retain(|(from, was)| {
                (was.from, run.from) != (Source::Pool, Source::Pool) || moved(*from, was)
            });
            self.leave(to, gone)?;
        }
        Ok(())
    }

    /// Knows from now on of `pages` pages of the process's own, from `at` of its memory, that the kernel's
    /// code attached at `guest`, or whose access it changed there. Either all are new or none is.
    fn note<T: Attach>(
        &mut self,
        to: &T,
        guest: u64,
        (pages, at): (u64, u64),
        access: crate::Access,
    ) {
        let from = Source::Own;
        let run = Run {
            pages,
            from,
            at,
            access,
        };
        let before = self.runs.forget(guest, pages);
        self.runs.add(guest, run);
        if before.is_empty() {
            to.noted(guest, pages * PAGE);
        }
        debug_assert!(
            before
                .iter()
                .all(|(was_at, was)| was.from == from && was.at == at + (was_at - guest)),
            "the kernel's code wrote the entry of another page: {before:x?}"
        );
    }

    /// Notes what the kernel's code attached and the process has not heard of yet, of the changes that nobody
    /// applies any more: what is attached is all to be detached.
    #[cfg(windows)]
    pub fn note_left<T: Attach>(&mut self, to: &T, change: &Change) {
        if let Change::Noted {
            guest,
            pages,
            own,
            access,
            ..
        } = *change
        {
            change.check(self.pool.len());
            self.note(to, guest, (pages, own), access);
        }
        if let Change::Taken { guest, pages } = *change {
            change.check(self.pool.len());
            for (start, run) in self.forget(guest, pages) {
                to.taken(start, run.pages * PAGE);
            }
        }
    }

    /// Has the host promise memory for the piece that the process's own page at `at` is in, which is at
    /// `guest`, and says so there. Where that page is not there, or the host has none to promise, the kernel
    /// goes on having each page put there.
    fn make_whole<T: Attach>(
        &mut self,
        to: &T,
        guest: u64,
        at: u64,
        fill: bool,
    ) -> Result<(), T::Error> {
        let there = |(_, run): &(u64, Run)| run.from == Source::Own && run.at == at;
        if !self.attached(guest, 1).first().is_some_and(there) {
            return Ok(());
        }
        let first = at - at % WHOLE;
        let len = WHOLE.min(self.pool.len() - first);
        let own = self.own_pages()?;
        match to.host(Step::Make, || own.have(first, len)) {
            Err(why) if is_refusal(&why) => {}
            done => {
                done?;
                to.has_room(guest, fill);
            }
        }
        Ok(())
    }

    /// Has the process write nothing of what is attached in `pages` pages from `guest`. The pages
    /// stay where they are, so nothing is counted, made or let go of but the views of files that
    /// could be written. With `done` the page tables say so already.
    fn read_only<T: Attach>(
        &mut self,
        to: &T,
        guest: u64,
        pages: u64,
        done: bool,
    ) -> Result<(), T::Error> {
        let written = self.attached(guest, pages).into_iter();
        for (start, run) in written.filter(|(_, run)| run.access.write) {
            let run = Run {
                access: run.access.unwritten(),
                ..run
            };
            if matches!(run.from, Source::File(_)) {
                // It comes from another view, so its entry is changed here. The kernel's code, which may have
                // taken that away by now, leaves such pages to a change that it waits for.
                debug_assert!(
                    !done,
                    "the kernel's code changed a file's page at {start:#x}"
                );
                self.put(to, start, run)?;
                continue;
            }
            if !done {
                self.attach(to, start, run)?;
                self.left = true;
            }
            self.runs.forget(start, run.pages);
            self.runs.add(start, run);
        }
        Ok(())
    }

    /// Detaches what is attached in `pages` pages from `guest`.
    fn take<T: Attach>(&mut self, to: &T, guest: u64, pages: u64) -> Result<(), T::Error> {
        let gone = self.forget(guest, pages);
        self.left |= !gone.is_empty();
        for (start, run) in &gone {
            to.detach(*start, run.pages * PAGE)?;
        }
        self.leave(to, gone)
    }

    /// Lets go of what the runs `gone`, which are not attached any more, were of.
    fn leave<T: Attach>(&mut self, to: &T, gone: Vec<(u64, Run)>) -> Result<(), T::Error> {
        self.idle(to, &gone)?;
        let mut unused = Vec::new();
        for (_, run) in gone {
            let file = match run.from {
                Source::File(file) => file,
                Source::Pool => {
                    to.host(Step::LetGo, || self.pool.let_go(run.at, run.pages * PAGE));
                    continue;
                }
                // The page is there until the kernel drops it.
                Source::Own => continue,
            };
            for (key, _, len) in parts(file, run) {
                if let Entry::Occupied(mut view) = self.views.entry(key) {
                    view.get_mut().1 -= len / PAGE;
                    if view.get().1 == 0 {
                        unused.push((key, view.remove().0));
                    }
                }
            }
        }
        unview(to, unused)
    }

    /// Counts the `len` bytes at `at` of a view as attached, and makes the view if it is the
    /// first to need it.
    fn view<T: Attach>(&mut self, to: &T, key: ViewKey, at: u64, len: u64) -> std::io::Result<()> {
        let inside = |view: &View| {
            if at + len <= view.len() {
                return Ok(());
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "the pages are past the end of the file",
            ))
        };
        // A view is kept only with a page attached from it: it keeps the host from shortening
        // the file.
        let pages = match self.views.entry(key) {
            Entry::Occupied(view) => {
                inside(&view.get().0)?;
                &mut view.into_mut().1
            }
            Entry::Vacant(place) => {
                let view = to.host(Step::View, || View::of(key.0, key.1, key.2))?;
                inside(&view)?;
                &mut place.insert((view, 0)).1
            }
        };
        *pages += len / PAGE;
        Ok(())
    }

    /// Detaches everything from the compartment `to`. The process's own pages are gone with it,
    /// also those it was never told of. Their places stay the same ones: the kernel's process
    /// goes on reading and writing the pages of the next program there.
    pub fn clear<T: Attach>(&mut self, to: &T) -> Result<(), T::Error> {
        let attached = self.runs.take_all();
        for (start, run) in attached.all() {
            to.detach(start, run.pages * PAGE)?;
        }
        self.settle(to)?;
        let of_pool: Vec<(u64, Run)> = (attached.all())
            .filter(|(_, run)| run.from == Source::Pool)
            .collect();
        for (_, run) in &of_pool {
            self.pool.let_go(run.at, run.pages * PAGE);
        }
        self.in_pieces.clear();
        self.idle(to, &of_pool)?;
        // Also those that were named already: the queue they were named in is read no more.
        #[cfg(windows)]
        self.changed.extend(self.pool.given());
        let views = std::mem::take(&mut self.views).into_iter();
        unview(to, views.map(|(key, (view, _))| (key, view)))?;
        if let Some(own) = &self.own {
            // On macOS other memory comes to the same addresses.
            #[cfg(target_os = "macos")]
            to.release(own.memory())?;
            #[cfg(not(target_os = "macos"))]
            to.empties(own.memory())?;
            own.empty()?;
        }
        Ok(())
    }

    /// As [`AddressSpace::clear`], for a process whose next program has another queue than `changes`. All that
    /// had to be applied of it is. What is left says what the kernel's code attached itself, which goes with
    /// all the rest.
    #[cfg(windows)]
    pub fn clear_with<T: Attach>(&mut self, to: &T, changes: &Changes) -> Result<(), T::Error> {
        changes.apply(|taken| taken.for_each(|change| self.note_left(to, &change)));
        self.clear(to)
    }

    /// As [`AddressSpace::clear`], and lets go of every piece of the pool that this process was given and
    /// that may have something of the program's: each that the kernel's code does not use here
    /// ([`Change::Give`]), each that the program had a page of that it might write, and those that hold a
    /// byte of `also`. Returns where they were.
    ///
    /// The others are the kernel's memory as every process has it, which no program reaches. The next
    /// program's calls use nearly all of them again, and to let go of one and be given it takes the host
    /// longer than most calls. Nothing is attached from them for the process's code.
    ///
    /// No queue is read in a piece any more.
    #[cfg(windows)]
    pub fn empty<T: Attach>(&mut self, to: &T, also: &[u64]) -> Result<Vec<u64>, T::Error> {
        for &at in also {
            self.wrote.insert(self.pool.start_of(at));
        }
        let wrote = std::mem::take(&mut self.wrote);
        self.clear(to)?;
        let mut gone = self.pool.given();
        gone.retain(|piece| wrote.contains(piece) || !self.stay.contains(piece));
        for &piece in &gone {
            self.lets_go(to, piece)?;
        }
        self.changed.clear();
        self.came.clear();
        self.refused = false;
        self.settle(to)?;
        Ok(gone)
    }

    /// Lets go of the piece of the pool from byte `at`, if the process has it. Nothing is attached from it
    /// for the process's code.
    #[cfg(windows)]
    pub fn lets_go<T: Attach>(&mut self, to: &T, at: u64) -> Result<(), T::Error> {
        self.stay.remove(&at);
        self.wrote.remove(&at);
        to.release(Memory {
            base: self.pool.address(at),
            len: self.pool.piece_len(at),
            write: true,
        })?;
        to.host(Step::Take, || self.pool.take(at))?;
        Ok(())
    }

    /// [`AddressSpace::lets_go`] of every piece that the process has.
    #[cfg(windows)]
    pub fn lets_go_of_all<T: Attach>(&mut self, to: &T) -> Result<(), T::Error> {
        for piece in self.pool.given() {
            self.lets_go(to, piece)?;
        }
        Ok(())
    }

    /// What is attached in `pages` pages from `guest`, cut at the ends.
    fn attached(&self, guest: u64, pages: u64) -> Vec<(u64, Run)> {
        self.runs.attached(guest, pages).collect()
    }

    /// The parts of `wanted` at `guest` that are not attached just so already.
    fn differing(&self, guest: u64, wanted: Run) -> Vec<(u64, Run)> {
        self.runs.differing(guest, wanted).collect()
    }

    /// Forgets what is attached in `pages` pages from `guest`, and returns the pieces that
    /// were, each with where it starts.
    fn forget(&mut self, guest: u64, pages: u64) -> Vec<(u64, Run)> {
        let pieces = self.runs.forget(guest, pages);
        for &(_, piece) in &pieces {
            self.count(piece, false);
        }
        pieces
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::{mach, Access};
    use std::io::Result;

    /// A compartment that no code runs in.
    struct Still;

    impl Attach for Still {
        type Error = std::io::Error;

        unsafe fn attach(&self, _: u64, _: Memory, _: u64, _: u64, _: Access) -> Result<()> {
            Ok(())
        }

        fn detach(&self, _: u64, _: u64) -> Result<()> {
            Ok(())
        }

        fn settle(&self) -> Result<()> {
            Ok(())
        }

        fn release(&self, _: Memory) -> Result<()> {
            Ok(())
        }
    }

    /// The kernel's process maps the entry of a process's own pages once. The next program's
    /// pages are in it too, and nothing of the first program's is.
    #[test]
    fn fr44_the_kernel_reaches_the_own_pages_of_the_next_program_too() {
        let pool = Arc::new(Pool::create(64 * PAGE).unwrap());
        let entry = mach::make_entry(pool.len(), false).unwrap();
        let access = mach::VM_PROT_READ | mach::VM_PROT_WRITE;
        let kernel = mach::map_anywhere(entry, 0, pool.len(), access).unwrap();
        let own = OwnPages::of(entry, pool.len()).unwrap();
        // SAFETY: inside the mapping made above, which stays for the test.
        let seen = |at: u64| unsafe { kernel.add(at as usize).read_volatile() };
        let mut space = AddressSpace::with_own_pages(pool, own);
        let map = Change::MapOwn {
            guest: 0x40_0000,
            pages: 5,
            at: 9 * PAGE,
            own: 0,
            access: Access::READ_WRITE,
        };
        let place = |space: &AddressSpace, at: u64| space.own.as_ref().unwrap().address(at);
        space.apply(&Still, [map]).unwrap();
        for page in 0..5 {
            // SAFETY: the page is there, and only the test uses it.
            unsafe { place(&space, page * PAGE).write_volatile(7) };
            assert_eq!(seen(page * PAGE), 7);
        }

        space.clear(&Still).unwrap();
        for page in 0..5 {
            assert_eq!(seen(page * PAGE), 0, "a page of the program before");
        }
        space.apply(&Still, [map]).unwrap();
        // SAFETY: as above.
        unsafe { place(&space, 4 * PAGE).write_volatile(9) };
        assert_eq!(seen(4 * PAGE), 9, "the kernel reads another memory");
    }
}
