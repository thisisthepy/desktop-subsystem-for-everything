//! The time zone of the guest, which is the host's: in the settings that a start reads, as the kernel has it there.
//!
//! The texts have as much room as Windows gives them in memory, so that another zone goes into the same places later: a
//! guest that is started anew has its settings on its disk, where nothing can be put between others.

use std::ops::Range;

use crate::disk::current;
use crate::hive::Hive;
use crate::settings::{wide, Settings, BYTES, TEXT};
use crate::Result;

const KEY: &str = r"Control\TimeZoneInformation";
/// How many bytes the names have, and the one that the zone is known by.
const NAME: usize = 64;
const KNOWN_BY: usize = 256;

/// One half of the year.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Half {
    pub name: String,
    /// What is added to the zone's own, in minutes.
    pub bias: i32,
    /// When it begins: the year, the month, the day, the hour, the minute, the second, its parts and the day of the week.
    pub begins: [u16; 8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zone {
    /// How many minutes Greenwich is ahead.
    pub bias: i32,
    pub standard: Half,
    pub daylight: Half,
    pub key: String,
    /// Whether its user wants the same time all year.
    pub is_fixed: bool,
    /// What holds now, with the half of the year.
    pub now: i32,
}

impl Default for Zone {
    /// Greenwich, where nobody said another one.
    fn default() -> Zone {
        let half = Half {
            name: "UTC".to_owned(),
            ..Half::default()
        };
        Zone {
            bias: 0,
            standard: half.clone(),
            daylight: half,
            key: "UTC".to_owned(),
            is_fixed: false,
            now: 0,
        }
    }
}

fn text(text: &str, room: usize) -> (u32, Vec<u8>) {
    let mut bytes = wide(text);
    // The last unit is a zero in any case.
    bytes.truncate(room - 2);
    bytes.resize(room, 0);
    (TEXT, bytes)
}

fn number(number: i32) -> (u32, Vec<u8>) {
    const NUMBER: u32 = 4;
    (NUMBER, number.to_le_bytes().to_vec())
}

impl Zone {
    fn values(&self) -> [(&'static str, (u32, Vec<u8>)); 10] {
        let begins = |half: &Half| {
            let bytes = half.begins.iter().flat_map(|one| one.to_le_bytes());
            (BYTES, bytes.collect())
        };
        [
            ("Bias", number(self.bias)),
            ("ActiveTimeBias", number(self.now)),
            ("StandardName", text(&self.standard.name, NAME)),
            ("StandardBias", number(self.standard.bias)),
            ("StandardStart", begins(&self.standard)),
            ("DaylightName", text(&self.daylight.name, NAME)),
            ("DaylightBias", number(self.daylight.bias)),
            ("DaylightStart", begins(&self.daylight)),
            ("TimeZoneKeyName", text(&self.key, KNOWN_BY)),
            ("DynamicDaylightTimeDisabled", number(self.is_fixed.into())),
        ]
    }

    /// Adds it to the settings `more` of a new system, whose set that holds is `set`.
    pub fn put(&self, more: &mut Settings, set: &str) {
        let key = more.key(&format!(r"{set}\{KEY}"));
        for (name, (kind, bytes)) in self.values() {
            key.set(name, kind, bytes);
        }
        // The firmware's clock has the time of Greenwich.
        key.number("RealTimeIsUniversal", 1);
    }

    /// What is to be written where in the settings `file` for them to have this zone: nothing where they have it. An error
    /// where it has no room, and then nothing is to be written.
    pub fn changes(&self, file: &[u8]) -> Result<Vec<(usize, Vec<u8>)>> {
        let hive = Hive::read(file)?;
        let key = hive.key(&format!(r"{}\{KEY}", current(&hive)?));
        let places = key.and_then(|key| key.places());
        let places = places.ok_or("the settings have no time zone")?;
        let mut all = Vec::new();
        for (name, (kind, mut bytes)) in self.values() {
            let of = |one: &&(String, Range<usize>)| one.0.eq_ignore_ascii_case(name);
            let place = places.iter().find(of).map(|(_, place)| place.clone());
            let place = place.ok_or_else(|| format!("the time zone has no {name}"))?;
            // A guest that changed it may have left less room, which is enough where only zeros have none.
            let is_short = bytes.len() > place.len();
            if is_short
                && (kind != TEXT
                    || bytes[place.len().saturating_sub(2)..]
                        .iter()
                        .any(|one| *one != 0))
            {
                return Err(format!("there is no room for the {name} of {}", self.key));
            }
            bytes.resize(place.len(), 0);
            if file[place.clone()] != bytes {
                all.push((place.start, bytes));
            }
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{disk, made, settings, whole};

    fn zone() -> Zone {
        Zone {
            bias: 480,
            standard: Half {
                name: "Winter".to_owned(),
                bias: 0,
                begins: [0, 11, 1, 2, 0, 0, 0, 0],
            },
            daylight: Half {
                name: "Summer".to_owned(),
                bias: -60,
                begins: [0, 3, 2, 2, 0, 0, 0, 0],
            },
            key: "Pacific Standard Time".to_owned(),
            is_fixed: false,
            now: 420,
        }
    }

    #[test]
    fn x_fr24_a_guest_that_is_there_already_gets_the_zone_that_the_host_has_now() {
        let mut file = disk::for_a_start(&made::system(), disk::OnDisk::default()).unwrap();
        assert_eq!(Zone::default().changes(&file).unwrap(), []);
        let changes = zone().changes(&file).unwrap();
        for (at, bytes) in &changes {
            file[*at..][..bytes.len()].copy_from_slice(bytes);
        }
        whole::check(&file).unwrap();
        let hive = Hive::read(&file).unwrap();
        let key = hive.key(&format!(r"ControlSet001\{KEY}")).unwrap();
        assert_eq!(key.number("Bias"), Some(480));
        assert_eq!(key.number("ActiveTimeBias"), Some(420));
        assert_eq!(key.number("DaylightBias"), Some(-60i32 as u32));
        assert_eq!(key.number("RealTimeIsUniversal"), Some(1));
        assert_eq!(key.text("TimeZoneKeyName").unwrap(), zone().key);
        assert_eq!(key.text("DaylightName").unwrap(), "Summer");
        // It is there now, so nothing is to be done.
        assert_eq!(zone().changes(&file).unwrap(), []);
        assert!(!Zone::default().changes(&file).unwrap().is_empty());
    }

    #[test]
    fn x_fr24_a_zone_without_room_changes_nothing() {
        let file = disk::for_a_start(&made::system(), disk::OnDisk::default()).unwrap();
        let has = |name: &str| {
            let mut more = Settings::default();
            let key = more.key(&format!(r"ControlSet001\{KEY}"));
            key.text("TimeZoneKeyName", name);
            let file = settings::with(&file, &more).unwrap();
            zone().changes(&file)
        };
        assert!(has("UTC").unwrap_err().contains("no room"));
        assert!(has(&zone().key).is_ok());
        assert!(zone().changes(&made::system()).is_err());
    }
}
