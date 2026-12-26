//! Which message of the guest's a delivery report is about.
//!
//! A report names its message only by the reference the modem gave it (TP-MR), and the guest's
//! telephony goes by that number alone. A host that does not say which one the modem gave would so
//! let a report end up at another message. Here each message that asked for a report is remembered,
//! and a report is taken for one only when nothing else fits: by the modem's reference where it
//! is known, and otherwise by who got the message and when the network took it. The report then
//! goes to the guest under the reference the guest was told. One that fits no message, or more
//! than one, goes nowhere: a missing report is no harm, and a wrong one is.

use super::Pdu;

/// The most messages whose reports are waited for.
const MAX_AWAITED: usize = 64;
/// How far the network's clock and the host's may be apart, in seconds.
const CLOCKS_APART: i64 = 60;
/// The fewest digits two numbers written in different ways are told by.
const TELLING_DIGITS: usize = 7;

/// A telephone number as a message has it.
#[derive(Clone, PartialEq, Eq)]
struct Number {
    kind: u8,
    digits: Vec<u8>,
}

impl Number {
    /// The number at the start of `bytes`, and what is after it.
    fn read(bytes: &[u8]) -> Option<(Number, &[u8])> {
        let (&[count, kind], rest) = bytes.split_first_chunk::<2>()?;
        let (coded, rest) = rest.split_at_checked(usize::from(count).div_ceil(2))?;
        let mut digits: Vec<u8> = coded.iter().flat_map(|it| [it & 0xF, it >> 4]).collect();
        digits.truncate(usize::from(count));
        Some((Number { kind, digits }, rest))
    }

    /// Whether both reach one phone. The network may write a number the user typed as the country's
    /// own with the country in front.
    fn is(&self, other: &Number) -> bool {
        if self.digits == other.digits {
            return true;
        }
        if self.kind == other.kind {
            return false;
        }
        let national = |it: &Number| {
            let zeros = it.digits.iter().take_while(|digit| **digit == 0).count();
            it.digits[zeros..].to_vec()
        };
        let (one, two) = (national(self), national(other));
        let (short, long) = if one.len() < two.len() {
            (one, two)
        } else {
            (two, one)
        };
        short.len() >= TELLING_DIGITS && long.ends_with(&short)
    }
}

/// What a message the guest sends says of itself, if it asks for a report.
pub(super) struct Asking {
    to: Number,
    /// The text it is a part of, if it is one of several.
    text: Option<u16>,
}

impl Asking {
    pub(super) fn of(pdu: &Pdu) -> Option<Asking> {
        let (&[first, _], rest) = pdu.message().split_first_chunk::<2>()?;
        if first & 0x20 == 0 {
            return None;
        }
        let (to, rest) = Number::read(rest)?;
        let text = if first & 0x40 != 0 {
            // After the protocol, the coding and the validity, whose length the first octet says.
            let validity = match first >> 3 & 0b11 {
                0 => 0,
                0b10 => 1,
                _ => 7,
            };
            rest.get(2 + validity + 1..).and_then(part_of)
        } else {
            None
        };
        Some(Asking { to, text })
    }

    /// Whether `report` can be about this message, by who it came from.
    pub(super) fn may_have(&self, report: &Pdu) -> bool {
        Report::read(report).is_some_and(|it| self.to.is(&it.from))
    }
}

/// The number of the text that a message with this header is a part of (TS 23.040 9.2.3.24.1).
fn part_of(data: &[u8]) -> Option<u16> {
    let (&length, rest) = data.split_first()?;
    let mut header = rest.get(..usize::from(length))?;
    while let Some((&[kind, length], rest)) = header.split_first_chunk::<2>() {
        let (element, rest) = rest.split_at_checked(usize::from(length))?;
        match (kind, element) {
            (0x00, [text, _, _]) => return Some(u16::from(*text)),
            (0x08, [high, low, _, _]) => return Some(u16::from_be_bytes([*high, *low])),
            _ => header = rest,
        }
    }
    None
}

/// A delivery report (SMS-STATUS-REPORT).
struct Report {
    reference: u8,
    from: Number,
    /// When the network took the message, in seconds since 1970.
    taken: Option<i64>,
    /// Whether another report may follow.
    more: bool,
}

impl Report {
    fn read(pdu: &Pdu) -> Option<Report> {
        let (&[_, reference], rest) = pdu.message().split_first_chunk::<2>()?;
        let (from, rest) = Number::read(rest)?;
        let (taken, rest) = rest.split_first_chunk::<7>()?;
        // After the time it was delivered.
        let status = *rest.get(7)?;
        Some(Report {
            reference,
            from,
            taken: seconds(taken),
            more: (0x20..0x40).contains(&status),
        })
    }
}

/// A time as the network writes it (TS 23.040 9.2.3.11), in seconds since 1970.
fn seconds(stamp: &[u8; 7]) -> Option<i64> {
    let two = |it: u8| {
        let (tens, ones) = (it & 0xF, it >> 4);
        (tens < 10 && ones < 10).then(|| i64::from(tens * 10 + ones))
    };
    let [year, month, day, hour, minute, second, zone] = *stamp;
    let (year, month, day) = (2000 + two(year)?, two(month)?, two(day)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // In quarters of an hour, with the sign in the tens.
    let east = two(zone & !0x08)? * 15 * 60;
    let east = if zone & 0x08 != 0 { -east } else { east };
    // Days since 1970, with the years begun in March so that a leap day is a year's last.
    let (year, month) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days =
        year * 365 + year / 4 - year / 100 + year / 400 + (month * 153 + 2) / 5 + day - 1 - 719_468;
    Some(days * 86_400 + two(hour)? * 3_600 + two(minute)? * 60 + two(second)? - east)
}

/// A message that was sent and asked for a report.
struct Awaited {
    asking: Asking,
    /// What the guest was told.
    reference: u8,
    /// What the modem gave it: from the host, or from a first report that was not the last.
    modems: Option<u8>,
    /// When the modem had it, in seconds since 1970.
    from: i64,
    until: i64,
}

/// The messages whose reports are waited for.
#[derive(Default)]
pub(super) struct Reports {
    awaited: Vec<Awaited>,
    last: u8,
}

impl std::fmt::Debug for Reports {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "({} awaited)", self.awaited.len())
    }
}

impl Reports {
    /// A message was sent, with the reference the modem gave it if the host says so. Returns the one
    /// for the guest, which is no other message's that waits for its report.
    pub(super) fn sent(
        &mut self,
        asking: Option<Asking>,
        modems: Option<u8>,
        from: i64,
        until: i64,
    ) -> u8 {
        let reference = modems.unwrap_or_else(|| loop {
            self.last = self.last.wrapping_add(1);
            if !self.awaited.iter().any(|it| it.reference == self.last) {
                return self.last;
            }
        });
        if let Some(asking) = asking {
            // The modem counts to 255 and begins again: the one before has had its time.
            self.awaited.retain(|it| it.reference != reference);
            if self.awaited.len() >= MAX_AWAITED {
                self.awaited.remove(0);
            }
            self.awaited.push(Awaited {
                asking,
                reference,
                modems,
                from,
                until,
            });
        }
        reference
    }

    /// Nobody is there any more who was told a reference.
    pub(super) fn forget(&mut self) {
        self.awaited.clear();
    }

    /// The report for the guest: `pdu` under the reference the guest knows the message by, or
    /// `None` when it is not certain which message it is about.
    pub(super) fn resolve(&mut self, pdu: &Pdu) -> Option<Pdu> {
        let report = Report::read(pdu)?;
        let at = self.about(&report)?;
        let awaited = &mut self.awaited[at];
        awaited.modems = Some(report.reference);
        let pdu = pdu.with_reference(awaited.reference);
        if !report.more {
            self.awaited.remove(at);
        }
        Some(pdu)
    }

    fn about(&self, report: &Report) -> Option<usize> {
        let to_it = |it: &Awaited| it.asking.to.is(&report.from);
        if let Some(at) =
            (self.awaited.iter()).position(|it| it.modems == Some(report.reference) && to_it(it))
        {
            return Some(at);
        }
        let taken = report.taken?;
        let fits = |it: &Awaited| {
            it.modems.is_none()
                && to_it(it)
                && (it.from - CLOCKS_APART..=it.until + CLOCKS_APART).contains(&taken)
        };
        let mut fitting = (self.awaited.iter().enumerate()).filter(|(_, it)| fits(it));
        let (first, one) = fitting.next()?;
        // The parts of one text went to one phone together, and it does not matter which of them a
        // report is counted for.
        let one_text = |it: &Awaited| it.asking.text.is_some() && it.asking.text == one.asking.text;
        fitting.all(|(_, it)| one_text(it)).then_some(first)
    }
}
