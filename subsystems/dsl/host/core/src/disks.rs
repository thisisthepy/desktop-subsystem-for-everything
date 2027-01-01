//! The disks of the host that the user has a distribution have: `dsl mount` and `dsl unmount`.
//!
//! A disk is a device or the file of an image. This service has it open, with nothing else of the host using
//! it, and lends it to the kernel of one distribution ([`crate::held`]): the kernel's process can open neither
//! itself. The guest makes a disk of it and mounts its file systems in every system of that distribution. One
//! distribution has it at a time, as two kernels that write one file system would destroy it.
//!
//! A device is opened by whoever the host gives an administrator's rights to ([`rights`]), and only the open
//! one comes here. The host has a disk back once it is unmounted, or the distribution is off.

use std::sync::{Mutex, MutexGuard, PoisonError};

use dsl_base_protocol::types::{AttachDisk, DetachDisk, DiskDone};
use dsl_base_protocol::Body;
use dsl_integration_protocol::{AttachedDisk, DiskMounted, MountDisk};
use dsx_files::folder::LentDisk;
use dsx_files::host_disk::{self, Held, Named};

use crate::kernels::Guest;
use crate::power::Power;
use crate::systems::kernel_of;

pub mod commands;
pub mod rights;

/// Where a distribution has what is mounted of them.
const PLACE: &str = "/media/";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A disk that a distribution has.
struct Given {
    kernel: String,
    /// As the user named it.
    disk: String,
    /// What it is called in the guest's `/dev`.
    name: String,
    /// Each partition that was named, or 0, and the name of the folder that it is mounted at.
    mounted: Vec<(u32, String)>,
    /// What keeps a device from the host. It goes after the kernel's process has the disk no longer.
    _device: Option<Held>,
}

/// The disks that the distributions have.
#[derive(Default)]
pub struct Disks {
    now: Mutex<Vec<Given>>,
    /// Held while one is mounted or unmounted.
    changing: Mutex<()>,
}

/// The disks of a distribution for a program that reads JSON.
pub fn shown(disks: &[AttachedDisk]) -> Vec<serde_json::Value> {
    let one = |disk: &AttachedDisk| serde_json::json!({ "disk": disk.disk, "name": disk.name, "places": disk.places });
    disks.iter().map(one).collect()
}

/// The name of the kernel's folder with the disk `name`.
fn folder_of(name: &str) -> String {
    format!("disk-{name}")
}

/// `text` as the name of a folder: what `/` and the like stood for is a `-`.
fn as_name(text: &str) -> Option<String> {
    let plain = |letter: char| match letter {
        '/' | '\0'..='\x1f' => '-',
        letter => letter,
    };
    let name: String = text.trim().chars().map(plain).collect();
    let is_one = !name.is_empty() && name != "." && name != ".." && name.len() <= 200;
    is_one.then_some(name)
}

/// What is known of a disk that a distribution has, as in [`Given`].
struct Known {
    kernel: String,
    name: String,
    mounted: Vec<(u32, String)>,
}

impl Given {
    fn shown(&self) -> AttachedDisk {
        let place = |(_, name): &(u32, String)| format!("{PLACE}{name}");
        AttachedDisk {
            disk: self.disk.clone(),
            name: self.name.clone(),
            places: self.mounted.iter().map(place).collect(),
        }
    }
}

impl Disks {
    /// The first name in the guest's `/dev` that none of the kernel's disks has.
    fn free_name(&self, kernel: &str) -> Result<String, String> {
        let now = lock(&self.now);
        let is_free = |name: &String| {
            let own = now.iter().filter(|one| one.kernel == kernel);
            !own.into_iter().any(|one| one.name == *name)
        };
        let mut all = ('a'..='z').map(|letter| format!("sd{letter}"));
        all.find(is_free)
            .ok_or_else(|| "a distribution has 26 of these disks at the most".to_owned())
    }

    /// The name of the folder that a file system is mounted at: the one that was asked for, or one made of the
    /// disk's.
    fn free_folder(&self, kernel: &str, asked: &MountDisk, disk: &Named) -> Result<String, String> {
        let now = lock(&self.now);
        let is_taken = |name: &str| {
            let own = now.iter().filter(|one| one.kernel == kernel);
            own.flat_map(|one| &one.mounted)
                .any(|(_, taken)| taken == name)
        };
        if !asked.name.is_empty() {
            let name = as_name(&asked.name).filter(|name| *name == asked.name);
            let name = name.ok_or_else(|| format!("{} is no name of a folder", asked.name))?;
            return match is_taken(&name) {
                true => Err(format!("another disk is at {PLACE}{name}")),
                false => Ok(name),
            };
        }
        let mut name = as_name(&disk.short()).unwrap_or_else(|| "disk".to_owned());
        if asked.partition != 0 {
            name.push_str(&format!("p{}", asked.partition));
        }
        let others = (2..).map(|number| format!("{name}-{number}"));
        let mut names = std::iter::once(name.clone()).chain(others);
        // There is always a next one.
        Ok(names.find(|name| !is_taken(name)).unwrap_or(name))
    }

    /// The disks of `kernel`, for whoever shows them.
    fn shown(&self, kernel: &str) -> Vec<AttachedDisk> {
        let now = lock(&self.now);
        let own = now.iter().filter(|one| one.kernel == kernel);
        own.map(Given::shown).collect()
    }

    /// Whether `disk` is a distribution's: which one's, what it is called there, and which of its partitions
    /// are mounted.
    fn find(&self, disk: &str) -> Option<Known> {
        let now = lock(&self.now);
        let one = now.iter().find(|one| one.disk == disk)?;
        Some(Known {
            kernel: one.kernel.clone(),
            name: one.name.clone(),
            mounted: one.mounted.clone(),
        })
    }
}

impl Power {
    /// Has the distribution of `asked`, which runs, have a disk, and mounts it unless only the disk is wanted.
    /// `bring` gets a device that only an administrator may open, by its name.
    pub fn mount_disk(
        &self,
        asked: &MountDisk,
        bring: impl FnOnce(&str) -> Result<Held, String>,
    ) -> Result<DiskMounted, String> {
        let kernel = kernel_of(&asked.distribution);
        let disk = Named::parse(&asked.disk).map_err(|why| why.to_string())?;
        let text = disk.text();
        let other = || {
            let has = self.disks.find(&text)?.kernel;
            (has != kernel)
                .then(|| format!("{has} has {text}; `dsl unmount {text}` takes it away there"))
        };
        if let Some(why) = other() {
            return Err(why);
        }
        // The user may take their time to answer, and others mount theirs meanwhile.
        let device = match &disk {
            Named::Device(name) if self.disks.find(&text).is_none() => {
                host_disk::check(name)?;
                Some(bring(name)?)
            }
            _ => None,
        };
        let _alone = lock(&self.disks.changing);
        if let Some(why) = other() {
            return Err(why);
        }
        let guest = self.kernels.of(kernel).ok_or("the distribution stops")?;
        let known = self.disks.find(&text);
        let is_new = known.is_none();
        let (name, mounted) = match known {
            Some(known) => (known.name, known.mounted),
            None => (self.disks.free_name(kernel)?, Vec::new()),
        };
        let folder = match asked.bare {
            true => String::new(),
            false => {
                if let Some((_, at)) = mounted.iter().find(|(one, _)| *one == asked.partition) {
                    return Err(format!("it is mounted at {PLACE}{at} already"));
                }
                self.disks.free_folder(kernel, asked, &disk)?
            }
        };
        let mut attach = AttachDisk {
            disk: name.clone(),
            bare: asked.bare,
            partition: asked.partition,
            kind: asked.kind.clone(),
            options: asked.options.clone(),
            name: folder.clone(),
            ..AttachDisk::default()
        };
        if is_new {
            let lent = lent(&disk, device.as_ref())?;
            attach.only_read = !lent.is_written();
            attach.folder = folder_of(&name);
            let held = guest.held().ok_or("the distribution stops")?;
            held.lend_disk(&attach.folder, lent)?;
        }
        let done = self.ask_disk(&guest, |request| {
            let attach = AttachDisk { request, ..attach };
            Body::AttachDisk(attach)
        });
        let done = done.and_then(|done| match done.failure.as_str() {
            "" => Ok(done),
            why => Err(why.to_owned()),
        });
        let done = match done {
            Ok(done) => done,
            Err(why) => {
                if is_new {
                    // The kernel's process lets go of it before the host has the device back.
                    if let Some(held) = guest.held() {
                        held.take_disk(&folder_of(&name));
                    }
                }
                return Err(format!("{text}: {why}"));
            }
        };
        let place = match asked.bare {
            true => String::new(),
            false => format!("{PLACE}{folder}"),
        };
        let shown = {
            let mut now = lock(&self.disks.now);
            if is_new {
                now.push(Given {
                    kernel: kernel.to_owned(),
                    disk: text.clone(),
                    name,
                    mounted: Vec::new(),
                    _device: device,
                });
            }
            let own = now.iter_mut().find(|one| one.disk == text);
            own.map(|own| {
                if !asked.bare {
                    own.mounted.push((asked.partition, folder));
                }
                own.shown()
            })
        };
        if !guest.answers() {
            // It went just now, maybe before this disk was known to go with it.
            self.disks_are_gone(kernel);
            return Err("the distribution stopped before it was done".to_owned());
        }
        self.tell_disks(kernel);
        Ok(DiskMounted {
            error: String::new(),
            disk: shown,
            place,
            partitions: done.partitions,
        })
    }

    /// Takes the disk `disk` away from the distribution that has it, or every one without a name, once what was
    /// written is on it. One that could not be taken away stays, and the error says why.
    pub fn unmount_disks(&self, disk: &str) -> Result<(), String> {
        // An image may be gone by now, and is found by what it was called then.
        let text = match Named::parse(disk) {
            Ok(named) if !disk.is_empty() => named.text(),
            _ => disk.to_owned(),
        };
        let _alone = lock(&self.disks.changing);
        let all: Vec<String> = {
            let now = lock(&self.disks.now);
            let wanted = now.iter().filter(|one| disk.is_empty() || one.disk == text);
            wanted.map(|one| one.disk.clone()).collect()
        };
        if all.is_empty() && !disk.is_empty() {
            return Err(format!("no distribution has {text}"));
        }
        let failed: Vec<String> = (all.iter())
            .filter_map(|disk| self.unmount(disk).err().map(|why| format!("{disk}: {why}")))
            .collect();
        match failed.is_empty() {
            true => Ok(()),
            false => Err(failed.join("\n")),
        }
    }

    fn unmount(&self, disk: &str) -> Result<(), String> {
        let Some(Known {
            kernel,
            name,
            mounted,
        }) = self.disks.find(disk)
        else {
            return Ok(());
        };
        let Some(guest) = self.kernels.of(&kernel) else {
            return Ok(());
        };
        let done = self.ask_disk(&guest, |request| {
            Body::DetachDisk(DetachDisk {
                request,
                disk: name.clone(),
                names: mounted.iter().map(|(_, name)| name.clone()).collect(),
            })
        });
        // One whose kernel went meanwhile had it unmounted before that.
        let Ok(done) = done else {
            return Ok(());
        };
        let stays = !done.failure.is_empty();
        if !stays {
            if let Some(held) = guest.held() {
                held.take_disk(&folder_of(&name));
            }
        }
        let gone = {
            let mut now = lock(&self.disks.now);
            match now.iter().position(|one| one.disk == disk) {
                Some(at) if !stays => Some(now.swap_remove(at)),
                Some(at) => {
                    now[at].mounted.retain(|(_, name)| done.left.contains(name));
                    None
                }
                None => None,
            }
        };
        drop(gone);
        self.tell_disks(&kernel);
        match (stays, done.warning.is_empty()) {
            (true, _) => Err(done.failure),
            (false, false) => Err(format!("the host has it back, but {}", done.warning)),
            (false, true) => Ok(()),
        }
    }

    /// Asks the guest for something of its disks, and waits until it is done.
    fn ask_disk(&self, guest: &Guest, body: impl FnOnce(u64) -> Body) -> Result<DiskDone, String> {
        let asked = guest.ask_disk(|request| self.shells.tell_guest(&guest.kernel, body(request)));
        asked
            .and_then(|answer| answer.recv().ok())
            .ok_or_else(|| "the distribution stopped before it was done".to_owned())
    }

    fn tell_disks(&self, kernel: &str) {
        self.session.disks(kernel, self.disks.shown(kernel));
    }

    /// The process of `kernel` is gone, and has nothing open any more. Its guest unmounted what it had, unless
    /// it ended by itself: a file system with a journal is whole then too.
    pub(crate) fn disks_are_gone(&self, kernel: &str) {
        let gone: Vec<Given> = {
            let mut now = lock(&self.disks.now);
            let (gone, left) = std::mem::take(&mut *now)
                .into_iter()
                .partition(|one| one.kernel == kernel);
            *now = left;
            gone
        };
        if !gone.is_empty() {
            drop(gone);
            self.tell_disks(kernel);
        }
    }
}

/// The disk for the kernel's process.
fn lent(disk: &Named, device: Option<&Held>) -> Result<LentDisk, String> {
    match (disk, device) {
        (Named::File(path), _) => host_disk::open_image(path, false).map_err(|why| why.to_string()),
        (Named::Device(name), Some(device)) => {
            (device.lent(false)).map_err(|why| format!("{name}: {why}"))
        }
        (Named::Device(name), None) => Err(format!("{name} went away just now; mount it again")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(kernel: &str, disk: &str, name: &str, mounted: &[(u32, &str)]) -> Given {
        Given {
            kernel: kernel.into(),
            disk: disk.into(),
            name: name.into(),
            mounted: mounted
                .iter()
                .map(|(part, name)| (*part, (*name).to_owned()))
                .collect(),
            _device: None,
        }
    }

    #[test]
    fn l_fr16_each_disk_has_a_name_of_its_own_in_its_distribution() {
        let disks = Disks::default();
        *lock(&disks.now) = vec![
            given("a", "/x/one.img", "sda", &[(0, "one"), (2, "onep2")]),
            given("b", "/x/two.img", "sdb", &[]),
        ];
        assert_eq!(disks.free_name("a").unwrap(), "sdb");
        assert_eq!(disks.free_name("b").unwrap(), "sda");
        let named = |name: &str, partition| MountDisk {
            name: name.into(),
            partition,
            ..MountDisk::default()
        };
        let disk = Named::File("/y/one.vhdx".into());
        let folder = |kernel: &str, asked| disks.free_folder(kernel, &asked, &disk);
        assert_eq!(folder("a", named("", 0)).unwrap(), "one-2");
        assert_eq!(folder("a", named("", 2)).unwrap(), "onep2-2");
        assert_eq!(folder("b", named("", 0)).unwrap(), "one");
        assert_eq!(folder("a", named("mine", 0)).unwrap(), "mine");
        assert!(folder("a", named("one", 0)).is_err());
        for name in ["..", ".", "a/b", " ", "../x"] {
            assert!(folder("a", named(name, 0)).is_err(), "{name}");
        }
        let shown = disks.shown("a");
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].places, ["/media/one", "/media/onep2"]);
    }
}
