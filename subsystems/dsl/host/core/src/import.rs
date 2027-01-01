//! Makes a distribution of a tarball: one that `dsl export` or WSL wrote, or any other of a whole user
//! space with systemd. A publisher's own, a `.wsl` file, is installed as its publisher says
//! ([`crate::publisher`]).
//!
//! The tarball is not trusted. It is only read into the disk that the guest later mounts, by
//! [`crate::image`], and no name in it ever becomes a file of the host's.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read};
use std::path::Path;

use dsx_base::own_folder;
use dsx_files::file_write::replace_on_disk;
use dsx_files::safe_paths::is_device_name;

use crate::image::stores::{Side, Split};
use crate::image::{erofs, tar, wrong};
use crate::install::{self, size, Host};
use crate::kernel::{OLD_DISK_FILE, SYSTEM_FILE, TURNED_ON_FILE};
use crate::{blank_disk, data_files, first_user, layout, place, publisher};

/// The longest name: a disk's name in the guest is at most 31 characters, and begins with what the disk
/// is for.
const LONGEST: usize = 24;

/// What a distribution needs of its own to start.
const NEEDS: [(&[u8], &str); 1] = [(b"/sbin/init", "systemd as /sbin/init")];

/// Whether a distribution of the user's may be called `name`: it is a folder on every host, a disk and a
/// group of processes in the guest, and a word of the kernel's command line.
pub fn check_name(name: &str) -> Result<(), String> {
    let refused = |why: &str| Err(format!("a distribution cannot be called {name:?}: {why}"));
    if name.is_empty() || name.len() > LONGEST {
        return refused(&format!("a name has 1 to {LONGEST} characters"));
    }
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    if !name.chars().all(is_plain) || !name.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return refused(
            "a name has letters, digits, `.`, `-` and `_`, and begins with a letter or a digit",
        );
    }
    let lower = name.to_ascii_lowercase();
    if name.ends_with('.') || lower.ends_with(layout::PLACE) {
        return refused("it has an end that DSL or the computer uses");
    }
    let first = lower.split('.').next().unwrap_or_default();
    if is_device_name(first) {
        return refused("Windows has a device of that name");
    }
    // Files of the folder in which the guest's kernel has the groups of processes.
    let groups = [
        "cgroup", "cpu", "cpuset", "dmem", "hugetlb", "io", "irq", "memory", "misc", "pids", "rdma",
    ];
    if name.contains('.') && groups.contains(&first) {
        return refused("the guest's kernel has a file of that name");
    }
    Ok(())
}

/// Makes the distribution `name` of the tarball `from`, which is `length` bytes long where that is known,
/// in the user's state or in the folder `location`.
pub fn import(
    state: &Path,
    name: &str,
    from: &mut dyn Read,
    length: Option<u64>,
    location: Option<&Path>,
    host: &mut dyn Host,
) -> Result<(), String> {
    take(state, name, from, length, location, host, false)
}

/// As [`import`], of a tarball that a publisher made to be installed: what it says of the distribution holds,
/// and the first opening makes its user.
pub fn install(
    state: &Path,
    name: &str,
    from: &mut dyn Read,
    length: Option<u64>,
    location: Option<&Path>,
    host: &mut dyn Host,
) -> Result<(), String> {
    take(state, name, from, length, location, host, true)
}

fn take(
    state: &Path,
    name: &str,
    from: &mut dyn Read,
    length: Option<u64>,
    location: Option<&Path>,
    host: &mut dyn Host,
    of_publisher: bool,
) -> Result<(), String> {
    check_name(name)?;
    let _change = install::change(state)?;
    let mut installed = install::installed_now(state)?;
    installed.add_own(name).map_err(|why| why.to_string())?;
    let location = location.map(|folder| place::chosen(state, folder));
    let location = location.transpose()?;
    let folder = install::there(location.as_deref().unwrap_or(state));
    let room = host
        .room(folder)
        .map_err(|why| format!("{}: {why}", folder.display()))?;
    // Unpacked it is no smaller.
    if length.is_some_and(|length| room < length) {
        return Err(format!(
            "{name} needs at least {} of free space where {} is, and there is {}",
            size(length.unwrap_or_default()),
            folder.display(),
            size(room)
        ));
    }
    host.say(&format!("making the disk of {name}"));
    let (mut off, mut wrong) = (Vec::new(), Vec::new());
    let fill = |new: &Path| {
        if of_publisher {
            wrong = make_published(from, new)?;
            return Ok(());
        }
        off = make(from, new)?.off;
        first_user::is_imported(new)
    };
    install::add(state, &installed, name, location.as_deref(), fill)?;
    for why in wrong {
        host.say(&format!("{name} is installed without something: {why}"));
    }
    if !off.is_empty() {
        host.say(&format!(
            "these services of {name} are off until you turn them on in it with \
             `systemctl enable`: {}",
            off.join(", ")
        ));
    }
    Ok(())
}

/// Fills a distribution's folder from its publisher's tarball. Gives what of the publisher's words was left out.
pub(crate) fn make_published(from: &mut dyn Read, new: &Path) -> io::Result<Vec<String>> {
    let Some(found) = make(from, new)?.publisher else {
        return Ok(Vec::new());
    };
    publisher::keep(new, &found)?;
    Ok(found.wrong)
}

/// The name that the tarball `from` says that a distribution made of it has.
pub fn name_of(from: &mut dyn Read) -> io::Result<Option<String>> {
    publisher::name_in(&mut *unpacked(BufReader::with_capacity(1 << 20, from))?)
}

struct Made {
    /// The names of the services that the tarball has turned on, when it does not say which of them the user
    /// did.
    off: Vec<String>,
    publisher: Option<publisher::Found>,
}

/// Fills a distribution's folder.
fn make(from: &mut dyn Read, new: &Path) -> io::Result<Made> {
    let system = new.join(layout::SYSTEM);
    std::fs::create_dir(&system)?;
    // What container engines kept in it goes to the user's files at the first start, as an old disk does.
    let old = new.join(layout::OLD_DATA);
    own_folder::make(&old)?;
    let places = [system.join(SYSTEM_FILE), old.join(OLD_DISK_FILE)];
    let disk = blank_disk::begin(&places[0])?;
    let old_disk = blank_disk::begin(&places[1])?;
    let side = |disk, place| -> io::Result<_> {
        Ok(Side {
            disk: erofs::Writer::new(BufWriter::with_capacity(1 << 20, disk))?,
            written: File::open(place)?,
        })
    };
    let mut split = Split::new(side(&disk, &places[0])?, side(&old_disk, &places[1])?);
    let mut unpacked = unpacked(BufReader::with_capacity(1 << 20, from))?;
    let found = tar::read_to(&mut unpacked, &mut |path, about, kind| {
        split.add(path, about, kind)
    })?;
    // To the end: what is after the files is checked with them.
    io::copy(&mut unpacked, &mut io::sink())?;
    let (mut writer, stores) = split.end()?;
    for (path, what) in NEEDS {
        if !writer.has(path) {
            return Err(wrong(format!("the distribution has no {what}")));
        }
    }
    let services = writer.names(b"/etc/systemd/system/multi-user.target.wants");
    let mut written = File::open(&places[0])?;
    let publisher =
        publisher::of_disk(&mut |path, most| writer.read_back(path, &mut written, most))?;
    writer.finish()?;
    disk.sync_all()?;
    if stores.map(erofs::Writer::finish).transpose()?.is_some() {
        old_disk.sync_all()?;
    } else {
        drop(old_disk);
        std::fs::remove_dir_all(&old)?;
    }
    let files = new.join(layout::FILES);
    data_files::make(&files)?;
    if !found.is_exported {
        let services = services
            .into_iter()
            .filter(|name| name.ends_with(".service"));
        let off = services.collect();
        return Ok(Made { off, publisher });
    }
    // The guest's first program makes them the user's again.
    let mut text = Vec::new();
    for (path, target) in &found.turned_on {
        if [path, target]
            .iter()
            .any(|part| part.contains(&b'\n') || part.contains(&b'\t'))
        {
            return Err(wrong("a service of the distribution has no name of one"));
        }
        text.extend([path, &b"\t"[..], target, b"\n"].concat());
    }
    if !text.is_empty() {
        replace_on_disk(&files.join(TURNED_ON_FILE), &text, "new")?;
    }
    let off = Vec::new();
    Ok(Made { off, publisher })
}

/// The tarball itself, whether it is compressed with gzip or xz or not at all: what it begins with says it.
fn unpacked<'a>(mut from: impl io::BufRead + 'a) -> io::Result<Box<dyn Read + 'a>> {
    // A pipe may give the first bytes one by one, so they are taken out and put back.
    let mut first = Vec::new();
    from.by_ref().take(8).read_to_end(&mut first)?;
    let is = |begin: &[u8]| first.starts_with(begin);
    let (gzip, xz, virtual_disk) = (is(b"\x1f\x8b"), is(b"\xfd7zXZ\0"), is(b"vhdxfile"));
    let whole = io::Cursor::new(first).chain(from);
    Ok(match () {
        () if gzip => Box::new(flate2::bufread::MultiGzDecoder::new(whole)),
        () if xz => Box::new(lzma_rust2::XzReader::new(whole, true)),
        () if virtual_disk => {
            return Err(wrong(
                "it is a virtual disk; `wsl --export` writes a tarball without `--format vhd`",
            ))
        }
        () => Box::new(whole),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::Computer;
    use dsl_base_protocol::files::{EXPORTED, TURNED_ON};
    use dsx_files::image::tar_writer::{end, header, Entry, Kind};
    use std::io::Write;
    use std::path::PathBuf;

    const SERVICE: &str = "etc/systemd/system/multi-user.target.wants/db.service";

    fn entry<'a>(path: &'a str, kind: Kind<'a>) -> Vec<u8> {
        let mut entry = Entry {
            path: path.as_bytes(),
            mode: 0o755,
            uid: 0,
            gid: 0,
            seconds: 1,
            nanoseconds: 0,
            attributes: &[],
            marks: &[],
            kind,
        };
        if path == SERVICE {
            entry.marks = &[TURNED_ON];
        }
        header(&entry).0
    }

    /// A distribution with just what every one needs.
    fn tarball(more: &[Vec<u8>]) -> Vec<u8> {
        let program = |path| {
            entry(
                path,
                Kind::File {
                    size: 0,
                    parts: &[],
                },
            )
        };
        [
            &[
                entry("usr/sbin", Kind::Folder),
                entry("sbin", Kind::Link(b"usr/sbin")),
                program("usr/sbin/tool"),
                program("usr/lib/systemd/systemd"),
                entry("usr/sbin/init", Kind::Link(b"../lib/systemd/systemd")),
            ],
            more,
        ]
        .concat()
        .concat()
    }

    fn state(name: &str) -> PathBuf {
        let state = std::env::temp_dir().join(format!("dsl-import-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        state
    }

    fn try_import(state: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
        import(
            state,
            name,
            &mut &bytes[..],
            None,
            None,
            &mut Computer::default(),
        )
    }

    #[test]
    fn l_fr14_a_tarball_is_taken_plain_and_with_gzip_and_xz() {
        let state = state("kinds");
        let plain = [tarball(&[]), end(&[EXPORTED])].concat();
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(&plain).unwrap();
        let options = lzma_rust2::XzOptions::with_preset(1);
        let mut xz = lzma_rust2::XzWriter::new(Vec::new(), options).unwrap();
        xz.write_all(&plain).unwrap();
        let all = [plain, gzip.finish().unwrap(), xz.finish().unwrap()];
        for (number, bytes) in all.iter().enumerate() {
            let name = format!("mine-{number}");
            try_import(&state, &name, bytes).unwrap();
            let disk = std::fs::read(layout::system_disk(&state, &name)).unwrap();
            assert!(erofs::read::all(&disk).contains_key("/usr/sbin/tool"));
            assert_eq!(data_files::ready(&state, &name).unwrap(), None);
        }
        assert_eq!(install::read_installed(&state).ids().len(), 3);
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn l_fr14_an_import_that_fails_leaves_nothing_and_a_name_is_used_once() {
        let state = state("fails");
        let whole = [tarball(&[]), end(&[EXPORTED])].concat();
        let out = [entry("../out", Kind::Folder), end(&[EXPORTED])].concat();
        let alone = [entry("usr", Kind::Folder), end(&[EXPORTED])].concat();
        for (bytes, why) in [
            (&out[..], "../out"),
            (&whole[..whole.len() - 1024], "end"),
            (&whole[..700], ""),
            (&alone[..], "systemd"),
            (b"vhdxfile and more", "virtual disk"),
        ] {
            let said = try_import(&state, "mine", bytes).unwrap_err();
            assert!(said.contains(why), "{said}");
            assert!(install::read_installed(&state).ids().is_empty());
            assert!(!layout::own_place(&state, "mine").exists());
            assert!(!layout::installing(&state, "mine").join("new").exists());
            assert!(!state.parent().unwrap().join("out").exists());
        }
        try_import(&state, "mine", &whole).unwrap();
        for name in ["mine", "MINE"] {
            let said = try_import(&state, name, &whole).unwrap_err();
            assert!(said.contains("installed already"), "{said}");
        }
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn l_fr14_the_services_the_user_turned_on_come_along() {
        let state = state("services");
        let link = || entry(SERVICE, Kind::Link(b"/usr/lib/systemd/system/db.service"));
        let bytes = [tarball(&[link()]), end(&[EXPORTED])].concat();
        try_import(&state, "mine", &bytes).unwrap();
        let text = std::fs::read_to_string(layout::data(&state, "mine").join(TURNED_ON_FILE));
        let wanted = format!("{SERVICE}\t/usr/lib/systemd/system/db.service\n");
        assert_eq!(text.unwrap(), wanted);
        std::fs::remove_dir_all(&state).unwrap();
    }

    /// A tarball as Fedora makes its `.wsl` file: what it says is where a link leads.
    fn published(command: &str) -> Vec<u8> {
        let text = format!(
            "[oobe]\ncommand = {command}\ndefaultUid = 1000\ndefaultName = Mine-1\n\
             [shortcut]\nicon = /usr/share/own.ico\n"
        );
        let icon = publisher::tests::icon(publisher::tests::PNG);
        let file = |path: &str, bytes: &[u8]| {
            let kind = Kind::File {
                size: bytes.len() as u64,
                parts: &[(0, bytes.len() as u64)],
            };
            let mut whole = entry(path, kind);
            whole.extend(bytes);
            whole.resize(whole.len().next_multiple_of(512), 0);
            whole
        };
        let more = [
            entry("etc", Kind::Folder),
            entry(
                "etc/wsl-distribution.conf",
                Kind::Link(b"../usr/lib/wsl-distribution.conf"),
            ),
            file("usr/lib/wsl-distribution.conf", text.as_bytes()),
            file("usr/share/own.ico", &icon),
        ];
        [tarball(&more), end(&[])].concat()
    }

    #[test]
    fn l_fr26_a_publishers_tarball_is_installed_as_it_says_and_an_import_is_not() {
        let state = state("published");
        let bytes = published("/usr/lib/own.sh");
        assert_eq!(name_of(&mut &bytes[..]).unwrap().as_deref(), Some("Mine-1"));
        let host = &mut Computer::default();
        install(&state, "Mine-1", &mut &bytes[..], None, None, host).unwrap();
        let said = publisher::read(&state, "Mine-1");
        assert_eq!(said.first_user.as_deref(), Some("/usr/lib/own.sh"));
        assert_eq!(said.uid, Some(1000));
        assert!(layout::icon(&state, "Mine-1").is_file());
        assert!(first_user::is_needed(&state, "Mine-1"));
        try_import(&state, "other", &bytes).unwrap();
        let said = publisher::read(&state, "other");
        assert_eq!(said, publisher::Publisher::default());
        assert!(!first_user::is_needed(&state, "other"));
        // One that says nothing has no name.
        let plain = [tarball(&[]), end(&[])].concat();
        assert_eq!(name_of(&mut &plain[..]).unwrap(), None);
        std::fs::remove_dir_all(&state).unwrap();
    }

    /// The kernel makes no container of layers that are in the publisher's disk, and what Docker says by
    /// a device or an attribute of a layer is no word to DSL's own layers.
    #[test]
    fn l_fr14_l_fr21_what_docker_keeps_is_not_in_the_publishers_disk() {
        let state = state("stores");
        let text = |path: &[u8], text: &[u8]| {
            let parts = [(0, text.len() as u64)];
            let (mut bytes, rest) = header(&Entry {
                path,
                mode: 0o640,
                uid: 7,
                gid: 0,
                seconds: 1,
                nanoseconds: 0,
                attributes: &[(b"trusted.overlay.origin".to_vec(), b"o".to_vec())],
                marks: &[],
                kind: Kind::File {
                    size: text.len() as u64,
                    parts: &parts,
                },
            });
            bytes.extend(text);
            bytes.resize(bytes.len() + rest, 0);
            bytes
        };
        let bytes = [
            tarball(&[
                entry("var/lib", Kind::Folder),
                text(b"var/lib/kept", b"apart"),
                entry("./var/lib/docker", Kind::Folder),
                text(b"var/lib/docker/one", b"a layer"),
                entry("var/lib/docker/two", Kind::Same(b"var/lib/docker/one")),
                entry("var/lib/docker/gone", Kind::Character(0, 0)),
                entry("var/lib/docker/kept", Kind::Same(b"var/lib/kept")),
                entry("srv", Kind::Same(b"var/lib/docker/one")),
                entry("var/lib/dockers", Kind::Folder),
            ]),
            end(&[EXPORTED]),
        ]
        .concat();
        try_import(&state, "mine", &bytes).unwrap();
        let read = |path: PathBuf| erofs::read::all(&std::fs::read(path).unwrap());
        let system = read(layout::system_disk(&state, "mine"));
        assert!(!system.contains_key("/var/lib/docker"));
        assert!(system.contains_key("/var/lib/dockers"));
        assert_eq!(system["/srv"].data, b"a layer");
        assert_eq!((system["/srv"].names, system["/srv"].uid), (1, 7));
        let old = layout::old_data(&state, "mine");
        let stores = read(old.join(OLD_DISK_FILE));
        let docker = |name: &str| &stores[&format!("/files/var/lib/docker/{name}")];
        assert_eq!(docker("one"), docker("two"));
        assert_eq!(
            (docker("one").names, &docker("one").data[..]),
            (2, &b"a layer"[..])
        );
        assert!(docker("one").attributes.ends_with(b"overlay.origino\0"));
        assert_eq!((docker("gone").mode, docker("gone").device), (0o020_755, 0));
        assert_eq!(
            (docker("kept").names, &docker("kept").data[..]),
            (1, &b"apart"[..])
        );
        assert_eq!(stores["/files/var/lib"].mode, system["/var/lib"].mode);
        assert_eq!(stores["/files"].mode, system[""].mode);
        assert!(!stores.contains_key("/files/var/lib/kept"));
        // The first start copies them.
        assert_eq!(data_files::ready(&state, "mine").unwrap(), Some(old));
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn l_fr14_l_fr11_an_imported_distribution_asks_for_no_user() {
        let state = state("user");
        let whole = [tarball(&[]), end(&[EXPORTED])].concat();
        let chosen = state.with_extension("chosen");
        let _ = std::fs::remove_dir_all(&chosen);
        for (name, at) in [("here", None), ("there", Some(chosen.as_path()))] {
            let from = &mut &whole[..];
            import(&state, name, from, None, at, &mut Computer::default()).unwrap();
            assert!(!first_user::is_needed(&state, name), "{name}");
            // Its own file names nobody yet, so it is root's.
            let shown = first_user::shown_settings(&state, name).default_user;
            assert_eq!(shown.as_deref(), Some("root"), "{name}");
        }
        // One that is removed leaves nothing of it, also where the user chose the place.
        install::remove(&state, "there").unwrap();
        assert!(!chosen.exists());
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn l_fr14_a_name_is_one_on_every_host_and_in_the_guest() {
        for name in ["Ubuntu-22.04", "a", "my_own.2", "com10", "cpu"] {
            check_name(name).unwrap();
        }
        for name in [
            "",
            ".a",
            "-a",
            "a/b",
            "a b",
            "a=b",
            "a,b",
            "..",
            "a.",
            "nul",
            "COM1.x",
            "a.place",
            "cgroup.procs",
            "memory.max",
            "ㄱ",
            "abcdefghijklmnopqrstuvwxy",
        ] {
            assert!(check_name(name).is_err(), "{name}");
        }
    }
}
