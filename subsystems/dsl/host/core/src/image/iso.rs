//! Finds a file in an installer's ISO 9660 image, and the live system's user space.

use std::io::{self, Read, Seek, SeekFrom};

use super::erofs::show;
use super::wrong;

const SECTOR: u64 = 2048;

/// Where an ISO has the squashfs of its live system: Ubuntu's own way, and that of dracut, which Wild OS uses.
const LIVE_SYSTEMS: [[&str; 2]; 2] = [
    ["casper", "filesystem.squashfs"],
    ["LiveOS", "squashfs.img"],
];

/// Where the squashfs of the live system begins in the ISO, and its length.
pub fn live_system<R: Read + Seek>(iso: &mut R) -> io::Result<(u64, u64)> {
    let mut why = None;
    for path in LIVE_SYSTEMS {
        match find(iso, &path) {
            Ok(found) => return Ok(found),
            Err(error) => why = why.or(Some(error)),
        }
    }
    Err(why.expect("there is a place to look at"))
}

/// Where the file at `path` begins in the ISO, and its length. The names are compared without
/// their case and version, as the ISO's own names have large letters.
pub fn find<R: Read + Seek>(iso: &mut R, path: &[&str]) -> io::Result<(u64, u64)> {
    let volume = read(iso, 16 * SECTOR, SECTOR)?;
    if volume[..6] != *b"\x01CD001" {
        return Err(wrong("the image is no ISO"));
    }
    let mut found = extent(&volume[156..190]);
    for (depth, name) in path.iter().enumerate() {
        let folder = read(iso, found.0, found.1)?;
        let entry = entries(&folder)
            .find(|entry| {
                let own = show(own_name(entry));
                own.split(';')
                    .next()
                    .unwrap_or_default()
                    .eq_ignore_ascii_case(name)
            })
            .ok_or_else(|| wrong(format!("the ISO has no {}", path.join("/"))))?;
        let is_folder = entry[25] & 2 != 0;
        // A file in several pieces is larger than any of these is.
        if is_folder == (depth + 1 == path.len()) || entry[25] & 0x80 != 0 {
            return Err(wrong(format!(
                "the ISO's {} is no plain file",
                path.join("/")
            )));
        }
        found = extent(entry);
    }
    Ok(found)
}

fn read<R: Read + Seek>(iso: &mut R, at: u64, length: u64) -> io::Result<Vec<u8>> {
    if length > 1 << 24 {
        return Err(wrong("the ISO is broken: a folder is too large"));
    }
    let mut bytes = vec![0; length as usize];
    iso.seek(SeekFrom::Start(at))?;
    iso.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn extent(entry: &[u8]) -> (u64, u64) {
    let number = |at: usize| {
        let bytes = entry[at..at + 4].try_into().expect("four bytes");
        u64::from(u32::from_le_bytes(bytes))
    };
    (number(2) * SECTOR, number(10))
}

fn own_name(entry: &[u8]) -> &[u8] {
    entry
        .get(33..33 + usize::from(entry[32]))
        .unwrap_or_default()
}

/// The entries of a folder. None goes over the end of a sector: the rest of it is zeros.
fn entries(folder: &[u8]) -> impl Iterator<Item = &[u8]> {
    folder.chunks(SECTOR as usize).flat_map(|sector| {
        let mut left = sector;
        std::iter::from_fn(move || {
            let length = usize::from(*left.first()?);
            if length < 34 || length > left.len() {
                return None;
            }
            let (entry, rest) = left.split_at(length);
            left = rest;
            Some(entry)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn entry(name: &[u8], sector: u32, length: u32, folder: bool) -> Vec<u8> {
        let mut entry = vec![0u8; 33];
        entry[2..6].copy_from_slice(&sector.to_le_bytes());
        entry[10..14].copy_from_slice(&length.to_le_bytes());
        entry[25] = if folder { 2 } else { 0 };
        entry[32] = name.len() as u8;
        entry.extend(name);
        entry.resize(entry.len().next_multiple_of(2), 0);
        entry[0] = entry.len() as u8;
        entry
    }

    #[test]
    fn a_file_is_found_by_its_plain_name() {
        let mut iso = vec![0u8; 21 * 2048];
        let mut put = |at: usize, bytes: &[u8]| iso[at..at + bytes.len()].copy_from_slice(bytes);
        put(16 * 2048, b"\x01CD001");
        put(16 * 2048 + 156, &entry(b"\0", 18, 2048, true));
        put(
            18 * 2048,
            &[
                entry(b"\0", 18, 2048, true),
                entry(b"CASPER", 19, 2048, true),
            ]
            .concat(),
        );
        put(19 * 2048, &entry(b"FILESYSTEM.SQUASHFS;1", 20, 5, false));
        let mut iso = Cursor::new(iso);
        let path = ["casper", "filesystem.squashfs"];
        assert_eq!(find(&mut iso, &path).unwrap(), (20 * 2048, 5));
        assert!(find(&mut iso, &["casper"]).is_err());
        assert!(find(&mut iso, &["casper", "none"]).is_err());
        assert!(find(&mut Cursor::new(vec![0; 40_000]), &path).is_err());
        assert_eq!(live_system(&mut iso).unwrap(), (20 * 2048, 5));
    }

    #[test]
    fn x_fr39_the_live_system_of_wild_os_is_found_where_dracut_has_it() {
        let mut iso = vec![0u8; 21 * 2048];
        let mut put = |at: usize, bytes: &[u8]| iso[at..at + bytes.len()].copy_from_slice(bytes);
        put(16 * 2048, b"\x01CD001");
        put(16 * 2048 + 156, &entry(b"\0", 18, 2048, true));
        put(18 * 2048, &entry(b"LIVEOS", 19, 2048, true));
        put(19 * 2048, &entry(b"SQUASHFS.IMG;1", 20, 7, false));
        assert_eq!(live_system(&mut Cursor::new(&iso)).unwrap(), (20 * 2048, 7));
        // One that has neither.
        iso[18 * 2048..19 * 2048].fill(0);
        assert!(live_system(&mut Cursor::new(&iso)).is_err());
    }
}
