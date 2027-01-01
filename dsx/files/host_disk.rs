//! A disk of the host for a guest: the file of an image, or a device.
//!
//! A guest reads and writes the whole of it ([`crate::folder::LentDisk`]), so nothing else may use it
//! meanwhile. The file is open for this program alone, and a device is taken only when the host has none of
//! its file systems in use. The disk that the host itself is on is never taken, whoever asks.
//!
//! To open a device takes the rights of an administrator, and the host asks for them in its own way: the
//! consent prompt on Windows, polkit on Linux and the administrator's password on macOS. Whoever has them
//! opens the device ([`open_device`]) and gives the open one on ([`Held::give`]). No program with those
//! rights is left then.

use std::fs::File;
use std::io::{self, Error, ErrorKind};
use std::path::{Path, PathBuf};

use crate::folder::LentDisk;
use crate::passing::Passing;

#[cfg(windows)]
#[path = "host_disk.mingw.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "host_disk.linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "host_disk.macos.rs"]
mod host;

pub use host::{check, open_device};

/// A disk as a user names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Named {
    /// The file of an image.
    File(PathBuf),
    /// A device, by the name that the host has for it.
    Device(String),
}

impl Named {
    /// What `name` is. A device is what the host's own programs call so (`\\.\PHYSICALDRIVE1`, `/dev/sdb`,
    /// `/dev/disk4`), and everything else is a file, by its whole path.
    pub fn parse(name: &str) -> io::Result<Named> {
        if let Some(device) = host::device(name) {
            return Ok(Named::Device(device));
        }
        let path = Path::new(name).canonicalize();
        let path = path.map_err(|why| Error::new(why.kind(), format!("{name}: {why}")))?;
        Ok(Named::File(path))
    }

    /// It in words, by which it is the same disk each time it is named.
    pub fn text(&self) -> String {
        match self {
            // As users write it, and not in the longer form that the host gives.
            Named::File(path) => {
                let path = path.display().to_string();
                match path.strip_prefix(r"\\?\UNC\") {
                    Some(share) => format!(r"\\{share}"),
                    None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned(),
                }
            }
            Named::Device(name) => name.clone(),
        }
    }

    /// What a folder for it is called when nobody says how.
    pub fn short(&self) -> String {
        let name = match self {
            Named::File(path) => path.file_stem().unwrap_or_default().to_string_lossy(),
            Named::Device(name) => name.rsplit(['/', '\\']).next().unwrap_or_default().into(),
        };
        name.into_owned()
    }
}

/// Opens the file of an image for this program alone. It is only read when the user may not write it, or
/// `only_read` says so.
pub fn open_image(path: &Path, only_read: bool) -> io::Result<LentDisk> {
    let named = |why: Error| Error::new(why.kind(), format!("{}: {why}", path.display()));
    let written = match only_read {
        true => None,
        false => match host::open_image(path, true) {
            Err(why)
                if matches!(
                    why.kind(),
                    ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
                ) =>
            {
                None
            }
            opened => Some(opened.map_err(named)?),
        },
    };
    let is_written = written.is_some();
    let file = match written {
        Some(file) => file,
        None => host::open_image(path, false).map_err(named)?,
    };
    LentDisk::file(file, is_written).map_err(named)
}

/// A device that is open, and what keeps the host from using it.
#[derive(Debug)]
pub struct Held {
    disk: File,
    size: u64,
    sector: u64,
    written: bool,
    /// Its volumes, each locked for as long as it is open (Windows). A host that knows of an open device by
    /// itself has none here.
    kept: Vec<File>,
}

/// The first byte of what goes with each open file of a device.
const VOLUME: u8 = 1;
const DISK: u8 = 2;
/// What comes in the place of a device that was not opened: why.
const REFUSED: u8 = 3;

/// Says over `to` that the device is not given, and why.
pub fn refuse(to: &mut Passing, key: &[u8], why: &str) -> io::Result<()> {
    to.send(key, None)?;
    to.send(&[&[REFUSED][..], why.as_bytes()].concat(), None)
}

impl Held {
    /// Gives the device over `to`, after `key`, by which the other end knows who asked for it.
    pub fn give(&self, to: &mut Passing, key: &[u8]) -> io::Result<()> {
        to.send(key, None)?;
        for volume in &self.kept {
            to.send(&[VOLUME], Some(volume))?;
        }
        let mut about = vec![DISK, self.written.into()];
        about.extend(self.size.to_le_bytes());
        about.extend(self.sector.to_le_bytes());
        to.send(&about, Some(&self.disk))?;
        // It is the other end's once that says so. This end keeps the volumes locked until then.
        match to.receive()? {
            Some(_) => Ok(()),
            None => Err(ErrorKind::UnexpectedEof.into()),
        }
    }

    /// Takes a device that the other end gives, with the key that came first.
    pub fn take(from: &mut Passing) -> io::Result<(Vec<u8>, Held)> {
        let (key, _) = from.receive()?.ok_or(ErrorKind::UnexpectedEof)?;
        let mut kept = Vec::new();
        loop {
            let (about, file) = from.receive()?.ok_or(ErrorKind::UnexpectedEof)?;
            if let [REFUSED, why @ ..] = about.as_slice() {
                return Err(Error::other(String::from_utf8_lossy(why).into_owned()));
            }
            let file = file.ok_or(ErrorKind::InvalidData)?;
            match about.as_slice() {
                [VOLUME] => kept.push(file),
                [DISK, written, numbers @ ..] => {
                    let (size, sector) = (numbers.split_first_chunk())
                        .and_then(|(size, sector)| Some((*size, sector.try_into().ok()?)))
                        .ok_or(ErrorKind::InvalidData)?;
                    let held = Held {
                        disk: file,
                        size: u64::from_le_bytes(size),
                        sector: u64::from_le_bytes(sector),
                        written: *written != 0,
                        kept,
                    };
                    from.send(b"taken", None)?;
                    return Ok((key, held));
                }
                _ => return Err(ErrorKind::InvalidData.into()),
            }
        }
    }

    /// It for a guest, which writes it unless `only_read` says so or the device does not let itself be
    /// written. The host has the device back once this is dropped.
    pub fn lent(&self, only_read: bool) -> io::Result<LentDisk> {
        let written = self.written && !only_read;
        LentDisk::device(self.disk.try_clone()?, self.size, self.sector, written)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.kept.clear();
        host::let_go(&self.disk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr16_an_image_is_opened_by_one_program_at_a_time_and_a_folder_is_none() {
        let folder = std::env::temp_dir().join(format!("dsx-images-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("a disk.img");
        std::fs::write(&path, vec![0; 4096]).unwrap();
        let named = Named::parse(path.to_str().unwrap()).unwrap();
        assert_eq!(named.short(), "a disk");
        assert!(named.text().ends_with("a disk.img"));
        let Named::File(same) = named else {
            panic!("a file is taken for a device");
        };
        let held = open_image(&same, false).unwrap();
        assert!(held.is_written());
        assert!(open_image(&same, false).is_err());
        drop(held);
        assert!(!open_image(&same, true).unwrap().is_written());
        assert!(open_image(&folder, false).is_err());
        assert!(Named::parse(folder.join("none").to_str().unwrap()).is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// Asked without the rights to open it, so that nothing happens to the disk should this ever fail.
    #[test]
    fn l_fr16_the_disk_of_the_host_itself_is_never_taken() {
        for disk in host::own_disks().expect("the host does not say which disk it is on") {
            let why = check(&disk).expect_err("the disk of the host is taken");
            assert!(why.contains("this computer"), "{disk}: {why}");
            assert!(open_device(&disk).is_err(), "{disk}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn l_fr16_a_device_goes_with_who_asked_for_it() {
        let path = std::env::temp_dir().join(format!("dsx-held-{}", std::process::id()));
        std::fs::write(&path, vec![7; 8192]).unwrap();
        let open = || File::open(&path).unwrap();
        let held = Held {
            disk: open(),
            size: 8192,
            sector: 4096,
            written: false,
            kept: vec![open(), open()],
        };
        let (one, other) = std::os::unix::net::UnixStream::pair().unwrap();
        let taking = std::thread::spawn(move || Held::take(&mut Passing::new(other)));
        held.give(&mut Passing::new(one), b"key").unwrap();
        let (key, taken) = taking.join().unwrap().unwrap();
        assert_eq!(key, b"key");
        assert_eq!(
            (taken.size, taken.sector, taken.kept.len()),
            (8192, 4096, 2)
        );
        assert!(!taken.lent(false).unwrap().is_written());
        let (one, other) = std::os::unix::net::UnixStream::pair().unwrap();
        refuse(&mut Passing::new(one), b"key", "it is in use").unwrap();
        let why = Held::take(&mut Passing::new(other)).unwrap_err();
        assert_eq!(why.to_string(), "it is in use");
        std::fs::remove_file(path).unwrap();
    }
}
