//! The disks of the distributions: files of the host's that the kernel makes a disk of when this program
//! asks for it, and closes again. So a distribution that was installed while DSL runs has its disks as
//! any other, and one that is off can be moved or deleted on the host.

use std::io;
use std::path::{Path, PathBuf};

use dsx_base::number::number;

/// Where the kernel is asked. It listens to root outside of every distribution alone.
const HOSTED: &str = "/sys/devices/platform/hosted";

/// What the guest does with a disk.
#[derive(Clone, Copy)]
pub enum Use {
    Reads,
    Writes,
    /// It begins small, and grows as there is more in it.
    Grows,
}

/// The disk of one kind that a distribution has: the file `file` in the host's folder `<prefix><id>`,
/// at [`Disk::path`].
pub struct Disk {
    pub prefix: &'static str,
    pub file: &'static str,
    pub used: Use,
}

pub const SYSTEM: Disk = Disk {
    prefix: "system-",
    file: "system.erofs",
    used: Use::Reads,
};
pub const NAMES: Disk = Disk {
    prefix: "data-",
    file: "names.img",
    used: Use::Grows,
};
pub const OLD: Disk = Disk {
    prefix: "old-",
    file: "data.img",
    used: Use::Writes,
};

/// The longest name that the kernel gives a disk.
const LONGEST: usize = 31;

impl Disk {
    /// What the kernel calls the disk of `id`: a number stands for an id that is too long, as one of a
    /// desktop that was added to a distribution may be.
    fn name(&self, id: &str) -> String {
        let name = format!("{}{id}", self.prefix);
        if name.len() <= LONGEST {
            return name;
        }
        format!("{}{:016x}", self.prefix, number(id.as_bytes()))
    }

    pub fn path(&self, id: &str) -> PathBuf {
        Path::new("/dev").join(self.name(id))
    }

    /// The words that ask the kernel for it.
    fn asked(&self, id: &str) -> String {
        let how = match self.used {
            Use::Reads => "read",
            Use::Writes => "write",
            Use::Grows => "grow",
        };
        let (name, folder) = (self.name(id), format!("{}{id}", self.prefix));
        format!("{how} {name}={folder}/{}", self.file)
    }

    /// Has the disk of `id` there. False when the host has no such file.
    pub fn add(&self, id: &str) -> io::Result<bool> {
        match std::fs::write(Path::new(HOSTED).join("add"), self.asked(id)) {
            // It is there since an earlier start.
            Err(why) if why.kind() == io::ErrorKind::AlreadyExists => Ok(true),
            Err(why) if why.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(why) => Err(said(&self.path(id), &why)),
            Ok(()) => Ok(true),
        }
    }
}

/// Has the disk `name` there, which is somebody else's: the host lends it by the folder `folder`.
pub fn attach(name: &str, folder: &str, only_read: bool) -> io::Result<()> {
    let how = if only_read { "attach-read" } else { "attach" };
    let asked = format!("{how} {name}={folder}/disk");
    std::fs::write(Path::new(HOSTED).join("add"), asked)
}

/// Lets go of the disk `name`, which has all that was written to it when this returns. The error is of the
/// kind [`io::ErrorKind::ResourceBusy`] while it is in use, and it stays then.
pub fn detach(name: &str) -> io::Result<()> {
    std::fs::write(Path::new(HOSTED).join("remove"), name)
}

/// Closes the disks of `id`. The error is of the kind [`io::ErrorKind::ResourceBusy`] while one is in
/// use, which then stays.
pub fn remove(id: &str) -> io::Result<()> {
    for disk in [OLD, NAMES, SYSTEM] {
        match std::fs::write(Path::new(HOSTED).join("remove"), disk.name(id)) {
            // It never started, or has no such disk.
            Err(why) if why.kind() == io::ErrorKind::NotFound => {}
            Err(why) => return Err(said(&disk.path(id), &why)),
            Ok(()) => {}
        }
    }
    Ok(())
}

fn said(disk: &Path, why: &io::Error) -> io::Error {
    io::Error::new(why.kind(), format!("{}: {why}", disk.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr13_a_distributions_disks_are_files_in_folders_of_its_own() {
        let asked = [SYSTEM, NAMES, OLD].map(|disk| disk.asked("a"));
        assert_eq!(
            asked,
            [
                "read system-a=system-a/system.erofs",
                "grow data-a=data-a/names.img",
                "write old-a=old-a/data.img"
            ]
        );
        assert_eq!(NAMES.path("a"), Path::new("/dev/data-a"));
    }

    #[test]
    fn x_fr39_a_desktops_disk_has_a_name_that_the_kernel_takes() {
        // The longest distribution there is keeps the names it had.
        let longest = "a".repeat(24);
        assert_eq!(SYSTEM.name(&longest), format!("system-{longest}"));
        let id = format!("{longest}+zorin-18-core");
        for disk in [SYSTEM, NAMES, OLD] {
            assert!(disk.name(&id).len() <= LONGEST);
            assert!(disk.asked(&id).contains(&format!("={}{id}/", disk.prefix)));
        }
        let other = format!("{}b+zorin-18-core", "a".repeat(23));
        assert_ne!(SYSTEM.name(&id), SYSTEM.name(&other));
    }
}
