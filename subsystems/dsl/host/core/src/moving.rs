//! Copies a distribution's folder to another drive, with the holes of its files. The files are read and
//! written through the core's own access to the host's folders, which knows holes on every host.

use std::io;
use std::path::Path;

use dsx_files::folder::{Errno, Folders, FILE, FOLDER, OWN, READ, WRITE};
use dsx_files::guest_view::errno::{EIO, ENOSPC};

use crate::install::{size, Host};

/// How much is copied at a time.
const CHUNK: usize = 1 << 20;

const FROM: usize = 0;
const TO: usize = 1;

/// Copies all that is in `from` to `to`, which is there and empty. It is on the disk when this returns.
pub fn copy(from: &Path, to: &Path, host: &mut dyn Host) -> Result<(), String> {
    let both = [
        ("from".to_owned(), from.to_owned()),
        ("to".to_owned(), to.to_owned()),
    ];
    let mut copy = Copy {
        folders: Folders::new(&both).map_err(|why| why.to_string())?,
        chunk: vec![0; CHUNK],
        from,
    };
    let needed = copy.each("", &mut |copy, path, kind| match kind {
        FILE => copy.taken(path),
        _ => Ok(0),
    })?;
    let room = host
        .room(to)
        .map_err(|why| format!("{}: {why}", to.display()))?;
    if room < needed {
        return Err(format!(
            "{} has {} free, and the distribution takes {}",
            to.display(),
            size(room),
            size(needed)
        ));
    }
    host.say(&format!("copying {} to {}", size(needed), to.display()));
    copy.each("", &mut Copy::one)?;
    copy.sync_names().map_err(|number| copy.at("", number))
}

struct Copy<'a> {
    folders: Folders,
    chunk: Vec<u8>,
    from: &'a Path,
}

/// What is done with each file and folder: its path, and which of the two it is.
type Each<'e, 'a> = &'e mut dyn FnMut(&mut Copy<'a>, &str, u32) -> Result<u64, Errno>;

impl<'a> Copy<'a> {
    fn at(&self, path: &str, number: Errno) -> String {
        // These numbers are Linux's on every host.
        let why = match number {
            ENOSPC => "the drive is full".to_owned(),
            number => format!("the host's error {number}"),
        };
        format!("{}{path}: {why}", self.from.display())
    }

    /// Goes through the folder `path`, and adds up what `each` gives. A folder comes before what is in
    /// it.
    fn each(&mut self, path: &str, each: Each<'_, 'a>) -> Result<u64, String> {
        let place = self.from.join(path.trim_start_matches('/'));
        let at = |why: io::Error| format!("{}: {why}", place.display());
        let mut all = 0;
        for entry in std::fs::read_dir(&place).map_err(at)? {
            let entry = entry.map_err(at)?;
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| format!("{}: a name in it is no text", place.display()))?;
            let path = format!("{path}/{name}");
            let kind = entry.file_type().map_err(at)?;
            let kind = match (kind.is_dir(), kind.is_file()) {
                (true, _) => FOLDER,
                (_, true) => FILE,
                _ => return Err(format!("{}{path} is no file", self.from.display())),
            };
            all += each(self, &path, kind).map_err(|number| self.at(&path, number))?;
            if kind == FOLDER {
                all += self.each(&path, each)?;
            }
        }
        Ok(all)
    }

    /// The bytes of a file that are not in holes.
    fn taken(&mut self, path: &str) -> Result<u64, Errno> {
        let mut taken = 0;
        self.parts(path, |_, _, _, length| {
            taken += length;
            Ok(())
        })?;
        Ok(taken)
    }

    /// Has `part` see each part of a file that is no hole: the open file, where it begins, and its length.
    fn parts(
        &mut self,
        path: &str,
        mut part: impl FnMut(&mut Self, u64, u64, u64) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let (file, about) = self.folders.open(FROM, path.as_bytes(), READ)?;
        let mut at = 0;
        let mut done = Ok(());
        while at < about.size && done.is_ok() {
            done = self
                .folders
                .hole(file, at, about.size - at)
                .and_then(|hole| {
                    let begin = at;
                    at = hole.end.max(hole.start);
                    match hole.start > begin {
                        true => part(self, file, begin, hole.start - begin),
                        false => Ok(()),
                    }
                });
        }
        self.folders.close(file);
        done
    }

    fn one(&mut self, path: &str, kind: u32) -> Result<u64, Errno> {
        self.folders.make(TO, path.as_bytes(), kind)?;
        if kind == FOLDER {
            return Ok(0);
        }
        let length = self.folders.look(FROM, path.as_bytes())?.size;
        let has_holes = self.taken(path)? < length;
        // One without a hole does not get the mark of files that have them.
        let how = if has_holes { READ | WRITE | OWN } else { WRITE };
        let (to, _) = self.folders.open(TO, path.as_bytes(), how)?;
        let sized = match has_holes {
            // Windows gives a file room for all of its length, unless it hears of the holes first.
            true => {
                (self.folders.skip(to, 0, length, 0)).and_then(|()| self.folders.resize(to, length))
            }
            false => Ok(()),
        };
        let done = sized
            .and_then(|()| {
                self.parts(path, |copy, from, at, length| {
                    copy.part(from, to, at, length)
                })
            })
            .and_then(|()| self.folders.sync(to));
        self.folders.close(to);
        done.map(|()| 0)
    }

    fn part(&mut self, from: u64, to: u64, at: u64, length: u64) -> Result<(), Errno> {
        let mut done = 0;
        while done < length {
            let most = (length - done).min(CHUNK as u64) as usize;
            let read = (self.folders).read(from, at + done, &mut self.chunk[..most])?;
            // It ended before the length it was said to have.
            if read == 0 {
                return Err(EIO);
            }
            let mut written = 0;
            while written < read {
                let place = at + done + written as u64;
                written += (self.folders).write(to, place, &self.chunk[written..read])?;
            }
            done += read as u64;
        }
        Ok(())
    }

    /// Has the names of every folder on the disk, the inner ones first.
    fn sync_names(&mut self) -> Result<(), Errno> {
        let mut folders = vec![String::new()];
        let mut found = Vec::new();
        self.each("", &mut |_, path, kind| {
            if kind == FOLDER {
                found.push(path.to_owned());
            }
            Ok(0)
        })
        .map_err(|_| EIO)?;
        folders.extend(found);
        for path in folders.iter().rev() {
            let path = if path.is_empty() { "/" } else { path };
            let (folder, _) = self.folders.open(TO, path.as_bytes(), READ)?;
            let done = self.folders.sync(folder);
            self.folders.close(folder);
            done?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::Computer;

    #[test]
    fn l_fr15_a_copy_to_another_drive_has_every_byte_and_every_hole() {
        let folder = std::env::temp_dir().join(format!("dsl-moving-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let (from, to) = (folder.join("from"), folder.join("to"));
        std::fs::create_dir_all(from.join("files/contents/0")).unwrap();
        std::fs::create_dir(&to).unwrap();
        std::fs::write(from.join("settings"), "").unwrap();
        let bytes: Vec<u8> = (0..3_000_000u32).map(|at| (at % 251) as u8).collect();
        std::fs::write(from.join("files/contents/0/a"), &bytes).unwrap();
        // Larger than any disk of a test's, but for its holes.
        let names = from.join("files/names.img");
        crate::blank_disk::make(&names, 1 << 42).unwrap();
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&names)
                .unwrap();
            file.seek(SeekFrom::Start(1 << 41)).unwrap();
            file.write_all(b"in the middle").unwrap();
        }
        copy(&from, &to, &mut Computer::default()).unwrap();
        assert_eq!(std::fs::read(to.join("settings")).unwrap(), b"");
        assert!(std::fs::read(to.join("files/contents/0/a")).unwrap() == bytes);
        let names = to.join("files/names.img");
        assert_eq!(std::fs::metadata(&names).unwrap().len(), 1 << 42);
        {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = std::fs::File::open(&names).unwrap();
            file.seek(SeekFrom::Start(1 << 41)).unwrap();
            let mut read = [0; 13];
            file.read_exact(&mut read).unwrap();
            assert_eq!(&read, b"in the middle");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
