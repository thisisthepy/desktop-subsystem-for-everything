//! The log of a VHDX whose writer ended without closing it: changes of the table, the metadata or the
//! disk that are nowhere else yet. The file is what the format means only once they are in their places.
//!
//! The log is a ring of entries. One is whole when its signature, its length, the log's id, the sequence
//! numbers in all of its sectors and its sum are right. Those one after another, each with the number after
//! the one before, are a sequence, and the one that ends with the highest number counts, from the entry that
//! its last one names as its tail.

use std::io;

use super::{take, u32_at, u64_at, wrong, Place, Sum, LOG_ID, MIB};

/// The unit of the log and of what it changes.
const UNIT: u64 = 4096;
/// The longest log that is read. Writers make one of 1 MiB.
const MOST: u64 = 64 * MIB;
const HEAD: u64 = 64;
const DESCRIPTOR: u64 = 32;

/// A change of the file.
enum Change {
    Zeros { at: u64, len: u64 },
    Bytes { at: u64, bytes: Vec<u8> },
}

/// An entry that is whole.
struct Entry {
    /// Where it begins in the log.
    start: u64,
    len: u64,
    sequence: u64,
    tail: u64,
    /// How long the file was on the disk before it, and is to be after it.
    flushed: u64,
    last: u64,
    changes: Vec<Change>,
}

/// Puts what the log of `place` has into its places. The file is on the disk so when this returns, and the
/// header names the log still.
pub(super) fn apply(place: &dyn Place, len: u64, header: &[u8]) -> io::Result<()> {
    let (log_at, log_len) = (u64_at(header, 72), u64::from(u32_at(header, 68)));
    let is_plausible = log_len != 0
        && log_len <= MOST
        && log_len % MIB == 0
        && log_at % MIB == 0
        && log_at >= MIB
        && log_at.checked_add(log_len).is_some_and(|end| end <= len);
    if !is_plausible {
        return Err(wrong("the log of the VHDX is not in it"));
    }
    let log = take(place, log_at, log_len as usize)?;
    let entries = active(&log, &header[LOG_ID])?;
    let Some(newest) = entries.last() else {
        // It was begun, and nothing was in it yet.
        return Ok(());
    };
    if len < newest.flushed {
        return Err(wrong("the VHDX is shorter than its log says that it was"));
    }
    let long = len.max(newest.last);
    // Behind the end nothing is changed, however long a damaged entry has the file be.
    let is_within = |at: u64, len: u64| at.checked_add(len).is_some_and(|end| end <= long);
    let all = || entries.iter().flat_map(|entry| &entry.changes);
    let fits = all().all(|change| match change {
        Change::Zeros { at, len } => is_within(*at, *len),
        Change::Bytes { at, bytes } => is_within(*at, bytes.len() as u64),
    });
    if !fits || long - len > MOST_GROWTH {
        return Err(wrong("the log of the VHDX changes what is not in it"));
    }
    if long > len {
        place.set_length(long)?;
    }
    for change in all() {
        match change {
            Change::Zeros { at, len } => {
                let zeros = vec![0; (*len).min(MIB) as usize];
                let mut done = 0;
                while done < *len {
                    let some = (*len - done).min(MIB);
                    place.write(at + done, &zeros[..some as usize])?;
                    done += some;
                }
            }
            Change::Bytes { at, bytes } => place.write(*at, bytes)?,
        }
    }
    place.sync()
}

/// The most that a log makes the file longer by.
const MOST_GROWTH: u64 = 64 << 30;

/// The entries that count, the oldest first.
fn active(log: &[u8], id: &[u8]) -> io::Result<Vec<Entry>> {
    let len = log.len() as u64;
    let mut best: Vec<Entry> = Vec::new();
    let mut start = 0;
    while start < len {
        let Some(first) = entry(log, start, id) else {
            start += UNIT;
            continue;
        };
        let mut covered = first.len;
        let mut sequence = vec![first];
        while covered < len {
            let after = sequence.last().map_or(0, |last| last.sequence);
            let next = entry(log, (start + covered) % len, id);
            let Some(next) = next.filter(|next| Some(next.sequence) == after.checked_add(1)) else {
                break;
            };
            covered += next.len;
            sequence.push(next);
        }
        let highest = |entries: &[Entry]| entries.last().map(|last| last.sequence);
        if highest(&sequence) > highest(&best) {
            best = sequence;
        }
        start += covered;
    }
    let Some(tail) = best.last().map(|last| last.tail) else {
        return Ok(best);
    };
    let from = best.iter().position(|entry| entry.start == tail);
    let from = from.ok_or_else(|| wrong("the log of the VHDX lacks what its last entry needs"))?;
    Ok(best.split_off(from))
}

/// The whole entry at `start` of the log. One that is damaged is none: a sequence ends before it.
fn entry(log: &[u8], start: u64, id: &[u8]) -> Option<Entry> {
    let unit = |index: u64| {
        let at = ((start + index * UNIT) % log.len() as u64) as usize;
        &log[at..at + UNIT as usize]
    };
    let first = unit(0);
    let (len, tail) = (u64::from(u32_at(first, 8)), u64::from(u32_at(first, 12)));
    let (sequence, count) = (u64_at(first, 16), u64::from(u32_at(first, 24)));
    let is_one = first.starts_with(b"loge")
        && len != 0
        && len % UNIT == 0
        && len <= log.len() as u64
        && sequence != 0
        && first[32..48] == *id;
    let head_units = (HEAD + count * DESCRIPTOR).div_ceil(UNIT);
    if !is_one || head_units > len / UNIT {
        return None;
    }
    let sum = (1..len / UNIT).fold(Sum::of(first), |sum, index| sum.and(unit(index)));
    if sum.value() != u32_at(first, 4) {
        return None;
    }
    let mut data = head_units..len / UNIT;
    let mut changes = Vec::new();
    for number in 0..count {
        let byte = HEAD + number * DESCRIPTOR;
        let descriptor = &unit(byte / UNIT)[(byte % UNIT) as usize..][..DESCRIPTOR as usize];
        let at = u64_at(descriptor, 16);
        if u64_at(descriptor, 24) != sequence || at % UNIT != 0 {
            return None;
        }
        changes.push(match &descriptor[..4] {
            b"zero" => {
                let len = u64_at(descriptor, 8);
                if len % UNIT != 0 {
                    return None;
                }
                Change::Zeros { at, len }
            }
            b"desc" => {
                let sector = unit(data.next()?);
                let is_its = sector.starts_with(b"data")
                    && u32_at(sector, 4) == (sequence >> 32) as u32
                    && u32_at(sector, 4092) == sequence as u32;
                if !is_its {
                    return None;
                }
                // Its first and last bytes are in the descriptor, as the sector has its number there.
                let mut bytes = sector.to_vec();
                bytes[..8].copy_from_slice(&descriptor[8..16]);
                bytes[4092..].copy_from_slice(&descriptor[4..8]);
                Change::Bytes { at, bytes }
            }
            _ => return None,
        });
    }
    Some(Entry {
        start,
        len,
        sequence,
        tail,
        flushed: u64_at(first, 48),
        last: u64_at(first, 56),
        changes,
    })
}
