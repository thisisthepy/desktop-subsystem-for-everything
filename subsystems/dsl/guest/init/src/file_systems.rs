//! Which file system a disk has, by what each writes at its beginning, and what `mount -o` says as the
//! kernel takes it.

/// How much of a disk [`kind`] looks at.
pub const LOOKED_AT: usize = 0x10048;

/// What is on a disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// A file system, by the name that the kernel has for it.
    FileSystem(&'static str),
    /// Something else that is no file system by itself: what it is, and what makes one of it.
    Other(&'static str),
}

/// Each with where it is and what is there.
const KINDS: [(usize, &[u8], Found); 14] = [
    (0x438, b"\x53\xef", Found::FileSystem("ext4")),
    (0, b"XFSB", Found::FileSystem("xfs")),
    (0x10040, b"_BHRfS_M", Found::FileSystem("btrfs")),
    (0x400, b"\xe2\xe1\xf5\xe0", Found::FileSystem("erofs")),
    (0, b"hsqs", Found::FileSystem("squashfs")),
    (3, b"NTFS    ", Found::FileSystem("ntfs3")),
    (3, b"EXFAT   ", Found::FileSystem("exfat")),
    (0x52, b"FAT32   ", Found::FileSystem("vfat")),
    (0x36, b"FAT", Found::FileSystem("vfat")),
    (0x400, b"\x10\x20\xf5\xf2", Found::FileSystem("f2fs")),
    (0x8001, b"CD001", Found::FileSystem("iso9660")),
    (
        0,
        b"LUKS\xba\xbe",
        Found::Other(
            "it is encrypted; use --bare, and open it with cryptsetup in the distribution",
        ),
    ),
    (
        0x218,
        b"LVM2 001",
        Found::Other(
            "it is a part of an LVM volume group; use --bare, and vgchange in the distribution",
        ),
    ),
    (
        0xff6,
        b"SWAPSPACE2",
        Found::Other("it is a swap area, which has no files"),
    ),
];

/// What is on the disk that begins with `first`.
pub fn kind(first: &[u8]) -> Option<Found> {
    let has =
        |(at, mark, _): &&(usize, &[u8], Found)| first[(*at).min(first.len())..].starts_with(mark);
    KINDS.iter().find(has).map(|(_, _, found)| *found)
}

/// `linux/mount.h`: the options that are no file system's own, and whether each is turned on by its bit.
const FLAGS: [(&str, u64, bool); 20] = [
    ("defaults", 0, true),
    ("ro", 1, true),
    ("rw", 1, false),
    ("nosuid", 2, true),
    ("suid", 2, false),
    ("nodev", 4, true),
    ("dev", 4, false),
    ("noexec", 8, true),
    ("exec", 8, false),
    ("sync", 16, true),
    ("async", 16, false),
    ("dirsync", 128, true),
    ("nosymfollow", 256, true),
    ("noatime", 1024, true),
    ("atime", 1024, false),
    ("nodiratime", 2048, true),
    ("diratime", 2048, false),
    ("relatime", 1 << 21, true),
    ("strictatime", 1 << 24, true),
    ("lazytime", 1 << 25, true),
];

/// Nobody writes what is mounted so.
pub const READ_ONLY: u64 = 1;

/// The bits and the rest of `options`, as `mount(2)` takes them. The last of two that say the opposite counts.
pub fn options(options: &str) -> (u64, String) {
    let (mut bits, mut own) = (0, Vec::new());
    for option in options
        .split(',')
        .map(str::trim)
        .filter(|one| !one.is_empty())
    {
        match FLAGS.iter().find(|(name, ..)| *name == option) {
            Some((_, bit, true)) => bits |= bit,
            Some((_, bit, false)) => bits &= !bit,
            None => own.push(option),
        }
    }
    (bits, own.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr16_a_disk_says_which_file_system_it_has() {
        let disk = |at: usize, mark: &[u8]| {
            let mut disk = vec![0; LOOKED_AT];
            disk[at..at + mark.len()].copy_from_slice(mark);
            disk
        };
        for (at, mark, found) in KINDS {
            assert_eq!(kind(&disk(at, mark)), Some(found));
        }
        assert_eq!(kind(&vec![0; LOOKED_AT]), None);
        // A disk that is shorter than all that is looked at.
        assert_eq!(kind(b"XFSB"), Some(Found::FileSystem("xfs")));
        assert_eq!(kind(&[]), None);
    }

    #[test]
    fn l_fr16_options_are_as_mount_takes_them() {
        assert_eq!(options(""), (0, String::new()));
        assert_eq!(options("defaults,ro, noatime"), (1 | 1024, String::new()));
        assert_eq!(
            options("data=ordered,ro,rw,discard"),
            (0, "data=ordered,discard".into())
        );
    }
}
