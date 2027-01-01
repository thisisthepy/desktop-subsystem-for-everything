//! The features of a guest whose system comes in pieces, for who has its files: they come as they are used and go when
//! nobody uses them, by themselves or because the user says so ([`crate::feature_book`]).
//!
//! A subsystem says where the files are and what else is to be told ([`Home`]). What a feature is like is read from
//! them by whoever asks. Only who has the files changes anything ([`Store`]).
//!
//! What nobody uses is looked for as something happens ([`look_after`]): the guest starts or ends, one of its programs
//! ends, something is installed or removed there, or the host's disk is full. For the days on which nothing happens a
//! subsystem asks the host's own maintenance for one run ([`Home::follow`]).

use std::collections::BTreeSet;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::bytes::Bytes;
use crate::feature_book::{After, Book, Day, Use, NAMED};
use crate::folder::Bringing;
use crate::pieces::Pieces;

/// A guest whose system comes in pieces, as its subsystem has it on the disk.
pub trait Home: Send + Sync {
    /// What the user knows it by.
    fn name(&self) -> &str;
    /// Its features as the files say now, also while somebody else has them. `None` when it is there whole.
    fn book(&self) -> io::Result<Option<Book>>;
    /// The features that `pieces` are of.
    fn find(&self, pieces: &[u64]) -> io::Result<BTreeSet<u32>>;
    /// The pieces, and where they come from, for who has the files while nobody else does. `None` as for the book.
    fn own(&self) -> io::Result<Option<Own>>;
    /// Whether all of it is to be there and stay.
    fn keeps_all(&self) -> bool;
    /// The file that says when each feature was used.
    fn uses_path(&self) -> PathBuf;
    /// The file with what the user chose of what goes by itself ([`Rule`]).
    fn rule_path(&self) -> PathBuf;
    /// How the user ends that all of it is kept, for a message.
    fn ends_offline(&self) -> String;
    /// Tells whoever follows the files that they say something else.
    fn tell_changed(&self);
    /// The next day on which something goes may be another: the host's maintenance is asked for one run then.
    fn follow(&self);
}

pub type Own = (Pieces, Arc<dyn Bytes>);

/// What the user asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    pub add: Vec<String>,
    pub remove: Vec<String>,
    /// Everything goes that the user did not choose.
    pub remove_unchosen: bool,
    /// What nobody used for long goes.
    pub tidy: bool,
    pub keep_all: bool,
    pub keep_all_no_more: bool,
}

pub fn whole(name: &str) -> String {
    format!("{name} was installed whole: all of it is on this computer, and stays")
}

/// Today, by the host's clock.
pub fn today() -> Day {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| (since.as_secs() / 86400) as Day)
}

/// A day as `2026-12-27`.
pub fn date(day: Day) -> String {
    let (year, month, day) = civil(day);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The year, the month and the day of the month, of the calendar everybody uses.
pub fn civil(day: Day) -> (u32, u32, u32) {
    // Counted from the first of March of the year 0, in turns of 400 years, so that the day that some years
    // have more is a year's last.
    let days = day + 719_468;
    let (turn, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let of_month = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    (year + turn * 400 + u32::from(month <= 2), month, of_month)
}

/// Whether what nobody uses goes by itself, and after how many days: the user's choice, as its file has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    pub is_on: bool,
    pub after: After,
}

/// The word before the days in the file of a rule that is off.
pub const NEVER: &str = "never";

impl Rule {
    /// What `text` says, or what holds without a choice.
    pub fn read(text: &str) -> Self {
        let days = text.trim();
        let days = days.strip_prefix(NEVER).unwrap_or(days);
        let mut days = days.split_whitespace().map(str::parse);
        let after = match (days.next(), days.next()) {
            (Some(Ok(once)), Some(Ok(often))) => After { once, often },
            _ => After::default(),
        };
        let is_on = !text.trim().starts_with(NEVER);
        Self { is_on, after }
    }

    /// What the user chose for a guest, or what holds without a choice.
    pub fn of(home: &dyn Home) -> Self {
        let text = std::fs::read_to_string(home.rule_path());
        Self::read(&text.unwrap_or_default())
    }

    pub fn text(&self) -> String {
        let never = if self.is_on { "" } else { "never " };
        format!("{never}{} {}", self.after.once, self.after.often)
    }
}

/// After how many days what nobody uses goes, or `None` when nothing goes by itself.
pub fn after(home: &dyn Home) -> Option<After> {
    let rule = Rule::of(home);
    let is_on = rule.is_on && !home.keeps_all();
    is_on.then_some(rule.after)
}

/// The setting that has all of a guest be there and stay, for use without a connection.
pub const OFFLINE: &str = "offline";

/// The settings of the features, by the names that the command and the settings app have for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Unused,
    Once,
    Often,
}

impl Choice {
    pub const ALL: [Self; 3] = [Self::Unused, Self::Once, Self::Often];

    pub fn name(self) -> &'static str {
        match self {
            Self::Unused => "unused-features",
            Self::Once => "days-once",
            Self::Often => "days-often",
        }
    }

    pub fn get(self, rule: &Rule) -> String {
        match self {
            Self::Unused => if rule.is_on { "on" } else { "off" }.to_owned(),
            Self::Once => rule.after.once.to_string(),
            Self::Often => rule.after.often.to_string(),
        }
    }

    /// Has it be `value`, or what it is without a choice for `None`.
    pub fn set(self, rule: &mut Rule, value: Option<&str>) -> Result<(), String> {
        let first = self.get(&Rule::read(""));
        let value = value.unwrap_or(&first);
        let days = value.parse::<u32>();
        let days = days.ok().filter(|days| *days <= MOST_DAYS);
        let days = || days.ok_or_else(|| format!("{value} is no number from 0 to {MOST_DAYS}"));
        match self {
            Self::Unused => {
                rule.is_on = match value {
                    "on" => true,
                    "off" => false,
                    _ => return Err(format!("{} is on or off", self.name())),
                }
            }
            Self::Once => rule.after.once = days()?,
            Self::Often => rule.after.often = days()?,
        }
        Ok(())
    }
}

/// A hundred years.
const MOST_DAYS: u32 = 36_500;

/// Who writes the file of the uses holds it: several threads of the service may.
static USES: Mutex<()> = Mutex::new(());

/// Changes when some features were used.
pub fn write_uses(
    home: &dyn Home,
    features: &BTreeSet<u32>,
    change: impl Fn(&mut Use) -> bool,
) -> io::Result<()> {
    let tell = || home.tell_changed();
    write_uses_of(&home.uses_path(), &tell, features, |_, one| change(one))
}

/// The same in the file at `path`, where the change is told which feature it is. `tell` is called when it is another.
pub fn write_uses_of(
    path: &Path,
    tell: &dyn Fn(),
    features: &BTreeSet<u32>,
    change: impl Fn(u32, &mut Use) -> bool,
) -> io::Result<()> {
    let _one = USES.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(&last) = features.last() else {
        return Ok(());
    };
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut file, &mut bytes)?;
    let mut uses = Use::read(&bytes, last as usize + 1);
    let mut is_new = false;
    for &feature in features {
        if change(feature, &mut uses[feature as usize]) {
            is_new = true;
            file.seek(SeekFrom::Start(u64::from(feature) * Use::LENGTH as u64))?;
            file.write_all(&uses[feature as usize].bytes())?;
        }
    }
    if is_new {
        tell();
    }
    Ok(())
}

/// Who has the files of a guest's system.
enum Files {
    /// This program, for as long as nobody else has them.
    Own(Box<Pieces>, Arc<dyn Bytes>),
    Brought(Arc<Bringing>),
}

impl Files {
    fn pieces(&self) -> &Pieces {
        match self {
            Files::Own(pieces, _) => pieces,
            Files::Brought(by) => by.pieces(),
        }
    }

    fn get(&self, these: &[u64]) -> io::Result<()> {
        let (pieces, from) = match self {
            Files::Own(pieces, from) => (pieces, from),
            Files::Brought(by) => return by.get_now(these),
        };
        let mut failed = None;
        pieces.bring(these, &**from, &mut |_, came| {
            if let (Err(why), true) = (came, failed.is_none()) {
                failed = Some(io::Error::new(why.kind(), why.to_string()));
            }
        });
        failed.map_or(Ok(()), Err)
    }

    /// As [`Bringing::leave`].
    fn leave(&self, these: &[u64], unused: bool) -> io::Result<()> {
        let pieces = match self {
            Files::Own(pieces, _) => pieces,
            Files::Brought(by) => return by.leave(these, unused).map(drop),
        };
        if unused {
            return pieces.leave_unused(these).map(drop);
        }
        let there = these.iter().filter(|&&piece| pieces.has(piece));
        there.into_iter().try_for_each(|&piece| pieces.leave(piece))
    }
}

/// The system of a guest, for who has its files.
pub struct Store<'a> {
    home: &'a dyn Home,
    files: Files,
}

impl<'a> Store<'a> {
    /// With what `by` brings.
    pub fn brought(home: &'a dyn Home, by: Arc<Bringing>) -> Self {
        let files = Files::Brought(by);
        Self { home, files }
    }

    /// For who has the files itself while nobody else does. `None` for a guest that is there whole.
    pub fn own(home: &'a dyn Home) -> io::Result<Option<Self>> {
        let own = home.own()?;
        Ok(own.map(|(pieces, from)| Self {
            home,
            files: Files::Own(Box::new(pieces), from),
        }))
    }

    fn book(&self) -> io::Result<Book> {
        let book = self.home.book()?;
        book.ok_or_else(|| io::Error::other(whole(self.home.name())))
    }

    /// Has the features go, with what no feature has, and forgets when those were used of which nothing is left.
    fn leave(&self, book: &Book, these: &BTreeSet<u32>, unused: bool) -> io::Result<()> {
        if these.is_empty() {
            return Ok(());
        }
        self.files.leave(&book.pieces(these), unused)?;
        self.files.leave(&book.nobodys(), true)?;
        self.home.tell_changed();
        let now = self.book()?;
        let gone = these.iter().copied().filter(|&one| !now.is_there(one));
        write_uses(self.home, &gone.collect(), |one| {
            let roots = one.roots;
            let was = std::mem::replace(
                one,
                Use {
                    roots,
                    ..Use::default()
                },
            );
            was != *one
        })
    }

    fn numbers(&self, book: &Book, names: &[String]) -> Result<Vec<u32>, String> {
        let find = |name: &String| {
            let found = book.find(name);
            found.ok_or_else(|| format!("{} has no feature called {name}", self.home.name()))
        };
        names.iter().map(find).collect()
    }

    /// Does what the user asked for. Whoever follows the guest's files is told by who calls this.
    pub fn change(&self, asked: &Change) -> Result<(), String> {
        let at = |why: io::Error| format!("{}: {why}", self.home.name());
        let book = self.book().map_err(at)?;
        let removes = asked.remove_unchosen || !asked.remove.is_empty();
        if removes && self.files.pieces().keeps_all() {
            return Err(format!(
                "all of {} is kept for use without the internet; {} ends that",
                self.home.name(),
                self.home.ends_offline()
            ));
        }
        if asked.keep_all {
            self.keep_all().map_err(at)?;
        }
        if asked.keep_all_no_more {
            self.files.pieces().keep_all(false).map_err(at)?;
            // The days begin now of what came by this alone.
            self.tidy().map_err(at)?;
        }
        // Before anything is changed: a name that is wrong changes nothing.
        let (add, remove) = (
            self.numbers(&book, &asked.add)?,
            self.numbers(&book, &asked.remove)?,
        );
        if !add.is_empty() {
            // The user's from now on, also what does not come now.
            let all = book.all_pieces(&book.with_needs(&add));
            self.files.pieces().keep(&all, true).map_err(at)?;
            let named = add.iter().copied().collect();
            write_uses(self.home, &named, |one| {
                one.roots & NAMED == 0 && {
                    one.roots |= NAMED;
                    true
                }
            })
            .map_err(at)?;
            self.files.get(&all).map_err(at)?;
        }
        if !remove.is_empty() {
            let mut free: BTreeSet<u32> = remove.iter().copied().collect();
            write_uses(self.home, &free, |one| std::mem::take(&mut one.roots) != 0).map_err(at)?;
            // Nor is what came for them alone the user's choice any more.
            free.extend(self.book().map_err(at)?.kept_for_nothing());
            let own = book.all_pieces(&free);
            self.files.pieces().keep(&own, false).map_err(at)?;
            let book = self.book().map_err(at)?;
            self.leave(&book, &book.going_with(&remove), false)
                .map_err(at)?;
        }
        if asked.remove_unchosen {
            let book = self.book().map_err(at)?;
            self.leave(&book, &book.unchosen(), false).map_err(at)?;
        }
        if asked.tidy {
            self.tidy().map_err(at)?;
        }
        Ok(())
    }

    /// Has everything be kept, and what is not here come: later when somebody goes on bringing it, or some now.
    fn keep_all(&self) -> io::Result<()> {
        /// How many pieces come at a time: 64 MiB.
        const SOME: usize = 1024;
        self.files.pieces().keep_all(true)?;
        let pieces = self.files.pieces();
        if let Files::Brought(by) = &self.files {
            by.have(0..pieces.count());
            return Ok(());
        }
        let here = pieces.here();
        let absent = (0..pieces.count()).filter(|&piece| !here.has(piece));
        let absent: Vec<u64> = absent.take(SOME).collect();
        match self.files.get(&absent) {
            // It is set all the same, and what is left comes later.
            Err(why) if why.kind() == io::ErrorKind::NetworkUnreachable => Ok(()),
            done => done,
        }
    }

    /// Has go what nobody used for long.
    pub fn tidy(&self) -> io::Result<()> {
        let Some(after) = after(self.home) else {
            return Ok(());
        };
        let mut book = self.book()?;
        let unknown = book.unknown();
        if !unknown.is_empty() {
            // They came for another and nobody used them. Their days begin now.
            let today = today();
            write_uses(self.home, &unknown.into_iter().collect(), |one| {
                one.on(today)
            })?;
            book = self.book()?;
        }
        let today = today();
        // What the guest was shown it may still read, which nobody hears of. So it is shown that no more some
        // days before it goes, and whoever reads it until then is heard of.
        let new = book.for_trial(today, after);
        let mut shown = BTreeSet::new();
        if let (Files::Brought(by), false) = (&self.files, new.is_empty()) {
            let pieces = by.rest_all(&book.pieces(&new))?;
            let was_shown = |one: &u32| {
                let own = book.feature(*one).pieces.clone();
                pieces.range(own).next().is_some()
            };
            shown.extend(new.iter().copied().filter(was_shown));
        }
        write_uses(self.home, &new, |one| one.on_trial(today))?;
        let mut going = book.expired(today, after);
        // One whose trial began only today, as the computer was off before, has until tomorrow.
        let is_unread = |one: u32| new.contains(&one) && !shown.contains(&one);
        going.retain(|&one| is_unread(one) || book.was_on_trial(one, today));
        self.leave(&book, &going, true)?;
        // What a program has in its memory stayed, and is used.
        let now = self.book()?;
        let stay = going.into_iter().filter(|&one| now.is_there(one));
        write_uses(self.home, &stay.collect(), |one| one.on(today))
    }

    /// Makes `bytes` of room with what nobody uses now, whenever that was used last. Whether it made any.
    pub fn make_room(&self, bytes: u64) -> io::Result<bool> {
        if self.files.pieces().keeps_all() {
            return Ok(false);
        }
        let book = self.book()?;
        let before = self.files.pieces().room();
        let made = || before.saturating_sub(self.files.pieces().room());
        // A program may have some of it in its memory, which stays. So one after the other goes until it is enough.
        for one in book.for_room() {
            if made() >= bytes {
                break;
            }
            self.leave(&book, &[one].into(), true)?;
        }
        if made() == 0 {
            self.files.leave(&book.nobodys(), true)?;
        }
        Ok(made() > 0)
    }
}

/// Looks after the features of a guest whose files the service has.
struct Keeper {
    home: Arc<dyn Home>,
    by: Weak<Bringing>,
    /// A thread is about to look for what nobody uses.
    looks: AtomicBool,
    /// Nothing goes by itself before this day.
    next: AtomicU32,
    /// The pieces that were used while the guest started, and whether it does still.
    started: Mutex<(BTreeSet<u64>, bool)>,
}

impl Keeper {
    fn with<T>(&self, done: impl FnOnce(Store<'_>) -> io::Result<T>) -> Option<T> {
        let by = self.by.upgrade()?;
        let done = done(Store::brought(&*self.home, by));
        done.inspect_err(|why| eprintln!("the features of {}: {why}", self.home.name()))
            .ok()
    }

    fn started(&self) -> MutexGuard<'_, (BTreeSet<u64>, bool)> {
        self.started.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn used(&self, pieces: &[u64]) {
        if let (used, true) = &mut *self.started() {
            used.extend(pieces);
        }
        self.with(|store| {
            let features = self.home.find(pieces)?;
            let today = today();
            write_uses(store.home, &features, |one| one.on(today))
        });
    }

    /// Something was used today for the first time: it may be the next that goes.
    fn has_new(&self) -> bool {
        let first = after(&*self.home).map(|after| after.first_day(today()));
        let next = self.next.load(Ordering::Relaxed);
        let is_sooner = first.is_some_and(|first| first < next);
        if let (Some(first), true) = (first, is_sooner) {
            self.next.store(first, Ordering::Relaxed);
        }
        is_sooner
    }

    /// Looks for what nobody uses, on a thread of its own, if any of it may go today, or to have the host asked
    /// for another day.
    fn look(self: &Arc<Self>, is_new: bool) {
        let is_due = is_new || today() >= self.next.load(Ordering::Relaxed);
        if !is_due || self.looks.swap(true, Ordering::AcqRel) {
            return;
        }
        let of = Arc::clone(self);
        let begun = std::thread::Builder::new()
            .name("unused features".into())
            .spawn(move || {
                of.looks.store(false, Ordering::Release);
                of.with(|store| store.tidy());
                let next = after(&*of.home).and_then(|after| of.home.book().ok()??.next_day(after));
                of.next.store(next.unwrap_or(0), Ordering::Relaxed);
                of.home.follow();
            });
        if begun.is_err() {
            self.looks.store(false, Ordering::Release);
        }
    }
}

/// What looks after the features of a guest.
#[derive(Clone)]
pub struct Looks(Arc<Keeper>);

impl Looks {
    /// Looks for what nobody uses, on a thread of its own.
    pub fn look(&self) {
        self.0.look(false);
    }

    /// The guest starts: what it uses from now on is what a start needs.
    pub fn starts(&self) {
        self.0.started().1 = true;
    }

    /// It is up.
    pub fn started(&self) {
        self.0.started().1 = false;
    }

    /// The pieces that its last starts used, once.
    pub fn take_started(&self) -> BTreeSet<u64> {
        std::mem::take(&mut self.0.started().0)
    }

    /// Makes `bytes` of room. Whether it made any.
    pub fn make_room(&self, bytes: u64) -> bool {
        let made = self.0.with(|store| store.make_room(bytes));
        made.unwrap_or(false)
    }
}

/// Looks after the features of the guest `home`, whose pieces `by` brings, for as long as it does.
pub fn look_after(home: Arc<dyn Home>, by: &Arc<Bringing>) -> Looks {
    let keeper = Arc::new(Keeper {
        home,
        by: Arc::downgrade(by),
        looks: AtomicBool::new(false),
        next: AtomicU32::new(0),
        started: Mutex::default(),
    });
    by.on_used({
        let keeper = Arc::clone(&keeper);
        move |pieces| {
            keeper.used(pieces);
            keeper.look(keeper.has_new());
        }
    });
    Looks(keeper)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr38_a_day_is_told_as_a_date() {
        for (day, text) in [
            (0, "1970-01-01"),
            (59, "1970-03-01"),
            (11_016, "2000-02-29"),
            (19_782, "2024-02-29"),
            (20_814, "2026-12-27"),
            (47_540, "2100-02-28"),
            (47_541, "2100-03-01"),
        ] {
            assert_eq!(date(day), text);
        }
        assert!(today() > 20_000);
    }

    #[test]
    fn x_fr38_the_user_says_after_how_many_days() {
        let mut rule = Rule::read("");
        assert_eq!(rule, Rule::read("soon"));
        assert_eq!(rule.after, After { once: 7, often: 30 });
        assert_eq!(rule.after, After::default());
        Choice::Often.set(&mut rule, Some("90")).unwrap();
        Choice::Unused.set(&mut rule, Some("off")).unwrap();
        for wrong in ["", "-1", "soon", "36501"] {
            assert!(Choice::Once.set(&mut rule, Some(wrong)).is_err());
        }
        assert!(Choice::Unused.set(&mut rule, Some("7")).is_err());
        assert!(!rule.is_on);
        // The days are kept for when it is turned on again.
        assert_eq!(rule.after, After { once: 7, often: 90 });
        assert_eq!(Rule::read(&rule.text()), rule);
        Choice::Unused.set(&mut rule, None).unwrap();
        Choice::Often.set(&mut rule, None).unwrap();
        assert_eq!(Rule::read(&rule.text()), Rule::read(""));
    }
}
