//! Tells the host which files a start of the distribution may run, so that all of them are on the host's disk before
//! the next one: a distribution whose system comes in pieces starts without a connection too. What the first start
//! read is not enough. A generator has more to do once the user has a setting, and a unit may be turned on.
//!
//! It is known from what systemd itself goes by: its generators, and the units that lead from what it starts to what
//! it ends with, also those that somebody turned on just now, each with the programs it names. A program needs its
//! loader and its libraries, and a script its interpreter. This runs once the distribution is up, and again as a unit
//! is turned on or a package changes. A program is looked into only once the host has it, so nobody waits for it.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Component, Path, PathBuf};

use dsl_integration_protocol::{decode, encode, greet, Body, Starts, FEATURES_LINK};
use dsx_transport::host_link;

use crate::units::OF_A_COMPUTER;

/// Where systemd looks for units, the first place first.
const UNITS: [&str; 8] = [
    "etc/systemd/system",
    "run/systemd/system",
    "run/systemd/generator.early",
    "run/systemd/generator",
    "run/systemd/generator.late",
    "usr/local/lib/systemd/system",
    "usr/lib/systemd/system",
    "lib/systemd/system",
];
/// What a start, a shell and an end begin with. DSL starts the first instead of the distribution's own target.
///
/// Not the targets that a computer reaches as it starts: DSL starts none of them, and what the user turned on for one is
/// named by a unit of DSL's own from the next start on ([`OF_A_COMPUTER`]).
const FIRST: [&str; 9] = [
    "dsl-apps.target",
    "dbus.service",
    "systemd-logind.service",
    "user-runtime-dir@.service",
    "user@.service",
    "shutdown.target",
    "umount.target",
    "final.target",
    "poweroff.target",
];
/// Where systemd looks for generators, the first place first.
const GENERATORS: [&str; 4] = [
    "run/systemd",
    "etc/systemd",
    "usr/local/lib/systemd",
    "usr/lib/systemd",
];
/// systemd's own: its first program, and what that runs for each unit and at the end.
const OWN: [&str; 3] = ["systemd", "systemd-executor", "systemd-shutdown"];
const PROGRAMS: [&str; 6] = [
    "usr/local/sbin",
    "usr/local/bin",
    "usr/sbin",
    "usr/bin",
    "sbin",
    "bin",
];
/// The words of a unit that name others which come with it.
const LEADS: [&str; 7] = [
    "Wants", "Requires", "BindsTo", "Upholds", "Sockets", "Unit", "Service",
];
/// More links than any path has.
const LINKS: usize = 40;

/// Has the host get all of it. `not_these` are units that are turned on and that no start begins.
pub fn main(not_these: &[OsString]) -> Result<(), String> {
    let distribution = std::fs::read_to_string("/run/dsl/id").map_err(|why| why.to_string())?;
    let link = host_link::link(FEATURES_LINK).map_err(|why| why.to_string())?;
    let link = link.ok_or("the kernel has no such link of the host's")?;
    let mut host = host_link::framed(link);
    greet(&mut *host, crate::BUILD).map_err(|why| why.to_string())?;
    let root = Path::new("/");
    let (mut told, mut next) = (BTreeSet::new(), roots(root, not_these));
    while !next.is_empty() {
        // First what the loader reads of each, which says whether there is a program in it.
        for of_all in [false, true] {
            let some = next.iter().filter(|file| !of_all || !is_data(root, file));
            let some = some.map(|file| file.display().to_string()).collect();
            let (heads, files) = match of_all {
                true => (Vec::new(), some),
                false => (some, Vec::new()),
            };
            let body = Body::Starts(Starts {
                distribution: distribution.trim().to_owned(),
                files,
                heads,
            });
            host.send(&encode(body)).map_err(|why| why.to_string())?;
            // It answers once they are there, however long the computer has no connection.
            let answer = host.recv(None).map_err(|why| why.to_string())?;
            match decode(&answer)? {
                Some(Body::Opened(opened)) if opened.error.is_empty() => {}
                Some(Body::Opened(opened)) => return Err(opened.error),
                _ => return Err("the host answered something else".into()),
            }
        }
        let needs: BTreeSet<PathBuf> = next.iter().flat_map(|file| needs(root, file)).collect();
        told.append(&mut next);
        next = needs.difference(&told).cloned().collect();
    }
    Ok(())
}

/// Where `path` of the system in `root` leads, as that system sees it, when it is a file.
fn real(root: &Path, path: &Path) -> Option<PathBuf> {
    let mut left: Vec<PathBuf> = vec![path.to_owned()];
    let (mut at, mut links) = (PathBuf::from("/"), 0);
    while let Some(next) = left.pop() {
        let mut parts = next.components();
        let first = parts.next()?;
        let rest = parts.as_path();
        if !rest.as_os_str().is_empty() {
            left.push(rest.to_owned());
        }
        match first {
            Component::RootDir => at = PathBuf::from("/"),
            Component::ParentDir => drop(at.pop()),
            Component::Normal(name) => {
                let here = at.join(name);
                match std::fs::read_link(below(root, &here)) {
                    Ok(target) => {
                        links += 1;
                        if links > LINKS {
                            return None;
                        }
                        left.push(target);
                    }
                    Err(_) => at = here,
                }
            }
            _ => {}
        }
    }
    let about = std::fs::symlink_metadata(below(root, &at)).ok()?;
    (about.is_file() && about.len() > 0).then_some(at)
}

fn below(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}

fn names(folder: &Path) -> impl Iterator<Item = String> {
    let all = std::fs::read_dir(folder).into_iter().flatten().flatten();
    all.filter_map(|one| one.file_name().into_string().ok())
}

/// The programs that systemd may run from a start to an end, and what they are given that is a file too.
fn roots(root: &Path, not_these: &[OsString]) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let mut add = |path: &Path| found.extend(real(root, path));
    let own = Path::new("/usr/lib/systemd");
    for name in OWN {
        add(&own.join(name));
    }
    for kind in [
        "system-generators",
        "system-environment-generators",
        "user-generators",
        "user-environment-generators",
    ] {
        // systemd runs the first of a name, and none where that leads to `/dev/null`.
        let mut seen = BTreeSet::new();
        for place in GENERATORS {
            let folder = Path::new("/").join(place).join(kind);
            for name in names(&below(root, &folder)) {
                if seen.insert(name.clone()) {
                    add(&folder.join(name));
                }
            }
        }
    }
    for program in programs(root, not_these) {
        add(&program);
    }
    for file in locales(root) {
        add(&file);
    }
    // What says who a user is and where a host is is loaded by its name here, and no program names it.
    let sources = std::fs::read_to_string(below(root, Path::new("/etc/nsswitch.conf")));
    let sources = sources.unwrap_or_default();
    let sources = sources.lines().filter(|line| !line.starts_with('#'));
    let sources = sources.filter_map(|line| line.split_once(':'));
    for source in sources.flat_map(|(_, sources)| sources.split_whitespace()) {
        for folder in libraries(root) {
            add(&folder.join(format!("libnss_{source}.so.2")));
        }
    }
    // What lets a user in names its own parts.
    let pam = Path::new("/etc/pam.d");
    for name in names(&below(root, pam)) {
        let text = std::fs::read_to_string(below(root, &pam.join(name))).unwrap_or_default();
        for word in text.lines().filter(|line| !line.starts_with('#')) {
            let modules = word.split_whitespace().filter(|word| word.ends_with(".so"));
            for module in modules {
                for folder in libraries(root) {
                    add(&folder.join("security").join(module));
                }
            }
        }
    }
    found
}

/// The files of the language that the system is set to, and of the one that programs have without that. Every program
/// that prints anything has them in its memory, and reads the pages of what it prints.
fn locales(root: &Path) -> Vec<PathBuf> {
    const PLACE: &str = "/usr/lib/locale";
    let mut names_of = BTreeSet::from(["C.utf8".to_owned()]);
    for file in ["/etc/locale.conf", "/etc/default/locale"] {
        let text = std::fs::read_to_string(below(root, Path::new(file))).unwrap_or_default();
        for (key, name) in text.lines().filter_map(|line| line.split_once('=')) {
            let name = name.trim().trim_matches(['"', '\'']);
            if (key == "LANG" || key.starts_with("LC_")) && !name.contains('/') {
                names_of.insert(name.replace("UTF-8", "utf8"));
            }
        }
    }
    let mut files = Vec::new();
    for name in names_of.iter().filter(|name| !name.is_empty()) {
        let folder = Path::new(PLACE).join(name);
        for one in names(&below(root, &folder)) {
            let path = folder.join(one);
            // One of them is a folder with a file in it.
            files.extend(names(&below(root, &path)).map(|one| path.join(one)));
            files.push(path);
        }
    }
    files
}

/// The programs of every unit that a start or an end leads to.
fn programs(root: &Path, not_these: &[OsString]) -> BTreeSet<PathBuf> {
    let mut programs = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut left: Vec<String> = FIRST.map(str::to_owned).into();
    // What the user turned on since this start is named by no unit of DSL's before the next one. The links of the
    // distribution's publisher are not in sight.
    for target in OF_A_COMPUTER {
        for kind in ["wants", "requires"] {
            let all = names(&root.join(UNITS[0]).join(format!("{target}.{kind}")));
            left.extend(all.filter(|name| !not_these.iter().any(|one| **one == **name)));
        }
        // It may be named among them, and is not started for that.
        seen.insert(target.to_owned());
    }
    while let Some(name) = left.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        // `getty@tty1.service` is made of `getty@.service`.
        let made_of = (name.split_once('@'))
            .and_then(|(stem, rest)| Some(format!("{stem}@.{}", rest.rsplit_once('.')?.1)));
        let mut texts = Vec::new();
        for name in [Some(&name), made_of.as_ref()].into_iter().flatten() {
            let mut is_found = false;
            for folder in UNITS.map(|folder| root.join(folder)) {
                for kind in ["wants", "requires"] {
                    left.extend(names(&folder.join(format!("{name}.{kind}"))));
                }
                let more = folder.join(format!("{name}.d"));
                let more = names(&more).map(|one| more.join(one));
                texts.extend(more.filter_map(|one| std::fs::read_to_string(one).ok()));
                // The first place that has it counts. An alias leads to the unit's own name.
                let own = folder.join(name);
                if is_found || std::fs::symlink_metadata(&own).is_err() {
                    continue;
                }
                is_found = true;
                let path = Path::new("/").join(own.strip_prefix(root).unwrap_or(&own));
                let Some(path) = real(root, &path) else {
                    continue;
                };
                let real = path.file_name().and_then(|name| name.to_str());
                left.extend(real.filter(|real| real != name).map(str::to_owned));
                texts.extend(std::fs::read_to_string(below(root, &path)).ok());
            }
        }
        // A socket and a timer start the service of their name.
        if let Some((stem, "socket" | "timer" | "path")) = name.rsplit_once('.') {
            left.push(format!("{stem}.service"));
            left.push(format!("{stem}@.service"));
        }
        for text in &texts {
            let (units, own) = says(root, text);
            left.extend(units);
            programs.extend(own);
        }
    }
    programs
}

/// The units that the text of one names, and its programs.
fn says(root: &Path, text: &str) -> (Vec<String>, Vec<PathBuf>) {
    let (mut units, mut programs) = (Vec::new(), Vec::new());
    let text = text.replace("\\\n", " ");
    for line in text.lines().map(str::trim) {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if LEADS.contains(&key) {
            units.extend(value.split_whitespace().map(str::to_owned));
        } else if key.starts_with("Exec") {
            // `-`, `@` and the like say how it is run.
            let line = value.trim_start_matches(['-', '@', ':', '+', '!', '|']);
            for (index, word) in line.split_whitespace().enumerate() {
                let word = word.trim_matches(['"', '\'', ';']);
                if word.starts_with('/') {
                    programs.push(PathBuf::from(word));
                } else if index == 0 && !word.is_empty() && !word.contains('/') {
                    let all = PROGRAMS
                        .iter()
                        .map(|folder| Path::new("/").join(folder).join(word));
                    programs.extend(all.into_iter().find(|path| real(root, path).is_some()));
                }
            }
        }
    }
    (units, programs)
}

/// Where the loader looks for libraries.
fn libraries(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let folder = Path::new("/etc/ld.so.conf.d");
    let mut all: Vec<_> = names(&below(root, folder)).collect();
    all.sort();
    for name in all {
        let text = std::fs::read_to_string(below(root, &folder.join(name))).unwrap_or_default();
        let lines = text.lines().map(str::trim);
        found.extend(
            lines
                .filter(|line| line.starts_with('/'))
                .map(PathBuf::from),
        );
    }
    found.extend(["/lib", "/usr/lib", "/lib64", "/usr/lib64"].map(PathBuf::from));
    found
}

/// Whether `file` is a library with data alone, as ICU has all languages of the world in one of 30 MiB. Who has it
/// loaded reads a little of that, if any.
fn is_data(root: &Path, file: &Path) -> bool {
    let read = || {
        let open = File::open(below(root, file)).ok()?;
        let mut head = Vec::new();
        (&open).take(4096).read_to_end(&mut head).ok()?;
        Needs::read(&open, &head)
    };
    read().is_some_and(|needs| !needs.has_code)
}

/// What the program or library `file` does not run without.
fn needs(root: &Path, file: &Path) -> BTreeSet<PathBuf> {
    let Ok(open) = File::open(below(root, file)) else {
        return BTreeSet::new();
    };
    let mut head = Vec::new();
    let _ = (&open).take(4096).read_to_end(&mut head);
    let mut found = BTreeSet::new();
    if let Some(line) = head.strip_prefix(b"#!") {
        let line = line.split(|byte| *byte == b'\n').next().unwrap_or_default();
        let line = String::from_utf8_lossy(line).into_owned();
        // `/usr/bin/env python3` runs the second word.
        for word in line.split_whitespace() {
            let all = PROGRAMS
                .iter()
                .map(|folder| Path::new("/").join(folder).join(word));
            let named = [PathBuf::from(word)]
                .into_iter()
                .filter(|word| word.is_absolute());
            found.extend(named.chain(all).find_map(|path| real(root, &path)));
        }
        return found;
    }
    let Some(elf) = Needs::read(&open, &head) else {
        return found;
    };
    found.extend(elf.loader.and_then(|loader| real(root, Path::new(&loader))));
    let own = file.parent().unwrap_or(Path::new("/"));
    let beside = elf.places.iter().flat_map(|places| places.split(':'));
    let beside = beside.map(|place| {
        let place = place.replace("${ORIGIN}", "$ORIGIN");
        PathBuf::from(place.replace("$ORIGIN", &own.display().to_string()))
    });
    let mut places: Vec<PathBuf> = beside.collect();
    places.extend(libraries(root));
    for name in &elf.libraries {
        found.extend(
            places
                .iter()
                .find_map(|place| real(root, &place.join(name))),
        );
    }
    found
}

/// What an ELF file of 64 bits says that it needs.
#[derive(Debug, Default, PartialEq, Eq)]
struct Needs {
    loader: Option<String>,
    libraries: Vec<String>,
    places: Vec<String>,
    /// More than the few instructions that the linker puts in each.
    has_code: bool,
}

impl Needs {
    fn read(file: &File, head: &[u8]) -> Option<Self> {
        const LOAD: u64 = 1;
        const DYNAMIC: u64 = 2;
        const LOADER: u64 = 3;
        /// More than any such part of a file has.
        const MOST: u64 = 1 << 20;
        let number = |bytes: &[u8], at: usize, length: usize| -> Option<u64> {
            let mut whole = [0; 8];
            whole[..length].copy_from_slice(bytes.get(at..at.checked_add(length)?)?);
            Some(u64::from_le_bytes(whole))
        };
        // Of 64 bits, with the lowest byte first.
        if !head.starts_with(b"\x7fELF\x02\x01") {
            return None;
        }
        let part = |at: u64, length: u64| -> Option<Vec<u8>> {
            let mut bytes = vec![0; usize::try_from(length.min(MOST)).ok()?];
            file.read_exact_at(&mut bytes, at).ok()?;
            Some(bytes)
        };
        let (at, size, count) = (
            number(head, 32, 8)?,
            number(head, 54, 2)?,
            number(head, 56, 2)?,
        );
        let table = part(at, size * count)?;
        let (mut loads, mut dynamic, mut found) = (Vec::new(), None, Self::default());
        for one in table.chunks_exact(usize::try_from(size).ok().filter(|size| *size >= 56)?) {
            let (from, address) = (number(one, 8, 8)?, number(one, 16, 8)?);
            let length = number(one, 32, 8)?;
            match number(one, 0, 4)? {
                LOAD => {
                    // PF_X
                    found.has_code |= number(one, 4, 4)? & 1 != 0 && length > 4096;
                    loads.push((address, from, length));
                }
                DYNAMIC => dynamic = Some(part(from, length)?),
                LOADER => found.loader = text(&part(from, length)?, 0),
                _ => {}
            }
        }
        let entries: Vec<(u64, u64)> = (dynamic?.chunks_exact(16))
            .map_while(|one| Some((number(one, 0, 8)?, number(one, 8, 8)?)))
            .take_while(|(kind, _)| *kind != 0)
            .collect();
        let of = |kind: u64| {
            entries
                .iter()
                .filter(move |one| one.0 == kind)
                .map(|one| one.1)
        };
        let address = of(5).next()?;
        let place = |(start, from, length): &(u64, u64, u64)| {
            (*start..start + length)
                .contains(&address)
                .then(|| address - start + from)
        };
        let texts = part(loads.iter().find_map(place)?, of(10).next()?)?;
        found.libraries = of(1).filter_map(|at| text(&texts, at)).collect();
        found.places = of(29)
            .chain(of(15))
            .filter_map(|at| text(&texts, at))
            .collect();
        Some(found)
    }
}

/// The text at `at`, which ends with a zero.
fn text(bytes: &[u8], at: u64) -> Option<String> {
    let rest = bytes.get(usize::try_from(at).ok()?..)?;
    let end = rest.iter().position(|byte| *byte == 0)?;
    String::from_utf8(rest[..end].to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A system in a folder of its own, with these files.
    fn system(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("dsl-starts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        root
    }

    #[test]
    fn x_fr37_what_a_start_may_run_is_found_by_what_systemd_goes_by() {
        let root = system(
            "units",
            &[
                ("usr/lib/systemd/systemd", "s"),
                ("usr/lib/systemd/system-generators/a", "g"),
                ("usr/libexec/net/generate", "g"),
                ("usr/lib/systemd/system/multi.target", "[Unit]\nWants=one.service\n"),
                (
                    "usr/lib/systemd/system/one.service",
                    "[Service]\nExecStart=-/usr/bin/one /etc/one.conf \\\n --all\nExecStop=two %i\n",
                ),
                ("usr/lib/systemd/system/off.service", "[Service]\nExecStart=/usr/bin/off\n"),
                ("usr/lib/systemd/system/on.service", "[Service]\nExecStart=/usr/bin/on\n"),
                ("usr/lib/systemd/system/job.timer", "[Timer]\nOnCalendar=daily\n"),
                ("usr/lib/systemd/system/job.service", "[Service]\nExecStart=/usr/bin/off\n"),
                ("usr/bin/on", "o"),
                ("usr/lib/systemd/system/my.socket", "[Socket]\nAccept=yes\n"),
                ("usr/lib/systemd/system/my@.service", "[Service]\nExecStart=/usr/bin/my\n"),
                ("usr/lib/systemd/system/getty@.service", "[Service]\nExecStart=/sbin/getty\n"),
                ("etc/systemd/system/one.service.d/more.conf", "[Service]\nExecStartPre=/usr/bin/more\n"),
                ("etc/one.conf", "c"),
                ("usr/bin/one", "1"),
                ("usr/bin/two", "2"),
                ("usr/bin/off", "0"),
                ("usr/bin/my", "m"),
                ("usr/bin/more", "+"),
                ("usr/sbin/getty", "t"),
            ],
        );
        symlink("usr/sbin", root.join("sbin")).unwrap();
        let unit = |target: &str, at: &str| {
            let at = root.join("etc/systemd/system").join(at);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            symlink(format!("/usr/lib/systemd/system/{target}"), at).unwrap();
        };
        unit("multi.target", "dsl-apps.target");
        // DSL starts no target of a computer's.
        let of_it = root.join("usr/lib/systemd/system/multi-user.target.wants");
        std::fs::create_dir_all(&of_it).unwrap();
        symlink("../off.service", of_it.join("off.service")).unwrap();
        // The user turned one on for such a target since the start. Another is a job for when the host is idle.
        unit("on.service", "multi-user.target.wants/on.service");
        unit("job.timer", "timers.target.wants/job.timer");
        // Turned on by the user, and an instance of a template.
        unit("my.socket", "multi.target.wants/my.socket");
        unit("getty@.service", "multi.target.wants/getty@tty1.service");
        let net = root.join("usr/lib/systemd/system-generators/net");
        symlink("../../../libexec/net/generate", net).unwrap();
        let found: Vec<_> = roots(&root, &["job.timer".into()])
            .into_iter()
            .map(|it| it.display().to_string())
            .collect();
        assert_eq!(
            found,
            [
                "/etc/one.conf",
                "/usr/bin/more",
                "/usr/bin/my",
                "/usr/bin/on",
                "/usr/bin/one",
                "/usr/bin/two",
                "/usr/lib/systemd/system-generators/a",
                "/usr/lib/systemd/systemd",
                "/usr/libexec/net/generate",
                "/usr/sbin/getty",
            ]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn x_fr37_a_generator_that_systemd_passes_over_does_not_come() {
        let of = |place: &str, name: &str| format!("{place}/systemd/system-generators/{name}");
        let files = [
            of("usr/lib", "left-out"),
            of("usr/lib", "the-users"),
            of("etc", "the-users"),
            of("usr/lib", "runs"),
            // The same name in another folder is another program.
            "usr/lib/systemd/user-generators/left-out".to_owned(),
        ];
        let root = system(
            "generators",
            &files.each_ref().map(|path| (path.as_str(), "g")),
        );
        let mask = root.join(of("run", "left-out"));
        std::fs::create_dir_all(mask.parent().unwrap()).unwrap();
        symlink("/dev/null", mask).unwrap();
        let found: Vec<_> = roots(&root, &[]).into_iter().collect();
        let wanted = [
            "/etc/systemd/system-generators/the-users",
            "/usr/lib/systemd/system-generators/runs",
            "/usr/lib/systemd/user-generators/left-out",
        ];
        assert_eq!(found, wanted.map(PathBuf::from));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn x_fr37_a_start_has_the_files_of_its_language_and_what_says_who_a_user_is() {
        let root = system(
            "language",
            &[
                (
                    "etc/default/locale",
                    "LANG=\"ko_KR.UTF-8\"\nLANGUAGE=../..\n",
                ),
                ("etc/ld.so.conf.d/a.conf", "/usr/lib/a\n"),
                (
                    "etc/nsswitch.conf",
                    "# passwd: nis\npasswd: files systemd\nhosts: files [NOTFOUND=return] dns\n",
                ),
                ("usr/lib/a/libnss_systemd.so.2", "s"),
                ("usr/lib/a/libnss_nis.so.2", "n"),
                ("usr/lib/libnss_dns.so.2", "d"),
                ("usr/lib/locale/C.utf8/LC_CTYPE", "c"),
                ("usr/lib/locale/C.utf8/LC_MESSAGES/SYS_LC_MESSAGES", "m"),
                ("usr/lib/locale/de_DE.utf8/LC_CTYPE", "c"),
                ("usr/lib/locale/ko_KR.utf8/LC_CTYPE", "c"),
            ],
        );
        let found: Vec<_> = roots(&root, &[]).into_iter().collect();
        let wanted = [
            "/usr/lib/a/libnss_systemd.so.2",
            "/usr/lib/libnss_dns.so.2",
            "/usr/lib/locale/C.utf8/LC_CTYPE",
            "/usr/lib/locale/C.utf8/LC_MESSAGES/SYS_LC_MESSAGES",
            "/usr/lib/locale/ko_KR.utf8/LC_CTYPE",
        ];
        assert_eq!(found, wanted.map(PathBuf::from));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn x_fr37_a_script_needs_its_interpreter_and_a_program_its_libraries() {
        let root = system(
            "needs",
            &[
                ("usr/bin/script", "#!/usr/bin/env sh\n:\n"),
                ("usr/bin/sh", "s"),
                ("usr/bin/env", "e"),
            ],
        );
        let found = needs(&root, Path::new("/usr/bin/script"));
        assert_eq!(
            found,
            ["/usr/bin/env", "/usr/bin/sh"].map(PathBuf::from).into()
        );
        std::fs::remove_dir_all(root).unwrap();
        // The loader or the C library of whichever system this runs on.
        let shell = real(Path::new("/"), Path::new("/bin/sh")).unwrap();
        let found = needs(Path::new("/"), &shell);
        assert!(!is_data(Path::new("/"), &shell));
        assert!(
            !found.is_empty() && found.iter().all(|one| one.is_file()),
            "{found:?}"
        );
    }

    #[test]
    fn x_fr37_a_link_in_a_circle_leads_nowhere() {
        let root = system("circle", &[("a/file", "f")]);
        symlink("two", root.join("one")).unwrap();
        symlink("one", root.join("two")).unwrap();
        symlink("../a/../a/file", root.join("a/three")).unwrap();
        assert_eq!(real(&root, Path::new("/one")), None);
        assert_eq!(real(&root, Path::new("/a/three")), Some("/a/file".into()));
        std::fs::remove_dir_all(root).unwrap();
    }
}
