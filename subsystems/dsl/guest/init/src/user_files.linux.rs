//! Where all that a distribution and its user write is: the kernel's `hosted_data` file system, which
//! has what each file holds in a file of its own in a folder of the host's, and the names, owners and
//! attributes in a small ext4. Its disk comes empty from the host, and the first start makes it
//! ([`crate::names_disk`]).
//!
//! A distribution of DSL's first builds has all of it in one ext4 instead, the old disk. Its files are
//! copied once, at a start, and the old disk is only read. The distribution has either all of the
//! copy or the old disk as it was: the copy counts from when its folder gets its name, and a copy that
//! did not get so far is thrown away before the old disk is written again. The host deletes the old
//! disk at a later start, once a file in its folder says that the copy is there.
//!
//! What an imported distribution's container engines kept comes in the same way ([`STORES`]), on a disk
//! that the host's import made, an EROFS. It has nothing else, so there is no going on without the copy.
//!
//! [`STORES`]: dsl_base_protocol::files::STORES

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// The folder of what the distribution's programs wrote. Others beside it are DSL's own.
pub use dsl_base_protocol::files::USER_FILES as FILES;
use dsl_base_protocol::files::{LIMIT_IS, LIMIT_LINK, LIMIT_NONE};
use dsx_transport::host_link;

use crate::carry;
use crate::disks;
use crate::services;
use crate::sys::{self, c_path, fail, mount};

/// The host's folder that a distribution's data is in is this and the distribution's id.
const HOST_FOLDER: &str = "data-";
/// What the files hold, and the file that says that the old disk was copied, in that folder.
const CONTENTS: &str = "contents";
const CARRIED: &str = "carried";
/// What an imported distribution's user had turned on, which only the host's import writes there.
const TURNED_ON: &str = "turned-on";

/// When each job last started ([`crate::jobs`]).
const JOBS: &str = "jobs";
/// Where the copy is made.
const CARRYING: &str = "carrying";

/// What is deleted goes back to the host. The kernel would fill the tables of every inode the disk
/// may ever have, gigabytes that nobody reads, so it is told not to.
const EXT4: &str = "discard,noinit_itable";
const FLAGS: libc::c_ulong = libc::MS_NODEV | libc::MS_NOATIME;

/// Mounts the user's files of the distribution `id` at `data`. `place` is the folder of its file
/// systems.
pub fn mount_at(data: &Path, id: &str, place: &Path) -> io::Result<()> {
    let user = User { id, data, place };
    if !disks::NAMES.add(id)? {
        return Err(io::Error::other("the user's files are not there"));
    }
    if !disks::OLD.add(id)? {
        return user.mount_files();
    }
    let old = disks::OLD.path(id).to_string_lossy().into_owned();
    match user.mount_carried(&old)? {
        Ok(()) => Ok(()),
        Err(why) if holds(&old)? == Some(EROFS) => Err(why),
        Err(why) => {
            eprintln!("dsl-init: {id} keeps its files on their old disk: {why}");
            mount(&old, data, "ext4", FLAGS, EXT4)
        }
    }
}

struct User<'a> {
    id: &'a str,
    data: &'a Path,
    place: &'a Path,
}

impl User<'_> {
    fn disk(&self) -> String {
        disks::NAMES.path(self.id).to_string_lossy().into_owned()
    }

    /// Mounts the files at their new places, which may have none yet.
    fn mount_files(&self) -> io::Result<()> {
        let (disk, names) = (self.disk(), self.place.join("names"));
        if is_blank(&disk)? {
            format(&disk)?;
        }
        mount(&disk, &names, "ext4", FLAGS, EXT4)?;
        // The host's files hold what the guest's do and nothing else, and so there is one cache of them.
        let mut contents = format!("contents={HOST_FOLDER}{}/{CONTENTS},plain", self.id);
        if let Some((limit, used)) = limit(self.id)? {
            contents += &format!(",limit={limit},used={used}");
        }
        let source = names.to_string_lossy();
        let mounted = mount(&source, self.data, "hosted_data", FLAGS, &contents);
        // That has a mount of its own of the ext4, which nobody else has a use for.
        sys::unmount(&names);
        mounted
    }

    /// As [`User::mount_files`], for a distribution with an old disk, whose files are copied unless
    /// they were. The inner error says why the old disk is to be used on, and then nothing is
    /// mounted and no copy is left. The outer one is a doubt which of the two has the user's files.
    fn mount_carried(&self, old: &str) -> io::Result<io::Result<()>> {
        let is_new = is_blank(&self.disk())?;
        match self.mount_files() {
            Err(why) if is_new => return Ok(Err(why)),
            mounted => mounted?,
        }
        if !self.data.join(FILES).exists() {
            if self.data.join(CARRYING).exists() {
                // A start that was cut off in the middle.
                self.start_over()?;
                self.mount_files()?;
            }
            if let Err(why) = self.carry(old) {
                self.start_over()?;
                return Ok(Err(why));
            }
        }
        if let Err(why) = self.say_carried() {
            // The old disk stays, and the next start says it again.
            eprintln!("dsl-init: the old disk of {} stays: {why}", self.id);
        }
        Ok(Ok(()))
    }

    /// Copies the files of the old disk.
    fn carry(&self, old: &str) -> io::Result<()> {
        let carrying = self.data.join(CARRYING);
        fs::create_dir(&carrying)?;
        if let Some(kind) = holds(old)? {
            let from = self.place.join("old");
            mount(old, &from, kind, FLAGS | libc::MS_RDONLY, "")?;
            let copied = self.copy(&from, &carrying, kind);
            sys::unmount(&from);
            copied?;
        } else {
            fs::create_dir(carrying.join(FILES))?;
        }
        // All of it is on the host's disk before it has its name, which is what makes it count.
        sync(self.data)?;
        if carrying.join(JOBS).exists() {
            fs::rename(carrying.join(JOBS), self.data.join(JOBS))?;
        }
        fs::rename(carrying.join(FILES), self.data.join(FILES))?;
        fs::remove_dir(&carrying)?;
        sync(self.data)?;
        // The kernel would keep what it knows of every file that was copied.
        if let Err(why) = fs::write("/proc/sys/vm/drop_caches", "3") {
            eprintln!("dsl-init: the kernel keeps what it read: {why}");
        }
        println!("dsl-init: {} has its files at their new place", self.id);
        Ok(())
    }

    fn copy(&self, from: &Path, carrying: &Path, kind: &str) -> io::Result<()> {
        let ((all, left), (_, room)) = (space(from)?, space(self.data)?);
        let needed = all.saturating_sub(left);
        // The names take room too. An EROFS counts the holes of its files, which take none.
        if kind != EROFS && room < needed + needed / 20 {
            let why = format!(
                "a copy of its files takes {} MiB, and {} MiB are free",
                needed >> 20,
                room >> 20
            );
            return Err(io::Error::new(io::ErrorKind::StorageFull, why));
        }
        println!("dsl-init: copying {} MiB of {}", needed >> 20, self.id);
        for name in [JOBS, FILES] {
            if from.join(name).exists() {
                carry::copy(
                    &from.join(name),
                    &carrying.join(name),
                    &carrying.join("links"),
                )?;
            } else if name == FILES {
                fs::create_dir(carrying.join(name))?;
            }
        }
        Ok(())
    }

    /// Throws away what is at the new places. Nothing of the user's is there alone.
    fn start_over(&self) -> io::Result<()> {
        sys::unmount(self.data);
        let emptied = in_host_folder(self.id, self.place, |folder| {
            fs::remove_dir_all(folder.join(CONTENTS))?;
            fs::create_dir(folder.join(CONTENTS))
        });
        if let Err(why) = emptied {
            // They go as the numbers of new files come to them.
            eprintln!(
                "dsl-init: some of what was copied for {} stays: {why}",
                self.id
            );
        }
        format(&self.disk())
    }

    /// Tells the host that it may delete the old disk.
    fn say_carried(&self) -> io::Result<()> {
        in_host_folder(self.id, self.place, |folder| {
            fs::File::create(folder.join(CARRIED))?.sync_all()
        })
    }
}

/// The most that the files of the distribution `id` may take, when the user set a limit, and what they
/// take now, as the host counts it. Nothing writes to them until they are mounted.
fn limit(id: &str) -> io::Result<Option<(u64, u64)>> {
    let Some(link) = host_link::link(LIMIT_LINK)? else {
        return Ok(None);
    };
    let failed = |why: String| io::Error::other(format!("the limit of {id}: {why}"));
    let mut host = host_link::framed(link);
    let told = host
        .send(id.as_bytes())
        .and_then(|()| host.recv(None))
        .map_err(|why| failed(why.to_string()))?;
    let text = String::from_utf8_lossy(told.get(1..).unwrap_or_default()).into_owned();
    let numbers = |text: &str| {
        let (limit, used) = text.split_once(' ')?;
        Some((limit.parse().ok()?, used.parse().ok()?))
    };
    match told.first() {
        Some(&LIMIT_NONE) => Ok(None),
        Some(&LIMIT_IS) => numbers(&text).ok_or_else(|| failed(text)).map(Some),
        _ => Err(failed(text)),
    }
}

/// Makes the services that the user of an imported distribution had turned on the user's again, once.
/// `place` is the folder of the distribution's file systems, and `place_of` gives where a path of the
/// distribution is among the user's files, with the folders it is in.
pub fn turn_on(
    id: &str,
    place: &Path,
    place_of: impl Fn(&str) -> io::Result<PathBuf>,
) -> io::Result<()> {
    in_host_folder(id, place, |folder| {
        let list = folder.join(TURNED_ON);
        let text = match fs::read_to_string(&list) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(()),
            text => text?,
        };
        for line in text.lines() {
            let Some((path, target)) = line.split_once('\t') else {
                continue;
            };
            // The list is of the tarball, which anybody may have written.
            if !services::turns_on(Path::new(path)) {
                continue;
            }
            let file = place_of(path)?;
            if fs::symlink_metadata(&file).is_ok() {
                continue;
            }
            match target {
                "" => fs::write(&file, "")?,
                target => std::os::unix::fs::symlink(target, &file)?,
            }
        }
        fs::remove_file(&list)
    })
}

/// Does something in the host's folder of the data of the distribution `id`.
fn in_host_folder(
    id: &str,
    place: &Path,
    what: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let folder = place.join("host");
    let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    mount(&format!("{HOST_FOLDER}{id}"), &folder, "hosted", flags, "")?;
    let done = what(&folder);
    sys::unmount(&folder);
    done
}

/// How much a file system holds at most, and how much of that is free, in bytes.
fn space(at: &Path) -> io::Result<(u64, u64)> {
    // SAFETY: plain data, for which all zeros is a value.
    let mut about: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path, and room for the answer.
    if unsafe { libc::statvfs(c_path(at).as_ptr(), &mut about) } != 0 {
        return Err(fail(&format!("the room of {}", at.display())));
    }
    let bytes = |blocks| blocks * about.f_frsize;
    Ok((bytes(about.f_blocks), bytes(about.f_bavail)))
}

/// Whether the kernel has the file system with the names of the files of `id` still.
pub fn is_in_use(id: &str) -> bool {
    let disk = disks::NAMES.path(id);
    (disk.file_name()).is_some_and(|name| Path::new("/sys/fs/ext4").join(name).exists())
}

/// Has all that was written to the file system `at` is in on the host's disk.
pub fn sync(at: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    let folder = fs::File::open(at)?;
    // SAFETY: an open descriptor.
    match unsafe { libc::syncfs(folder.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(fail("writing the files to the disk")),
    }
}

/// The file system on a disk that the host's import made.
const EROFS: &str = "erofs";
/// How much of a disk says what it holds.
const START: u64 = 64 << 10;

/// Whether nothing was ever written on the disk.
fn is_blank(disk: &str) -> io::Result<bool> {
    Ok(holds(disk)?.is_none())
}

/// The file system on the disk, or `None` when nothing was ever written on it. One that holds something
/// else is refused, so nothing of the user's is ever written over.
fn holds(disk: &str) -> io::Result<Option<&'static str>> {
    let mut start = Vec::new();
    // A disk may be shorter than that.
    fs::File::open(disk)?.take(START).read_to_end(&mut start)?;
    match start.get(1024..1024 + 58) {
        Some([0xe2, 0xe1, 0xf5, 0xe0, ..]) => Ok(Some(EROFS)),
        Some([.., 0x53, 0xef]) => Ok(Some("ext4")),
        Some(_) if start.iter().all(|byte| *byte == 0) => Ok(None),
        _ => {
            let why = format!("{disk} holds something that is not DSL's");
            Err(io::Error::new(io::ErrorKind::InvalidData, why))
        }
    }
}

/// Makes the ext4 on `disk`.
fn format(disk: &str) -> io::Result<()> {
    let made = (fs::File::options().read(true).write(true).open(disk))
        .and_then(|mut disk| crate::names_disk::write(&mut disk));
    made.map_err(|why| io::Error::new(why.kind(), format!("no file system on {disk}: {why}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr15_a_disk_is_known_by_what_it_begins_with() {
        let name = format!("dsl-init-disk-{}", std::process::id());
        let disk = std::env::temp_dir().join(name);
        let held = |magic: &[u8], at: usize, length: usize| {
            let mut bytes = vec![0; length];
            bytes[at..at + magic.len()].copy_from_slice(magic);
            fs::write(&disk, bytes).unwrap();
            holds(&disk.to_string_lossy()).map_err(|why| why.to_string())
        };
        assert_eq!(held(b"", 0, 1 << 20), Ok(None));
        assert_eq!(held(&[0x53, 0xef], 1080, 1 << 20), Ok(Some("ext4")));
        // The smallest that an import makes.
        let magic = 0xE0F5_E1E2_u32.to_le_bytes();
        assert_eq!(held(&magic, 1024, 3 * 4096), Ok(Some(EROFS)));
        assert!(held(b"mine", 5000, 1 << 20).unwrap_err().contains("DSL's"));
        fs::remove_file(&disk).unwrap();
    }
}
