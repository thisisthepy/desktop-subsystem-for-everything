//! Where the files of the guest's system come from.
//!
//! On a Windows computer whose own system is a release that DSW starts, the guest uses that system's files
//! where they are. Nothing is downloaded and nothing is copied. On every other computer the user gets the
//! system's image from its maker. Which of the two it is, is decided here and nowhere else.
//!
//! - [`source`]: which one, for the facts of a computer.
//! - `here` (Windows): the facts of this computer.
//! - [`own`]: the files of this computer's own system, as a guest may have them.
//! - [`folder`]: files of a system in a folder.
//! - [`image`]: files of a system in the image that its maker gives.
//! - [`sums`]: whether an image is the maker's.
//! - [`kept`]: which image the user gave.
//! - `signed` (Windows): whether the system's maker signed a program of this computer's system.
//! - `disk` (Windows): the guest's disk, which is made of this computer's system once and looked after since.
//! - `given` (Windows): what that disk has beside this computer's files: the folders and the settings of a new system.
//! - `journal` (Windows): what changed on a disk of the host.
//! - `listed` (Windows): the files of this computer's system for the guest's disk, where they are.
//! - [`checked`]: which of them were found to be the maker's before.
//! - [`identity`]: whether a file is still the one that was looked at.
//! - [`parts`]: what a new system begins with, by what the parts of an installed one say.

pub mod checked;
#[cfg(windows)]
#[path = "disk.mingw.rs"]
pub mod disk;
pub mod folder;
#[cfg(windows)]
#[path = "given.mingw.rs"]
pub mod given;
#[cfg(windows)]
#[path = "here.mingw.rs"]
pub mod here;
pub mod identity;
pub mod image;
#[cfg(windows)]
#[path = "journal.mingw.rs"]
pub mod journal;
pub mod kept;
#[cfg(windows)]
#[path = "listed.mingw.rs"]
pub mod listed;
pub mod own;
pub mod parts;
#[cfg_attr(not(windows), allow(dead_code))]
mod rights;
#[cfg(windows)]
#[path = "signed.mingw.rs"]
pub mod signed;
pub mod source;
pub mod sums;
#[cfg(windows)]
#[path = "zone.mingw.rs"]
pub mod zone;

use std::path::{Path, PathBuf};

/// The driver of the guest's screen, which this library has in itself. Empty where it was built without.
pub const SCREEN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/dswscreen.sys"));
/// That of its keyboard and mouse, in the same way.
pub const INPUT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/dswinput.sys"));

pub use dsw_nt::linked::Files;
use dsw_nt::release::Release;

/// What this computer is, as [`source::choose`] asks for it.
pub fn facts() -> source::Facts {
    #[cfg(windows)]
    {
        here::facts()
    }
    #[cfg(not(windows))]
    {
        source::Facts {
            windows: None,
            processor: std::env::consts::ARCH.to_owned(),
        }
    }
}

/// The files of the guest's system on this computer, and what they are in words.
pub fn files() -> Result<(Box<dyn dsw_nt::linked::Files>, String), String> {
    match source::choose(&facts())? {
        source::Source::Host {
            folder,
            release,
            edition,
        } => {
            // They are made of its own parts, so nothing is to be got. They are the guest's, and not this
            // computer's settings.
            let made = made(&folder, release, edition)?;
            let (mut own, said) = own(folder, release)?;
            own.settings = Some(Box::new(made));
            Ok((Box::new(own), said))
        }
        source::Source::Image { why } => {
            let kept = kept::Kept::read(&kept::folder()?)?;
            let kept = kept.ok_or_else(|| {
                format!(
                    "an image of the system is needed: {why}. `dsw system get` says how to get it"
                )
            })?;
            let failed = |why: std::io::Error| format!("{}: {why}", kept.image.display());
            let file = std::fs::File::open(&kept.image).map_err(failed)?;
            if identity::of(&file).map_err(failed)? != kept.identity {
                return Err(format!(
                    "{} is not as it was when it was found to be the maker's: `dsw system use` looks at it again",
                    kept.image.display()
                ));
            }
            let image = image::Image::of(std::sync::Mutex::new(file));
            in_image(image, &kept.image, &kept.edition, true)
        }
    }
}

fn made(folder: &Path, release: Release, edition: String) -> Result<parts::made::Made, String> {
    let kept = kept::folder()?.join("made");
    let system = folder.to_owned();
    Ok(parts::made::Made::new(system, release, edition, kept))
}

/// The disk of a guest that uses this computer's system, which is in `folder`. It begins with the settings of a new one,
/// or with those in `image`.
#[cfg(windows)]
fn disk(
    folder: PathBuf,
    release: Release,
    edition: String,
    image: Option<&Path>,
) -> Result<disk::Disk, String> {
    let new = given::New {
        made: made(&folder, release, edition)?,
        image: image.map(Path::to_owned),
    };
    let kept = kept::folder()?.join("disk");
    Ok(disk::Disk::new(folder, kept, Box::new(new)))
}

/// The settings of a new system, out of the image at `image`.
#[cfg(windows)]
fn settings_of(image: &Path) -> Result<Box<dyn Files>, String> {
    in_image(image::Image::open(image), image, kept::EDITION, false).map(|(files, _)| files)
}

/// The disk that a guest gets here when nothing else is said.
#[cfg(windows)]
pub fn disk_here() -> Result<disk::Disk, String> {
    match source::choose(&facts())? {
        source::Source::Host {
            folder,
            release,
            edition,
        } => disk(folder, release, edition, None),
        source::Source::Image { why } => {
            Err(format!("this computer's own files cannot be used: {why}"))
        }
    }
}

/// The disk that a guest of this computer's system starts from, which gets ready meanwhile. `None` where the guest's
/// system is not this computer's own. With `image` it begins with the settings that are in there.
#[cfg(windows)]
pub fn first_disk(
    image: Option<&Path>,
    says: impl Fn(&str) + Send + Sync + 'static,
) -> Result<Option<disk::First>, String> {
    match source::choose(&facts())? {
        source::Source::Host {
            folder,
            release,
            edition,
        } => disk(folder, release, edition, image)?.first(says).map(Some),
        source::Source::Image { .. } => Ok(None),
    }
}

/// Makes ahead what a guest's first start would wait for. `says` is told what goes on, a line at a time. Whether there
/// was anything to do.
pub fn ready(says: &(dyn Fn(&str) + Sync)) -> Result<bool, String> {
    match source::choose(&facts())? {
        source::Source::Host {
            folder,
            release,
            edition,
        } => {
            let made = made(&folder, release, edition.clone())?.ready(says)?;
            #[cfg(windows)]
            let made = disk(folder, release, edition, None)?.ready(says)? || made;
            Ok(made)
        }
        // An image has all of it as it is.
        source::Source::Image { .. } => Ok(false),
    }
}

/// What the parts of this computer's system say that nothing here reads: how many of them, and how often.
pub fn unread() -> Result<parts::unread::Unread, String> {
    match source::choose(&facts())? {
        source::Source::Host {
            folder,
            release,
            edition,
        } => {
            let installed = parts::Installed(folder);
            parts::made::unread(&installed, &edition, release.build, &|_| {})
        }
        source::Source::Image { why } => {
            Err(format!("this computer's own files cannot be used: {why}"))
        }
    }
}

/// Has this program work behind all others from here on: its processors, its disk and its memory come last.
pub fn go_behind() -> Result<(), String> {
    #[cfg(windows)]
    {
        here::go_behind().map_err(|why| format!("working behind other programs: {why}"))
    }
    #[cfg(not(windows))]
    {
        Err("only Windows has something to make ahead".to_owned())
    }
}

type Said = (own::Own, String);

fn own(folder: PathBuf, release: Release) -> Result<Said, String> {
    let said = format!(
        "this computer's own files in {}: {} (build {})",
        folder.display(),
        release.name,
        release.build
    );
    let settings = None;
    let checked = kept::folder().map(checked::Checked::read)?;
    let own = own::Own {
        folder,
        checked,
        release,
        settings,
    };
    Ok((own, said))
}

fn with_settings(own: Said, image: &Path, edition: &str) -> Result<Said, String> {
    let (own, said) = own;
    let (image, name) = in_image(image::Image::open(image), image, edition, false)?;
    let own = (own.with_settings(image)).map_err(|why| format!("{name}: {why}"))?;
    Ok((own, format!("{said}, with the settings of {name}")))
}

/// This computer's own files with the settings of a new system out of the image at `image`, for whoever tries
/// that without giving the image to DSW.
pub fn files_with(image: &Path) -> Result<(Box<dyn dsw_nt::linked::Files>, String), String> {
    match source::choose(&facts())? {
        source::Source::Host {
            folder, release, ..
        } => {
            let (own, said) = with_settings(own(folder, release)?, image, kept::EDITION)?;
            Ok((Box::new(own), said))
        }
        source::Source::Image { why } => Err(format!("an image has all of the system: {why}")),
    }
}

/// The files of the system at `path`, for whoever tries one: its folder, or an image of it.
pub fn named(path: &Path) -> Result<(Box<dyn dsw_nt::linked::Files>, String), String> {
    if path.is_file() {
        return in_image(image::Image::open(path), path, kept::EDITION, false);
    }
    let folder = folder::Installed(path.to_owned());
    Ok((Box::new(folder), path.display().to_string()))
}

/// The files of `edition` of `image`, which is at `path`. `is_makers` says that it was found to be the maker's.
fn in_image(
    image: std::io::Result<image::Image<std::sync::Mutex<std::fs::File>>>,
    path: &Path,
    edition: &str,
    is_makers: bool,
) -> Result<(Box<dyn dsw_nt::linked::Files>, String), String> {
    let system = image.and_then(|image| image.system(edition));
    let mut system = system.map_err(|why| format!("{}: {why}", path.display()))?;
    system.is_makers = is_makers;
    Ok((Box::new(system), format!("{edition} of {}", path.display())))
}
