//! Installs and removes distributions.
//!
//! Everything of an install is made in a folder of its own ([`layout::installing`]) and goes to its
//! place in one step at the end, so a download that was cut off, an image that is not the
//! publisher's or a computer that lost its power never leaves half a distribution. What a cut
//! off download already has is kept for the next try. An image is read only once its SHA-256 is
//! the pinned one.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read};
use std::path::Path;
use std::sync::Mutex;

use dsx_base::own_folder;
use dsx_files::file_write::{replace_on_disk, sync_folder};
use dsx_transport::Connection;
use sha2::{Digest, Sha256};

use crate::distros::{Installed, Pin, Refused};
use crate::image::{erofs, iso, squashfs, tar};
use crate::integration::{menu, opener};
use crate::running::Running;
use crate::system_pieces::Way;
use crate::{
    data_files, fetch, import, layout, moving, place, ssh, system_pieces, terminal_profiles, wsl,
};
use dsx_files::lock::Lock;

/// What an install asks of the host.
pub trait Host {
    /// Downloads the image of `pin` to a file, going on with what the file already has.
    fn fetch(&mut self, pin: &Pin, to: &Path) -> Result<(), String>;
    /// How the distribution of `pin` comes in pieces to this computer, when it does.
    fn in_pieces(&self, _pin: &Pin) -> Option<Way> {
        None
    }
    /// How many bytes this user may still write where `folder` is.
    fn room(&self, folder: &Path) -> io::Result<u64>;
    /// Tells the user what is being done.
    fn say(&mut self, what: &str);
    /// Hears how far a download is.
    fn progress(&self) -> fetch::Progress;
}

/// This computer.
#[derive(Debug, Clone, Copy, Default)]
pub struct Computer {
    /// A program reads how far it is, and has words of its own for what is being done.
    pub as_json: bool,
}

impl Host for Computer {
    fn fetch(&mut self, pin: &Pin, to: &Path) -> Result<(), String> {
        fetch::fetch(pin, to, self.progress())
    }

    fn in_pieces(&self, pin: &Pin) -> Option<Way> {
        let own = std::env::current_exe().ok()?;
        system_pieces::way(pin, own.parent()?)
    }

    fn room(&self, folder: &Path) -> io::Result<u64> {
        data_files::space(folder).map(|(_, free)| free)
    }

    fn say(&mut self, what: &str) {
        if !self.as_json {
            eprintln!("dsl: {what}");
        }
    }

    fn progress(&self) -> fetch::Progress {
        match self.as_json {
            true => fetch::Progress::as_json(),
            false => fetch::Progress::new(),
        }
    }
}

pub fn read_installed(state: &Path) -> Installed {
    Installed::parse(&std::fs::read_to_string(layout::installed(state)).unwrap_or_default())
}

/// The list as it is, for whoever goes by what is not in it.
pub fn installed_now(state: &Path) -> Result<Installed, String> {
    list(state).map(Option::unwrap_or_default)
}

/// `None` when there is no list.
fn list(state: &Path) -> Result<Option<Installed>, String> {
    let path = layout::installed(state);
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(Installed::parse(&text))),
        Err(why) if why.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(why) => Err(format!("{}: {why}", path.display())),
    }
}

fn write_installed(state: &Path, installed: &Installed) -> Result<(), String> {
    let path = layout::installed(state);
    replace_on_disk(&path, installed.to_text().as_bytes(), "new")
        .map_err(|why| format!("{}: {why}", path.display()))
}

/// Holds the user's distributions for a change: one at a time.
pub(crate) fn change(state: &Path) -> Result<Lock, String> {
    if !wsl::may_write(state) {
        return Err(format!("{} is a place of WSL's", state.display()));
    }
    layout::make_folder(state).map_err(|why| format!("{}: {why}", state.display()))?;
    let path = layout::changing(state);
    let held = Lock::take(&path)
        .map_err(|why| format!("{}: {why}", path.display()))?
        .ok_or_else(|| {
            "another `dsl` is installing, moving or removing a distribution".to_owned()
        })?;
    place::tidy(state, list(state)?.as_ref())?;
    Ok(held)
}

/// What a new distribution is made from, and where.
#[derive(Debug, Clone, Copy, Default)]
pub struct Source<'a> {
    /// Its publisher's image, when the user has it already.
    pub image: Option<&'a Path>,
    /// The folder the user chose for it.
    pub location: Option<&'a Path>,
    /// What it is installed as, when that is not the image's own id: a desktop of a distribution.
    pub id: Option<&'a str>,
}

/// Installs the distribution of `pin`.
pub fn install(
    state: &Path,
    pin: &Pin,
    from: Source<'_>,
    host: &mut dyn Host,
) -> Result<(), String> {
    let _change = change(state)?;
    let mut installed = installed_now(state)?;
    let id = from.id.unwrap_or(&pin.id);
    installed.add_own(id).map_err(|why| why.to_string())?;
    let location = from.location.map(|folder| place::chosen(state, folder));
    let location = location.transpose()?;
    let work = layout::installing(state, id);
    let at = |path: &Path, why: io::Error| format!("{}: {why}", path.display());
    layout::make_folder(&work).map_err(|why| at(&work, why))?;

    let has_room = |host: &dyn Host, folder: &Path, needed: u64| {
        let room = host.room(folder).map_err(|why| at(folder, why))?;
        match room < needed {
            true => Err(format!(
                "{id} needs {} of free space where {} is, and there is {}",
                size(needed),
                folder.display(),
                size(room)
            )),
            false => Ok(()),
        }
    };
    // A user who has the image has no need of a connection.
    let way = match from.image {
        Some(_) => None,
        None => host.in_pieces(pin),
    };
    if let Some(way) = way {
        let needed = system_pieces::room(&way);
        has_room(host, &work, needed)?;
        if let Some(location) = &location {
            has_room(host, there(location), needed)?;
        }
        host.say(&format!("getting what {id} starts with"));
        // In the folder that stays when this is cut off, so that the next try goes on.
        let system = work.join(layout::SYSTEM);
        let mut progress = host.progress();
        system_pieces::make(&way, &system, &mut |came, all| progress.at(came, all))
            .map_err(|why| format!("{id} could not be had: {why}"))?;
        drop(progress);
        let fill = |new: &Path| {
            take_system(&system, &new.join(layout::SYSTEM), host)?;
            data_files::make(&new.join(layout::FILES))
        };
        return add(state, &installed, id, location.as_deref(), fill);
    }

    let downloaded = work.join("image");
    let had = match from.image {
        Some(_) => pin.download,
        None => std::fs::metadata(&downloaded).map_or(0, |file| file.len()),
    };
    let missing = pin.download.saturating_sub(had);
    match &location {
        Some(location) => {
            has_room(host, &work, missing)?;
            has_room(host, there(location), pin.disk)?;
        }
        None => has_room(host, &work, pin.disk + missing)?,
    }
    if from.image.is_none() {
        host.say(&format!("downloading {id} ({})", size(pin.download)));
        host.fetch(pin, &downloaded)?;
    }
    let image = from.image.unwrap_or(&downloaded);
    let sum = sum_of(image).map_err(|why| at(image, why))?;
    if sum != pin.sha256 {
        if image == downloaded {
            let _ = std::fs::remove_file(&downloaded);
        }
        return Err(format!(
            "{} is not the image its publisher made: its SHA-256 is {sum} and has to be {}",
            image.display(),
            pin.sha256
        ));
    }

    host.say(&format!("making the disk of {id}"));
    let fill = |new: &Path| make(pin, image, new);
    add(state, &installed, id, location.as_deref(), fill)
}

/// Has the folder `system`, which was made elsewhere, at `to`, which may be on another drive.
fn take_system(system: &Path, to: &Path, host: &mut dyn Host) -> io::Result<()> {
    match std::fs::rename(system, to) {
        // It brought along who may look into its old place.
        Ok(()) => own_folder::close(to),
        Err(why) if why.kind() == io::ErrorKind::CrossesDevices => {
            own_folder::make(to)?;
            moving::copy(system, to, host).map_err(io::Error::other)
        }
        Err(why) => Err(why),
    }
}

/// The nearest folder of `folder`'s that is there.
pub(crate) fn there(folder: &Path) -> &Path {
    let mut all = folder.ancestors();
    all.find(|folder| folder.is_dir()).unwrap_or(folder)
}

/// Adds the distribution `id`, whose folder `fill` fills, at its place in the state or at `location`. It
/// is there whole or not at all. `installed` has it already. A DSL that runs can start it then.
pub(crate) fn add(
    state: &Path,
    installed: &Installed,
    id: &str,
    location: Option<&Path>,
    fill: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), String> {
    let at = |path: &Path, why: io::Error| format!("{}: {why}", path.display());
    let work = layout::installing(state, id);
    let made = match location {
        None => {
            layout::make_folder(&work).map_err(|why| at(&work, why))?;
            let new = work.join("new");
            // What an install that was cut off here left.
            clear(&new)?;
            let made = own_folder::make(&new).and_then(|()| fill(&new));
            if made.is_err() {
                let _ = std::fs::remove_dir_all(&new);
            }
            made.map_err(|why| format!("the disk of {id} could not be made: {why}"))?;
            let place = layout::own_place(state, id);
            // It is not installed, so what is there was being removed, or was not installed to the
            // end.
            clear(&place)?;
            let parent = place.parent().expect("a distribution is in a folder");
            layout::make_folder(parent).map_err(|why| at(parent, why))?;
            std::fs::rename(&new, &place)
                .and_then(|()| sync_folder(parent))
                .map_err(|why| at(&place, why))
        }
        Some(folder) => {
            clear(&layout::own_place(state, id))?;
            place::begin(state, id, folder).map_err(|why| at(folder, why))?;
            let made = place::make_empty(folder).and_then(|()| fill(folder));
            made.and_then(|()| place::if_installed(state, id, folder))
                .map_err(|why| {
                    let left = place::clear(folder).and_then(|()| place::forget(state, id));
                    let left = left.err().map(|why| format!("; {why}")).unwrap_or_default();
                    format!("the disk of {id} could not be made: {why}{left}")
                })
        }
    };
    made?;
    write_installed(state, installed)?;
    if let Some(folder) = location {
        place::settle(state, id, folder).map_err(|why| at(folder, why))?;
    }
    let _ = std::fs::remove_dir_all(&work);
    if let Err(why) = opener::read_installed(state) {
        eprintln!("dsl: DSL runs and has not heard of {id} yet: {why}");
    }
    // The distribution is there whether or not the terminal program lists it.
    if let Err(why) = terminal_profiles::follow(state, installed.ids()) {
        eprintln!("dsl: {why}");
    }
    ssh::follow_or_say(state);
    Ok(())
}

/// Has nothing of DSL have the files of the distribution `id` open, which ends for that. The others go on.
/// It starts for nobody then until [`again`], also when DSL ends and starts meanwhile: `mark` writes into
/// the file of its place what is done to it ([`place::is_changing`]).
fn let_go(
    state: &Path,
    id: &str,
    mark: impl FnOnce() -> Result<(), String>,
) -> Result<Option<Box<dyn Connection>>, String> {
    let at = |path: &Path, why: io::Error| format!("{}: {why}", path.display());
    let starting = layout::starting(state);
    let _nobody_starts_dsl = Lock::wait(&starting).map_err(|why| at(&starting, why))?;
    let released = opener::release(state, id)?;
    let _nothing_runs = match &released {
        Some(_) => None,
        // The kernel of a service that ended may still have the files.
        None => Some(Running::wait(state).map_err(|why| at(state, why))?),
    };
    mark().map(|()| released)
}

/// The list, or the place of a distribution, is another now, which a DSL that runs goes by when this
/// returns. False when none runs.
fn again(state: &Path, released: Option<Box<dyn Connection>>) -> Result<bool, String> {
    if let Some(mut released) = released {
        match opener::done(&mut *released) {
            Err(why) if why == opener::STOPPED => {}
            done => return done.map(|()| true),
        }
    }
    opener::read_installed(state)
}

/// Removes a distribution and its disks, with its desktops. One that runs ends for it, and the others go on.
pub fn remove(state: &Path, id: &str) -> Result<(), String> {
    let _change = change(state)?;
    let all = installed_now(state)?.all_of(id);
    all.iter().try_for_each(|id| remove_one(state, id))
}

fn remove_one(state: &Path, id: &str) -> Result<(), String> {
    let mut installed = installed_now(state)?;
    installed.remove(id).map_err(|why| why.to_string())?;
    let folder = layout::distribution(state, id);
    let released = let_go(state, id, || {
        place::if_installed(state, id, &folder)
            .map_err(|why| format!("{}: {why}", folder.display()))
    })?;
    // First it is no longer installed, so it never starts from a folder that is half removed.
    write_installed(state, &installed)?;
    let told = again(state, released);
    place::remove(state, id, &folder)?;
    if !told? {
        menu::clear(state, installed.ids())?;
    }
    ssh::follow_or_say(state);
    terminal_profiles::follow(state, installed.ids())
}

/// Takes a distribution to another folder, which may be on another drive. One that runs ends for it, and
/// the others go on.
pub fn relocate(state: &Path, id: &str, to: &Path, host: &mut dyn Host) -> Result<(), String> {
    let _change = change(state)?;
    if !installed_now(state)?.contains(id) {
        return Err(Refused::NotInstalled(id.to_owned()).to_string());
    }
    let to = place::chosen(state, to)?;
    let released = let_go(state, id, || {
        place::begin_move(state, id, &to).map_err(|why| format!("{}: {why}", to.display()))
    })?;
    let taken = place::take(state, id, &to, host);
    let told = again(state, released).map(drop);
    taken.and(told)
}

fn clear(folder: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(folder) {
        Err(why) if why.kind() != io::ErrorKind::NotFound => {
            Err(format!("{}: {why}", folder.display()))
        }
        _ => Ok(()),
    }
}

/// Fills a distribution's folder, as [`layout`] has it, at `new`, which is there and the user's alone.
fn make(pin: &Pin, image: &Path, new: &Path) -> io::Result<()> {
    if pin.kind == "wsl" {
        return import::make_published(&mut File::open(image)?, new).map(drop);
    }
    let system = new.join(layout::SYSTEM);
    std::fs::create_dir(&system)?;
    let disk = File::create_new(system.join(crate::kernel::SYSTEM_FILE))?;
    let mut writer = erofs::Writer::new(BufWriter::with_capacity(1 << 20, &disk))?;
    let image = BufReader::with_capacity(1 << 20, File::open(image)?);
    match pin.kind.as_str() {
        "rootfs" => {
            let mut unpacked = lzma_rust2::XzReader::new(image, true);
            tar::read(&mut unpacked, &mut writer)?;
            // To the end: what is after the files is checked with them.
            io::copy(&mut unpacked, &mut io::sink())?;
        }
        "iso" => {
            let mut image = image;
            let (begin, _) = iso::live_system(&mut image)?;
            let image = Mutex::new(image.into_inner());
            squashfs::read(&image, begin, &mut writer)?;
        }
        kind => {
            return Err(crate::image::wrong(format!(
                "an image cannot be of kind {kind}"
            )))
        }
    }
    writer.finish()?;
    disk.sync_all()?;
    data_files::make(&new.join(layout::FILES))
}

/// The SHA-256 of a file, in lower-case hexadecimal.
pub(crate) fn sum_of(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut sum = Sha256::new();
    let mut bytes = vec![0; 1 << 20];
    loop {
        match file.read(&mut bytes)? {
            0 => break,
            length => sum.update(&bytes[..length]),
        }
    }
    Ok(sum
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub(crate) fn size(bytes: u64) -> String {
    match bytes {
        0..=999_999_999 => format!("{} MB", bytes.div_ceil(1_000_000)),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    /// A computer whose downloads are these bytes.
    struct Fake {
        image: Vec<u8>,
        room: u64,
        fetched: usize,
    }

    /// A computer to which the distribution comes in pieces.
    struct InPieces(u64);

    impl Host for InPieces {
        fn fetch(&mut self, _pin: &Pin, _to: &Path) -> Result<(), String> {
            panic!("the whole image is not downloaded");
        }

        fn in_pieces(&self, _pin: &Pin) -> Option<Way> {
            let from = squashfs::tests::sample_of(true).0;
            let image = system_pieces::Image {
                sha256: "ab".repeat(32),
                size: from.len() as u64,
                url: "https://dsl.invalid/image".into(),
            };
            let from = std::sync::Arc::new(from);
            let mut list = system_pieces::List::of(image.sha256.clone(), from.clone()).unwrap();
            list.first = vec![0];
            Some(Way {
                image,
                list,
                from,
                alone: false,
            })
        }

        fn room(&self, _folder: &Path) -> io::Result<u64> {
            Ok(self.0)
        }

        fn say(&mut self, _what: &str) {}

        fn progress(&self) -> fetch::Progress {
            fetch::Progress::new()
        }
    }

    #[test]
    fn x_fr36_a_distribution_that_comes_in_pieces_is_installed_moved_and_removed_as_any() {
        let state = state("pieces");
        let pin = pin(b"");
        let mut host = InPieces(1 << 40);
        install(&state, &pin, Source::default(), &mut host).unwrap();
        assert!(!layout::installing(&state, &pin.id).exists());
        assert_eq!(data_files::ready(&state, &pin.id).unwrap(), None);
        let system = layout::system(&state, &pin.id);
        // Someone who starts it finds who brings the rest, and lets go of the files for a move.
        assert!(system_pieces::bringing(&system).unwrap().is_some());
        let next = state.with_extension("next");
        let _ = std::fs::remove_dir_all(&next);
        relocate(&state, &pin.id, &next, &mut host).unwrap();
        let system = layout::system(&state, &pin.id);
        assert!(system.starts_with(&next));
        assert!(system_pieces::bringing(&system).unwrap().is_some());
        remove(&state, &pin.id).unwrap();
        assert!(!next.exists());

        // With the image at hand all of it is there.
        let own = state.join("own");
        let image = image();
        std::fs::write(&own, &image).unwrap();
        let from = Source {
            image: Some(&own),
            ..Source::default()
        };
        install(&state, &super::tests::pin(&image), from, &mut host).unwrap();
        let system = layout::system(&state, &pin.id);
        assert!(system_pieces::bringing(&system).unwrap().is_none());
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn x_fr36_no_piece_is_asked_for_where_there_is_no_room() {
        let state = state("pieces-room");
        let pin = pin(b"");
        let mut host = InPieces(1 << 20);
        let why = install(&state, &pin, Source::default(), &mut host).unwrap_err();
        assert!(why.contains("free space"), "{why}");
        assert!(read_installed(&state).ids().is_empty());
        std::fs::remove_dir_all(&state).unwrap();
    }

    impl Host for Fake {
        fn fetch(&mut self, _pin: &Pin, to: &Path) -> Result<(), String> {
            self.fetched += 1;
            std::fs::write(to, &self.image).map_err(|why| why.to_string())
        }

        fn room(&self, _folder: &Path) -> io::Result<u64> {
            Ok(self.room)
        }

        fn say(&mut self, _what: &str) {}

        fn progress(&self) -> fetch::Progress {
            fetch::Progress::new()
        }
    }

    /// A tarball of no files, compressed as a publisher's is.
    fn image() -> Vec<u8> {
        let mut writer =
            lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
        writer.write_all(&[0; 1024]).unwrap();
        writer.finish().unwrap()
    }

    fn pin(image: &[u8]) -> Pin {
        Pin {
            id: "ubuntu-24.04".into(),
            processor: "x86_64".into(),
            kind: "rootfs".into(),
            sha256: Sha256::digest(image)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            url: "https://dsl.invalid/image".into(),
            download: image.len() as u64,
            disk: 10_000,
        }
    }

    fn state(name: &str) -> PathBuf {
        let state = std::env::temp_dir().join(format!("dsl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        state
    }

    #[test]
    fn l_fr2_an_install_makes_the_publishers_disk_and_the_places_of_the_users_files() {
        let state = state("install");
        let image = image();
        let pin = pin(&image);
        let mut host = Fake {
            image,
            room: 1 << 40,
            fetched: 0,
        };
        install(&state, &pin, Source::default(), &mut host).unwrap();
        assert!(read_installed(&state).contains(&pin.id));
        let disk = std::fs::read(layout::system_disk(&state, &pin.id)).unwrap();
        assert_eq!(erofs::read::all(&disk).len(), 1);
        assert_eq!(data_files::ready(&state, &pin.id).unwrap(), None);
        assert!(!layout::installing(&state, &pin.id).exists());
        assert!(install(&state, &pin, Source::default(), &mut host).is_err());

        remove(&state, &pin.id).unwrap();
        assert!(read_installed(&state).ids().is_empty());
        assert!(!layout::distribution(&state, &pin.id).exists());
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn l_fr2_a_broken_download_leaves_no_distribution() {
        let state = state("broken");
        let whole = image();
        let pin = pin(&whole);
        let mut broken = whole.clone();
        broken[20] ^= 1;
        let mut host = Fake {
            image: broken,
            room: 1 << 40,
            fetched: 0,
        };
        let why = install(&state, &pin, Source::default(), &mut host).unwrap_err();
        assert!(why.contains("SHA-256"), "{why}");
        assert!(read_installed(&state).ids().is_empty());
        assert!(!layout::distribution(&state, &pin.id).exists());
        assert!(!layout::installing(&state, &pin.id).join("image").exists());

        // The next try fetches it anew and installs.
        host.image = whole;
        install(&state, &pin, Source::default(), &mut host).unwrap();
        assert_eq!(host.fetched, 2);
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn l_fr2_an_image_that_cannot_be_read_leaves_no_distribution() {
        let state = state("unreadable");
        let image = b"not a tarball".to_vec();
        let mut host = Fake {
            image: image.clone(),
            room: 1 << 40,
            fetched: 0,
        };
        assert!(install(&state, &pin(&image), Source::default(), &mut host).is_err());
        assert!(read_installed(&state).ids().is_empty());
        assert!(!layout::distribution(&state, "ubuntu-24.04").exists());
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn l_fr2_nothing_is_downloaded_where_there_is_no_room() {
        let state = state("room");
        let image = image();
        let pin = pin(&image);
        let room = pin.disk + pin.download - 1;
        let mut host = Fake {
            image,
            room,
            fetched: 0,
        };
        let why = install(&state, &pin, Source::default(), &mut host).unwrap_err();
        assert!(why.contains("free space"), "{why}");
        assert_eq!(host.fetched, 0);
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn l_fr15_a_distribution_is_made_in_the_folder_the_user_chose_and_goes_from_there() {
        let state = state("location");
        let there = state.with_extension("chosen");
        let _ = std::fs::remove_dir_all(&there);
        let image = image();
        let pin = pin(&image);
        let from = Source {
            location: Some(&there),
            ..Source::default()
        };
        let mut host = Fake {
            image: b"broken".to_vec(),
            room: 1 << 40,
            fetched: 0,
        };
        assert!(install(&state, &pin, from, &mut host).is_err());
        assert!(!there.exists() && !layout::place(&state, &pin.id).exists());
        host.image = image;
        install(&state, &pin, from, &mut host).unwrap();
        assert_eq!(layout::distribution(&state, &pin.id), there);
        assert!(there.join(layout::SYSTEM).is_dir());
        assert!(!layout::own_place(&state, &pin.id).exists());

        let next = state.with_extension("next");
        relocate(&state, &pin.id, &next, &mut host).unwrap();
        assert!(!there.exists() && next.join(layout::FILES).is_dir());
        std::fs::write(next.join("letter"), "the user's").unwrap();
        remove(&state, &pin.id).unwrap();
        assert!(next.join("letter").exists() && !next.join(layout::FILES).exists());
        assert!(!layout::place(&state, &pin.id).exists());
        std::fs::remove_dir_all(&next).unwrap();
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn l_fr15_a_removal_waits_until_the_kernel_of_an_ended_service_is_gone() {
        let state = state("running");
        let image = image();
        let pin = pin(&image);
        let mut host = Fake {
            image,
            room: 1 << 40,
            fetched: 0,
        };
        install(&state, &pin, Source::default(), &mut host).unwrap();
        let running = Lock::take(&layout::running(&state)).unwrap();
        assert!(running.is_some());
        std::thread::scope(|scope| {
            let removing = scope.spawn(|| remove(&state, &pin.id));
            // Whoever waits for it is not told that it is over.
            while matches!(Lock::take(&layout::starting(&state)), Ok(Some(_))) {
                std::thread::yield_now();
            }
            assert!(read_installed(&state).contains(&pin.id));
            assert!(layout::system_disk(&state, &pin.id).exists());
            drop(running);
            removing.join().unwrap().unwrap();
        });
        assert!(!layout::distribution(&state, &pin.id).exists());
        assert!(!layout::place(&state, &pin.id).exists());
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn l_fr15_a_list_that_cannot_be_read_is_not_an_empty_one() {
        let state = state("unlisted");
        std::fs::create_dir_all(layout::installed(&state)).unwrap();
        let image = image();
        let pin = pin(&image);
        let mut host = Fake {
            image,
            room: 1 << 40,
            fetched: 0,
        };
        assert!(install(&state, &pin, Source::default(), &mut host).is_err());
        assert_eq!(host.fetched, 0);
        std::fs::remove_dir_all(&state).unwrap();
    }
}
