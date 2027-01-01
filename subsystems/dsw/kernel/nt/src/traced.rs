//! What a guest writes down of itself from its start on, for whoever looks for why something in it does not work. Windows
//! has parts that tell of what they do, each by a public name, and a list of who is to be heard from the start on.

use crate::settings::Settings;

/// Something that is looked into: the file that it is written into is `System32\LogFiles\WMI\<name>.etl`.
pub struct Trace {
    name: &'static str,
    /// What tells it from every other one.
    id: &'static str,
    /// Which parts of Windows are heard, with the kinds of their events. 0 is all of them.
    parts: &'static [(&'static str, u64)],
}

/// What Windows does with its displays: what is asked of a driver, what changed with a monitor, and what a driver did
/// wrong.
pub const DISPLAYS: Trace = Trace {
    name: "DswScreen",
    id: "{2F6C1B0E-7A35-4D19-B8E2-50D4C3917AF6}",
    parts: &[(
        "{802ec45a-1e99-4b83-9920-87c98277ba9d}",
        0x1 | 0x100 | 0x400 | 0x1_0000 | 0x40_0000,
    )],
};

/// What Windows does when an app of a package is opened: the shell, what runs apps, what may run by the rules of whoever
/// manages the computer, and what is installed.
pub const APPS: Trace = Trace {
    name: "DswApps",
    id: "{71B0A8D4-3C52-4E6F-9A17-C4E8D20B5F93}",
    parts: &[
        ("{315a8872-923e-4ea2-9889-33cd4754bf64}", 0),
        ("{f1ef270a-0d32-4352-ba52-dbab41e1d859}", 0),
        ("{bff15e13-81bf-45ee-8b16-7cfead00da86}", 0),
        ("{3cb2a168-fe19-4a4e-bdad-dcf422f13473}", 0),
        ("{cbda4dbf-8d5d-4f69-9578-be14aa540d22}", 0),
        ("{8127f6d4-59f9-4abf-8952-3e3a02073d5f}", 0),
        ("{d49918cf-9489-4bf1-9d7b-014d864cf71f}", 0),
    ],
};

/// The settings `file` of a system that writes down what `trace` is of.
pub fn traced(file: &[u8], trace: &Trace) -> Result<Vec<u8>, String> {
    const LONG_NUMBER: u32 = 11;
    let set = crate::disk::current(&crate::hive::Hive::read(file)?)?;
    let mut more = Settings::default();
    let session = more.key(&format!(r"{set}\Control\WMI\Autologger\{}", trace.name));
    session.text("Guid", trace.id);
    // In MiB. What was seen until then is what counts, and a guest that is ended keeps what was written each second.
    for (name, number) in [("Start", 1), ("MaxFileSize", 64), ("FlushTimer", 1)] {
        session.number(name, number);
    }
    for (part, kinds) in trace.parts {
        let part = session.key(part);
        part.number("Enabled", 1);
        part.number("EnableLevel", 5);
        part.set("MatchAnyKeyword", LONG_NUMBER, kinds.to_le_bytes().to_vec());
    }
    crate::settings::with(file, &more)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hive::Hive;

    #[test]
    fn w_fr5_what_windows_does_is_written_down_when_asked_for() {
        let mut file = crate::made::system();
        for (trace, parts) in [(DISPLAYS, 1), (APPS, 7)] {
            file = traced(&file, &trace).unwrap();
            crate::whole::check(&file).unwrap();
            let hive = Hive::read(&file).unwrap();
            let session = format!(r"ControlSet001\Control\WMI\Autologger\{}", trace.name);
            let session = hive.key(&session).unwrap();
            assert_eq!(session.number("Start"), Some(1));
            assert!(session.text("Guid").is_some());
            let heard = session.keys().unwrap();
            assert_eq!(heard.len(), parts);
            assert!(heard.iter().all(|one| one.number("Enabled") == Some(1)));
        }
    }
}
