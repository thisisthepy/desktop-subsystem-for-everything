//! Who writes events down, and where: publishers, each with the channels that it writes to. The parts say it with all that
//! the events hold, and the settings have what whoever writes and reads them has to find.
//!
//! What each is in the settings was found by comparing the 911 publishers and 1,176 channels of the maker's image that the
//! parts tell of.

use std::collections::{BTreeMap, HashMap};

use dsw_nt::settings::{wide, Settings, BYTES, EXPANDING_TEXT, LONG_NUMBER, NUMBER, TEXT};
use roxmltree::Node;

use super::chosen::below;
use super::says::{number, with_folders};
use crate::rights::of_text;

/// Those who may write to a channel and read it, where a part says nothing of its own: of programs, and of the system.
const OF_PROGRAMS: &str = "O:BAG:SYD:(A;;0x2;;;S-1-15-2-1)(A;;0x2;;;S-1-15-3-1024-3153509613-960666767-3724611135-2725662640-12138253-543910227-1950414635-4190290187)(A;;0xf0007;;;SY)(A;;0x7;;;BA)(A;;0x7;;;SO)(A;;0x3;;;IU)(A;;0x3;;;SU)(A;;0x3;;;S-1-5-3)(A;;0x3;;;S-1-5-33)(A;;0x1;;;S-1-5-32-573)";
const OF_THE_SYSTEM: &str = "O:BAG:SYD:(A;;0xf0007;;;SY)(A;;0x7;;;BA)(A;;0x3;;;BO)(A;;0x5;;;SO)(A;;0x1;;;IU)(A;;0x3;;;SU)(A;;0x1;;;S-1-5-3)(A;;0x2;;;S-1-5-33)(A;;0x1;;;S-1-5-32-573)";

const AT_A_START: &str = r"ControlSet001\Control\WMI\Autologger\EventLog-";

/// The kinds of a channel, of which the first two are always written down, and the logs that these go to at a start.
const KINDS: [&str; 4] = ["Admin", "Operational", "Analytic", "Debug"];
const LOGS: [&str; 3] = ["Application", "System", "Custom"];

/// The channels that are always there, with the number that each has for everybody.
const THERE: [(&str, u32); 5] = [
    ("TraceClassic", 0),
    ("System", 8),
    ("Application", 9),
    ("Security", 10),
    ("TraceLogging", 11),
];

/// A channel that a publisher brings.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Channel {
    kind: u32,
    log: u32,
    is_on: bool,
    access: String,
    /// How it is kept, by the names that the settings have for it.
    more: Vec<(&'static str, u32)>,
    control: Option<String>,
}

/// One that a publisher writes to: its name, the number that is said for it, and what it is where the publisher brings it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WritesTo {
    name: String,
    number: Option<u32>,
    own: Option<Channel>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publisher {
    guid: String,
    name: String,
    files: Vec<(&'static str, String)>,
    channels: Vec<WritesTo>,
}

fn place_in(all: &[&str], word: &str) -> Option<u32> {
    let found = all.iter().position(|one| one.eq_ignore_ascii_case(word));
    found.map(|index| index as u32)
}

/// The channel that `node` tells of. `None` for one of no kind that is known.
fn channel(node: Node) -> Option<Channel> {
    let said = |name: &str| node.attribute(name);
    let log = place_in(&LOGS, said("isolation").unwrap_or(LOGS[0]))?;
    let mut own = Channel {
        kind: place_in(&KINDS, said("type")?)?,
        log,
        is_on: said("enabled").is_some_and(|it| it.eq_ignore_ascii_case("true")),
        access: said("access")
            .unwrap_or(if log == 1 { OF_THE_SYSTEM } else { OF_PROGRAMS })
            .to_owned(),
        more: Vec::new(),
        control: None,
    };
    let how = ["logging", "publishing"].into_iter();
    let how = how.flat_map(|name| below(node, name));
    for one in how.flat_map(|one| one.children().filter(Node::is_element)) {
        let text = one.text().unwrap_or_default().trim();
        let is_so = text.eq_ignore_ascii_case("true");
        let low = number(text).unwrap_or(0) as u32;
        let high = (number(text).unwrap_or(0) >> 32) as u32;
        match one.tag_name().name() {
            "maxSize" => own.more.extend([("MaxSize", low), ("MaxSizeUpper", high)]),
            "keywords" => {
                let both = [("KeywordsLower", low), ("KeywordsUpper", high)];
                own.more.extend(both);
            }
            // Nothing that is written down is ever gone, or what is oldest goes.
            "retention" => (own.more).push(("Retention", if is_so { u32::MAX } else { 0 })),
            "autoBackup" => own.more.push(("AutoBackupLogFiles", is_so.into())),
            "level" => own.more.push(("Level", low)),
            "bufferSize" => own.more.push(("BufferSize", low)),
            "minBuffers" => own.more.push(("MinBuffers", low)),
            "maxBuffers" => own.more.push(("MaxBuffers", low)),
            "latency" => own.more.push(("Latency", low)),
            "clockType" => (own.more).push(("ClockType", text.eq_ignore_ascii_case("QPC").into())),
            "controlGuid" => own.control = Some(text.to_lowercase()),
            _ => {}
        }
    }
    Some(own)
}

/// The publishers of the part that `root` tells of.
pub fn publishers(root: Node) -> Vec<Publisher> {
    let all = below(root, "instrumentation")
        .flat_map(|all| below(all, "events"))
        .flat_map(|all| below(all, "provider"));
    let one = |node: Node| {
        let said = |name: &str| node.attribute(name);
        let files = [
            ("ResourceFileName", "resourceFileName"),
            ("MessageFileName", "messageFileName"),
            ("ParameterFileName", "parameterFileName"),
        ];
        let files = files.into_iter();
        let files = files.filter_map(|(name, from)| Some((name, with_folders(said(from)?, false))));
        let channels = below(node, "channels")
            .flat_map(|all| all.children())
            .filter_map(|one| {
                let own = match one.tag_name().name() {
                    "channel" => Some(channel(one)?),
                    "importChannel" => None,
                    _ => return None,
                };
                Some(WritesTo {
                    name: one.attribute("name")?.to_owned(),
                    number: (one.attribute("value")).and_then(|it| Some(number(it)? as u32)),
                    own,
                })
            });
        Some(Publisher {
            guid: said("guid")?.to_lowercase(),
            name: said("name")?.to_owned(),
            files: files.collect(),
            channels: channels.collect(),
        })
    };
    all.filter_map(one).collect()
}

/// The logs that were there before publishers were, and how long each is until its oldest events go.
const OLD_LOGS: [&str; 4] = ["Application", "Security", "System", "HardwareEvents"];
const LONGEST: u32 = 20 << 20;

/// Puts the old logs into the settings of a system, with those of `all` that write to them: whoever reads events there
/// looks for the publisher below its log.
fn put_old(all: &BTreeMap<String, Publisher>, system: &mut Settings) {
    let logs = system.key(r"ControlSet001\Services\EventLog");
    for log in OLD_LOGS {
        let key = logs.key(log);
        let file = format!(r"%SystemRoot%\system32\winevt\Logs\{log}.evtx");
        key.set("File", EXPANDING_TEXT, wide(&file));
        key.number("MaxSize", LONGEST);
        key.number("Retention", 0);
        for one in all.values() {
            let mut channels = one.channels.iter();
            if !channels.any(|to| to.own.is_none() && to.name.eq_ignore_ascii_case(log)) {
                continue;
            }
            let key = key.key(&one.name);
            key.text("ProviderGuid", &one.guid);
            let file = one
                .files
                .iter()
                .find(|(name, _)| *name == "MessageFileName");
            if let Some((_, file)) = file {
                key.set("EventMessageFile", EXPANDING_TEXT, wide(file));
            }
        }
    }
}

/// How the two logs are written that events go to as they happen: by a session that is there from the start. Its name is
/// the log's, and its number is made of that, the same on every computer.
struct Session {
    log: &'static str,
    guid: &'static str,
    most: u32,
    mode: u32,
    /// Who may write to it: whoever may write to the log. And the system and the service of the events may do all.
    access: &'static str,
}

const SESSIONS: [Session; 2] = [
    Session {
        log: LOGS[0],
        guid: "c4a0a2bc-c743-5810-8ad4-2655a8ca2744",
        most: 64,
        mode: 0x1900_0180,
        access: "O:BAG:BAD:(A;;0x200;;;S-1-15-2-1)(A;;0x200;;;S-1-15-3-1024-3153509613-960666767-3724611135-2725662640-12138253-543910227-1950414635-4190290187)(A;;0x200;;;SY)(A;;0x200;;;BA)(A;;0x200;;;SO)(A;;0x200;;;IU)(A;;0x200;;;SU)(A;;0x200;;;S-1-5-3)(A;;0x200;;;S-1-5-33)(A;;0xffff;;;SY)(A;;0xff7f;;;BA)(A;;0xffff;;;S-1-5-80-880578595-1860270145-482643319-2788375705-1540778122)",
    },
    Session {
        log: LOGS[1],
        guid: "d2112be4-cd15-5a9c-e38f-080a207e08d5",
        most: 16,
        mode: 0x9800_0180,
        access: "O:BAG:BAD:(A;;0x200;;;SY)(A;;0x200;;;BA)(A;;0x200;;;BO)(A;;0x200;;;SU)(A;;0x200;;;S-1-5-33)(A;;0xffff;;;SY)(A;;0xff7f;;;BA)(A;;0xffff;;;S-1-5-80-880578595-1860270145-482643319-2788375705-1540778122)",
    },
];

/// Puts the sessions into the settings of a system. Without them the service of the events has nothing to read from.
fn put_sessions(system: &mut Settings) {
    for one in &SESSIONS {
        let key = system.key(&format!(r"{AT_A_START}{}", one.log));
        for (name, number) in [
            ("Start", 1),
            ("BufferSize", 64),
            ("MinimumBuffers", 0),
            ("MaximumBuffers", one.most),
            ("FlushTimer", 1),
            ("LogFileMode", one.mode),
            ("ClockType", 2),
        ] {
            key.number(name, number);
        }
        key.text("Guid", &format!("{{{}}}", one.guid));
        key.text("OwningChannel", one.log);
        // Only Windows makes rights of the words for them.
        if let Ok(access) = of_text(one.access) {
            let all = system.key(r"ControlSet001\Control\WMI\Security");
            all.set(one.guid, BYTES, access);
        }
    }
}

/// Puts all publishers of a system, by their numbers, into its settings and into those of its programs.
pub fn put(all: Vec<Publisher>, system: &mut Settings, software: &mut Settings) {
    const EVENTS: &str = r"Microsoft\Windows\CurrentVersion\WINEVT";
    let all: BTreeMap<String, Publisher> = (all.into_iter())
        .map(|one| (one.guid.clone(), one))
        .collect();
    put_old(&all, system);
    put_sessions(system);
    // Which log each channel goes to when it is on and is written down. One may be another publisher's.
    let mut logs: HashMap<String, Option<u32>> = HashMap::new();
    for (index, name) in LOGS[..2].iter().enumerate() {
        logs.insert(name.to_lowercase(), Some(index as u32));
    }
    for one in all.values().flat_map(|one| &one.channels) {
        if let Some(own) = &one.own {
            let is_kept = own.is_on && own.kind < 2 && own.log < 2;
            let log = is_kept.then_some(own.log);
            logs.entry(one.name.to_lowercase()).or_insert(log);
        }
    }
    for one in all.values() {
        let key = software.key(&format!(r"{EVENTS}\Publishers\{}", one.guid));
        key.text("", &one.name);
        for (name, file) in &one.files {
            key.set(name, EXPANDING_TEXT, wide(file));
        }
        if !one.channels.is_empty() {
            let count = one.channels.len() as u32;
            key.key("ChannelReferences").number("Count", count);
        }
        let mut next = 16;
        let mut words = [0u64; 2];
        for (index, to) in one.channels.iter().enumerate() {
            let there = THERE.iter().find(|(name, _)| *name == to.name);
            let there = there
                .filter(|_| to.own.is_none())
                .map(|(_, number)| *number);
            let number = to.number.or(there).unwrap_or_else(|| {
                next += 1;
                next - 1
            });
            let place = software.key(&format!(
                r"{EVENTS}\Publishers\{}\ChannelReferences\{index}",
                one.guid
            ));
            place.text("", &to.name);
            place.number("Id", number);
            place.number("Flags", to.own.is_none().into());
            // An event says by its highest bits which channels it is for: the first one by the first of them.
            let log = logs.get(&to.name.to_lowercase()).copied().flatten();
            if let Some(log) = log.filter(|_| index < 64) {
                words[log as usize] |= 1 << (63 - index);
            }
            let Some(own) = &to.own else {
                continue;
            };
            let channel = software.key(&format!(r"{EVENTS}\Channels\{}", to.name));
            channel.text("OwningPublisher", &one.guid);
            channel.text("ChannelAccess", &own.access);
            channel.number("Type", own.kind);
            channel.number("Isolation", own.log);
            channel.number("Enabled", own.is_on.into());
            for (name, number) in &own.more {
                channel.number(name, *number);
            }
            if let Some(control) = &own.control {
                channel.text("ControlGuid", control);
            }
        }
        for (log, bits) in LOGS.iter().zip(words).filter(|(_, bits)| *bits != 0) {
            let key = system.key(&format!(r"{AT_A_START}{log}\{}", one.guid));
            for (name, number) in [("Enabled", 1), ("EnableLevel", 0), ("EnableProperty", 1)] {
                key.set(name, NUMBER, u32::to_le_bytes(number).to_vec());
            }
            key.set("LoggerName", TEXT, wide(&format!("EventLog-{log}")));
            for (name, number) in [("MatchAnyKeyword", bits), ("MatchAllKeyword", 0)] {
                key.set(name, LONG_NUMBER, number.to_le_bytes().to_vec());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use roxmltree::Document;

    #[test]
    fn w_fr1_a_publisher_and_its_channels_are_where_events_are_looked_for() {
        let told = r#"<assembly><instrumentation><events>
            <provider guid="{AB}" name="One" resourceFileName="%SystemRoot%\a.dll" messageFileName="m">
                <channels>
                    <channel name="One/Debug" type="Debug" enabled="true" isolation="System"/>
                    <importChannel name="System" chid="s"/>
                    <channel name="One/Operational" type="Operational" enabled="true" access="D:">
                        <logging><maxSize>4294967298</maxSize><retention>true</retention></logging>
                        <publishing><level>0xF</level><clockType>QPC</clockType></publishing>
                    </channel>
                    <channel name="One/Admin" type="Admin" value="40"/>
                </channels>
            </provider>
            <provider guid="{cd}" name="Two" resourceFileName="r" messageFileName="m"/>
        </events></instrumentation></assembly>"#;
        let document = Document::parse(told).unwrap();
        let (mut system, mut software) = (Settings::default(), Settings::default());
        let all = publishers(document.root_element());
        put(all, &mut system, &mut software);
        let events = software
            .at(r"Microsoft\Windows\CurrentVersion\WINEVT")
            .unwrap();
        let word = |number: u32| (NUMBER, number.to_le_bytes().to_vec());
        let one = events.at(r"Publishers\{ab}").unwrap();
        assert_eq!(one.value(""), Some(&(TEXT, wide("One"))));
        let file = (EXPANDING_TEXT, wide(r"%SystemRoot%\a.dll"));
        assert_eq!(one.value("ResourceFileName"), Some(&file));
        let count = one.at("ChannelReferences").unwrap().value("Count");
        assert_eq!(count, Some(&word(4)));
        for (index, id, flags) in [(0, 16, 0), (1, 8, 1), (2, 17, 0), (3, 40, 0)] {
            let place = one.at(&format!(r"ChannelReferences\{index}")).unwrap();
            assert_eq!(place.value("Id"), Some(&word(id)));
            assert_eq!(place.value("Flags"), Some(&word(flags)));
        }
        let kept = events.at(r"Channels\One/Operational").unwrap();
        for (name, number) in [
            ("Type", 1),
            ("Isolation", 0),
            ("Enabled", 1),
            ("MaxSize", 2),
            ("MaxSizeUpper", 1),
            ("Retention", u32::MAX),
            ("Level", 15),
            ("ClockType", 1),
        ] {
            assert_eq!(kept.value(name), Some(&word(number)), "{name}");
        }
        assert_eq!(kept.value("ChannelAccess"), Some(&(TEXT, wide("D:"))));
        assert!(events.at(r"Channels\System").is_none());
        // What is only looked at now and then goes to no log.
        let log = |name: &str| {
            let key = system.at(&format!(
                r"ControlSet001\Control\WMI\Autologger\EventLog-{name}\{{ab}}"
            ));
            let bits = key?.value("MatchAnyKeyword")?.1.clone();
            Some(u64::from_le_bytes(bits.try_into().ok()?))
        };
        assert_eq!(log("System"), Some(1 << 62));
        assert_eq!(log("Application"), Some(1 << 61));
        assert!(events.at(r"Publishers\{cd}\ChannelReferences").is_none());
        let session = system.at(&format!("{AT_A_START}System")).unwrap();
        assert_eq!(session.value("Start"), Some(&word(1)));
        assert_eq!(
            session.value("OwningChannel"),
            Some(&(TEXT, wide("System")))
        );
        let access = system.at(r"ControlSet001\Control\WMI\Security");
        let access = access.and_then(|all| all.value(SESSIONS[1].guid));
        assert_eq!(access.is_some(), cfg!(windows));
        let old = system.at(r"ControlSet001\Services\EventLog").unwrap();
        let log = old.at("System").unwrap();
        assert_eq!(log.value("MaxSize"), Some(&word(0x140_0000)));
        let one = log.at("One").unwrap();
        assert_eq!(one.value("ProviderGuid"), Some(&(TEXT, wide("{ab}"))));
        let file = (EXPANDING_TEXT, wide("m"));
        assert_eq!(one.value("EventMessageFile"), Some(&file));
        assert!(log.at("Two").is_none() && old.at(r"Application\One").is_none());
    }
}
