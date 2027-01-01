//! The files that a volume is made of.

use std::io;

use crate::table::Table;

/// Which one of the files and folders it is, by the order in which they were told of.
pub type Which = u32;

/// The top folder is the first one.
pub const TOP: Which = 0;

/// A file or a folder, without its names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Node {
    pub is_folder: bool,
    /// How many bytes it holds. None for a folder.
    pub len: u64,
    /// What Windows calls its attributes: read-only, hidden, of the system, and the like.
    pub attributes: u32,
    pub times: Times,
    /// Which one of [`Tree::rights`] it has.
    pub rights: u32,
    /// Which one of [`Tree::extended`] it has, for a file with any.
    pub extended: Option<u32>,
    /// What tells it from every other file as long as it exists, whatever its names are. 0 where nothing does. Files that
    /// begin with the bytes of another have the number of that one, and come after it.
    pub id: u64,
}

/// Tenths of a microsecond since the year 1601.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Times {
    pub made: u64,
    pub written: u64,
    /// When anything of it changed, its name as well.
    pub changed: u64,
    pub read: u64,
}

/// A name of a file, in a folder. A file can have more than one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    pub folder: Which,
    pub of: Which,
    pub name: String,
}

/// All that a volume has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tree {
    /// The first is the top folder, which has no name. A folder is before what is in it.
    pub nodes: Vec<Node>,
    pub names: Vec<Name>,
    /// Who may do what: the descriptors of Windows, each in one piece, as `GetFileSecurity` gives them.
    pub rights: Vec<Vec<u8>>,
    /// Attributes that somebody gave a file by a name, one for each kind of file that has the same.
    pub extended: Vec<Extended>,
}

/// An attribute by a name of its own, which Windows calls an extended one.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Extended {
    /// In letters of ASCII.
    pub name: String,
    pub value: Vec<u8>,
}

/// How long the name and the value of an extended attribute may be together, so that they are in the file's record.
pub const MOST_OF_EXTENDED: usize = 320;

impl Extended {
    /// As NTFS keeps it, with how far the next one would be before it. There is one for a file.
    pub(crate) fn bytes(&self) -> Vec<u8> {
        let len = (self.packed_len() + 4).next_multiple_of(4);
        let mut bytes = (len as u32).to_le_bytes().to_vec();
        bytes.extend([0, self.name.len() as u8]);
        bytes.extend((self.value.len() as u16).to_le_bytes());
        bytes.extend(self.name.bytes());
        bytes.push(0);
        bytes.extend(&self.value);
        bytes.resize(len, 0);
        bytes
    }

    /// How long it is without that, which is what OS/2 had, and what the folder of a file says.
    pub(crate) fn packed_len(&self) -> usize {
        5 + self.name.len() + self.value.len()
    }
}

/// What the files hold, wherever that is.
pub trait Contents: Send + Sync {
    /// Fills `into` with what `file` has at `at`. Nothing behind its end is asked for. `table` says where the file is
    /// and how long it was when the volume was made of it.
    fn read(&self, table: &Table, file: Which, at: u64, into: &mut [u8]) -> io::Result<()>;
}
