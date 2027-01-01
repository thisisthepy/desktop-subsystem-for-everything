//! The features of a distribution whose system comes in pieces: its packages. They come as they are used and go
//! when nobody uses them, by themselves or because the user says so ([`dsx_files::feature_store`]).
//!
//! What a feature is like is read from the distribution's files by whoever asks. Only who has the files changes
//! anything: DSL's service while it runs, for the kernel has them open then, and else the `dsl` command itself.
//!
//! What nobody uses is looked for as something happens: a distribution starts or ends, one of its programs
//! ends, something is installed or removed there, or the host's disk is full. For the days on which nothing
//! happens the host's own maintenance is asked for one run, as long as there is something that could go
//! ([`crate::maintenance`]).

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dsl_integration_protocol::ChangeFeatures;
use dsx_files::feature_book::{Book, Day, Row, State};
use dsx_files::feature_store::{
    self, date, whole, Change, Choice, Home, Looks, Own, Rule, Store, NEVER, OFFLINE,
};
use dsx_files::file_write::replace;
use dsx_files::folder::Bringing;
use serde_json::json;

use crate::install::{installed_now, size};
use crate::integration::opener;
use crate::running::Running;
use crate::{fetch, layout, maintenance, system_pieces};
use dsx_files::lock::Lock;

/// A distribution, for who looks after its features.
pub struct Distribution {
    state: PathBuf,
    id: String,
    system: PathBuf,
}

impl Distribution {
    pub fn new(state: &Path, id: &str) -> Self {
        Self {
            state: state.to_owned(),
            id: id.to_owned(),
            system: layout::system(state, id),
        }
    }
}

impl Home for Distribution {
    fn name(&self) -> &str {
        &self.id
    }

    fn book(&self) -> io::Result<Option<Book>> {
        system_pieces::book(&self.system)
    }

    fn find(&self, pieces: &[u64]) -> io::Result<BTreeSet<u32>> {
        system_pieces::features_with(&self.system, pieces)
    }

    fn own(&self) -> io::Result<Option<Own>> {
        system_pieces::own(&self.system, &fetch::remote)
    }

    fn keeps_all(&self) -> bool {
        system_pieces::keeps_all(&self.system)
    }

    fn uses_path(&self) -> PathBuf {
        system_pieces::uses_path(&self.system)
    }

    fn rule_path(&self) -> PathBuf {
        layout::features_after(&self.state, &self.id)
    }

    fn ends_offline(&self) -> String {
        format!("`dsl option {} {OFFLINE} off`", self.id)
    }

    fn tell_changed(&self) {
        system_pieces::tell_changed(&self.system);
    }

    fn follow(&self) {
        follow(&self.state);
    }
}

fn after(state: &Path, id: &str) -> Option<dsx_files::feature_book::After> {
    feature_store::after(&Distribution::new(state, id))
}

/// Looks after the features of the distribution `id`, whose pieces `by` brings, for as long as it does.
pub fn look_after(state: &Path, id: &str, by: &Arc<Bringing>) -> Looks {
    feature_store::look_after(Arc::new(Distribution::new(state, id)), by)
}

/// What the message of the apps' integration asks for.
fn asked_for(asked: &ChangeFeatures) -> Change {
    Change {
        add: asked.add.clone(),
        remove: asked.remove.clone(),
        remove_unchosen: asked.remove_unchosen,
        tidy: asked.tidy,
        keep_all: asked.keep_all,
        keep_all_no_more: asked.keep_all_no_more,
    }
}

/// The settings of the features of a distribution that comes in pieces: the name, the value, and whether it is
/// a switch.
pub fn options(state: &Path, id: &str) -> Vec<(&'static str, String, bool)> {
    if !system_pieces::is_in_pieces(&layout::system(state, id)) {
        return Vec::new();
    }
    let rule = Rule::of(&Distribution::new(state, id));
    let one = |one: Choice| (one.name(), one.get(&rule), one == Choice::Unused);
    let all = system_pieces::keeps_all(&layout::system(state, id));
    let all = (OFFLINE, if all { "on" } else { "off" }.to_owned(), true);
    Choice::ALL.map(one).into_iter().chain([all]).collect()
}

/// Has the setting `name` be `value`, or what it is without a choice for `None`. `None` when it is none of the
/// features'.
pub fn set_option(
    state: &Path,
    id: &str,
    name: &str,
    value: Option<&str>,
) -> Option<Result<(), String>> {
    if name == OFFLINE {
        return Some(match value {
            Some("on") => keep_all(state, id),
            Some("off") | None => keep_all_no_more(state, id),
            _ => Err(format!("{OFFLINE} is on or off")),
        });
    }
    let choice = Choice::ALL.into_iter().find(|one| one.name() == name)?;
    let mut rule = Rule::of(&Distribution::new(state, id));
    let set = choice.set(&mut rule, value);
    Some(set.and_then(|()| choose(state, id, &rule)))
}

fn choose(state: &Path, id: &str, rule: &Rule) -> Result<(), String> {
    read_book(state, id)?;
    let path = layout::features_after(state, id);
    replace(&path, rule.text().as_bytes(), "new")
        .map_err(|why| format!("{}: {why}", path.display()))?;
    let asked = ChangeFeatures {
        tidy: true,
        ..ChangeFeatures::default()
    };
    change(state, id, asked).map(drop)
}

/// Has all of a distribution come and stay. The service brings it while it runs. Without one this program does, some
/// of it at a time, so that DSL can start in between.
fn keep_all(state: &Path, id: &str) -> Result<(), String> {
    let mut before = None;
    loop {
        let asked = ChangeFeatures {
            keep_all: true,
            ..ChangeFeatures::default()
        };
        if change(state, id, asked)? {
            println!("the rest comes while DSL runs");
            return Ok(());
        }
        let (here, whole) = read_book(state, id)?.progress();
        println!("{} of {} are on this computer", size(here), size(whole));
        if here == whole {
            return Ok(());
        }
        if before == Some(here) {
            println!("the rest comes when there is a connection and DSL runs");
            return Ok(());
        }
        before = Some(here);
    }
}

fn keep_all_no_more(state: &Path, id: &str) -> Result<(), String> {
    read_book(state, id)?;
    let asked = ChangeFeatures {
        keep_all_no_more: true,
        ..ChangeFeatures::default()
    };
    change(state, id, asked).map(drop)
}

/// How much is to come before the app `app` of a distribution can begin, when nothing of it is on this computer.
/// `None` for one that has some, and where all is not known to be so.
pub fn absent(state: &Path, id: &str, app: &str) -> Option<u64> {
    let book = system_pieces::book(&layout::system(state, id));
    book.ok()??.absent(app)
}

/// The next day on which something of any distribution is to go, or to be looked at before that. `None` when
/// nothing could go.
fn next_day(state: &Path) -> Option<Day> {
    let installed = installed_now(state).ok()?;
    let ends = installed.ids().iter().filter_map(|id| {
        let after = after(state, id)?;
        let book = system_pieces::book(&layout::system(state, id)).ok()??;
        book.next_day(after)
    });
    ends.min()
}

/// Has the host's maintenance run DSL's on the next day on which something goes, or never.
fn follow(state: &Path) {
    let asked = maintenance::of(state).and_then(|run| run.follow(next_day(state)));
    if let Err(why) = asked {
        eprintln!("dsl: the host's maintenance is not asked: {why}");
    }
}

/// Changes the features of a distribution for who has its files: `by`, or this program.
pub fn change_here(
    state: &Path,
    id: &str,
    by: Option<Arc<Bringing>>,
    asked: &ChangeFeatures,
) -> Result<(), String> {
    let home = Distribution::new(state, id);
    let store = match by {
        Some(by) => Some(Store::brought(&home, by)),
        None => Store::own(&home).map_err(|why| format!("{id}: {why}"))?,
    };
    let done = store.ok_or_else(|| whole(id))?.change(&asked_for(asked));
    home.tell_changed();
    home.follow();
    done
}

/// Changes the features of a distribution, wherever DSL has them. Whether DSL's service did it.
fn change(state: &Path, id: &str, mut asked: ChangeFeatures) -> Result<bool, String> {
    if !installed_now(state)?.contains(id) {
        return Err(format!("{id} is not installed"));
    }
    asked.request = 1;
    id.clone_into(&mut asked.distribution);
    let starting = layout::starting(state);
    let at = |path: &Path, why: io::Error| format!("{}: {why}", path.display());
    let _nobody_starts_dsl = Lock::wait(&starting).map_err(|why| at(&starting, why))?;
    if opener::change_features(state, asked.clone())? {
        return Ok(true);
    }
    // The kernel of a service that ended may still have the files.
    let _nothing_runs = Running::wait(state).map_err(|why| at(state, why))?;
    change_here(state, id, None, &asked).map(|()| false)
}

/// Has go what nobody used for long, of every distribution: the host's maintenance runs this. It starts
/// nothing.
pub fn tidy(state: &Path) -> Result<(), String> {
    let mut problems = Vec::new();
    for id in installed_now(state)?.ids() {
        if !system_pieces::is_in_pieces(&layout::system(state, id)) {
            continue;
        }
        let asked = ChangeFeatures {
            tidy: true,
            ..ChangeFeatures::default()
        };
        problems.extend(change(state, id, asked).err());
    }
    // The run that was asked for is this one.
    maintenance::of(state)?.ran()?;
    follow(state);
    match problems.is_empty() {
        true => Ok(()),
        false => Err(problems.join("; ")),
    }
}

pub const USAGE: &str = "dsl features <id> [list] [--all] [--json] | \
     dsl features <id> add <name>... | dsl features <id> remove <name>...|--unchosen | \
     dsl features <id> after [<days> <days>|never]";

/// Does what the words after `dsl features` say, or gives `None` when they say nothing.
pub fn run(state: &Path, words: &[&str]) -> Option<Result<(), String>> {
    let (id, words) = match words {
        ["tidy"] => return Some(tidy(state)),
        [id, words @ ..] => (*id, words),
        [] => return None,
    };
    let names = |names: &[&str]| -> Option<Vec<String>> {
        let are_names = !names.is_empty() && names.iter().all(|name| !name.starts_with('-'));
        are_names.then(|| names.iter().map(|&name| name.to_owned()).collect())
    };
    Some(match words {
        ["add", add @ ..] => {
            let asked = ChangeFeatures {
                add: names(add)?,
                ..ChangeFeatures::default()
            };
            changed(state, id, asked)
        }
        ["remove", "--unchosen"] => {
            let asked = ChangeFeatures {
                remove_unchosen: true,
                ..ChangeFeatures::default()
            };
            changed(state, id, asked)
        }
        ["remove", remove @ ..] => {
            let asked = ChangeFeatures {
                remove: names(remove)?,
                ..ChangeFeatures::default()
            };
            changed(state, id, asked)
        }
        ["after"] => read_book(state, id).map(|_| match after(state, id) {
            Some(days) => println!(
                "what was used on one day goes after {} days, and what was used on several after {}",
                days.once, days.often
            ),
            None => println!("nothing goes by itself"),
        }),
        ["after", days @ ..] => {
            let mut rule = Rule::of(&Distribution::new(state, id));
            let set = match days {
                [never] if *never == NEVER => Choice::Unused.set(&mut rule, Some("off")),
                [once, often] => {
                    rule.is_on = true;
                    let once = Choice::Once.set(&mut rule, Some(once));
                    once.and_then(|()| Choice::Often.set(&mut rule, Some(often)))
                }
                _ => return None,
            };
            set.and_then(|()| choose(state, id, &rule))
        }
        words => {
            let (mut all, mut as_json) = (false, false);
            for word in words.strip_prefix(&["list"]).unwrap_or(words) {
                match *word {
                    "--all" => all = true,
                    "--json" => as_json = true,
                    _ => return None,
                }
            }
            list(state, id, all, as_json)
        }
    })
}

fn read_book(state: &Path, id: &str) -> Result<Book, String> {
    if !installed_now(state)?.contains(id) {
        return Err(format!("{id} is not installed"));
    }
    let book = system_pieces::book(&layout::system(state, id));
    book.map_err(|why| format!("{id}: {why}"))?
        .ok_or_else(|| whole(id))
}

/// How much of the host's disk the system of a distribution takes, as its features say it.
fn total(book: &Book) -> u64 {
    let (first, nobodys) = book.rest();
    let sizes = book.rows().into_iter().map(|row| row.size);
    first + nobodys + sizes.sum::<u64>()
}

fn changed(state: &Path, id: &str, asked: ChangeFeatures) -> Result<(), String> {
    let removed = asked.remove.clone();
    let before = total(&read_book(state, id)?);
    change(state, id, asked)?;
    let book = read_book(state, id)?;
    let now = total(&book);
    match now >= before {
        true => println!("{} came", size(now - before)),
        false => println!("{} of the disk came back", size(before - now)),
    }
    let left = removed.iter().filter_map(|name| book.find(name));
    for one in left.filter(|&one| book.is_there(one)) {
        println!(
            "a part of {} is in use now and stays",
            book.feature(one).name
        );
    }
    Ok(())
}

fn word(state: State) -> &'static str {
    match state {
        State::None => "none",
        State::AsUsed => "as used",
        State::All => "all",
        State::Always => "always",
    }
}

/// What a list says of the features: every one when `all`, or those that take room.
pub fn json(book: &Book, all: bool) -> serde_json::Value {
    let one = |row: &Row| {
        json!({
            "name": row.name,
            "state": word(row.state),
            "chosen": row.chosen,
            "size": row.size,
            "frees": row.frees,
            "comes": row.comes,
            "last_used": row.last.map(date),
        })
    };
    let (first, nobodys) = book.rest();
    let rows = book.rows();
    let rows = rows.iter().filter(|row| all || row.size > 0);
    json!({
        "always": first,
        "shared": nobodys,
        "features": rows.map(one).collect::<Vec<_>>(),
    })
}

/// What the settings app shows of a distribution's features, or null for one that is there whole.
pub fn shown(state: &Path, id: &str) -> serde_json::Value {
    let book = system_pieces::book(&layout::system(state, id));
    let book = book.unwrap_or_else(|why| {
        eprintln!("dsl: the features of {id}: {why}");
        None
    });
    let Some(book) = book else {
        return serde_json::Value::Null;
    };
    let options = options(state, id).into_iter();
    // That one has a row of its own, with how much there is to come.
    let options = options
        .filter(|(name, ..)| *name != OFFLINE)
        .map(|(name, value, switch)| json!({ "name": name, "switch": switch, "value": value }));
    let mut shown = json(&book, true);
    shown["options"] = options.collect();
    let (here, whole) = book.progress();
    let is_on = system_pieces::keeps_all(&layout::system(state, id));
    for one in shown["features"].as_array_mut().into_iter().flatten() {
        // Nobody has it go before that ends.
        if is_on && one["size"] != 0 {
            one["state"] = word(State::Always).into();
        }
    }
    shown["offline"] = json!({ "on": is_on, "here": here, "whole": whole });
    shown
}

fn list(state: &Path, id: &str, all: bool, as_json: bool) -> Result<(), String> {
    let book = read_book(state, id)?;
    if as_json {
        println!("{}", json(&book, all));
        return Ok(());
    }
    println!(
        "{:<32} {:<8} {:>9} {:>9}  {:<10}",
        "FEATURE", "STATE", "SIZE", "FREES", "LAST USED"
    );
    for row in book.rows() {
        if !all && row.size == 0 {
            continue;
        }
        println!(
            "{:<32} {:<8} {:>9} {:>9}  {:<10}{}",
            row.name,
            word(row.state),
            size(row.size),
            size(row.frees),
            row.last.map(date).unwrap_or_default(),
            if row.chosen { "  chosen" } else { "" }
        );
    }
    let (first, nobodys) = book.rest();
    println!(
        "{:<32} {:<8} {:>9}",
        "(what it starts with)",
        "always",
        size(first)
    );
    println!(
        "{:<32} {:<8} {:>9}",
        "(of no feature)",
        "as used",
        size(nobodys)
    );
    println!("{:<41} {:>9}", "(all)", size(total(&book)));
    Ok(())
}
