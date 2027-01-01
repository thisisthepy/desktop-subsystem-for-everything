//! Which parts a new system of an edition has, and which version of each.
//!
//! The files tell of every version that is still there, and of what is only there to be turned on. So:
//!
//! 1. Of the versions of one part or package, the newest is the one that is used. Some parts have the build of a release
//!    as the second number of their version, one for each release that the same files can be. Those of a later release
//!    than the system is are only there to be turned on one day.
//! 2. An edition may be another one with other rights and nothing of its own (`Enterprise` is `Professional`), which the
//!    system says in a list.
//! 3. The edition's own package names others, and they name parts. What a user can turn on counts where the package
//!    says that it is on in a new system, and what is only for another one of these where that one is on.
//!    So does the package that turns the system into the release that it is. Nothing names it: whoever brings a release adds
//!    it, and what is of that release alone belongs to it.
//! 4. A package that names one of these as the one it belongs to counts as well: languages, and what is
//!    delivered apart. Some say that they are only there for whichever they belong to. Such a one may be named by the
//!    edition too, so that its files are at hand, and counts where one that it belongs to is on. What a language says of
//!    something that can be turned on does not turn it on.
//! 5. A part brings those that it depends on.
//! 6. Some parts are nothing but lists of others, and an update divides these anew among lists that it numbers anew. What
//!    names the new numbers is packed into a file of the installer's own, so all lists that differ from a named one in the
//!    number alone count, and every version of each: together they are the same as before the update and after it.
//!
//! A part's file is named by what the part is, so only the files of the parts that are chosen are opened, and each
//! once: what it needs and what it sets are read together.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use roxmltree::{Document, Node};

use super::apps::{apps, App};
use super::beside::{winner, words};
use super::doors::doors;
use super::edition::Sets;
use super::events::{publishers, Publisher};
use super::network::{components, Component};
use super::packed::text;
use super::places::{places, Place};
use super::says::{managed, says, Says};
use super::sockets::{sockets, Sockets};
use super::{each, version, Hears, Store, Told, Version};

/// What a part or a package is, whichever its version. All in small letters.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id {
    pub name: String,
    pub key: String,
    /// The processor it is for. `wow64`, `x86` and, on a computer with ARM,
    /// `arm64.x86` are for programs of 32 bits.
    pub processor: String,
    pub language: String,
}

/// Of no language, or of whichever.
pub(super) const NEUTRAL: &str = "neutral";

impl Id {
    pub(super) fn of(node: Node) -> Option<Id> {
        let read = |name: &str| node.attribute(name).unwrap_or_default().to_lowercase();
        let name = read("name");
        let language = match read("language") {
            all if all.is_empty() || all == "*" => NEUTRAL.to_owned(),
            language => language,
        };
        (!name.is_empty()).then(|| Id {
            name,
            key: read("publicKeyToken"),
            processor: read("processorArchitecture"),
            language,
        })
    }

    /// Whether whoever names `self` means `other`, which is alike but for the language.
    fn means(&self, other: &Id) -> bool {
        self.language == NEUTRAL || self.language == other.language
    }

    fn without_language(&self) -> [String; 3] {
        [&self.name, &self.key, &self.processor].map(String::clone)
    }
}

/// A part that a new system has, and what it sets.
#[derive(Debug)]
pub struct Part {
    pub id: Id,
    /// The file that tells of it.
    pub file: String,
    pub says: Vec<Says>,
    /// Which folders and files it has.
    pub places: Vec<Place>,
    /// What it has of the network.
    pub network: Vec<Component>,
    /// Who writes events down, and what it has for sockets.
    pub publishers: Vec<Publisher>,
    pub sockets: Sockets,
    /// What it tells whoever manages the system of itself.
    pub managed: Vec<String>,
    pub apps: Vec<App>,
    /// How many of its values are not understood.
    pub left: usize,
    needs: Vec<Id>,
}

impl Part {
    /// Whether it is for programs of 32 bits.
    pub fn is_short(&self) -> bool {
        matches!(&*self.id.processor, "x86" | "wow64" | "arm64.x86")
    }
}

/// Files, each with the version that it tells of.
type Versions = Vec<(Version, String)>;

/// The files that tell of one part in its versions, which are there one instead of another: the newest first. Parts
/// whose long names are shortened to the same are together.
struct Alike {
    /// As the names of the files have it, where `none` is no language.
    language: String,
    versions: Versions,
}

/// `text` as the names of files have it: of a longer one its beginning and its end.
pub(super) fn shortened(text: &str, most: usize) -> String {
    let kept = |letter: &char| letter.is_alphanumeric() || matches!(letter, '-' | '.' | '_');
    let letters: Vec<char> = text.chars().filter(kept).collect();
    if letters.len() <= most {
        return letters.into_iter().collect();
    }
    let first = (most - 2) / 2;
    let last = letters.len() - (most - 2 - first);
    let (first, last) = (&letters[..first], &letters[last..]);
    first.iter().chain(&['.', '.']).chain(last).collect()
}

pub(super) const MOST_OF_A_NAME: usize = 40;
pub(super) const MOST_OF_A_LANGUAGE: usize = 8;

/// The files by the name, the key and the processor that their names say, but for those of a later release than the one
/// whose build is `build`.
fn by_names(files: Vec<String>, build: u32) -> HashMap<[String; 3], Vec<Alike>> {
    let mut all: HashMap<[String; 3], HashMap<_, Versions>> = HashMap::new();
    for file in files {
        // `amd64_a-name_31bf3856ad364e35_10.0.26100.1_none_7b547ea3515807e4.manifest`
        let mut parts = file.trim_end_matches(".manifest").rsplitn(5, '_').skip(1);
        let said = || {
            let (language, number) = (parts.next()?, version(parts.next()?)?);
            let (key, rest) = (parts.next()?, parts.next()?);
            let (processor, name) = rest.split_once('_')?;
            let part = [name, key, processor].map(str::to_lowercase);
            Some((part, language.to_lowercase(), number))
        };
        let Some((part, language, number)) = { said }() else {
            continue;
        };
        if number[1] > build {
            continue;
        }
        // Two that differ in the first two numbers of their version are there side by side.
        let beside = (language, [number[0], number[1]]);
        let versions = all.entry(part).or_default().entry(beside).or_default();
        versions.push((number, file));
    }
    let all = all.into_iter().map(|(part, all)| {
        let all = all.into_iter().map(|((language, _), mut versions)| {
            versions.sort_unstable_by(|a, b| b.cmp(a));
            Alike { language, versions }
        });
        (part, all.collect())
    });
    all.collect()
}

/// One of the things that a package has.
#[derive(Default)]
struct Update {
    name: String,
    /// Whether it is on in a new system.
    is_on: bool,
    /// Of each of these lists, one of the updates or packages is to be on.
    only_with: Vec<Vec<String>>,
    packages: Vec<Id>,
    parts: Vec<Id>,
}

struct Package {
    id: Id,
    belongs_to: Vec<String>,
    /// Where there are any, one of these is to be on: updates or packages.
    only_for: Vec<String>,
    updates: Vec<Update>,
}

pub(super) fn below<'a, 'i>(
    node: Node<'a, 'i>,
    name: &'static str,
) -> impl Iterator<Item = Node<'a, 'i>> {
    let below = node.children().filter(Node::is_element);
    below.filter(move |child| child.tag_name().name() == name)
}

fn ids(node: Node) -> Vec<Id> {
    below(node, NAMED).filter_map(Id::of).collect()
}

const NAMED: &str = "assemblyIdentity";

fn update(node: Node) -> Update {
    let mut update = Update {
        name: node.attribute("name").unwrap_or_default().to_lowercase(),
        is_on: true,
        ..Update::default()
    };
    for child in node.children() {
        match child.tag_name().name() {
            "selectable" => {
                let mut said = below(child, "detectNone");
                update.is_on = said.any(|said| said.attribute("default") == Some("true"));
            }
            "applicable" => {
                let with = below(child, "detectUpdate").flat_map(|with| with.children());
                let with: Vec<String> = with
                    .filter_map(|one| Some(one.attribute("name")?.to_lowercase()))
                    .collect();
                if !with.is_empty() {
                    update.only_with.push(with);
                }
            }
            "package" => update.packages.extend(ids(child)),
            "component" | "driver" => update.parts.extend(ids(child)),
            _ => {}
        }
    }
    update
}

fn package(told: &str) -> Result<Package, String> {
    let document = Document::parse(told).map_err(|why| why.to_string())?;
    let root = document.root_element();
    let id = ids(root).into_iter().next().ok_or("it has no name")?;
    let whole: Vec<Node> = below(root, "package").collect();
    let whole = || whole.iter().copied();
    let owners = whole().flat_map(|one| below(one, "parent")).flat_map(ids);
    let only_for = whole()
        .flat_map(|one| below(one, "parent"))
        .filter(|one| {
            let is = |name: &str, what: &str| one.attribute(name) == Some(what);
            is("integrate", "delegate") || is("disposition", "staged")
        })
        .flat_map(|one| one.children())
        .filter_map(|one| Some(one.attribute("name")?.to_lowercase()));
    Ok(Package {
        id,
        only_for: only_for.collect(),
        belongs_to: owners.map(|owner| owner.name).collect(),
        updates: (whole().flat_map(|one| below(one, "update")))
            .map(update)
            .collect(),
    })
}

/// What `told` says when it tells of `wanted`, and `None` when it is of another part. `sets` is what the edition sets.
fn part(told: &str, file: &str, wanted: &Id, sets: &Sets) -> Result<Option<Part>, String> {
    let document = Document::parse(told).map_err(|why| why.to_string())?;
    let root = document.root_element();
    let id = ids(root).into_iter().next().ok_or("it has no name")?;
    if id.without_language() != wanted.without_language() || !wanted.means(&id) {
        return Ok(None);
    }
    let needs = below(root, "dependency").flat_map(|one| one.children());
    let mut part = Part {
        id,
        file: file.to_owned(),
        needs: needs.flat_map(ids).collect(),
        says: Vec::new(),
        places: Vec::new(),
        network: Vec::new(),
        publishers: Vec::new(),
        sockets: Sockets::default(),
        managed: Vec::new(),
        apps: Vec::new(),
        left: 0,
    };
    (part.says, part.left) = says(root, part.is_short(), sets.of(&part.id));
    let named = below(root, NAMED).next();
    let winner = named.and_then(|named| winner(&part.id, named));
    part.says.extend(winner);
    part.says.extend(words(&part.id, root));
    // These are the system's, and a part for programs of 32 bits has none of its own.
    if !part.is_short() {
        let (doors, left) = doors(root);
        part.says.extend(doors);
        part.left += left;
        part.publishers = publishers(root);
        part.managed = managed(root);
        part.apps = apps(root, file.trim_end_matches(".manifest"), false);
        let (sockets, left) = sockets(root);
        part.sockets = sockets;
        part.left += left;
    }
    part.network = components(root);
    part.places = places(root, file, part.is_short());
    Ok(Some(part))
}

/// Of the packages `files`, whose names say what they are, the newest version of each.
fn newest_packages(files: Vec<String>) -> Vec<String> {
    let mut newest: HashMap<String, (Version, String)> = HashMap::new();
    for file in files {
        let said = (file.strip_suffix(".mum")).and_then(|all| all.rsplit_once('~'));
        let said = said.and_then(|(what, last)| Some((what.to_lowercase(), version(last)?)));
        let Some((what, version)) = said else {
            continue;
        };
        if (newest.get(&what)).is_none_or(|(known, _)| *known < version) {
            newest.insert(what, (version, file));
        }
    }
    let mut files: Vec<String> = newest.into_values().map(|(_, file)| file).collect();
    files.sort_unstable();
    files
}

/// The edition whose packages `edition` has, by the system's list of them.
fn made_of(list: &str, edition: &str) -> Result<String, String> {
    /// No list has more steps, and one that leads round has no end.
    const MOST: usize = 8;
    let list = Document::parse(list).map_err(|why| why.to_string())?;
    let text = |node: Node<'_, '_>, name: &'static str| {
        let found = below(node, name).next().and_then(|one| one.text());
        found.map(|text| text.trim().to_owned())
    };
    let mut edition = edition.to_owned();
    for _ in 0..MOST {
        let mut all = below(list.root_element(), "Edition");
        let own = all
            .find(|one| text(*one, "Name").is_some_and(|name| name.eq_ignore_ascii_case(&edition)));
        match own.and_then(|own| text(own, "ParentEdition")) {
            Some(parent) => edition = parent,
            None => return Ok(edition),
        }
    }
    Err(format!("the edition {edition} is made of itself"))
}

/// The parts that those of `packages` name that a new system of `edition` has, in the release whose build is `build`.
fn named_parts(packages: &[Package], edition: &str, build: u32) -> Result<Vec<Id>, String> {
    let mut alike: HashMap<[String; 3], Vec<usize>> = HashMap::new();
    for (index, one) in packages.iter().enumerate() {
        let like = alike.entry(one.id.without_language()).or_default();
        like.push(index);
    }
    let first = format!("microsoft-windows-{}edition", edition.to_lowercase());
    let first = packages.iter().position(|one| one.id.name == first);
    let first =
        first.ok_or_else(|| format!("the system has no package of the edition {edition}"))?;
    // `Microsoft-Windows-Ge-Client-Server-26300-Version-Enablement-Package`
    let turns_on = format!("-{build}-version-enablement-package");
    let release = packages.iter().enumerate();
    let release = release.filter(|(_, one)| one.id.name.ends_with(&turns_on));
    let mut waiting = vec![first];
    waiting.extend(release.map(|(index, _)| index));
    let mut chosen: HashSet<usize> = waiting.iter().copied().collect();
    // Those that are named, and are only there for others.
    let mut held: HashSet<usize> = HashSet::new();
    // What is there whichever the language is, by the package.
    let neutral = packages.iter().filter(|one| one.id.language == NEUTRAL);
    let neutral: HashSet<([String; 3], &str)> = neutral
        .flat_map(|one| {
            let updates = one.updates.iter();
            updates.map(|update| (one.id.without_language(), &*update.name))
        })
        .collect();
    let is_of_language = |one: &Package, update: &Update| {
        one.id.language != NEUTRAL && neutral.contains(&(one.id.without_language(), &*update.name))
    };
    // The names of the updates and packages that are on.
    let mut on: HashSet<&str> = HashSet::new();
    let mut undecided: Vec<(&Package, &Update)> = Vec::new();
    let mut parts = Vec::new();
    loop {
        while let Some(index) = waiting.pop() {
            let package = &packages[index];
            on.insert(&package.id.name);
            let updates = package.updates.iter().filter(|one| one.is_on);
            undecided.extend(updates.map(|one| (package, one)));
        }
        let (now, later): (Vec<_>, Vec<_>) = undecided.into_iter().partition(|(package, one)| {
            let mut all = one.only_with.iter();
            all.all(|with| with.iter().any(|name| on.contains(&**name)))
                && (!is_of_language(package, one) || on.contains(&*one.name))
        });
        undecided = later;
        let mut more: Vec<usize> = Vec::new();
        for (_, update) in &now {
            on.insert(&update.name);
            parts.extend(update.parts.iter().cloned());
            for named in &update.packages {
                let like = alike.get(&named.without_language());
                let like = like.into_iter().flatten().copied();
                more.extend(like.filter(|index| named.means(&packages[*index].id)));
            }
        }
        if now.is_empty() {
            // Nothing names any more. Others may name one of these as theirs.
            let theirs = packages.iter().enumerate().filter(|(_, one)| {
                let mut owners = one.belongs_to.iter();
                owners.any(|owner| on.contains(&**owner))
            });
            more.extend(theirs.map(|(index, _)| index));
            more.extend(held.iter().copied());
        }
        more.retain(|index| {
            let only_for = &packages[*index].only_for;
            let is_for = only_for.iter().any(|name| on.contains(&**name));
            if !only_for.is_empty() && !is_for {
                held.insert(*index);
                return false;
            }
            chosen.insert(*index)
        });
        if now.is_empty() && more.is_empty() {
            return Ok(parts);
        }
        waiting.extend(more);
    }
}

/// What the name of a list of parts has before its number. `None` for any other part.
fn list_of_parts(name: &str) -> Option<&str> {
    let before = name.trim_end_matches(|letter: char| letter.is_ascii_digit());
    before.ends_with("-deployment").then_some(before)
}

/// The lists whose names are `before` with a number, by the names of all `files`. `id` is one of them.
fn lists_like(files: &HashMap<[String; 3], Vec<Alike>>, before: &str, id: &Id) -> Vec<Id> {
    let key = if id.key.is_empty() { "none" } else { &id.key };
    let same = files
        .keys()
        .filter(|[_, own, processor]| (&**own, &**processor) == (key, &*id.processor));
    let named = same.filter_map(|[file, ..]| {
        let rest = file.trim_end_matches(|letter: char| letter.is_ascii_digit());
        let name = format!("{before}{}", &file[rest.len()..]);
        // The file has a long name shortened, so it is the one that this name gives.
        (shortened(&name, MOST_OF_A_NAME) == *file).then(|| Id {
            name,
            language: NEUTRAL.to_owned(),
            ..id.clone()
        })
    });
    named.collect()
}

/// The newest version of each part that is in `named` or that one of those needs, in the order of their names, for the
/// release whose build is `build`. `read` gives the text of a file.
fn with_what_they_need(
    files: Vec<String>,
    build: u32,
    named: Vec<Id>,
    sets: &Sets,
    read: &(dyn Fn(&str) -> Result<String, String> + Sync),
) -> Result<Vec<Part>, String> {
    let files = by_names(files, build);
    let mut asked: HashSet<Id> = HashSet::new();
    let mut looked_for: HashSet<(*const Alike, String)> = HashSet::new();
    let mut parts: Vec<Part> = Vec::new();
    let mut waiting = named;
    let mut lists: HashSet<[String; 3]> = HashSet::new();
    while !waiting.is_empty() {
        let mut wanted = Vec::new();
        let more: Vec<Id> = (waiting.iter())
            .filter_map(|id| Some((list_of_parts(&id.name)?, id)))
            .filter(|(before, id)| {
                lists.insert([before, &*id.key, &*id.processor].map(str::to_owned))
            })
            .flat_map(|(before, id)| lists_like(&files, before, id))
            .collect();
        waiting.extend(more);
        for id in waiting {
            if !asked.insert(id.clone()) {
                continue;
            }
            let key = if id.key.is_empty() { "none" } else { &id.key };
            let name = shortened(&id.name, MOST_OF_A_NAME);
            let alike = files.get(&[name, key.to_owned(), id.processor.clone()]);
            for one in alike.into_iter().flatten() {
                let is_of = id.language == NEUTRAL
                    || shortened(&id.language, MOST_OF_A_LANGUAGE) == one.language;
                if is_of && looked_for.insert((one, id.name.clone())) {
                    wanted.push((id.clone(), one));
                }
            }
        }
        let found = each(&wanted, |(id, alike)| {
            let mut newest: Option<Part> = None;
            for (_, file) in &alike.versions {
                let found = read(file).and_then(|told| part(&told, file, id, sets));
                let found = found.map_err(|why| format!("{file}: {why}"))?;
                // Another one whose long name is shortened to the same may have a newer version.
                newest = match (newest, found) {
                    (Some(mut newest), Some(older)) => {
                        newest.needs.extend(older.needs);
                        Some(newest)
                    }
                    (newest, found) => newest.or(found),
                };
                // Of a list every version counts.
                if newest.is_some() && list_of_parts(&id.name).is_none() {
                    break;
                }
            }
            Ok(newest)
        })?;
        let begun = parts.len();
        parts.extend(found.into_iter().flatten());
        waiting = (parts[begun..].iter())
            .flat_map(|part| part.needs.iter().cloned())
            .collect();
    }
    parts.sort_unstable_by(|a, b| (&a.id, &a.file).cmp(&(&b.id, &b.file)));
    Ok(parts)
}

/// The parts of a new system of `edition`, which `store` tells of, in the release whose build is `build`. `common` is what
/// its files are like. `hears` is told how many files were read so far, now and then.
pub fn choose(
    store: &dyn Store,
    common: &[u8],
    edition: &str,
    build: u32,
    hears: Hears<'_>,
) -> Result<Vec<Part>, String> {
    const NOW_AND_THEN: usize = 2000;
    let count = AtomicUsize::new(0);
    let read = |told: Told, name: &str| {
        let read = count.fetch_add(1, Ordering::Relaxed) + 1;
        if read % NOW_AND_THEN == 0 {
            hears(read);
        }
        let file = store.read(told, name).map_err(|why| why.to_string())?;
        text(common, file)
    };
    let names = |told: Told| {
        let names = store.names(told);
        names.map_err(|why| format!("the list of the system's {told:?}: {why}"))
    };
    let files = newest_packages(names(Told::Packages)?);
    let packages = each(&files, |file| {
        let read = read(Told::Packages, file).and_then(|told| package(&told));
        read.map_err(|why| format!("{file}: {why}"))
    })?;
    let list = store.editions().map_err(|why| why.to_string());
    let made_of = list.and_then(|list| match list {
        Some(list) => made_of(&text(common, list)?, edition),
        None => Ok(edition.to_owned()),
    });
    let made_of = made_of.map_err(|why| format!("the list of the system's editions: {why}"))?;
    let named = named_parts(&packages, &made_of, build)?;
    let mut files = names(Told::Parts)?;
    files.retain(|file| file.ends_with(".manifest"));
    let sets = store.of_edition(edition).map_err(|why| why.to_string());
    let sets = sets.and_then(|told| match told {
        Some(told) => Sets::read(&text(common, told)?),
        None => Ok(Sets::default()),
    });
    let sets = sets.map_err(|why| format!("what the edition {edition} sets: {why}"))?;
    with_what_they_need(files, build, named, &sets, &|file| read(Told::Parts, file))
}

#[cfg(test)]
mod tests {
    use super::super::testing::Files;
    use super::*;

    fn id(name: &str, version: &str, language: &str) -> String {
        format!(
            "<assemblyIdentity name='{name}' version='{version}' language='{language}' \
             publicKeyToken='31bf' processorArchitecture='amd64'/>"
        )
    }

    fn any(name: &str) -> String {
        id(name, "1.0.0.0", "*")
    }

    const EDITION: &str = "Microsoft-Windows-ProfessionalEdition";
    const BUILD: u32 = 100;

    fn packages(files: &mut Files) {
        let mut add = |name: &str, version: &str, language: &str, inside: &str| {
            let id = id(name, version, language);
            let told = format!("<assembly>{id}<package>{inside}</package></assembly>");
            let file = format!("{name}~31bf~amd64~{language}~{version}.mum");
            files.packages.insert(file, told.into_bytes());
        };
        let part = |name: &str| format!("<component>{}</component>", any(name));
        let update =
            |name: &str, inside: String| format!("<update name='{name}'>{inside}</update>");
        let can_be = |is_on: bool| {
            let said = format!("<detectNone default='{is_on}'/>");
            format!("<selectable disposition='staged'>{said}</selectable>")
        };
        let only = |name: &str| {
            let with = format!("<update name='{name}'/>");
            format!("<applicable><detectUpdate>{with}</detectUpdate></applicable>")
        };
        let owner = |name: &str| format!("<parent>{}</parent>", any(name));
        add(EDITION, "1.0.0.3", "", &update("u", part("Old")));
        let inside = [
            update("Base", format!("<package>{}</package>", any("Base"))),
            update("On", can_be(true) + &part("On") + &part(LONG[0])),
            update("Off", can_be(false) + &part("Off")),
            update("With", only("on") + &part("With")),
            update("Without", only("off") + &part("Without")),
            update("h", format!("<package>{}</package>", any("Held"))),
            update("k", format!("<package>{}</package>", any("Kept"))),
        ];
        add(EDITION, "1.0.0.20", "", &inside.concat());
        let inside = [
            update("b", part("Base")),
            update("Turned", can_be(false) + &part("Turned")),
            update("Below", only("turned") + &part("Below")),
        ];
        add("Base", "1.0.0.3", "", &inside.concat());
        // What it says in a language of what is not on has no word of that.
        add("Base", "1.0.0.3", "ko-KR", &update("Turned", String::new()));
        // These are named, and are only there for others.
        for (name, only_for) in [("Held", "Off"), ("Kept", "Base-Words")] {
            let owner = owner(only_for).replace("<parent>", "<parent integrate='delegate'>");
            add(name, "1.0.0.3", "", &(owner + &update("o", part(name))));
        }
        let theirs = owner("Base") + &update("l", part("Language"));
        add("Base-Words", "1.0.0.3", "ko-KR", &theirs);
        // What turns the system into a release is named by nothing. This one is of the release, and the other is not.
        for build in [BUILD, BUILD + 1] {
            let release = format!("Microsoft-Windows-{build}-Version-Enablement-Package");
            add(&release, "1.0.0.3", "", &update("r", String::new()));
            let owner = owner(&release).replace("<parent>", "<parent integrate='delegate'>");
            let name = format!("Of-{build}");
            add(&name, "1.0.0.3", "", &(owner + &update("o", part(&name))));
        }
        let other = owner("Enterprise") + &update("e", part("Enterprise"));
        add("Enterprise-More", "1.0.0.3", "", &other);
    }

    fn parts(files: &mut Files) {
        let mut add = |name: &str, version: &str, language: &str, needs: &str| {
            let needs = match needs {
                "" => String::new(),
                needs => {
                    let named = any(needs);
                    format!(
                        "<dependency><dependentAssembly>{named}</dependentAssembly></dependency>"
                    )
                }
            };
            let told = format!(
                "<assembly>{}{needs}</assembly>",
                id(name, version, language)
            );
            let name = shortened(&name.to_lowercase(), MOST_OF_A_NAME);
            let language = if language == NEUTRAL {
                "none"
            } else {
                language
            };
            let file = format!("amd64_{name}_31bf_{version}_{language}_1a.manifest");
            files.parts.insert(file, told.into_bytes());
        };
        let alone = [
            "Old",
            "On",
            "Off",
            "With",
            "Without",
            "Language",
            "Enterprise",
            "Turned",
            "Below",
            "Held",
            "Kept",
            "Of-100",
            "Of-101",
        ];
        for name in alone {
            add(name, "1.0.0.1", "neutral", "");
        }
        add("Base", "1.0.0.9", "neutral", "Off");
        add("Base", "1.0.0.10", "neutral", "Words");
        add("Words", "1.0.0.10", "en-US", "");
        add("Words", "1.0.0.10", "ko-KR", "Base");
        // Side by side with the other.
        add("Base", "2.0.0.1", "neutral", "");
        // One for each release that the same files can be. The last one is not out yet.
        for version in ["1.90.0.1", "1.100.0.1", "1.101.0.1"] {
            add("On", version, "neutral", "");
        }
        // Two whose names are shortened to the same: the wanted one is the older.
        add(LONG[0], "1.0.0.1", "neutral", "");
        add(LONG[1], "1.0.0.2", "neutral", "");
    }

    const LONG: [&str; 2] = [
        "A-Name-That-Is-Longer-One-Than-The-Names-Of-Files-Have-Room-For",
        "A-Name-That-Is-Longer-Two-Than-The-Names-Of-Files-Have-Room-For",
    ];

    #[test]
    fn w_fr4_what_is_for_programs_of_32_bits_is_known_on_every_computer() {
        for (processor, is_short) in [
            ("amd64", false),
            ("arm64", false),
            ("msil", false),
            ("x86", true),
            ("wow64", true),
            ("arm64.x86", true),
        ] {
            let told = format!(
                "<assembly><assemblyIdentity name='A' processorArchitecture='{processor}'/>\
                 <registryKeys><registryKey keyName='HKEY_LOCAL_MACHINE\\SOFTWARE\\A'/></registryKeys></assembly>"
            );
            let document = Document::parse(&told).unwrap();
            let id = ids(document.root_element()).remove(0);
            let part = part(&told, "a.manifest", &id, &Sets::default())
                .unwrap()
                .unwrap();
            assert_eq!(part.is_short(), is_short, "{processor}");
            // Those have a place of their own, so that they do not change what the others are told.
            let mut software = dsw_nt::settings::Settings::default();
            part.says.into_iter().for_each(|one| one.put(&mut software));
            assert_eq!(software.at("A").is_none(), is_short, "{processor}");
            assert_eq!(
                software.at(r"WOW6432Node\A").is_some(),
                is_short,
                "{processor}"
            );
        }
    }

    #[test]
    fn w_fr4_a_long_name_is_shortened_as_the_names_of_the_files_are() {
        let name = shortened("microsoft-windows-directx-directplay8-payload", 40);
        assert_eq!(name, "microsoft-windows-d..directplay8-payload");
        assert_eq!(shortened("en-us", 8), "en-us");
        let [a, b] = LONG.map(|name| shortened(name, 40));
        assert_eq!(a, b);
    }

    #[test]
    fn w_fr4_an_update_that_divides_the_lists_of_parts_anew_loses_none() {
        const LIST: &str = "Microsoft-Windows-Client-Desktop-Required-Deployment";
        let mut files: HashMap<String, String> = HashMap::new();
        let mut add = |name: &str, version: &str, needs: &[&str]| {
            let needs = needs.iter().map(|name| {
                let named = any(name);
                format!("<dependency><dependentAssembly>{named}</dependentAssembly></dependency>")
            });
            let needs: String = needs.collect();
            let own = id(name, version, "neutral");
            let short = shortened(&name.to_lowercase(), MOST_OF_A_NAME);
            files.insert(
                format!("amd64_{short}_31bf_{version}_none_1a.manifest"),
                format!("<assembly>{own}{needs}</assembly>"),
            );
        };
        // The first is what the installed system's packages name. The update has the second list, and no longer has
        // everything in the first.
        add(&format!("{LIST}04170"), "1.0.0.1", &["Smss", "Csrss"]);
        add(&format!("{LIST}04170"), "1.0.0.9", &["Csrss"]);
        add(&format!("{LIST}04190"), "1.0.0.9", &["Smss", "Fresh"]);
        add(
            "Microsoft-Windows-Other-Features-Deployment04190",
            "1.0.0.9",
            &["Not-On"],
        );
        for name in ["Csrss", "Fresh", "Not-On"] {
            add(name, "1.0.0.9", &[]);
        }
        add("Smss", "1.0.0.1", &[]);
        let named = Id {
            name: format!("{LIST}04170").to_lowercase(),
            key: "31bf".to_owned(),
            processor: "amd64".to_owned(),
            language: NEUTRAL.to_owned(),
        };
        let names = files.keys().cloned().collect();
        let read = |file: &str| Ok(files[file].clone());
        let parts =
            with_what_they_need(names, BUILD, vec![named], &Sets::default(), &read).unwrap();
        let parts = parts.iter().map(|one| &*one.id.name);
        let parts: Vec<_> = parts.filter(|name| !name.contains("deployment")).collect();
        assert_eq!(parts, ["csrss", "fresh", "smss"]);
    }

    #[test]
    fn w_fr4_a_new_system_has_the_newest_parts_that_its_edition_names() {
        let mut store = Files::default();
        packages(&mut store);
        parts(&mut store);
        let parts = choose(&store, b"", "Professional", BUILD, &|_| {}).unwrap();
        let mut files: Vec<_> = parts.iter().map(|one| &*one.file).collect();
        files.sort_unstable();
        let long = format!(
            "amd64_{}_31bf_1.0.0.1_none_1a.manifest",
            shortened(&LONG[0].to_lowercase(), 40)
        );
        let expected = [
            &*long,
            "amd64_base_31bf_1.0.0.10_none_1a.manifest",
            "amd64_base_31bf_2.0.0.1_none_1a.manifest",
            "amd64_kept_31bf_1.0.0.1_none_1a.manifest",
            "amd64_language_31bf_1.0.0.1_none_1a.manifest",
            "amd64_of-100_31bf_1.0.0.1_none_1a.manifest",
            "amd64_on_31bf_1.0.0.1_none_1a.manifest",
            "amd64_on_31bf_1.100.0.1_none_1a.manifest",
            "amd64_on_31bf_1.90.0.1_none_1a.manifest",
            "amd64_with_31bf_1.0.0.1_none_1a.manifest",
            "amd64_words_31bf_1.0.0.10_en-US_1a.manifest",
            "amd64_words_31bf_1.0.0.10_ko-KR_1a.manifest",
        ];
        assert_eq!(files, expected);
        // One that has no package of its own.
        let list = "<WindowsEditions><Edition virtual='true'><Name>Enterprise</Name>\
                    <ParentEdition>Professional</ParentEdition></Edition>\
                    <Edition><Name>Professional</Name></Edition></WindowsEditions>";
        assert!(choose(&store, b"", "Enterprise", BUILD, &|_| {}).is_err());
        store.editions = Some(list.as_bytes().to_vec());
        let same = choose(&store, b"", "Enterprise", BUILD, &|_| {}).unwrap();
        assert_eq!(same.len(), parts.len());
        let round = list.replace(
            "<Name>Professional</Name>",
            "<Name>Professional</Name>\
                    <ParentEdition>Enterprise</ParentEdition>",
        );
        assert!(made_of(&round, "Enterprise").is_err());
        let why = choose(&store, b"", "Home", BUILD, &|_| {}).unwrap_err();
        assert!(why.contains("Home"), "{why}");
        // One that nobody asks for is not opened, and one that is asked for is to be whole.
        for (name, is_asked) in [("off", false), ("on", true)] {
            let file = format!("amd64_{name}_31bf_1.0.0.1_none_1a.manifest");
            store.parts.insert(file.clone(), b"<a".to_vec());
            let said = choose(&store, b"", "Professional", BUILD, &|_| {}).err();
            assert_eq!(said.is_some_and(|why| why.starts_with(&file)), is_asked);
        }
    }
}
