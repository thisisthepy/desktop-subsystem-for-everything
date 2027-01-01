//! A host folder as the guest's kernel reads it.
#![cfg(any(windows, target_os = "linux", target_os = "macos"))]

use dsx_files::errno;
use dsx_files::folder::{Folders, DIRECT, END, FILE, FOLDER, LINK, OWN, READ, WRITE};
use std::io::IoSliceMut;
use std::path::{Path, PathBuf};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

/// A folder of the test's own, gone when it ends. It has a file, a folder with a file, and
/// beside it there is a file that is not in it.
struct Scratch(PathBuf, #[allow(dead_code)] Disk);

/// The tests' use of the disk: together, or alone for the one that fills it.
#[allow(dead_code)]
enum Disk {
    Shared(RwLockReadGuard<'static, ()>),
    Alone(RwLockWriteGuard<'static, ()>),
}

static DISK: RwLock<()> = RwLock::new(());

impl Scratch {
    fn new(name: &str) -> Self {
        let disk = DISK.read().unwrap_or_else(|held| held.into_inner());
        Self::with(name, Disk::Shared(disk))
    }

    /// With no other test beside it, which would find the disk full for a moment.
    fn alone(name: &str) -> Self {
        let disk = DISK.write().unwrap_or_else(|held| held.into_inner());
        Self::with(name, Disk::Alone(disk))
    }

    fn with(name: &str, disk: Disk) -> Self {
        let own = std::env::temp_dir().join(format!("dsx-folder-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&own);
        std::fs::create_dir_all(own.join("shared/inner")).unwrap();
        std::fs::write(own.join("shared/word.txt"), b"from the host\n").unwrap();
        std::fs::write(own.join("shared/inner/deep.txt"), b"deep").unwrap();
        std::fs::write(own.join("secret.txt"), b"not shared").unwrap();
        Self(own, disk)
    }

    fn folders(&self) -> Folders {
        Folders::new(&[("docs".into(), self.0.join("shared"))]).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The names `list` gives with room for `room` bytes at a time, with their ids and kinds.
fn names(folders: &Folders, open: u64, room: usize) -> Vec<(String, u64, u32)> {
    let mut found = Vec::new();
    let mut buffer = vec![0u8; room];
    loop {
        let len = folders.list(open, found.len() as u64, &mut buffer).unwrap();
        if len == 0 {
            found.sort();
            return found;
        }
        let mut at = 0;
        while at < len {
            let word = |from: usize| u32::from_ne_bytes(buffer[from..from + 4].try_into().unwrap());
            let id = u64::from_ne_bytes(buffer[at..at + 8].try_into().unwrap());
            let end = at + 16 + word(at + 12) as usize;
            let name = std::str::from_utf8(&buffer[at + 16..end]).unwrap();
            found.push((name.to_owned(), id, word(at + 8)));
            at = end.next_multiple_of(8);
        }
    }
}

#[test]
fn fr29_a_file_is_read_as_the_host_has_it() {
    let scratch = Scratch::new("read");
    let folders = scratch.folders();
    let docs = folders.find("docs").unwrap();
    assert_eq!(folders.find("other"), Err(errno::ENOENT));

    let about = folders.look(docs, b"/word.txt").unwrap();
    assert_eq!((about.kind, about.size, about.links), (FILE, 14, 1));
    let (open, at_open) = folders.open(docs, b"/word.txt", READ).unwrap();
    assert_eq!(at_open, about);
    let mut bytes = [0u8; 32];
    assert_eq!(folders.read(open, 0, &mut bytes), Ok(14));
    assert_eq!(&bytes[..14], b"from the host\n");
    assert_eq!(folders.read(open, 9, &mut bytes[..2]), Ok(2));
    assert_eq!(&bytes[..2], b"ho");
    assert_eq!(folders.read(open, 14, &mut bytes), Ok(0));

    // What a program of the host writes is there at once, and so is the new size.
    std::fs::write(scratch.0.join("shared/word.txt"), b"longer than it was").unwrap();
    assert_eq!(folders.about(open).unwrap().size, 18);
    assert_eq!(folders.read(open, 12, &mut bytes), Ok(6));
    assert_eq!(&bytes[..6], b"it was");

    // The host may take the file away while the guest has it open.
    std::fs::remove_file(scratch.0.join("shared/word.txt")).unwrap();
    assert_eq!(folders.read(open, 0, &mut bytes), Ok(18));
    assert_eq!(folders.look(docs, b"/word.txt"), Err(errno::ENOENT));
    folders.close(open);
    assert_eq!(folders.read(open, 0, &mut bytes), Err(errno::EIO));
}

/// The kernel is given every folder the user may share when it starts, and the host lets it into
/// one only while the user shares it: until then the folder is the guest's by name, and nothing
/// of it can be had.
#[test]
fn fr29_a_folder_the_host_lets_in_after_the_start_is_reached_from_then_on() {
    let scratch = Scratch::new("later");
    let later = scratch.0.join("later");
    let folders = Folders::new(&[("later".into(), later.clone())]).unwrap();
    let folder = folders.find("later").unwrap();
    assert_eq!(folders.look(folder, b"/"), Err(errno::ENOENT));

    std::fs::create_dir(&later).unwrap();
    std::fs::write(later.join("now.txt"), b"here").unwrap();
    assert_eq!(folders.look(folder, b"/").unwrap().kind, FOLDER);
    assert_eq!(folders.look(folder, b"/now.txt").unwrap().size, 4);
    // It stays one folder: a path still does not leave it.
    assert_ne!(folders.look(folder, b"/../secret.txt").map(|_| ()), Ok(()));
}

#[test]
fn fr29_a_folder_lists_its_names_with_what_they_are() {
    let scratch = Scratch::new("list");
    for number in 0..300 {
        std::fs::write(scratch.0.join(format!("shared/inner/{number}")), b"").unwrap();
    }
    let folders = scratch.folders();
    let (root, about) = folders.open(0, b"/", READ).unwrap();
    assert_eq!(about.kind, FOLDER);
    let inner = folders.look(0, b"/inner").unwrap();
    let word = folders.look(0, b"/word.txt").unwrap();
    assert_eq!(
        names(&folders, root, 4096),
        [
            ("inner".to_owned(), inner.id, FOLDER),
            ("word.txt".to_owned(), word.id, FILE)
        ]
    );
    let (open, _) = folders.open(0, b"/inner", READ).unwrap();
    let few = names(&folders, open, 64);
    assert_eq!(few.len(), 301);
    assert_eq!(few, names(&folders, open, 64 << 10));
    assert_eq!(folders.list(open, 0, &mut [0; 8]), Err(errno::EINVAL));

    // The names are asked for again from the first.
    std::fs::remove_file(scratch.0.join("shared/word.txt")).unwrap();
    assert_eq!(names(&folders, root, 4096).len(), 1);
}

#[test]
fn fr29_a_path_does_not_leave_the_folder() {
    let scratch = Scratch::new("inside");
    let folders = scratch.folders();
    for path in ["/../secret.txt", "/inner/../../secret.txt", "/./word.txt"] {
        assert_eq!(
            folders.look(0, path.as_bytes()),
            Err(errno::ENOENT),
            "{path}"
        );
    }
    assert_eq!(folders.look(0, b"/\xff"), Err(errno::ENOENT));
    assert_eq!(folders.look(0, b"/word.txt:stream"), Err(errno::ENOENT));
    assert_eq!(folders.look(0, b"/word.txt/more"), not_a_folder());
    assert_eq!(folders.look(0, b"/inner/deep.txt").unwrap().size, 4);

    // A link out of the folder is neither opened nor listed, and one that stays inside is.
    link(&scratch.0, &scratch.0.join("shared").join("out"));
    link(
        &scratch.0.join("shared/inner"),
        &scratch.0.join("shared").join("in"),
    );
    assert_eq!(folders.look(0, b"/out/secret.txt"), Err(errno::EACCES));
    assert_eq!(folders.look(0, b"/out"), Err(errno::EACCES));
    assert_eq!(folders.look(0, b"/in/deep.txt").unwrap().size, 4);
    let (root, _) = folders.open(0, b"/", READ).unwrap();
    let listed: Vec<_> = names(&folders, root, 4096)
        .into_iter()
        .map(|(name, ..)| name)
        .collect();
    assert_eq!(listed, ["in", "inner", "word.txt"]);
}

#[test]
fn fr29_only_a_name_every_host_takes_is_made_or_found() {
    let scratch = Scratch::new("plain-names");
    let folders = scratch.folders();
    let shared = scratch.0.join("shared");
    let long = "a".repeat(256);
    // Such a name leads out of the folder, or to another file, on one host or another: two names
    // would be one, or the name would be a device's or a second stream of a file's.
    for name in [
        "",
        ".",
        "..",
        "..\\x",
        "C:",
        "file:stream",
        "con",
        "NUL.txt",
        "com1",
        "a.",
        "a ",
        "a\nb",
        "a*b",
        &long,
    ] {
        let path = format!("/inner/{name}");
        for kind in [FILE, FOLDER] {
            assert!(folders.make(0, path.as_bytes(), kind).is_err(), "{name:?}");
        }
        assert!(
            folders
                .rename(0, b"/word.txt", path.as_bytes(), true)
                .is_err(),
            "{name:?}"
        );
        let file = format!("{path}/more");
        assert!(folders.look(0, file.as_bytes()).is_err(), "{name:?}");
    }
    let there = |folder: &str| std::fs::read_dir(shared.join(folder)).unwrap().count();
    assert_eq!((there("inner"), there("")), (1, 2));
    assert_eq!(std::fs::read_dir(&scratch.0).unwrap().count(), 2);

    for name in [
        "photo.jpg",
        "..hidden",
        "\u{d55c}\u{ae00}.txt",
        "console.log",
        "com10",
    ] {
        let path = format!("/inner/{name}");
        folders.make(0, path.as_bytes(), FILE).unwrap();
        assert!(shared.join("inner").join(name).is_file(), "{name:?}");
        assert_eq!(folders.look(0, path.as_bytes()).unwrap().kind, FILE);
    }
}

/// What the host says of a path that goes through a file.
fn not_a_folder() -> Result<dsx_files::folder::About, u32> {
    Err(if cfg!(windows) {
        errno::ENOENT
    } else {
        errno::ENOTDIR
    })
}

#[test]
fn fr29_a_new_file_of_the_same_name_is_another_file() {
    let scratch = Scratch::new("again");
    let folders = scratch.folders();
    let before = folders.look(0, b"/word.txt").unwrap();
    std::fs::write(scratch.0.join("shared/next"), b"new").unwrap();
    std::fs::rename(
        scratch.0.join("shared/next"),
        scratch.0.join("shared/word.txt"),
    )
    .unwrap();
    let after = folders.look(0, b"/word.txt").unwrap();
    assert_ne!((before.id, before.born), (after.id, after.born));
    let (total, free) = folders.space(0, b"/").unwrap();
    assert!(total > 0 && free <= total);
}

#[test]
fn fr29_what_the_guest_writes_is_the_hosts_file() {
    let scratch = Scratch::new("write");
    let folders = scratch.folders();
    let there = scratch.0.join("shared/new.txt");
    let made = folders.make(0, b"/new.txt", FILE).unwrap();
    assert_eq!((made.kind, made.size), (FILE, 0));
    assert_eq!(folders.make(0, b"/new.txt", FILE), Err(errno::EEXIST));
    let (open, about) = folders.open(0, b"/new.txt", WRITE).unwrap();
    assert_eq!((about.id, about.born), (made.id, made.born));
    assert_eq!(folders.write(open, 0, b"one two"), Ok(7));
    assert_eq!(std::fs::read(&there).unwrap(), b"one two");

    // At the end, also when a program of the host moved it.
    std::fs::write(&there, b"host").unwrap();
    assert_eq!(folders.write(open, END, b" and guest"), Ok(10));
    assert_eq!(folders.write(open, 0, b"H"), Ok(1));
    assert_eq!(std::fs::read(&there).unwrap(), b"Host and guest");

    // The name is another file's now: the bytes still go to the one that is open.
    folders.remove(0, b"/new.txt", FILE).unwrap();
    folders.make(0, b"/new.txt", FILE).unwrap();
    assert_eq!(folders.write(open, END, b"!"), Ok(1));
    assert_eq!(folders.about(open).unwrap().size, 15);
    assert_eq!(std::fs::read(&there).unwrap(), b"");
    folders.close(open);
    folders.remove(0, b"/new.txt", FILE).unwrap();
    std::fs::write(&there, b"Host and guest").unwrap();
    let (open, _) = folders.open(0, b"/new.txt", WRITE).unwrap();

    // Past the end: what is between reads as zeros.
    folders.resize(open, 4).unwrap();
    assert_eq!(folders.write(open, 6, b"!"), Ok(1));
    assert_eq!(std::fs::read(&there).unwrap(), b"Host\0\0!");
    folders.sync(open).unwrap();
    assert!(folders.read(open, 0, &mut [0; 4]).is_err());

    let (reader, _) = folders.open(0, b"/new.txt", READ).unwrap();
    assert!(folders.write(reader, 0, b"no").is_err());
    folders.sync(reader).unwrap();
    let (root, _) = folders.open(0, b"/", READ).unwrap();
    folders.sync(root).unwrap();
    let (both, _) = folders.open(0, b"/new.txt", READ | WRITE).unwrap();
    assert_eq!(folders.write(both, 0, b"h"), Ok(1));
    let mut bytes = [0; 4];
    assert_eq!(folders.read(both, 0, &mut bytes), Ok(4));
    assert_eq!(&bytes, b"host");
}

#[test]
fn fr29_names_are_made_moved_and_taken_away() {
    let scratch = Scratch::new("names");
    let folders = scratch.folders();
    let shared = scratch.0.join("shared");
    assert_eq!(folders.make(0, b"/box", FOLDER).unwrap().kind, FOLDER);
    assert_eq!(folders.make(0, b"/box", FOLDER), Err(errno::EEXIST));
    assert_eq!(folders.make(0, b"/none/x", FILE), Err(errno::ENOENT));
    assert_eq!(folders.make(0, b"/a:b", FILE), Err(errno::EINVAL));

    // A file takes another name and another folder, over what was there, and is the same file.
    let word = folders.look(0, b"/word.txt").unwrap();
    std::fs::write(shared.join("box/old"), b"old").unwrap();
    assert_eq!(
        folders.rename(0, b"/word.txt", b"/box/old", false),
        Err(errno::EEXIST)
    );
    let (old, _) = folders.open(0, b"/box/old", READ).unwrap();
    folders.rename(0, b"/word.txt", b"/box/old", true).unwrap();
    let moved = folders.look(0, b"/box/old").unwrap();
    assert_eq!((moved.id, moved.born), (word.id, word.born));
    assert_eq!(folders.look(0, b"/word.txt"), Err(errno::ENOENT));
    // What was there is gone by name, and whoever has it open keeps it.
    let mut bytes = [0; 3];
    assert_eq!(folders.read(old, 0, &mut bytes), Ok(3));
    assert_eq!(&bytes, b"old");

    // Only the spelling changes.
    folders.rename(0, b"/box/old", b"/box/OLD", true).unwrap();
    assert_eq!(folders.is_spelled(0, b"/box/OLD"), Ok(true));
    if cfg!(windows) {
        assert_eq!(folders.is_spelled(0, b"/box/old"), Ok(false));
    }

    // A folder goes where an empty one is, and not where one with names is.
    assert_eq!(folders.remove(0, b"/box", FOLDER), Err(errno::ENOTEMPTY));
    assert_eq!(
        folders.rename(0, b"/inner", b"/box", true),
        Err(errno::ENOTEMPTY)
    );
    folders.make(0, b"/empty", FOLDER).unwrap();
    folders.rename(0, b"/inner", b"/empty", true).unwrap();
    assert_eq!(folders.look(0, b"/empty/deep.txt").unwrap().size, 4);
    folders.rename(0, b"/empty", b"/Empty", true).unwrap();

    // A name goes at once, also while the file is open, and can be had again.
    let (open, _) = folders.open(0, b"/box/OLD", READ | WRITE).unwrap();
    folders
        .set_read_only(0, b"/box/OLD", word.id, true)
        .unwrap();
    folders.remove(0, b"/box/OLD", FILE).unwrap();
    assert_eq!(folders.look(0, b"/box/OLD"), Err(errno::ENOENT));
    folders.make(0, b"/box/OLD", FILE).unwrap();
    assert_eq!(folders.write(open, 0, b"still"), Ok(5));
    assert_eq!(folders.look(0, b"/box/OLD").unwrap().size, 0);
    folders.remove(0, b"/box/OLD", FILE).unwrap();
    folders.remove(0, b"/box", FOLDER).unwrap();
    assert!(!shared.join("box").exists());
}

#[test]
fn fr29_nothing_is_changed_outside_the_folder() {
    let scratch = Scratch::new("outside");
    let folders = scratch.folders();
    link(&scratch.0, &scratch.0.join("shared").join("out"));
    let refused = Err(errno::EACCES);
    assert_eq!(folders.make(0, b"/out/new", FILE), Err(errno::EACCES));
    assert_eq!(folders.make(0, b"/out/new", FOLDER), Err(errno::EACCES));
    assert_eq!(folders.remove(0, b"/out/secret.txt", FILE), refused);
    assert_eq!(
        folders.rename(0, b"/word.txt", b"/out/word.txt", true),
        refused
    );
    assert_eq!(
        folders.rename(0, b"/out/secret.txt", b"/secret.txt", true),
        refused
    );
    assert_eq!(
        folders.set_times(0, b"/out/secret.txt", 1, Some(0), Some(0)),
        refused
    );
    assert_eq!(
        folders.set_read_only(0, b"/out/secret.txt", 1, true),
        refused
    );
    assert_eq!(
        folders.open(0, b"/out/secret.txt", WRITE).err(),
        Some(errno::EACCES)
    );
    assert_eq!(folders.make(0, b"/../beside", FILE), Err(errno::ENOENT));
    assert_eq!(
        std::fs::read(scratch.0.join("secret.txt")).unwrap(),
        b"not shared"
    );
}

#[test]
fn fr29_the_guest_sets_a_files_times_and_whether_it_may_be_written() {
    const THEN: i64 = 1_000_000_000_123_456_700;
    const BEFORE: i64 = -1_000_000_000;
    let scratch = Scratch::new("times");
    let folders = scratch.folders();
    let word = folders.look(0, b"/word.txt").unwrap().id;
    let inner = folders.look(0, b"/inner").unwrap().id;
    let (open, _) = folders.open(0, b"/word.txt", WRITE).unwrap();
    folders.write(open, 0, b"F").unwrap();
    folders
        .set_times(0, b"/word.txt", word, Some(BEFORE), Some(THEN))
        .unwrap();
    // As `cp -p` does it: the file that was written is closed after its time was set.
    folders.close(open);
    let about = folders.look(0, b"/word.txt").unwrap();
    assert_eq!((about.read, about.changed), (BEFORE, THEN));

    // A write after that is noted as any other.
    let (open, _) = folders.open(0, b"/word.txt", WRITE).unwrap();
    folders
        .set_times(0, b"/word.txt", word, None, Some(THEN))
        .unwrap();
    folders.write(open, 0, b"f").unwrap();
    folders.close(open);
    assert!(folders.look(0, b"/word.txt").unwrap().changed > THEN);
    folders
        .set_times(0, b"/inner", inner, Some(THEN), Some(THEN))
        .unwrap();
    assert_eq!(folders.look(0, b"/inner").unwrap().changed, THEN);

    folders.set_read_only(0, b"/word.txt", word, true).unwrap();
    assert_eq!(folders.look(0, b"/word.txt").unwrap().read_only, 1);
    folders.set_read_only(0, b"/word.txt", word, false).unwrap();
    assert_eq!(folders.look(0, b"/word.txt").unwrap().read_only, 0);
    let (open, _) = folders.open(0, b"/word.txt", WRITE).unwrap();

    // Another file has the name now. It is left alone, and the one that is open is changed.
    folders.remove(0, b"/word.txt", FILE).unwrap();
    let next = folders.make(0, b"/word.txt", FILE).unwrap();
    folders
        .set_times(0, b"/word.txt", word, None, Some(THEN))
        .unwrap();
    folders.set_read_only(0, b"/word.txt", word, true).unwrap();
    let about = folders.about(open).unwrap();
    assert_eq!((about.changed, about.read_only), (THEN, 1));
    assert_eq!(folders.look(0, b"/word.txt").unwrap(), next);
    folders.close(open);
    let set = folders.set_times(0, b"/word.txt", word, None, Some(THEN));
    assert_eq!(set, Err(errno::ENOENT));
}

#[test]
fn fr29_room_is_kept_for_a_file() {
    let scratch = Scratch::alone("room");
    let folders = scratch.folders();
    let (open, _) = folders.open(0, b"/word.txt", READ | WRITE).unwrap();
    folders.reserve(open, 0, 5).unwrap();
    assert_eq!(folders.about(open).unwrap().size, 14, "it is not cut");
    folders.reserve(open, 10, 1 << 20).unwrap();
    assert_eq!(folders.about(open).unwrap().size, 10 + (1 << 20));
    let mut bytes = [1; 20];
    assert_eq!(folders.read(open, 0, &mut bytes), Ok(20));
    assert_eq!(&bytes, b"from the host\n\0\0\0\0\0\0");
    let (_, free) = folders.space(0, b"/").unwrap();
    assert_eq!(
        folders.reserve(open, 0, free + (1 << 40)),
        Err(errno::ENOSPC)
    );
    assert_eq!(folders.about(open).unwrap().size, 10 + (1 << 20));
    // Other programs use the disk meanwhile, so it is only told from one that was filled.
    assert!(
        folders.space(0, b"/").unwrap().1 > free / 2,
        "the room is back"
    );
}

#[test]
fn nfr9_the_free_space_told_is_what_the_hosts_disk_has_at_each_question() {
    const STEP: u64 = 32 << 20;
    let scratch = Scratch::alone("free");
    let folders = scratch.folders();
    let shared = scratch.0.join("shared");
    let (total, first) = folders.space(0, b"/").unwrap();
    assert_eq!(total, host_space(&shared).0);
    // Something else on the host takes room, with nobody told of it, until the host's own answer
    // is another one than at first. How much of it a host counts as taken is its own to say, and
    // other programs use the disk meanwhile, so the answer is held against the host's just before
    // and just after it. One that was kept is never between two that both lie past it.
    let (open, _) = folders.open(0, b"/word.txt", READ | WRITE).unwrap();
    let mut seen = Vec::new();
    let followed = (1..=32).any(|step| {
        folders.reserve(open, 0, step * STEP).unwrap();
        let before = host_space(&shared).1;
        let told = folders.space(0, b"/").unwrap().1;
        let after = host_space(&shared).1;
        seen.push((before, told, after));
        let moved = before.max(after) < first || before.min(after) > first;
        moved && (before.min(after)..=before.max(after)).contains(&told)
    });
    assert!(followed, "{first} bytes were free, then {seen:?}");
}

#[test]
fn nfr9_a_folders_disk_says_its_size_and_what_is_free() {
    let scratch = Scratch::new("disk");
    let (total, free) = dsx_files::folder::disk_space(&scratch.0).unwrap();
    assert_eq!(total, host_space(&scratch.0).0);
    assert!(free > 0 && free <= total, "{free} of {total}");
    assert!(dsx_files::folder::disk_space(&scratch.0.join("no such folder")).is_err());
}

#[test]
fn nfr9_bytes_that_are_cleared_take_no_room_on_the_disk() {
    const LONG: u64 = 8 << 20;
    let scratch = Scratch::new("clear");
    let folders = scratch.folders();
    let (open, _) = folders.open(0, b"/word.txt", READ | WRITE).unwrap();
    let written = folders.write(open, 0, &vec![7; LONG as usize]);
    assert_eq!(written, Ok(LONG as usize));
    folders.sync(open).unwrap();
    let before = on_disk(&scratch.0.join("shared/word.txt"));
    assert!(before >= LONG, "{before} bytes of the disk");
    folders.clear(open, 100, LONG - 200).unwrap();
    assert_eq!(folders.about(open).unwrap().size, LONG, "it is as long");
    for (at, value) in [
        (99, 7),
        (100, 0),
        (LONG / 2, 0),
        (LONG - 101, 0),
        (LONG - 100, 7),
    ] {
        let mut byte = [1];
        assert_eq!(folders.read(open, at, &mut byte), Ok(1));
        assert_eq!(byte[0], value, "at {at}");
    }
    let after = on_disk(&scratch.0.join("shared/word.txt"));
    assert!(after <= 256 << 10, "{after} bytes of the disk");
    let (reader, _) = folders.open(0, b"/word.txt", READ).unwrap();
    assert!(folders.clear(reader, 0, 1).is_err(), "only to be read");
}

#[test]
fn nfr9_the_holes_of_a_file_are_given_room_and_the_rest_stays() {
    const LONG: u64 = 4 << 20;
    const PAGE: usize = 4096;
    let scratch = Scratch::new("fill");
    let folders = scratch.folders();
    let (open, _) = folders.open(0, b"/word.txt", READ | WRITE).unwrap();
    folders.resize(open, LONG).unwrap();
    // The file may have holes from here on, and is one but for a page in its middle.
    folders.clear(open, 0, LONG).unwrap();
    assert_eq!(folders.write(open, LONG / 2, &[7; PAGE]), Ok(PAGE));
    folders.sync(open).unwrap();
    let path = scratch.0.join("shared/word.txt");
    assert!(on_disk(&path) <= 256 << 10, "{}", on_disk(&path));
    folders.close(open);
    // As the kernel has the file of a disk open: past the host's cache.
    let (open, _) = folders
        .open(0, b"/word.txt", READ | WRITE | DIRECT)
        .unwrap();
    folders.fill(open, 1 << 20, 2 << 20).unwrap();
    folders.sync(open).unwrap();
    let kept = on_disk(&path);
    assert!((2 << 20..3 << 20).contains(&kept), "{kept} bytes");
    folders.fill(open, 0, LONG).unwrap();
    folders.fill(open, 0, LONG).unwrap();
    folders.sync(open).unwrap();
    assert!(on_disk(&path) >= LONG, "{}", on_disk(&path));
    folders.close(open);
    let (open, about) = folders.open(0, b"/word.txt", READ).unwrap();
    assert_eq!(about.size, LONG);
    let mut bytes = vec![1; LONG as usize];
    assert_eq!(folders.read(open, 0, &mut bytes), Ok(LONG as usize));
    let middle = LONG as usize / 2;
    let is_as_it_was = |(at, byte): (usize, &u8)| {
        *byte
            == if (middle..middle + PAGE).contains(&at) {
                7
            } else {
                0
            }
    };
    assert!(bytes.iter().enumerate().all(is_as_it_was));
}

/// The kernel asks after a crash which parts of a file have no room yet.
#[test]
fn nfr9_the_holes_of_a_file_are_told() {
    const MIB: u64 = 1 << 20;
    let scratch = Scratch::new("holes");
    let folders = scratch.folders();
    let (open, _) = folders.open(0, b"/word.txt", READ | WRITE).unwrap();
    folders.resize(open, 4 * MIB).unwrap();
    folders.clear(open, 0, 4 * MIB).unwrap();
    folders.write(open, MIB, &vec![7; MIB as usize]).unwrap();
    folders.sync(open).unwrap();
    // Not up to the end of the file, where APFS keeps a block.
    assert_eq!(folders.hole(open, 0, 3 * MIB), Ok(0..MIB));
    assert_eq!(folders.hole(open, MIB, 2 * MIB), Ok(2 * MIB..3 * MIB));
    // Where all has room there is none: it is empty, at the end of what was asked about.
    assert_eq!(folders.hole(open, MIB, MIB), Ok(2 * MIB..2 * MIB));
    folders.write(open, 0, &vec![7; 4 * MIB as usize]).unwrap();
    folders.sync(open).unwrap();
    assert_eq!(folders.hole(open, 0, 4 * MIB), Ok(4 * MIB..4 * MIB));
    // What is past the end of the file has none either.
    assert_eq!(folders.hole(open, 0, 5 * MIB), Ok(4 * MIB..5 * MIB));
    assert_eq!(folders.hole(open, 5 * MIB, MIB), Ok(5 * MIB..6 * MIB));
}

/// A program that has room kept is told that its file takes it.
#[test]
fn nfr9_room_that_is_kept_and_not_written_is_no_hole() {
    const MIB: u64 = 1 << 20;
    for how in [READ | WRITE, READ | WRITE | OWN] {
        let scratch = Scratch::new("kept");
        let folders = scratch.folders();
        let (open, _) = folders.open(0, b"/word.txt", how).unwrap();
        let size = folders.look(0, b"/word.txt").unwrap().size;
        folders.reserve(open, size, 4 * MIB - size).unwrap();
        folders.sync(open).unwrap();
        assert_eq!(folders.hole(open, 0, 4 * MIB), Ok(4 * MIB..4 * MIB));
        // A hole in the middle is one still, with what is kept on both sides.
        folders.clear(open, MIB, MIB).unwrap();
        assert_eq!(folders.hole(open, 0, 4 * MIB), Ok(MIB..2 * MIB));
        assert_eq!(folders.hole(open, 2 * MIB, 2 * MIB), Ok(4 * MIB..4 * MIB));
        let mut bytes = [0; 14];
        assert_eq!(folders.read(open, 0, &mut bytes), Ok(14));
        assert_eq!(&bytes, b"from the host\n");
    }
}

/// The room a program had kept is there until the program gives it back itself, whatever is written and
/// cleared behind it.
#[test]
fn nfr9_kept_room_stays_before_every_write_and_every_hole() {
    const MIB: u64 = 1 << 20;
    let scratch = Scratch::new("stays");
    let folders = scratch.folders();
    let how = READ | WRITE | OWN;
    let (open, _) = folders.open(0, b"/word.txt", how).unwrap();
    folders.reserve(open, 14, 12 * MIB - 14).unwrap();
    folders.clear(open, MIB, MIB).unwrap();
    // It is known of a file that was closed meanwhile too.
    folders.close(open);
    let (open, _) = folders.open(0, b"/word.txt", how).unwrap();
    assert_eq!(folders.write(open, 3 * MIB + 5, b"three"), Ok(5));
    folders.clear(open, 5 * MIB, MIB).unwrap();
    assert_eq!(folders.write(open, 7 * MIB + 7, b"seven"), Ok(5));
    // Past the end a program may leave something out, and what is kept before it stays.
    folders.skip(open, 12 * MIB, 40 * MIB, 4096).unwrap();
    assert_eq!(folders.write(open, 40 * MIB, &Page([4; 4096]).0), Ok(4096));
    folders.sync(open).unwrap();
    let holes = [MIB..2 * MIB, 5 * MIB..6 * MIB, 12 * MIB..40 * MIB];
    let mut from = 0;
    for hole in holes {
        assert_eq!(folders.hole(open, from, 40 * MIB - from), Ok(hole.clone()));
        from = hole.end;
    }
    let whole = std::fs::read(scratch.0.join("shared/word.txt")).unwrap();
    let mut wanted = vec![0; 40 * MIB as usize];
    wanted[..14].copy_from_slice(b"from the host\n");
    wanted[3 * MIB as usize + 5..][..5].copy_from_slice(b"three");
    wanted[7 * MIB as usize + 7..][..5].copy_from_slice(b"seven");
    wanted.extend([4; 4096]);
    assert!(whole == wanted, "other bytes than were written");
}

/// The first thing left out of a file is after the room a program had kept in it.
#[test]
fn nfr9_kept_room_stays_as_a_file_gets_its_first_hole_past_its_end() {
    const MIB: u64 = 1 << 20;
    let scratch = Scratch::new("first");
    let folders = scratch.folders();
    let (open, _) = folders.open(0, b"/word.txt", READ | WRITE | OWN).unwrap();
    folders.reserve(open, 14, 4 * MIB - 14).unwrap();
    folders.skip(open, 4 * MIB, 40 * MIB, 4096).unwrap();
    assert_eq!(folders.write(open, 40 * MIB, &Page([4; 4096]).0), Ok(4096));
    folders.sync(open).unwrap();
    assert_eq!(folders.hole(open, 0, 40 * MIB), Ok(4 * MIB..40 * MIB));
    assert_eq!(folders.about(open).unwrap().size, 40 * MIB + 4096);
}

/// Another program writes its part of the file while one gives room back in another.
#[test]
fn nfr9_what_is_written_beside_a_clear_stays() {
    const MIB: u64 = 1 << 20;
    const PAGE: u64 = 4096;
    let scratch = Scratch::new("beside");
    let folders = scratch.folders();
    let (open, _) = folders.open(0, b"/word.txt", READ | WRITE | OWN).unwrap();
    folders.reserve(open, 14, 16 * MIB - 14).unwrap();
    let value = |at: u64| (at / PAGE) as u8 | 1;
    std::thread::scope(|scope| {
        for writer in 0..4 {
            let folders = &folders;
            scope.spawn(move || {
                // From the end on, so that each is before what was written.
                for page in (0..512).rev() {
                    let at = (8 + writer * 2) * MIB + page * PAGE;
                    let bytes = [value(at); PAGE as usize];
                    assert_eq!(folders.write(open, at, &bytes), Ok(bytes.len()));
                }
            });
        }
        for at in 1..7 {
            folders.clear(open, at * MIB, MIB / 2).unwrap();
        }
    });
    let mut from = 0;
    for at in 1..7 {
        let hole = at * MIB..at * MIB + MIB / 2;
        assert_eq!(folders.hole(open, from, 16 * MIB - from), Ok(hole.clone()));
        from = hole.end;
    }
    let whole = std::fs::read(scratch.0.join("shared/word.txt")).unwrap();
    for at in (8 * MIB..16 * MIB).step_by(PAGE as usize) {
        let page = &whole[at as usize..][..PAGE as usize];
        assert!(page.iter().all(|byte| *byte == value(at)), "at {at}");
    }
}

/// What a program wrote into its file as memory, far past what was written otherwise, is no room that is
/// only kept: no zeros go there.
#[cfg(windows)]
#[test]
fn nfr9_what_was_written_through_memory_stays_as_room_before_it_is_kept() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_WRITE, PAGE_READWRITE,
    };
    const MIB: u64 = 1 << 20;
    let scratch = Scratch::new("memory");
    let folders = scratch.folders();
    let (open, _) = folders.open(0, b"/word.txt", READ | WRITE | OWN).unwrap();
    folders.reserve(open, 14, 4 * MIB - 14).unwrap();
    let wrote = folders.with_file(open, |file| {
        // SAFETY: an open file of 4 MiB, a view of all of it that ends here, and a byte within it.
        unsafe {
            let file = file.as_raw_handle();
            let (whole, name) = (std::ptr::null(), std::ptr::null());
            let section = CreateFileMappingW(file, whole, PAGE_READWRITE, 0, 0, name);
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 0);
            assert!(!view.Value.is_null());
            view.Value.cast::<u8>().add(3 * MIB as usize).write(77);
            UnmapViewOfFile(view);
            CloseHandle(section);
        }
        Ok(())
    });
    wrote.unwrap();
    folders.clear(open, MIB, MIB).unwrap();
    assert_eq!(folders.write(open, 4 * MIB - 1, b"x"), Ok(1));
    let mut byte = [0];
    assert_eq!(folders.read(open, 3 * MIB, &mut byte), Ok(1));
    assert_eq!(byte, [77]);
    assert_eq!(folders.hole(open, 0, 4 * MIB), Ok(MIB..2 * MIB));
    assert_eq!(folders.hole(open, 2 * MIB, 2 * MIB), Ok(4 * MIB..4 * MIB));
}

/// A file of the guest that is the host's as it is goes through the host's cache. What is there alone so far
/// is no hole to be filled with zeros, and a cut gives its room back while the file is open.
#[test]
fn x_fr6_what_only_the_cache_has_of_a_file_stays_as_its_holes_are_filled() {
    const MIB: u64 = 1 << 20;
    let scratch = Scratch::new("cached");
    let folders = scratch.folders();
    let how = READ | WRITE | OWN;
    let (open, _) = folders.open(0, b"/word.txt", how).unwrap();
    folders.resize(open, 0).unwrap();
    // As the kernel writes far past the end: any bytes, at any place.
    folders.skip(open, 0, 4 * MIB, 3).unwrap();
    assert_eq!(folders.write(open, 4 * MIB, b"end"), Ok(3));
    assert_eq!(folders.about(open).unwrap().size, 4 * MIB + 3);
    assert_eq!(folders.write(open, MIB + 10, b"word"), Ok(4));
    folders.fill(open, MIB, 64 << 10).unwrap();
    folders.fill(open, 4 * MIB, 3).unwrap();
    let mut bytes = [1; 16];
    assert_eq!(folders.read(open, MIB, &mut bytes), Ok(16));
    assert_eq!(&bytes, b"\0\0\0\0\0\0\0\0\0\0word\0\0");
    assert_eq!(folders.read(open, 4 * MIB, &mut bytes), Ok(3));
    assert_eq!(&bytes[..3], b"end");
    folders.sync(open).unwrap();
    let path = scratch.0.join("shared/word.txt");
    assert!(on_disk(&path) <= 512 << 10, "{}", on_disk(&path));
    // The host has what was asked for, and nothing else: a program of it reads the file as it is.
    assert_eq!(
        std::fs::read(&path).unwrap()[MIB as usize + 10..][..4],
        *b"word"
    );
    folders.resize(open, 0).unwrap();
    let whole = vec![7; 4 * MIB as usize];
    assert_eq!(folders.write(open, 0, &whole), Ok(whole.len()));
    folders.sync(open).unwrap();
    assert!(room_of(&path) >= 4 * MIB);
    folders.resize(open, 5).unwrap();
    folders.sync(open).unwrap();
    assert!(room_of(&path) <= 64 << 10, "{}", room_of(&path));
    assert_eq!(std::fs::read(&path).unwrap(), [7; 5]);
    assert_eq!(
        folders.open(0, b"/word.txt", READ | OWN),
        Err(errno::EINVAL)
    );
}

/// A page that begins where a direct write asks for it.
#[repr(align(4096))]
struct Page([u8; 4096]);

/// APFS has all that is near a write written as zeros when the file has no block after it.
#[test]
fn nfr9_what_is_written_in_a_hole_takes_its_own_room_only() {
    const MIB: u64 = 1 << 20;
    let scratch = Scratch::new("hole");
    let folders = scratch.folders();
    let (open, _) = folders
        .open(0, b"/word.txt", READ | WRITE | DIRECT)
        .unwrap();
    let path = scratch.0.join("shared/word.txt");
    let few = |what: &str| {
        folders.sync(open).unwrap();
        let taken = on_disk(&path);
        assert!(taken <= 512 << 10, "{what}: {taken} bytes of the disk");
    };
    let put = |at: u64| {
        let page = Page([(at / MIB) as u8; 4096]);
        assert_eq!(folders.write(open, at, &page.0), Ok(4096));
    };
    folders.resize(open, 4 * MIB).unwrap();
    // On Windows a file may have holes once a part of it is cleared.
    folders.clear(open, 0, 4 * MIB).unwrap();
    put(2 * MIB);
    few("a page in a file of 4 MiB");
    put(MIB);
    put(3 * MIB);
    few("one on either side of it");
    folders.resize(open, 12 * MIB).unwrap();
    put(8 * MIB);
    few("one where the file grew");
    folders.clear(open, 6 * MIB, 6 * MIB).unwrap();
    put(9 * MIB);
    few("one where the file was cleared to its end");
    assert_eq!(folders.about(open).unwrap().size, 12 * MIB);
    let mut page = Page([1; 4096]);
    for (at, value) in [
        (0, 0),
        (1, 1),
        (2, 2),
        (3, 3),
        (4, 0),
        (8, 0),
        (9, 9),
        (11, 0),
    ] {
        assert_eq!(folders.read(open, at * MIB, &mut page.0), Ok(4096));
        assert!(page.0.iter().all(|&byte| byte == value), "at {at} MiB");
    }
}

/// What a program writes past the end of its file, as the kernel has the host write it.
#[test]
fn nfr9_what_is_left_out_before_a_write_past_the_end_takes_no_room() {
    const MIB: u64 = 1 << 20;
    let scratch = Scratch::new("gap");
    let folders = scratch.folders();
    let (open, _) = folders
        .open(0, b"/word.txt", READ | WRITE | DIRECT)
        .unwrap();
    let path = scratch.0.join("shared/word.txt");
    folders.resize(open, 0).unwrap();
    let put = |from: u64, at: u64| {
        folders.skip(open, from, at, 4096).unwrap();
        let page = Page([(at / MIB) as u8 + 1; 4096]);
        assert_eq!(folders.write(open, at, &page.0), Ok(4096));
    };
    let few = |what: &str| {
        folders.sync(open).unwrap();
        let taken = on_disk(&path);
        assert!(taken <= 512 << 10, "{what}: {taken} bytes of the disk");
    };
    put(0, 0);
    put(4096, 4 * MIB);
    few("a page after 4 MiB of nothing");
    put(4 * MIB + 4096, 40 * MIB);
    few("one after 36 MiB more");
    // What was left out is written later, as a file that comes in parts is.
    let page = Page([99; 4096]);
    assert_eq!(folders.write(open, 20 * MIB, &page.0), Ok(4096));
    few("one in what was left out");
    assert_eq!(folders.about(open).unwrap().size, 40 * MIB + 4096);
    let mut read = Page([1; 4096]);
    for (at, value) in [(0, 1), (2, 0), (4, 5), (12, 0), (20, 99), (30, 0), (40, 41)] {
        assert_eq!(folders.read(open, at * MIB, &mut read.0), Ok(4096));
        assert!(read.0.iter().all(|&byte| byte == value), "at {at} MiB");
    }
}

/// The host finds room for a file that may have holes in another way than for others, so only one that
/// has some is one, and a file that is emptied for another use is none.
#[cfg(windows)]
#[test]
fn nfr9_only_a_file_with_something_left_out_is_one_with_holes() {
    use std::os::windows::fs::MetadataExt;
    const SPARSE: u32 = 0x200;
    let scratch = Scratch::new("plain");
    let folders = scratch.folders();
    let (open, _) = folders
        .open(0, b"/word.txt", READ | WRITE | DIRECT)
        .unwrap();
    let path = scratch.0.join("shared/word.txt");
    let has_holes = || path.metadata().unwrap().file_attributes() & SPARSE != 0;
    folders.resize(open, 0).unwrap();
    let put = |from: u64, at: u64| {
        folders.skip(open, from, at, 4096).unwrap();
        assert_eq!(folders.write(open, at, &Page([7; 4096]).0), Ok(4096));
    };
    put(0, 0);
    // Less than the host would leave out, as before the hashes of an app's file.
    put(4096, 64 << 10);
    assert!(!has_holes());
    put(68 << 10, 1 << 20);
    assert!(has_holes());
    folders.resize(open, 0).unwrap();
    assert!(!has_holes());
    put(0, 1 << 20);
    assert!(has_holes());
    folders.sync(open).unwrap();
    assert!(on_disk(&path) <= 128 << 10);
}

/// The room on the disk that is the file's, also after its end.
#[cfg(windows)]
fn room_of(path: &Path) -> u64 {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileStandardInfo, GetFileInformationByHandleEx, FILE_STANDARD_INFO,
    };
    let file = std::fs::File::open(path).unwrap();
    let mut about = FILE_STANDARD_INFO::default();
    // SAFETY: an open handle and a structure of the size given, which the call fills.
    let known = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&raw mut about).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    assert_ne!(known, 0, "{}", std::io::Error::last_os_error());
    about.AllocationSize as u64
}

#[cfg(not(windows))]
fn room_of(path: &Path) -> u64 {
    on_disk(path)
}

/// A program may keep a file open that it cut, and another write into the room meanwhile.
#[test]
fn nfr9_the_room_of_what_is_cut_off_comes_back_while_the_file_is_open() {
    const LONG: u64 = 4 << 20;
    let scratch = Scratch::new("cut");
    let folders = scratch.folders();
    let (open, _) = folders
        .open(0, b"/word.txt", READ | WRITE | DIRECT)
        .unwrap();
    let path = scratch.0.join("shared/word.txt");
    // Nothing is left of it, a page, and more than a piece.
    for size in [0, 4096, 100 << 10] {
        folders.resize(open, 0).unwrap();
        for at in (0..LONG).step_by(4096) {
            assert_eq!(folders.write(open, at, &Page([7; 4096]).0), Ok(4096));
        }
        folders.sync(open).unwrap();
        assert!(room_of(&path) >= LONG);
        folders.resize(open, size).unwrap();
        folders.sync(open).unwrap();
        let room = room_of(&path);
        assert!(room <= size + (64 << 10), "{room} bytes for {size}");
        let left = std::fs::read(&path).unwrap();
        assert_eq!(left.len() as u64, size);
        assert!(left.iter().all(|&byte| byte == 7));
    }
}

#[test]
fn nfr9_what_small_clears_leave_of_a_piece_comes_back_once_the_whole_of_it_is_cleared() {
    const PAGE: u64 = 4096;
    const LONG: u64 = 1 << 20;
    let scratch = Scratch::new("pieces");
    let folders = scratch.folders();
    let (open, _) = folders.open(0, b"/word.txt", READ | WRITE).unwrap();
    let written = folders.write(open, 0, &vec![7; LONG as usize]);
    assert_eq!(written, Ok(LONG as usize));
    // The end of the file is not among them: a host may keep its last block.
    let mut piece = 0;
    for at in (0..LONG / 2).step_by(PAGE as usize) {
        piece = folders.clear(open, at, PAGE).unwrap();
    }
    if piece > 0 {
        assert!(piece.is_power_of_two() && piece <= 64 << 10, "{piece}");
        for at in (0..LONG / 2).step_by(piece as usize) {
            assert_eq!(folders.clear(open, at, piece), Ok(piece));
        }
    }
    folders.sync(open).unwrap();
    let after = on_disk(&scratch.0.join("shared/word.txt"));
    assert!(after <= LONG / 2 + (64 << 10), "{after} bytes of the disk");
}

#[test]
fn nfr9_a_clear_past_the_end_leaves_the_file_as_long_as_it_was() {
    const PAGE: usize = 4096;
    let scratch = Scratch::new("past");
    let folders = scratch.folders();
    let (open, _) = folders
        .open(0, b"/word.txt", READ | WRITE | DIRECT)
        .unwrap();
    // An end that is a page's, one within a page, and one in the page the clear begins in.
    for (size, at) in [
        (4 * PAGE, PAGE),
        (3 * PAGE + 512, PAGE),
        (PAGE + 512, PAGE),
        (4 * PAGE, 3 * PAGE),
    ] {
        folders.resize(open, 0).unwrap();
        for place in 0..size.div_ceil(PAGE) {
            let at = (place * PAGE) as u64;
            assert_eq!(folders.write(open, at, &Page([7; PAGE]).0), Ok(PAGE));
        }
        folders.resize(open, size as u64).unwrap();
        folders.clear(open, at as u64, 64 * PAGE as u64).unwrap();
        // Ones that begin where the file ends, and after it.
        for from in [size.next_multiple_of(PAGE), 8 * PAGE] {
            folders.clear(open, from as u64, 2 * PAGE as u64).unwrap();
        }
        folders.sync(open).unwrap();
        assert_eq!(folders.about(open).unwrap().size, size as u64);
        let bytes = std::fs::read(scratch.0.join("shared/word.txt")).unwrap();
        assert_eq!(bytes.len(), size);
        assert!(bytes[..at].iter().all(|&byte| byte == 7), "{size} {at}");
        assert!(bytes[at..].iter().all(|&byte| byte == 0), "{size} {at}");
    }
}

#[test]
fn fr51_a_file_opened_direct_goes_past_the_host_cache() {
    const PAGE: usize = 4096;
    let scratch = Scratch::new("direct");
    let folders = scratch.folders();
    folders.make(0, b"/contents", FILE).unwrap();
    let (open, _) = folders
        .open(0, b"/contents", READ | WRITE | DIRECT)
        .unwrap();

    // Room that begins at a multiple of a page, as the kernel's pages do.
    let mut room = vec![0u8; 3 * PAGE];
    let skip = room.as_ptr().align_offset(PAGE);
    let page = &mut room[skip..skip + 2 * PAGE];
    page.fill(0x5a);
    assert_eq!(folders.write(open, PAGE as u64, &page[..PAGE]), Ok(PAGE));
    folders.sync(open).unwrap();
    page.fill(0);
    assert_eq!(folders.read(open, PAGE as u64, &mut page[..PAGE]), Ok(PAGE));
    assert!(page[..PAGE].iter().all(|&byte| byte == 0x5a));
    let on_host = std::fs::read(scratch.0.join("shared/contents")).unwrap();
    assert_eq!(on_host.len(), 2 * PAGE);
    assert!(on_host[..PAGE].iter().all(|&byte| byte == 0));

    // The host's cache is not between: it takes only whole sectors at their places, which a
    // file read through the cache would take at any place. (Where in memory the bytes go is
    // not checked: Linux takes any place a disk's controller can reach, one byte apart on
    // some, and the kernel's pages begin at a page anyway.)
    assert!(
        folders.write(open, 1, &page[..PAGE]).is_err(),
        "a write at byte 1"
    );
    assert!(
        folders.write(open, 0, &page[..100]).is_err(),
        "a write of 100 bytes"
    );
}

/// The guest's data is written through the host's cache where a write is of a part of a page, and
/// read past it: a read has what was just written, without a sync, and the other way round.
#[test]
fn fr51_a_file_open_both_ways_holds_the_same_bytes() {
    const PAGE: usize = 4096;
    let scratch = Scratch::new("both-ways");
    let folders = scratch.folders();
    folders.make(0, b"/contents", FILE).unwrap();
    let (direct, _) = folders
        .open(0, b"/contents", READ | WRITE | DIRECT)
        .unwrap();
    let (cached, _) = folders.open(0, b"/contents", READ | WRITE).unwrap();
    let mut room = vec![0u8; 3 * PAGE];
    let skip = room.as_ptr().align_offset(PAGE);
    let page = &mut room[skip..skip + PAGE];
    for turn in 0..32u8 {
        let at = u64::from(turn % 3) * PAGE as u64;
        for (from, to, value) in [
            (cached, direct, 2 * turn + 1),
            (direct, cached, 2 * turn + 2),
        ] {
            page.fill(value);
            assert_eq!(folders.write(from, at, page), Ok(PAGE));
            page.fill(0);
            assert_eq!(folders.read(to, at, page), Ok(PAGE));
            assert!(page.iter().all(|&byte| byte == value), "turn {turn}");
        }
    }
    // A sync of the one through the cache has everything on the disk, and closing it keeps it.
    page.fill(0x77);
    assert_eq!(folders.write(cached, 0, page), Ok(PAGE));
    folders.sync(cached).unwrap();
    folders.close(cached);
    page.fill(0);
    assert_eq!(folders.read(direct, 0, page), Ok(PAGE));
    assert!(page.iter().all(|&byte| byte == 0x77));
}

/// How many bytes of the disk the file has.
#[cfg(windows)]
fn on_disk(path: &Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetCompressedFileSizeW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut high = 0;
    // SAFETY: a path with its zero, and a number the call fills.
    let low = unsafe { GetCompressedFileSizeW(wide.as_ptr(), &mut high) };
    u64::from(high) << 32 | u64::from(low)
}

#[cfg(not(windows))]
fn on_disk(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    path.metadata().unwrap().blocks() * 512
}

/// A link to the folder `to`. On Windows a junction, which needs no right of its own.
fn link(to: &Path, at: &Path) {
    #[cfg(windows)]
    {
        // The command takes a `/` for the beginning of an option.
        let [at, to] = [at, to].map(|path| path.components().collect::<PathBuf>());
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([at, to])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(to, at).unwrap();
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn x_fr21_the_hosts_drives_are_listed_when_asked() {
    let folders = Folders::new(&[("mnt".into(), dsx_files::folder::EVERY_DRIVE.into())]).unwrap();
    let mnt = folders.find("mnt").unwrap();
    let root = folders.look(mnt, b"/").unwrap();
    assert_eq!((root.kind, root.read_only), (FOLDER, 1));
    let (open, _) = folders.open(mnt, b"/", READ).unwrap();
    let drives = names(&folders, open, 4096);
    assert!(!drives.is_empty());
    // Each is a folder with an id of its own, and says how large its own disk is.
    for (name, id, kind) in &drives {
        let path = format!("/{name}");
        let about = folders.look(mnt, path.as_bytes()).unwrap();
        assert_eq!((about.id, about.kind), (*id, *kind));
        assert_eq!(*kind, FOLDER);
        assert!(folders.space(mnt, path.as_bytes()).unwrap().0 > 0);
    }
    folders.close(open);

    // The guest makes no drive and names none.
    assert_eq!(folders.make(mnt, b"/new", FOLDER), Err(errno::EACCES));
    assert_eq!(folders.remove(mnt, b"/new", FOLDER), Err(errno::EACCES));
    assert_eq!(folders.look(mnt, b"/no-such-drive"), Err(errno::ENOENT));
}

#[cfg(windows)]
#[test]
fn x_fr21_a_file_is_reached_through_its_drive() {
    let scratch = Scratch::new("drive");
    let file = scratch.0.join("shared/word.txt");
    let text = file.to_str().unwrap();
    let path = format!(
        "/{}{}",
        text[..1].to_lowercase(),
        text[2..].replace('\\', "/")
    );
    let folders = Folders::new(&[("mnt".into(), dsx_files::folder::EVERY_DRIVE.into())]).unwrap();
    let (open, about) = folders.open(0, path.as_bytes(), READ | WRITE).unwrap();
    assert_eq!(folders.about(open), Ok(about));
    assert_eq!(folders.write(open, END, b"and the guest\n"), Ok(14));
    folders.close(open);
    let whole = std::fs::read(&file).unwrap();
    assert!(whole.ends_with(b"and the guest\n"));
}

/// What the host itself says at this moment of the volume `folder` is on: its size and what of
/// it is free.
#[cfg(windows)]
fn host_space(folder: &Path) -> (u64, u64) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let (mut free, mut total) = (0, 0);
    // SAFETY: a path with its zero, and two numbers the call fills.
    let done =
        unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) };
    assert_ne!(done, 0, "{}", std::io::Error::last_os_error());
    (total, free)
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
fn host_space(folder: &Path) -> (u64, u64) {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes()).unwrap();
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut space: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a path with its zero, and a structure the call fills.
    assert_eq!(unsafe { libc::statvfs(path.as_ptr(), &mut space) }, 0);
    let unit = space.f_frsize as u64;
    (space.f_blocks as u64 * unit, space.f_bavail as u64 * unit)
}

/// Memory of whole pages, each apart from the others.
#[repr(C, align(4096))]
struct Pages([u8; 3 * 4096]);

#[test]
fn x_nfr7_one_read_fills_several_places() {
    let scratch = Scratch::new("parts");
    let folders = scratch.folders();
    let bytes: Vec<u8> = (0..5 * 4096 + 100).map(|at| (at / 7) as u8).collect();
    let (open, _) = folders.open(0, b"/word.txt", READ | WRITE).unwrap();
    assert_eq!(folders.write(open, 0, &bytes), Ok(bytes.len()));
    // Past the cache is what the disk has.
    folders.sync(open).unwrap();
    for how in [READ, READ | DIRECT] {
        let (read, about) = folders.open(0, b"/word.txt", how).unwrap();
        assert_eq!(about.size, bytes.len() as u64);
        let (mut first, mut second) = (Pages([1; 3 * 4096]), Pages([1; 3 * 4096]));
        // The later part of the file goes to the place that comes first.
        let got = folders.read_parts(
            read,
            4096,
            &mut [
                IoSliceMut::new(&mut second.0[4096..]),
                IoSliceMut::new(&mut first.0[..4096]),
            ],
        );
        assert_eq!(got, Ok(3 * 4096), "{how}");
        assert_eq!(second.0[4096..], bytes[4096..3 * 4096], "{how}");
        assert_eq!(first.0[..4096], bytes[3 * 4096..4 * 4096], "{how}");
        assert!(second.0[..4096].iter().all(|byte| *byte == 1), "{how}");
        // The file ends in the last page.
        let got = folders.read_parts(read, 4 * 4096, &mut [IoSliceMut::new(&mut first.0)]);
        assert_eq!(got, Ok(4096 + 100), "{how}");
        assert_eq!(first.0[..4096 + 100], bytes[4 * 4096..], "{how}");
        assert_eq!(folders.read(read, 4 * 4096, &mut first.0), Ok(4096 + 100));
        let got = folders.read_parts(read, 8 * 4096, &mut [IoSliceMut::new(&mut first.0)]);
        assert_eq!(got, Ok(0), "{how}");
        assert!(folders.write(read, 0, &bytes[..4096]).is_err(), "{how}");
        folders.close(read);
    }
    let (read, _) = folders.open(0, b"/word.txt", READ | DIRECT).unwrap();
    let mut pages = Pages([1; 3 * 4096]);
    assert_eq!(
        folders.read(read, 100, &mut pages.0[..4096]),
        Err(errno::EINVAL)
    );
    assert_eq!(
        folders.read(read, 0, &mut pages.0[..100]),
        Err(errno::EINVAL)
    );
    folders.close(read);
    folders.close(open);
}

/// The shared folder of `scratch` as a guest of Linux has it, with links and every name.
fn with_links(scratch: &Scratch) -> Folders {
    let folders = scratch.folders();
    folders.show_links(0, b"/mnt").unwrap();
    folders
}

#[test]
fn x_fr21_a_link_is_one_for_the_guest_and_its_text_stays() {
    let scratch = Scratch::new("links");
    let folders = with_links(&scratch);
    // To a file, to a folder, up and down again, through another link, to what is not there, to a place of
    // the guest's alone, and to texts that a path of Windows would read otherwise.
    let texts = [
        "word.txt",
        "inner",
        "./inner/deep.txt",
        "inner/../word.txt",
        "l1/deep.txt",
        "missing",
        "/proc/self/exe",
        "../../../etc/passwd",
        "inner/",
        "a:b\\c",
        "../shared/word.txt",
    ];
    for (n, text) in texts.iter().enumerate() {
        let path = format!("/l{n}");
        let made = folders.make_link(0, path.as_bytes(), text.as_bytes());
        let made = made.unwrap_or_else(|why| panic!("{text}: {why}"));
        assert_eq!((made.kind, made.size), (LINK, text.len() as u64), "{text}");
        let found = folders.look(0, path.as_bytes()).unwrap();
        assert_eq!(
            (found.kind, found.size, found.id),
            (LINK, made.size, made.id)
        );
        assert_eq!(folders.link_text(0, path.as_bytes()).unwrap(), *text);
        // The guest follows it itself.
        assert_eq!(
            folders.open(0, path.as_bytes(), READ).err(),
            Some(errno::ENOENT)
        );
    }
    let again = folders.make_link(0, b"/l0", b"other");
    assert_eq!(again, Err(errno::EEXIST));
    assert_eq!(folders.link_text(0, b"/word.txt"), Err(errno::EINVAL));

    let (root, _) = folders.open(0, b"/", READ).unwrap();
    let listed = names(&folders, root, 4096);
    folders.close(root);
    let mut wanted: Vec<_> = (0..texts.len()).map(|n| (format!("l{n}"), LINK)).collect();
    wanted.extend([("inner".to_owned(), FOLDER), ("word.txt".to_owned(), FILE)]);
    wanted.sort();
    // Each once, and neither the folder itself nor the one above it.
    let listed: Vec<_> = (listed.into_iter())
        .map(|(name, _, kind)| (name, kind))
        .collect();
    assert_eq!(listed, wanted);

    // A time that is set is the link's.
    let times = |path: &[u8]| folders.look(0, path).unwrap().changed;
    let before = times(b"/word.txt");
    let link = folders.look(0, b"/l0").unwrap();
    let then = 1_000_000_000_000_000_000;
    folders
        .set_times(0, b"/l0", link.id, None, Some(then))
        .unwrap();
    assert_eq!((times(b"/l0"), times(b"/word.txt")), (then, before));

    // It takes another name, also that of a link to a folder, and goes. What it leads to stays.
    folders.rename(0, b"/l0", b"/l1", true).unwrap();
    assert_eq!(folders.link_text(0, b"/l1").unwrap(), "word.txt");
    assert_eq!(folders.look(0, b"/l0"), Err(errno::ENOENT));
    folders.make_link(0, b"/to-folder", b"inner").unwrap();
    for path in ["/l1", "/l2", "/to-folder"] {
        folders.remove(0, path.as_bytes(), LINK).unwrap();
        assert_eq!(folders.look(0, path.as_bytes()), Err(errno::ENOENT));
    }
    assert!(folders.remove(0, b"/word.txt", FOLDER).is_err());
    assert_eq!(folders.look(0, b"/inner/deep.txt").unwrap().size, 4);
    assert_eq!(folders.look(0, b"/word.txt").unwrap().size, 14);
}

#[test]
fn x_fr21_no_path_leaves_the_folder_through_a_link() {
    let scratch = Scratch::new("links-out");
    let folders = with_links(&scratch);
    link(&scratch.0, &scratch.0.join("shared").join("out"));
    // The guest reads where it leads, and goes there in what it has itself.
    assert_eq!(folders.look(0, b"/out").unwrap().kind, LINK);
    assert!(folders.link_text(0, b"/out").unwrap().starts_with('/'));
    let path = b"/out/secret.txt";
    assert_eq!(folders.look(0, path), Err(errno::EACCES));
    assert_eq!(folders.link_text(0, path), Err(errno::EACCES));
    for path in ["/out/secret.txt", "/out/new"] {
        let path = path.as_bytes();
        assert_eq!(folders.make(0, path, FILE), Err(errno::EACCES));
        assert_eq!(folders.make_link(0, path, b"x"), Err(errno::EACCES));
        assert_eq!(folders.link(0, b"/word.txt", path), Err(errno::EACCES));
        assert_eq!(folders.link(0, path, b"/got"), Err(errno::EACCES));
        assert_eq!(folders.remove(0, path, LINK), Err(errno::EACCES));
    }
    assert_eq!(std::fs::read_dir(&scratch.0).unwrap().count(), 2);
    // It goes as the link that it is.
    folders.remove(0, b"/out", LINK).unwrap();
    assert!(scratch.0.join("secret.txt").is_file());
}

#[test]
fn x_fr21_a_file_has_a_second_name() {
    let scratch = Scratch::new("second-name");
    let folders = with_links(&scratch);
    folders.link(0, b"/word.txt", b"/inner/also").unwrap();
    let [first, second] = [&b"/word.txt"[..], b"/inner/also"].map(|path| folders.look(0, path));
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!((first.id, first.links), (second.id, 2));
    assert_eq!(
        folders.link(0, b"/word.txt", b"/inner/also"),
        Err(errno::EEXIST)
    );
    assert_eq!(folders.link(0, b"/none", b"/new"), Err(errno::ENOENT));
    folders.remove(0, b"/word.txt", FILE).unwrap();
    let left = folders.look(0, b"/inner/also").unwrap();
    assert_eq!((left.id, left.links, left.size), (first.id, 1, 14));
    // Of a link it is the link that has it.
    folders.make_link(0, b"/link", b"nowhere").unwrap();
    folders.link(0, b"/link", b"/link2").unwrap();
    assert_eq!(folders.link_text(0, b"/link2").unwrap(), "nowhere");
}

#[test]
fn x_fr21_a_guest_of_linux_has_every_name_that_linux_takes() {
    let scratch = Scratch::new("every-name");
    let folders = with_links(&scratch);
    let long = "a".repeat(256);
    for name in ["", ".", "..", &long] {
        let path = format!("/inner/{name}");
        assert!(folders.make(0, path.as_bytes(), FILE).is_err(), "{name:?}");
    }
    let wanted = [
        "aux.c",
        "NUL",
        "a:b",
        "a?*b",
        "back\\slash",
        "dot.",
        "space ",
        "new\nline",
        "<\"|>",
    ];
    for name in wanted {
        let path = format!("/inner/{name}");
        folders.make(0, path.as_bytes(), FILE).unwrap();
        let (open, _) = folders.open(0, path.as_bytes(), READ | WRITE).unwrap();
        assert_eq!(
            folders.write(open, 0, name.as_bytes()),
            Ok(name.len()),
            "{name:?}"
        );
        folders.close(open);
        assert_eq!(folders.is_spelled(0, path.as_bytes()), Ok(true), "{name:?}");
    }
    let (open, _) = folders.open(0, b"/inner", READ).unwrap();
    let listed = names(&folders, open, 4096);
    folders.close(open);
    // And the one that was there.
    assert_eq!(listed.len(), wanted.len() + 1, "{listed:?}");
    for name in wanted {
        assert!(listed.iter().any(|(found, ..)| found == name), "{name:?}");
        let path = format!("/inner/{name}");
        assert_eq!(
            folders.look(0, path.as_bytes()).unwrap().size,
            name.len() as u64
        );
        folders.remove(0, path.as_bytes(), FILE).unwrap();
    }
    assert_eq!(
        std::fs::read_dir(scratch.0.join("shared/inner"))
            .unwrap()
            .count(),
        1
    );
}

/// A folder that nobody asked the links of is as before: no link is made there, and one leads on.
#[test]
fn fr29_a_guest_without_links_makes_none() {
    let scratch = Scratch::new("no-links");
    let folders = scratch.folders();
    assert_eq!(
        folders.make_link(0, b"/link", b"word.txt"),
        Err(errno::EPERM)
    );
    assert_eq!(folders.link(0, b"/word.txt", b"/also"), Err(errno::EPERM));
    link(
        &scratch.0.join("shared/inner"),
        &scratch.0.join("shared").join("in"),
    );
    assert_eq!(folders.look(0, b"/in").unwrap().kind, FOLDER);
    assert_eq!(folders.show_links(0, b"/mnt"), Ok(()));
    assert_eq!(folders.show_links(0, b"/media"), Err(errno::EBUSY));
}

/// A program of Windows follows the links that it can, whatever made them: one in developer mode, or that
/// an administrator runs.
#[cfg(windows)]
#[test]
fn x_fr21_windows_follows_a_link_of_the_guests_where_it_lets_one_be_made() {
    use std::os::windows::fs::symlink_file;
    let scratch = Scratch::new("windows-links");
    let shared = scratch.0.join("shared");
    let folders = with_links(&scratch);
    let may = symlink_file("inner\\deep.txt", shared.join("theirs")).is_ok();
    println!("a program may make links of Windows here: {may}");
    folders.make_link(0, b"/ours", b"inner/deep.txt").unwrap();
    folders.make_link(0, b"/folder", b"inner").unwrap();
    if may {
        assert_eq!(folders.link_text(0, b"/theirs").unwrap(), "inner/deep.txt");
        assert_eq!(std::fs::read(shared.join("ours")).unwrap(), b"deep");
        assert_eq!(
            std::fs::read(shared.join("folder/deep.txt")).unwrap(),
            b"deep"
        );
    }
    // A junction that stays in the folder is reached without the host's drives.
    link(&shared.join("inner"), &shared.join("junction"));
    assert_eq!(folders.link_text(0, b"/junction").unwrap(), "inner");
    assert_eq!(folders.look(0, b"/junction").unwrap().size, 5);
}
