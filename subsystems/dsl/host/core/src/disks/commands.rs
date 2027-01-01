//! `dsl mount` and `dsl unmount`.

use std::path::Path;

use dsl_integration_protocol::MountDisk;
use dsx_files::host_disk::Named;

use super::rights;
use crate::choosing::named;
use crate::distros::display_name;
use crate::integration::opener;

pub const USAGE: &str = "dsl mount <disk> [-d <id>] [--partition <number>] [--type <file system>] \
     [--options <options>] [--name <name>] | dsl mount <disk> [-d <id>] --bare | dsl unmount [<disk>]";

/// Does what `words` say, or gives `None` when they are of no command here.
pub fn run(state: &Path, words: &[&str]) -> Option<Result<(), String>> {
    Some(match words {
        ["mount", rest @ ..] => match asked(rest)? {
            Ok(asked) => mount(state, asked),
            Err(why) => Err(why),
        },
        ["unmount"] => opener::unmount(state, "").map(drop),
        ["unmount", disk] if !disk.starts_with('-') => unmount(state, disk),
        [rights::LEND, rest @ ..] => rights::lend(rest),
        _ => return None,
    })
}

/// What `dsl mount` is asked for. `None` for words that say nothing here, and an error for those that do not go
/// together.
fn asked(mut words: &[&str]) -> Option<Result<MountDisk, String>> {
    let mut asked = MountDisk {
        request: 1,
        ..MountDisk::default()
    };
    let mut partition = "";
    while let [first, rest @ ..] = words {
        if *first == "--bare" {
            if std::mem::replace(&mut asked.bare, true) {
                return None;
            }
            words = rest;
            continue;
        }
        let mut number = String::new();
        let (given, value, rest) = match (*first, rest) {
            ("-d" | "--distribution", [id, rest @ ..]) => (&mut asked.distribution, *id, rest),
            ("--partition", [one, rest @ ..]) if partition.is_empty() => {
                partition = *one;
                (&mut number, *one, rest)
            }
            ("--type", [kind, rest @ ..]) => (&mut asked.kind, *kind, rest),
            ("--options", [options, rest @ ..]) => (&mut asked.options, *options, rest),
            ("--name", [name, rest @ ..]) => (&mut asked.name, *name, rest),
            (disk, rest) if !disk.starts_with('-') => (&mut asked.disk, disk, rest),
            _ => return None,
        };
        if value.is_empty() || !std::mem::replace(given, value.to_owned()).is_empty() {
            return None;
        }
        words = rest;
    }
    if asked.disk.is_empty() {
        return None;
    }
    if !partition.is_empty() {
        asked.partition = match partition.parse() {
            Ok(number) if number > 0 => number,
            _ => {
                return Some(Err(format!(
                    "a partition is a number from 1 on, not {partition}"
                )))
            }
        };
    }
    let says_how = asked.partition != 0
        || [&asked.kind, &asked.options, &asked.name]
            .iter()
            .any(|one| !one.is_empty());
    if asked.bare && says_how {
        return Some(Err(
            "with --bare nothing is mounted, so nothing can be said of how".to_owned(),
        ));
    }
    Some(Ok(asked))
}

fn mount(state: &Path, mut asked: MountDisk) -> Result<(), String> {
    let id = Some(asked.distribution.as_str()).filter(|id| !id.is_empty());
    asked.distribution = named(state, id)?;
    // The service is in another folder.
    let disk = Named::parse(&asked.disk).map_err(|why| why.to_string())?;
    asked.disk = disk.text();
    let name = display_name(&asked.distribution);
    let mounted = opener::mount(state, asked, |place, key| {
        rights::bring(&disk.text(), place, key)
    })?;
    let own = mounted.disk.unwrap_or_default();
    if !mounted.place.is_empty() {
        println!("{} is mounted at {} in {name}", own.disk, mounted.place);
        return Ok(());
    }
    println!("{} is /dev/{} in {name}", own.disk, own.name);
    if !mounted.partitions.is_empty() {
        println!("its partitions are {}", mounted.partitions.join(", "));
    }
    Ok(())
}

fn unmount(state: &Path, disk: &str) -> Result<(), String> {
    // An image may be gone from where it was.
    let text = Named::parse(disk).map_or_else(|_| disk.to_owned(), |disk| disk.text());
    match opener::unmount(state, &text)? {
        true => Ok(()),
        false => Err(format!("no distribution has {text}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr16_what_the_command_takes_is_what_it_asks_for() {
        let parse = |line: &str| {
            let words: Vec<&str> = line.split(' ').filter(|word| !word.is_empty()).collect();
            asked(&words)
        };
        let all = parse("--type xfs a.img --partition 2 --options ro,noatime --name x -d ubuntu");
        let all = all.unwrap().unwrap();
        assert_eq!((all.disk.as_str(), all.partition), ("a.img", 2));
        assert_eq!((all.kind.as_str(), all.name.as_str()), ("xfs", "x"));
        assert_eq!(all.options, "ro,noatime");
        assert_eq!((all.distribution.as_str(), all.bare), ("ubuntu", false));
        assert!(parse("a.img --bare").unwrap().unwrap().bare);
        for wrong in [
            "",
            "--bare",
            "a.img b.img",
            "a.img --partition",
            "a.img --what",
            "a.img --partition 1 --partition 2",
            "a.img --bare --bare",
        ] {
            assert!(parse(wrong).is_none(), "{wrong}");
        }
        for wrong in [
            "a.img --partition 0",
            "a.img --partition x",
            "a.img --bare --type ext4",
        ] {
            assert!(parse(wrong).unwrap().is_err(), "{wrong}");
        }
    }

    #[test]
    fn l_fr16_nothing_is_unmounted_when_no_distribution_runs() {
        let state = std::env::temp_dir().join(format!("dsl-unmount-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        assert_eq!(run(&state, &["unmount"]), Some(Ok(())));
        let named = run(&state, &["unmount", "/x/none.img"]).unwrap();
        assert!(named.unwrap_err().contains("no distribution has"));
        assert_eq!(run(&state, &["unmount", "a", "b"]), None);
        std::fs::remove_dir_all(state).unwrap();
    }
}
