//! What an edition may do, as the system has it at hand from its start on. The edition's own file says it, which is among
//! the files of the system, and whoever sets the edition of a system writes it down so: in the maker's images of editions
//! that share their parts with another, it is the same as this byte for byte.
//!
//! The part that such editions share says what the one with the most rights may do. The system takes itself for that one
//! then.
//!
//! This is only what the edition has or has not. Whether the system is activated is nowhere in it: the system finds that out
//! by itself, and writes this anew by what it found.

use std::collections::BTreeMap;

use roxmltree::Document;

/// Where the file of an edition is, in the system's folder.
pub fn file(edition: &str) -> String {
    format!("System32/spp/tokens/skus/{edition}/{edition}-ppdlic.xrm-ms")
}

/// What `told` says, as it is kept in the settings.
pub fn kept(told: &str) -> Result<Vec<u8>, String> {
    /// Of these the service has a use for itself, and nobody else.
    const RESERVED: &str = "Security-SPP-Reserved-";
    /// The kinds of the values, as the settings call them.
    const TEXT: u16 = 1;
    const BYTES: u16 = 3;
    const NUMBER: u16 = 4;
    /// What is before a name, and what is before all of them.
    const HEAD: usize = 16;
    const TOP: u32 = 20;
    const END: [u8; 4] = [0x45, 0, 0, 0];

    let document = Document::parse(told).map_err(|why| why.to_string())?;
    // They are in the order of their names.
    let mut all = BTreeMap::new();
    for one in document.descendants() {
        let Some(kind) = one.tag_name().name().strip_prefix("policy") else {
            continue;
        };
        let name = one.attribute("name").ok_or("one of them has no name")?;
        if name.starts_with(RESERVED) {
            continue;
        }
        let said = one.text().unwrap_or_default();
        let number = |said: &str| number(said).map(u32::to_le_bytes);
        let value = match kind {
            // The last kind is a number that those of several licences are added up to.
            "Int" | "Sum" => number(said).map(|number| (NUMBER, number.to_vec())),
            "Str" => {
                let units = said.encode_utf16().chain([0]);
                Some((TEXT, units.flat_map(u16::to_le_bytes).collect()))
            }
            "Bin" => bytes(said).map(|bytes| (BYTES, bytes)),
            _ => None,
        };
        let value = value.ok_or_else(|| format!("{name} is {said:?} of the kind {kind}"))?;
        all.insert(name, value);
    }
    if all.is_empty() {
        return Err("it says nothing of what the edition may do".to_owned());
    }
    let mut inside = Vec::new();
    for (name, (kind, value)) in all {
        let long = || format!("{name} is too long");
        let short = |len: usize| u16::try_from(len).map_err(|_| long());
        let own: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let len = HEAD + own.len() + value.len();
        // There are always some zeros behind it.
        let whole = (len / 4 + 1) * 4;
        let head = [short(whole)?, short(own.len())?, kind, short(value.len())?];
        inside.extend(head.into_iter().flat_map(u16::to_le_bytes));
        inside.extend([0; 8]);
        inside.extend(own);
        inside.extend(value);
        inside.resize(inside.len() + whole - len, 0);
    }
    let len = u32::try_from(inside.len()).map_err(|_| "it is too long")?;
    let end = END.len() as u32;
    let top = [TOP + len + end, len, end, 0, 1];
    let top: Vec<u8> = top.into_iter().flat_map(u32::to_le_bytes).collect();
    Ok([&top[..], &inside, &END].concat())
}

/// The number that `said` says in 32 bits. One below zero, such as `-1` for no limit, has the bits of its kind.
fn number(said: &str) -> Option<u32> {
    let below = || said.parse().ok().map(|number: i32| number as u32);
    said.parse().ok().or_else(below)
}

/// The bytes that `said` says with 64 letters.
fn bytes(said: &str) -> Option<Vec<u8>> {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let letters = said.trim_end_matches('=');
    let (mut bits, mut count, mut all) = (0u32, 0, Vec::new());
    for letter in letters.bytes() {
        let value = LETTERS.iter().position(|one| *one == letter)?;
        bits = bits << 6 | value as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            all.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    Some(all)
}

/// What is in `kept`, each by its name, with its kind.
#[cfg(test)]
pub fn values(kept: &[u8]) -> BTreeMap<String, (u16, Vec<u8>)> {
    let half = |at: usize| u16::from_le_bytes([kept[at], kept[at + 1]]);
    let (mut at, mut all) = (20, BTreeMap::new());
    while at < kept.len() - 4 {
        let name = at + 16..at + 16 + usize::from(half(at + 2));
        let value = name.end..name.end + usize::from(half(at + 6));
        let units = kept[name].chunks(2).map(|one| char::from(one[0]));
        all.insert(units.collect(), (half(at + 4), kept[value].to_vec()));
        at += usize::from(half(at));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr4_what_an_edition_may_do_is_kept_as_the_system_keeps_it() {
        let told = r#"<license xmlns:sl="s"><sl:productPolicies><sl:priority>200</sl:priority>
            <sl:policyStr name="Name">A</sl:policyStr>
            <sl:policyInt name="Info" attributes="override-only">48</sl:policyInt>
            <sl:policyBin name="Bits">//+/</sl:policyBin>
            <sl:policySum name="a">1</sl:policySum>
            <sl:policyInt name="Security-SPP-Reserved-Own">1</sl:policyInt>
            </sl:productPolicies></license>"#;
        let kept = kept(told).unwrap();
        let word = |at: usize| u32::from_le_bytes(kept[at..at + 4].try_into().unwrap()) as usize;
        let half = |at: usize| usize::from(u16::from_le_bytes([kept[at], kept[at + 1]]));
        assert_eq!(
            [word(0), word(4), word(8), word(12)],
            [kept.len(), kept.len() - 24, 4, 0]
        );
        assert_eq!((word(16), word(kept.len() - 4)), (1, 0x45));
        let (mut at, mut all) = (20, Vec::new());
        while at < kept.len() - 4 {
            let name = at + 16..at + 16 + half(at + 2);
            let value = name.end..name.end + half(at + 6);
            let units = kept[name].chunks(2).map(|one| char::from(one[0]));
            all.push((
                units.collect::<String>(),
                half(at + 4),
                kept[value.clone()].to_vec(),
            ));
            let behind = &kept[value.end..at + half(at)];
            assert!((1..=4).contains(&behind.len()) && behind.iter().all(|one| *one == 0));
            at += half(at);
        }
        let expected = [
            ("Bits", 3, vec![255, 255, 191]),
            ("Info", 4, vec![48, 0, 0, 0]),
            ("Name", 1, vec![65, 0, 0, 0]),
            ("a", 4, vec![1, 0, 0, 0]),
        ];
        assert_eq!(
            all,
            expected.map(|(name, kind, value)| (name.to_owned(), kind, value))
        );
        assert_eq!(
            bytes("//+///////8="),
            Some(vec![255, 255, 191, 255, 255, 255, 255, 255])
        );
        // One without a limit, and the ends of what there is room for.
        for (said, expected) in [
            ("-1", Some(u32::MAX)),
            ("-2147483648", Some(1 << 31)),
            ("4294967295", Some(u32::MAX)),
            ("-2147483649", None),
            ("4294967296", None),
            ("", None),
            ("0x1", None),
        ] {
            assert_eq!(number(said), expected, "{said}");
        }
        // Nothing is made up for what is not understood.
        for (from, to) in [
            (">48<", ">many<"),
            ("policySum", "policyNew"),
            ("//+/", "?"),
        ] {
            assert!(super::kept(&told.replace(from, to)).is_err(), "{to}");
        }
        assert!(super::kept("<license/>").is_err());
    }
}
