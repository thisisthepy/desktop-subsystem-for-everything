//! A folder as one stream of bytes, for a side that cannot reach it by a path: a program there
//! pastes it or takes it in a drop.
//!
//! The stream has each folder before what is in it, then the files, and the links at the very end,
//! so nothing is ever written through a link that came in it. An entry is its kind in one byte, how
//! long its name is in two, the name from the folder on with `/` between its parts, how long its
//! content is in eight, and the content, every number with its lowest byte first. The last entry
//! has the kind 0 and nothing else. Owners, times and modes stay behind, but for whether a file may be
//! run; what is neither a file, a folder nor a link is left out.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

const END: u8 = 0;
const FOLDER: u8 = 1;
const FILE: u8 = 2;
/// A file that may be run.
const PROGRAM: u8 = 3;
const LINK: u8 = 4;

/// How long an entry is before its name, without the kind.
const LENGTHS: usize = 2;

/// Reads the folder at a path as a stream.
pub struct Packer {
    root: PathBuf,
    /// What is still to come, by its way from the root, the next one last.
    left: Vec<PathBuf>,
    links: Vec<PathBuf>,
    /// The file that is read now, and how much of it is still to come.
    file: Option<(File, u64)>,
    out: Vec<u8>,
    taken: usize,
    ended: bool,
}

fn broken(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

/// The way `below` as the stream has it.
fn name_of(below: &Path) -> io::Result<String> {
    let parts = below.iter().map(|part| {
        (part.to_str()).ok_or_else(|| broken(format!("{} is not text", below.display())))
    });
    Ok(parts.collect::<io::Result<Vec<_>>>()?.join("/"))
}

fn may_run(about: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        about.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = about;
        false
    }
}

impl Packer {
    pub fn new(root: &Path) -> io::Result<Packer> {
        let mut packer = Packer {
            root: root.to_owned(),
            left: Vec::new(),
            links: Vec::new(),
            file: None,
            out: Vec::new(),
            taken: 0,
            ended: false,
        };
        packer.enter(Path::new(""))?;
        Ok(packer)
    }

    /// Has what is in the folder `below` come next, in the order of the names.
    fn enter(&mut self, below: &Path) -> io::Result<()> {
        let mut names = fs::read_dir(self.root.join(below))?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        names.sort_unstable_by(|a, b| b.cmp(a));
        self.left.extend(names.iter().map(|name| below.join(name)));
        Ok(())
    }

    fn begin(&mut self, kind: u8, below: &Path, length: u64) -> io::Result<()> {
        let name = name_of(below)?;
        let long = u16::try_from(name.len()).map_err(|_| broken("a name is too long"))?;
        self.out = vec![kind];
        self.out.extend_from_slice(&long.to_le_bytes());
        self.out.extend_from_slice(name.as_bytes());
        self.out.extend_from_slice(&length.to_le_bytes());
        self.taken = 0;
        Ok(())
    }

    /// Has the next entry begin in `out`, or the end.
    fn next(&mut self) -> io::Result<()> {
        while let Some(below) = self.left.pop() {
            let path = self.root.join(&below);
            let about = fs::symlink_metadata(&path)?;
            if about.is_symlink() {
                self.links.push(below);
            } else if about.is_dir() {
                self.enter(&below)?;
                return self.begin(FOLDER, &below, 0);
            } else if about.is_file() {
                let file = File::open(&path)?;
                let about = file.metadata()?;
                let kind = if may_run(&about) { PROGRAM } else { FILE };
                self.begin(kind, &below, about.len())?;
                self.file = Some((file, about.len()));
                return Ok(());
            }
        }
        if let Some(below) = self.links.pop() {
            let to = fs::read_link(self.root.join(&below))?;
            let to = to.to_str().ok_or_else(|| broken("a link is not text"))?;
            self.begin(LINK, &below, to.len() as u64)?;
            self.out.extend_from_slice(to.as_bytes());
            return Ok(());
        }
        self.out = vec![END];
        self.taken = 0;
        self.ended = true;
        Ok(())
    }
}

impl Read for Packer {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            if self.taken < self.out.len() {
                let count = buffer.len().min(self.out.len() - self.taken);
                buffer[..count].copy_from_slice(&self.out[self.taken..self.taken + count]);
                self.taken += count;
                return Ok(count);
            }
            if let Some((file, left)) = self.file.as_mut().filter(|(_, left)| *left > 0) {
                let most = usize::try_from(*left).unwrap_or(usize::MAX);
                let count = buffer.len().min(most);
                let count = file.read(&mut buffer[..count])?;
                if count == 0 {
                    return Err(broken("a file became shorter while it was read"));
                }
                *left -= count as u64;
                return Ok(count);
            }
            if self.ended {
                return Ok(0);
            }
            self.file = None;
            self.next()?;
        }
    }
}

/// What the content that comes now goes into.
enum Goes {
    /// The entry's own numbers and name are not whole yet.
    Entry,
    File(File, u64),
    Link(PathBuf, Vec<u8>, u64),
    Nothing,
}

/// Makes the folder of a stream that is written to it.
pub struct Unpacker {
    root: PathBuf,
    entry: Vec<u8>,
    into: Goes,
    links_only: bool,
}

/// The way in the folder that `name` says, when it stays in it.
fn way_of(name: &[u8]) -> io::Result<PathBuf> {
    let name = std::str::from_utf8(name).map_err(|_| broken("a name is not text"))?;
    let way = Path::new(name);
    let stays = !name.is_empty()
        && !name.contains(['\0', '\\'])
        && way
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && name.split('/').all(|part| !part.is_empty() && part != ".");
    let stays = stays && (cfg!(unix) || !name.contains(':'));
    stays
        .then(|| way.to_owned())
        .ok_or_else(|| broken(format!("{name:?} leads out of the folder")))
}

impl Unpacker {
    /// `root` is a folder that is not there yet.
    pub fn new(root: &Path) -> io::Result<Unpacker> {
        fs::create_dir(root)?;
        Ok(Unpacker {
            root: root.to_owned(),
            entry: Vec::new(),
            into: Goes::Entry,
            links_only: false,
        })
    }

    /// The stream is over. An error when it broke off before its end.
    pub fn finish(self) -> io::Result<()> {
        match self.into {
            Goes::Nothing => Ok(()),
            _ => Err(broken("the folder came in part")),
        }
    }

    /// Begins the entry in `entry`, once it is whole.
    fn begin(&mut self) -> io::Result<()> {
        let kind = self.entry[0];
        if kind == END {
            self.into = Goes::Nothing;
            return Ok(());
        }
        let name = &self.entry[1 + LENGTHS..self.entry.len() - 8];
        let mut length = [0; 8];
        length.copy_from_slice(&self.entry[self.entry.len() - 8..]);
        let length = u64::from_le_bytes(length);
        let path = self.root.join(way_of(name)?);
        if self.links_only && kind != LINK {
            return Err(broken("something comes after a link"));
        }
        self.into = match kind {
            FOLDER if length == 0 => {
                fs::create_dir(&path)?;
                Goes::Entry
            }
            FILE | PROGRAM => {
                let mut how = File::options();
                how.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    how.mode(if kind == PROGRAM { 0o777 } else { 0o666 });
                }
                Goes::File(how.open(&path)?, length)
            }
            LINK if length <= 4096 => {
                self.links_only = true;
                Goes::Link(path, Vec::new(), length)
            }
            _ => return Err(broken("an entry of no kind there is")),
        };
        self.entry.clear();
        self.end_content()
    }

    /// Goes on to the next entry when nothing of the content is left.
    fn end_content(&mut self) -> io::Result<()> {
        let over = matches!(self.into, Goes::File(_, 0) | Goes::Link(_, _, 0));
        if !over {
            return Ok(());
        }
        if let Goes::Link(path, to, _) = std::mem::replace(&mut self.into, Goes::Entry) {
            let to = String::from_utf8(to).map_err(|_| broken("a link is not text"))?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(to, path)?;
            // Windows lets no ordinary user make one.
            #[cfg(not(unix))]
            let _ = (to, path);
        }
        Ok(())
    }

    /// How long the entry that begins in `entry` is, as far as that is known.
    fn wanted(&self) -> usize {
        match self.entry[..] {
            [] | [END, ..] => 1,
            [_, a, b, ..] => 1 + LENGTHS + usize::from(u16::from_le_bytes([a, b])) + 8,
            _ => 1 + LENGTHS,
        }
    }
}

impl Write for Unpacker {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let Some(first) = bytes.first() else {
            return Ok(0);
        };
        let part = |left: u64| bytes.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let count = match &mut self.into {
            Goes::Nothing => return Err(broken("something comes after the end")),
            Goes::Entry => {
                if self.entry.is_empty() {
                    self.entry.push(*first);
                    1
                } else {
                    let count = bytes.len().min(self.wanted() - self.entry.len());
                    self.entry.extend_from_slice(&bytes[..count]);
                    count
                }
            }
            Goes::File(file, left) => {
                let count = file.write(&bytes[..part(*left)])?;
                *left -= count as u64;
                count
            }
            Goes::Link(_, to, left) => {
                let count = part(*left);
                to.extend_from_slice(&bytes[..count]);
                *left -= count as u64;
                count
            }
        };
        if matches!(self.into, Goes::Entry) {
            if self.entry.len() == self.wanted() {
                self.begin()?;
            }
        } else {
            self.end_content()?;
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of the test's own, which goes with it.
    struct Own(PathBuf);

    impl Own {
        fn new(name: &str) -> Own {
            let path = std::env::temp_dir().join(format!("dsx-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir(&path).unwrap();
            Own(path)
        }
    }

    impl Drop for Own {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn packed(root: &Path) -> Vec<u8> {
        let mut stream = Vec::new();
        Packer::new(root).unwrap().read_to_end(&mut stream).unwrap();
        stream
    }

    /// Writes the stream in pieces of `piece` bytes.
    fn unpacked(stream: &[u8], piece: usize, root: &Path) -> io::Result<()> {
        let mut unpacker = Unpacker::new(root)?;
        for part in stream.chunks(piece) {
            unpacker.write_all(part)?;
        }
        unpacker.finish()
    }

    fn entry(kind: u8, name: &str, content: &[u8]) -> Vec<u8> {
        let mut entry = vec![kind];
        entry.extend_from_slice(&(name.len() as u16).to_le_bytes());
        entry.extend_from_slice(name.as_bytes());
        entry.extend_from_slice(&(content.len() as u64).to_le_bytes());
        entry.extend_from_slice(content);
        entry
    }

    #[test]
    fn l_fr5_a_folder_is_the_same_on_the_other_side() {
        let own = Own::new("folder-stream");
        let from = own.0.join("from");
        fs::create_dir_all(from.join("empty")).unwrap();
        fs::create_dir_all(from.join("하위/깊이")).unwrap();
        fs::write(from.join("nothing"), "").unwrap();
        fs::write(from.join("하위/깊이/큰 파일"), vec![7u8; 70_000]).unwrap();
        fs::write(from.join("run.sh"), "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};
            let runs = fs::Permissions::from_mode(0o755);
            fs::set_permissions(from.join("run.sh"), runs).unwrap();
            symlink("하위", from.join("a link")).unwrap();
        }
        let stream = packed(&from);
        for piece in [1, 7, stream.len()] {
            let to = own.0.join(format!("to-{piece}"));
            unpacked(&stream, piece, &to).unwrap();
            assert_eq!(packed(&to), stream, "in pieces of {piece}");
            assert!(to.join("empty").is_dir());
        }
        // One that breaks off is not taken for whole.
        let part = own.0.join("part");
        assert!(unpacked(&stream[..stream.len() - 1], 100, &part).is_err());
    }

    #[test]
    fn l_fr5_nothing_of_a_folder_is_written_outside_of_it() {
        let own = Own::new("folder-stream-out");
        for (at, name) in [
            "../out",
            "/out",
            "a/../../out",
            "",
            ".",
            "a//b",
            "a\\b",
            "a\0b",
        ]
        .into_iter()
        .enumerate()
        {
            let to = own.0.join(format!("to-{at}"));
            let stream = [entry(FILE, name, b"x"), vec![END]].concat();
            assert!(unpacked(&stream, 9, &to).is_err(), "{name:?}");
        }
        assert!(!own.0.join("out").exists());
        // Nor through a link that came before.
        let through = [
            entry(LINK, "away", b".."),
            entry(FILE, "away/out", b"x"),
            vec![END],
        ];
        assert!(unpacked(&through.concat(), 9, &own.0.join("through")).is_err());
        assert!(!own.0.join("out").exists());
    }
}
