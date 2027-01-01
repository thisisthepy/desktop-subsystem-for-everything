//! What a part sets, by the file that tells of it. There are three ways in which it says so: keys with their values,
//! services, and lists of what can be set with what is set when nobody does.
//!
//! The rest of what a part says is not taken here: who may use a key, what it has of the network ([`super::network`]) and
//! which events are written down.

use std::collections::HashMap;

use dsw_nt::settings::{wide, Settings, BYTES, EXPANDING_TEXT, LONG_NUMBER, NUMBER, TEXT, TEXTS};
use roxmltree::Node;

use super::chosen::below;
use super::edition::Set;
use crate::rights::{of_a_service, of_text};

/// The files of settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum File {
    System,
    Software,
    /// Those of whoever works before a user came.
    Default,
    /// Those that a new user begins with.
    User,
}

/// How a value goes with one that is there already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Goes {
    Instead,
    Before,
    Behind,
    /// It is one more of those that are in one text, each behind this letter: first or last.
    First(char),
    Last(char),
}

type Value = (u32, Vec<u8>);

/// What a part sets of one key. It is there also with no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Says {
    pub file: File,
    key: String,
    values: Vec<(String, Value, Goes)>,
    /// A value of another key that belongs to it: the key, the name and the value.
    pub above: Option<(String, String, Value)>,
    /// Who may do what with the key, as the part says it (SDDL).
    rights: Option<String>,
    /// It adds to what others set, whichever part these are of. So it has its turn when all of them had theirs.
    pub is_last: bool,
}

/// `more` as one more of those in the text `old`, before or behind them.
fn one_more(old: Option<&(u32, Vec<u8>)>, more: &[u8], letter: char, is_first: bool) -> Vec<u8> {
    let text = |bytes: &[u8]| dsw_nt::bytes::wide(bytes);
    let more = text(more);
    let old = old.map(|(_, old)| text(old)).unwrap_or_default();
    let mut all: Vec<&str> = old.split(letter).filter(|one| !one.is_empty()).collect();
    if !all.iter().any(|one| one.eq_ignore_ascii_case(&more)) {
        all.insert(if is_first { 0 } else { all.len() }, &more);
    }
    wide(&all.join(&letter.to_string()))
}

impl Says {
    pub fn of(file: File, key: String, values: Vec<(String, Value)>) -> Says {
        let values = values.into_iter();
        Says {
            file,
            key,
            values: values
                .map(|(name, value)| (name, value, Goes::Instead))
                .collect(),
            above: None,
            rights: None,
            is_last: false,
        }
    }

    /// Puts it into `settings`. The rights stay the text that they are until all parts had their turn.
    pub fn put(self, settings: &mut Settings) {
        if let Some((key, name, (kind, bytes))) = self.above {
            settings.key(&key).set(&name, kind, bytes);
        }
        let key = settings.key(&self.key);
        if let Some(rights) = self.rights {
            key.rights = Some(rights.into_bytes().into());
        }
        for (name, (kind, bytes), goes) in self.values {
            if let Goes::First(letter) | Goes::Last(letter) = goes {
                let is_first = matches!(goes, Goes::First(_));
                let all = one_more(key.value(&name), &bytes, letter, is_first);
                key.set(&name, kind, all);
                continue;
            }
            let old = key
                .value(&name)
                .filter(|(old, _)| (*old, kind) == (TEXTS, TEXTS));
            let bytes = match (old, goes) {
                (Some((_, old)), Goes::Before) => joined(&bytes, old),
                (Some((_, old)), Goes::Behind) => joined(old, &bytes),
                _ => bytes,
            };
            key.set(&name, kind, bytes);
        }
    }
}

/// Two lists of texts as one. The end of each is one more zero.
fn joined(first: &[u8], second: &[u8]) -> Vec<u8> {
    [&first[..first.len().saturating_sub(2)], second].concat()
}

/// What `one` says as `name`, whichever words the name is of.
fn said_of<'a>(one: Node<'a, '_>, name: &str) -> Option<&'a str> {
    one.attributes()
        .find(|it| it.name() == name)
        .map(|it| it.value())
}

/// What something that can be set is kept as.
fn name_of<'a>(one: Node<'a, '_>) -> &'a str {
    let name = said_of(one, "legacyName").or_else(|| said_of(one, "name"));
    name.unwrap_or_default()
}

/// The file and the key that `path` is in the guest, for a part for programs of 32 bits when `is_short`. `None`
/// for what is a user's, and for what is in a file of its own.
fn key(path: &str, is_short: bool) -> Option<(File, String)> {
    const CURRENT: &str = "CurrentControlSet";
    /// What programs of 32 bits have a list of their own of.
    const APART: [&str; 6] = [
        "CLSID",
        "Interface",
        "AppID",
        "DirectShow",
        "Media Type",
        "MediaFoundation",
    ];
    /// The files' names, which some call by the first letters.
    const SHORT: [(&str, &str); 4] = [
        ("HKLM", "HKEY_LOCAL_MACHINE"),
        ("HKCR", "HKEY_CLASSES_ROOT"),
        ("HKCU", "HKEY_CURRENT_USER"),
        ("HKU", "HKEY_USERS"),
    ];
    let path = path.trim_end_matches('\\');
    let (first, rest) = path.split_once('\\').unwrap_or((path, ""));
    let long = SHORT
        .iter()
        .find(|(short, _)| short.eq_ignore_ascii_case(first));
    let path = &long.map_or(path.to_owned(), |(_, long)| format!(r"{long}\{rest}"));
    let path = path.trim_end_matches('\\');
    let cut = |path: &str, first: &str| -> Option<String> {
        let rest = path.get(first.len()..)?;
        let is_so = path.get(..first.len())?.eq_ignore_ascii_case(first);
        match rest.strip_prefix('\\') {
            Some(rest) if is_so => Some(rest.to_owned()),
            _ => (is_so && rest.is_empty()).then(String::new),
        }
    };
    if let Some(rest) = cut(path, r"HKEY_LOCAL_MACHINE\SYSTEM") {
        let key = cut(&rest, CURRENT).map(|below| format!(r"ControlSet001\{below}"));
        return Some((File::System, key.unwrap_or(rest)));
    }
    if let Some(rest) = cut(path, r"HKEY_USERS\.DEFAULT") {
        return Some((File::Default, rest));
    }
    if let Some(rest) = cut(path, "HKEY_CURRENT_USER") {
        return Some((File::User, rest));
    }
    let classes = cut(path, "HKEY_CLASSES_ROOT");
    let classes = classes.or_else(|| cut(path, r"HKEY_LOCAL_MACHINE\SOFTWARE\Classes"));
    let key = match classes {
        Some(rest) if is_short && APART.iter().any(|apart| cut(&rest, apart).is_some()) => {
            format!(r"Classes\WOW6432Node\{rest}")
        }
        Some(rest) => format!(r"Classes\{rest}"),
        None => {
            let rest = cut(path, r"HKEY_LOCAL_MACHINE\SOFTWARE")?;
            if is_short && cut(&rest, "WOW6432Node").is_none() {
                format!(r"WOW6432Node\{rest}")
            } else {
                rest
            }
        }
    };
    Some((File::Software, key))
}

/// `text` with the guest's own folders for the names that programs know them by: `%SystemRoot%`.
fn with_places(text: &str) -> String {
    const PLACES: [(&str, &str); 3] = [
        ("%systemroot%", r"C:\Windows"),
        ("%windir%", r"C:\Windows"),
        ("%systemdrive%", "C:"),
    ];
    let mut whole = text.to_owned();
    for (name, place) in PLACES {
        while let Some(at) = whole.to_ascii_lowercase().find(name) {
            whole.replace_range(at..at + name.len(), place);
        }
    }
    whole
}

/// `text` with the folders of the guest for the names that stand for them: `$(runtime.system32)`.
pub(super) fn with_folders(text: &str, is_short: bool) -> String {
    let mut whole = String::new();
    let mut rest = text;
    while let Some((before, behind)) = rest.split_once("$(") {
        whole.push_str(before);
        let Some((name, after)) = behind.split_once(')') else {
            rest = &rest[before.len()..];
            break;
        };
        let (system, programs) = match is_short {
            true => (r"C:\Windows\SysWOW64", r"C:\Program Files (x86)"),
            false => (r"C:\Windows\System32", r"C:\Program Files"),
        };
        let folder = match &*name.to_ascii_lowercase() {
            "runtime.system32" => system.to_owned(),
            "runtime.syswow64" => r"C:\Windows\SysWOW64".to_owned(),
            "runtime.drivers" => r"C:\Windows\System32\drivers".to_owned(),
            "runtime.wbem" => format!(r"{system}\wbem"),
            "runtime.windows" | "runtime.windir" | "runtime.systemroot" => r"C:\Windows".to_owned(),
            "runtime.inf" => r"C:\Windows\INF".to_owned(),
            "runtime.fonts" => r"C:\Windows\Fonts".to_owned(),
            "runtime.help" => r"C:\Windows\Help".to_owned(),
            "runtime.programfiles" => programs.to_owned(),
            "runtime.programfilesx86" => r"C:\Program Files (x86)".to_owned(),
            "runtime.commonfiles" => format!(r"{programs}\Common Files"),
            "runtime.programdata" => r"C:\ProgramData".to_owned(),
            "runtime.public" => r"C:\Users\Public".to_owned(),
            // By the name that it had before Windows Vista.
            "runtime.documentssettings" => r"C:\Users".to_owned(),
            "runtime.userprofile" => r"C:\Users\Default".to_owned(),
            "runtime.bootdrive" => "C:".to_owned(),
            "runtime.apppatch" => r"C:\Windows\apppatch".to_owned(),
            "runtime.system" => r"C:\Windows\System".to_owned(),
            "runtime.startmenu" => r"C:\ProgramData\Microsoft\Windows\Start Menu".to_owned(),
            "runtime.startup" => {
                r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Startup".to_owned()
            }
            _ => format!("$({name})"),
        };
        whole.push_str(&folder);
        rest = after;
    }
    whole.push_str(rest);
    whole
}

fn texts<'a>(all: impl IntoIterator<Item = &'a str>) -> Value {
    let mut bytes: Vec<u8> = all.into_iter().flat_map(wide).collect();
    bytes.extend([0; 2]);
    (TEXTS, bytes)
}

/// The texts of `"a","b"`, in which a `"` of a text is written twice. One without any `"` is a text by itself.
fn quoted(list: &str) -> Vec<String> {
    if !list.contains('"') {
        return vec![list.to_owned()];
    }
    let mut all = Vec::new();
    let mut letters = list.chars().peekable();
    while letters.by_ref().any(|letter| letter == '"') {
        let mut text = String::new();
        while let Some(letter) = letters.next() {
            if letter == '"' && letters.next_if_eq(&'"').is_none() {
                break;
            }
            text.push(letter);
        }
        all.push(text);
    }
    all
}

pub(super) fn number(text: &str) -> Option<u64> {
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(digits) => u64::from_str_radix(digits, 16).ok(),
        None => (text.parse().ok()).or_else(|| Some(text.parse::<i64>().ok()? as u64)),
    }
}

fn bytes(digits: &str) -> Option<Vec<u8>> {
    let digits = digits.as_bytes();
    let pairs = digits.chunks(2).map(|pair| {
        let pair = std::str::from_utf8(pair)
            .ok()
            .filter(|pair| pair.len() == 2)?;
        u8::from_str_radix(pair, 16).ok()
    });
    pairs.collect()
}

fn word(number: u32) -> Value {
    (NUMBER, number.to_le_bytes().to_vec())
}

/// A value of a kind that is called `kind`, as the keys have it.
fn value(kind: &str, said: &str, is_short: bool) -> Option<Value> {
    let text = || with_folders(said, is_short);
    Some(match kind {
        "REG_SZ" => (TEXT, wide(&text())),
        "REG_EXPAND_SZ" => (EXPANDING_TEXT, wide(&text())),
        "REG_MULTI_SZ" => texts(quoted(&text()).iter().map(|one| &**one)),
        // One without a number is there, and has nothing in it.
        "REG_DWORD" if said.is_empty() => (NUMBER, Vec::new()),
        "REG_DWORD" => word(number(said)? as u32),
        "REG_QWORD" if said.starts_with("0x") => {
            (LONG_NUMBER, number(said)?.to_le_bytes().to_vec())
        }
        "REG_QWORD" => (LONG_NUMBER, bytes(said)?),
        "REG_BINARY" => (BYTES, bytes(said)?),
        "REG_NONE" => (0, bytes(said)?),
        "REG_RESOURCE_LIST" => (8, bytes(said)?),
        "REG_FULL_RESOURCE_DESCRIPTOR" => (9, bytes(said)?),
        "REG_RESOURCE_REQUIREMENTS_LIST" => (10, bytes(said)?),
        // Others are told by their number.
        other => (u32::from_str_radix(other, 16).ok()?, bytes(said)?),
    })
}

/// What is said, and how much of it is not understood.
#[derive(Default)]
struct All {
    says: Vec<Says>,
    left: usize,
}

impl All {
    /// Adds a value to the key that was named last.
    fn put(&mut self, name: &str, value: Option<Value>, goes: Goes) {
        match (value, self.says.last_mut()) {
            (Some(value), Some(says)) => says.values.push((name.to_owned(), value, goes)),
            _ => self.left += 1,
        }
    }

    fn key(&mut self, (file, key): (File, String)) {
        self.says.push(Says {
            file,
            key,
            values: Vec::new(),
            above: None,
            rights: None,
            is_last: false,
        });
    }

    /// What the part is one more of: a service in a program that several share, a folder where programs are looked for, or
    /// one of those that the network or its security is asked by.
    fn member(&mut self, node: Node) {
        let kind = below(node, "id").find_map(|id| id.attribute("typeName"));
        for one in below(node, "categoryInstance") {
            let of = one.attribute("subcategory").unwrap_or_default();
            for named in one.children().filter(Node::is_element) {
                let name = named.attribute("name").or(named.attribute("serviceName"));
                let Some(name) = name.filter(|_| !of.is_empty()) else {
                    continue;
                };
                let is_first = named.attribute("position") == Some("first");
                let by = |letter| match is_first {
                    true => Goes::First(letter),
                    false => Goes::Last(letter),
                };
                let (file, key, value, said, goes) = match kind {
                    Some("SvcHost") => (
                        File::Software,
                        r"Microsoft\Windows NT\CurrentVersion\Svchost".to_owned(),
                        of,
                        texts([name]),
                        if is_first { Goes::Before } else { Goes::Behind },
                    ),
                    Some("Environment") if of.eq_ignore_ascii_case("path") => (
                        File::System,
                        r"ControlSet001\Control\Session Manager\Environment".to_owned(),
                        "Path",
                        (EXPANDING_TEXT, wide(name)),
                        by(';'),
                    ),
                    Some("Network") => {
                        let Some((list, value)) = of.split_once('\\') else {
                            continue;
                        };
                        (
                            File::System,
                            format!(r"ControlSet001\Control\NetworkProvider\{list}"),
                            value,
                            (TEXT, wide(name)),
                            by(','),
                        )
                    }
                    Some("SecurityProvider") => (
                        File::System,
                        r"ControlSet001\Control\SecurityProviders".to_owned(),
                        of,
                        (TEXT, wide(name)),
                        by(','),
                    ),
                    _ => continue,
                };
                self.key((file, key));
                self.put(value, Some(said), goes);
                if let Some(says) = self.says.last_mut() {
                    says.is_last = true;
                }
            }
        }
    }

    fn keys(&mut self, node: Node, is_short: bool, rights: &HashMap<&str, &str>) {
        for one in below(node, "registryKey") {
            let path = one.attribute("keyName").unwrap_or_default();
            let Some(place) = key(path, is_short) else {
                continue;
            };
            self.key(place);
            let said = below(one, "securityDescriptor").next();
            self.guard(said.and_then(|said| rights.get(said.attribute("name")?)));
            for has in below(one, "registryValue") {
                let read = |name: &str| has.attribute(name).unwrap_or_default();
                let goes = match read("operationHint") {
                    "append" => Goes::Behind,
                    "prepend" => Goes::Before,
                    _ => Goes::Instead,
                };
                let value = value(read("valueType"), read("value"), is_short);
                self.put(read("name"), value, goes);
            }
        }
    }

    /// The bytes in `list`, each by the name that is said for it, in the key below `place` that is called as the list is.
    fn list(&mut self, (file, above): (File, String), list: &Node) {
        self.key((file, format!(r"{above}\{}", list.tag_name().name())));
        for one in list.children().filter(Node::is_element) {
            let mut said = one.attributes();
            let Some(name) = said.find(|it| it.name() == "keyValue") else {
                self.left += 1;
                continue;
            };
            let digits = one.text().unwrap_or_default().trim();
            let value = bytes(digits).map(|bytes| (BYTES, bytes));
            self.put(name.value(), value, Goes::Instead);
        }
    }

    /// What can be set, each with the key it is kept in and what it is when nobody set it. One that is of a type with
    /// things of its own in it is a key, with these as its values. Some only say that a key is there with whatever is in it.
    /// `rights` are by their names, and what can be set may name those of its key. What is in `set` was set.
    fn defaults(
        &mut self,
        node: Node,
        is_short: bool,
        rights: &HashMap<&str, &str>,
        set: Option<&Set>,
    ) {
        // Lists have their values apart from what says where they are kept.
        let lists: HashMap<&str, Node> = below(node, "metadata")
            .flat_map(|one| below(one, "elements"))
            .flat_map(|one| one.children().filter(Node::is_element))
            .map(|one| (one.tag_name().name(), one))
            .collect();
        let types: HashMap<&str, Node> = node
            .descendants()
            .filter(|one| one.tag_name().name() == "complexType")
            .filter_map(|one| Some((one.attribute("name")?, one)))
            .collect();
        for one in node
            .descendants()
            .filter(|one| one.tag_name().name() == "element")
        {
            let read = |name: &str| said_of(one, name);
            // `regkey('HKEY_LOCAL_MACHINE\...')`
            let kept = read("handler").map(str::trim);
            let whole = kept.and_then(|kept| kept.strip_prefix("regtree"));
            let path = whole.or(kept.and_then(|kept| kept.strip_prefix("regkey")));
            let path = path.and_then(|kept| kept.trim().strip_prefix('(')?.strip_suffix(')'));
            let Some(path) = path.map(|path| path.trim().trim_matches(['\'', '"'])) else {
                continue;
            };
            let Some(place) = key(path, is_short) else {
                continue;
            };
            let own = read("accessControl").and_then(|name| rights.get(name));
            if let Some(list) = read("name").and_then(|name| lists.get(name)) {
                self.list(place, list);
                self.guard(own);
                continue;
            }
            if whole.is_some() {
                self.key(place);
                self.guard(own);
                continue;
            }
            // `<element type='app:AType'>`, or the type itself in it.
            let kind = read("type").map(|kind| kind.rsplit(':').next().unwrap_or(kind));
            let kind = kind.and_then(|kind| types.get(kind).copied());
            let kind = kind.or_else(|| below(one, "complexType").next());
            let inside = kind.into_iter().flat_map(|kind| kind.descendants());
            let mut inside = inside
                .filter(|one| one.tag_name().name() == "element")
                .filter(|one| said_of(*one, "default").is_some())
                .peekable();
            if inside.peek().is_some() {
                let (file, above) = place;
                self.key((file, format!(r"{above}\{}", name_of(one))));
                self.guard(own);
                inside.for_each(|one| self.set(one, is_short, said_of(one, "default")));
                continue;
            }
            self.key(place);
            self.guard(own);
            let set = set.zip(read("name")).and_then(|(set, name)| set.get(name));
            self.set(one, is_short, set.map(|set| &**set).or(read("default")));
        }
    }

    /// Gives the key that was put last the rights in `said`.
    fn guard(&mut self, said: Option<&&str>) {
        // What says so by a word has what the key above gives, as one that nothing is said of.
        let said = said.filter(|said| !said.eq_ignore_ascii_case("(inherit)"));
        if let Some(says) = self.says.last_mut() {
            says.rights = said.map(|said| (*said).to_owned());
        }
    }

    /// Has `one` that can be set be what is `said`, by whoever set it or else by itself.
    fn set(&mut self, one: Node, is_short: bool, said: Option<&str>) {
        let read = |name: &str| said_of(one, name);
        let Some(said) = said else {
            return;
        };
        let kind = read("legacyType").unwrap_or(match read("type") {
            Some("xsd:string") => "REG_SZ",
            Some("wcm:multiString") => "REG_MULTI_SZ",
            Some("xsd:hexBinary") => "REG_BINARY",
            Some("xsd:long" | "xsd:unsignedLong") => "REG_QWORD",
            _ => "REG_DWORD",
        });
        let value = match (kind, said) {
            ("REG_MULTI_SZ", list) => {
                let list: Vec<String> = list
                    .split_whitespace()
                    .map(|one| with_places(&unwritten(one)))
                    .collect();
                Some(texts(list.iter().map(|one| &**one)))
            }
            ("REG_DWORD", "true") => Some(word(1)),
            ("REG_DWORD", "false") => Some(word(0)),
            ("REG_QWORD", said) => {
                number(said).map(|number| (LONG_NUMBER, number.to_le_bytes().to_vec()))
            }
            // What stands for a folder is put there by who sets it, but in a text that is itself to be read so.
            ("REG_SZ", said) => value(kind, &with_places(said), is_short),
            (kind, said) => value(kind, said, is_short),
        };
        self.put(name_of(one), value, Goes::Instead);
    }

    fn service(&mut self, node: Node, rights: &HashMap<&str, &str>) {
        let read = |name: &str| node.attribute(name).filter(|said| !said.is_empty());
        let Some(name) = read("name") else {
            self.left += 1;
            return;
        };
        let small = |name: &str| read(name).unwrap_or_default().to_ascii_lowercase();
        let key = format!(r"ControlSet001\Services\{name}");
        self.key((File::System, key.clone()));
        let mut put = |name: &str, value: Option<Value>| self.put(name, value, Goes::Instead);
        let start = small("start");
        let numbers = [
            ("Type", service_kind(&small("type"))),
            ("Start", start_of(&start)),
            ("ErrorControl", error_control(&small("errorControl"))),
        ];
        for (name, number) in numbers {
            put(name, number.map(word));
        }
        if start == "delayedauto" {
            put("DelayedAutostart", Some(word(1)));
        }
        for (name, from) in [
            ("DisplayName", "displayName"),
            ("Description", "description"),
            ("ObjectName", "objectName"),
            ("Group", "group"),
        ] {
            if let Some(said) = read(from) {
                put(name, Some((TEXT, wide(said))));
            }
        }
        if let Some(said) = read("imagePath") {
            put("ImagePath", Some((EXPANDING_TEXT, wide(said))));
        }
        for (name, from) in [
            ("DependOnService", "dependOnService"),
            ("DependOnGroup", "dependOnGroup"),
            ("RequiredPrivileges", "requiredPrivileges"),
        ] {
            if let Some(said) = read(from) {
                // An empty one would end the list for whoever reads it.
                let all = said.split(',').map(str::trim);
                put(name, Some(texts(all.filter(|one| !one.is_empty()))));
            }
        }
        if let Some(said) = read("tag") {
            put("Tag", number(said).map(|number| word(number as u32)));
        }
        if read("sidType").is_some() {
            let kinds = ["none", "unrestricted", "", "restricted"];
            put(
                "ServiceSidType",
                place_in(&kinds, &small("sidType")).map(word),
            );
        }
        if read("launchProtected").is_some() {
            let kinds = ["none", "windows", "windowslight", "antimalwarelight"];
            let kind = place_in(&kinds, &small("launchProtected"));
            put("LaunchProtected", kind.map(word));
        }
        if read("failureActionsFlag").is_some() {
            put("FailureActionsOnNonCrashFailures", Some(word(1)));
        }
        for failed in below(node, "failureActions") {
            put("FailureActions", failure_actions(failed));
            for (name, from) in [
                ("FailureCommand", "command"),
                ("RebootMessage", "rebootMessage"),
            ] {
                if let Some(said) = failed.attribute(from) {
                    put(name, Some((TEXT, wide(said))));
                }
            }
        }
        let said = below(node, "securityDescriptor").next();
        if let Some(said) = said.and_then(|said| rights.get(said.attribute("name")?)) {
            // Whoever starts the services wants to be told whose each is.
            let said = match said.starts_with("O:") {
                true => (*said).to_owned(),
                false => format!("O:SYG:SY{said}"),
            };
            self.key((File::System, format!(r"{key}\Security")));
            let said = of_text(&said).ok();
            let said = said.map(|said| (BYTES, of_a_service(said)));
            self.put("Security", said, Goes::Instead);
        }
        for (index, trigger) in below(node, "serviceTrigger").enumerate() {
            self.key((File::System, format!(r"{key}\TriggerInfo\{index}")));
            match trigger_values(trigger) {
                Some(values) => {
                    for (name, value) in values {
                        self.put(&name, Some(value), Goes::Instead);
                    }
                }
                None => self.left += 1,
            }
        }
    }
}

/// `text` without what stands for a letter by its number: `&#x20;`.
fn unwritten(text: &str) -> String {
    let mut whole = String::new();
    let mut rest = text;
    while let Some((before, behind)) = rest.split_once("&#x") {
        let letter = behind.split_once(';').and_then(|(digits, after)| {
            let letter = u32::from_str_radix(digits, 16)
                .ok()
                .and_then(char::from_u32)?;
            Some((letter, after))
        });
        let Some((letter, after)) = letter else {
            break;
        };
        whole.push_str(before);
        whole.push(letter);
        rest = after;
    }
    whole + rest
}

fn place_in(all: &[&str], wanted: &str) -> Option<u32> {
    let mut all = (0..).zip(all);
    all.find(|(_, one)| **one == wanted).map(|(at, _)| at)
}

fn service_kind(kind: &str) -> Option<u32> {
    Some(match kind {
        "kerneldriver" => 1,
        "filesystemdriver" => 2,
        "recognizerdriver" => 8,
        "win32ownprocess" => 0x10,
        "win32shareprocess" => 0x20,
        "win32userownprocess" => 0x50,
        "win32usershareprocess" => 0x60,
        "win32owninteractiveprocess" => 0x110,
        _ => return None,
    })
}

fn start_of(start: &str) -> Option<u32> {
    let start = if start == "delayedauto" {
        "auto"
    } else {
        start
    };
    place_in(&["boot", "system", "auto", "demand", "disabled"], start)
}

fn error_control(control: &str) -> Option<u32> {
    place_in(&["ignore", "normal", "severe", "critical"], control)
}

/// What is done when a service ends by itself, as `SERVICE_FAILURE_ACTIONS` is kept: the list is behind it.
fn failure_actions(node: Node) -> Option<Value> {
    const BEHIND: u32 = 20;
    let steps = below(node, "actions").flat_map(|all| below(all, "action"));
    let steps = steps.map(|step| {
        let kind = match &*step.attribute("type")?.to_ascii_lowercase() {
            "none" => 0,
            "restartservice" => 1,
            "reboot" | "rebootmachine" => 2,
            "runcommand" => 3,
            _ => return None,
        };
        Some([kind, number(step.attribute("delay").unwrap_or("0"))? as u32])
    });
    let steps: Vec<[u32; 2]> = steps.collect::<Option<_>>()?;
    let period = node.attribute("resetPeriod").unwrap_or("0");
    // One that is not a number is never.
    let period = number(period).map_or(u32::MAX, |period| period as u32);
    let mut words = vec![period, 0, 0, steps.len() as u32, BEHIND];
    words.extend(steps.concat());
    Some((
        BYTES,
        words.into_iter().flat_map(u32::to_le_bytes).collect(),
    ))
}

/// The bytes of `{00112233-4455-6677-8899-AABBCCDDEEFF}` as a structure has them.
fn guid(text: &str) -> Option<Vec<u8>> {
    let digits: String = text.chars().filter(char::is_ascii_hexdigit).collect();
    let mut all = bytes(&digits).filter(|all| all.len() == 16)?;
    for part in [0..4, 4..6, 6..8] {
        all[part].reverse();
    }
    Some(all)
}

/// When a service is started or stopped by itself: the kinds and names of the public `winsvc.h`.
fn trigger_values(node: Node) -> Option<Vec<(String, Value)>> {
    let kind = match &*node.attribute("type")?.to_ascii_lowercase() {
        "deviceinterfacearrival" => 1,
        "ipaddressavailability" => 2,
        "domainavailability" => 3,
        "firewallportevent" => 4,
        "grouppolicychange" => 5,
        "networkendpointevent" => 6,
        "wnfstateevent" => 7,
        "custom" => 20,
        "aggregateevent" => 30,
        _ => return None,
    };
    let action = match &*node.attribute("action")?.to_ascii_lowercase() {
        "start" => 1,
        "stop" => 2,
        _ => return None,
    };
    let what = match node.attribute("subtype")? {
        "RPC_INTERFACE_EVENT" => "bc90d167-9470-4139-a9ba-be0bbbf5b74d",
        "NAMED_PIPE_EVENT" => "1f81d131-3fac-4537-9e0c-7e7b0c2f4b55",
        "WNF_STATE_CHANGE" => "2d7a2816-0c5e-45fc-9ce7-570e5ecde9c9",
        "FIREWALL_PORT_OPEN" => "b7569e07-8421-4ee0-ad10-86915afdad09",
        "FIREWALL_PORT_CLOSE" => "a144ed38-8e12-4de4-9d96-e64740b1a524",
        "MACHINE_POLICY_PRESENT" => "659fcae6-5bdb-4da9-b1ff-ca2a178d46e0",
        "USER_POLICY_PRESENT" => "54fb46c8-f089-464c-b1fd-59d1b62c3b50",
        "DOMAIN_JOIN" => "1ce20aba-9851-4421-9430-1ddeb766e809",
        "DOMAIN_LEAVE" => "ddaf516e-58c2-4866-9574-c3b615d42ea1",
        "FIRST_IP_ADDRESS_ARRIVAL" => "4f27f2de-14e2-430b-a549-7cd48cbc8245",
        "LAST_IP_ADDRESS_REMOVAL" => "cc4ba62a-162e-4648-847a-b6bdf993e335",
        own => own,
    };
    let mut values = vec![
        ("Type".to_owned(), word(kind)),
        ("Action".to_owned(), word(action)),
        ("GUID".to_owned(), (BYTES, guid(what)?)),
    ];
    for (index, data) in below(node, "triggerData").enumerate() {
        let said = data.attribute("value")?;
        let (kind, held) = match &*data.attribute("type")?.to_ascii_lowercase() {
            "binary" => (1, bytes(said)?),
            "string" => (2, wide(said)),
            // The texts of a list have a `;` between them.
            "multistring" => (2, texts(said.split(';')).1),
            "kwany" => (4, number(said)?.to_le_bytes().to_vec()),
            _ => return None,
        };
        values.push((format!("DataType{index}"), word(kind)));
        values.push((format!("Data{index}"), (BYTES, held)));
    }
    Some(values)
}

/// The files by which a part tells the system's own tools for whoever manages it (WMI) what it has, as the settings name
/// them. Those tools make their store of these when there is none.
pub fn managed(root: Node) -> Vec<String> {
    const FOLDERS: [(&str, &str); 4] = [
        ("$(runtime.wbem)", r"%windir%\system32\wbem"),
        ("$(runtime.system32)", r"%windir%\system32"),
        ("$(runtime.windows)", "%windir%"),
        ("$(runtime.programfiles)", "%programfiles%"),
    ];
    let all = below(root, "mof").filter_map(|one| {
        let name = one.attribute("name")?.to_lowercase();
        let mut folders = FOLDERS.iter();
        folders.find_map(|(from, to)| Some(format!("{to}{}", name.strip_prefix(from)?)))
    });
    all.collect()
}

/// What a part sets, by the first element of the file that tells of it, and how many of its values are not
/// understood. It is one for programs of 32 bits when `is_short`. `set` is what the edition of the system sets of it.
pub fn says(root: Node, is_short: bool, set: Option<&Set>) -> (Vec<Says>, usize) {
    let mut all = All::default();
    // Who may do what is said by names, all of them in one place.
    let rights = below(root, "trustInfo").flat_map(|one| one.descendants());
    let rights = rights.filter(|one| one.tag_name().name() == "securityDescriptorDefinition");
    let rights = rights.filter_map(|one| Some((one.attribute("name")?, one.attribute("sddl")?)));
    let rights: HashMap<&str, &str> = rights.collect();
    // What is set outright comes last: it is what holds.
    for node in below(root, "configuration") {
        all.defaults(node, is_short, &rights, set);
    }
    for node in below(root, "memberships") {
        let services = node.descendants();
        for service in services.filter(|one| one.tag_name().name() == "serviceData") {
            all.service(service, &rights);
        }
        // A program that several services share is one of 64 bits, and so are the lists here.
        if !is_short {
            for one in below(node, "categoryMembership") {
                all.member(one);
            }
        }
    }
    for node in below(root, "registryKeys") {
        all.keys(node, is_short, &rights);
    }
    (all.says, all.left)
}

#[cfg(test)]
mod tests {
    use super::*;
    use roxmltree::Document;

    fn says(told: &str, is_short: bool) -> (Vec<Says>, usize) {
        super::says(
            Document::parse(told).unwrap().root_element(),
            is_short,
            None,
        )
    }

    fn settings(told: &str, is_short: bool, file: File) -> Settings {
        let (says, left) = says(told, is_short);
        assert_eq!(left, 0);
        let mut settings = Settings::default();
        for one in says.into_iter().filter(|one| one.file == file) {
            one.put(&mut settings);
        }
        settings
    }

    #[test]
    fn w_fr4_a_parts_keys_are_in_the_files_that_the_system_has_them_in() {
        let told = r#"<assembly><registryKeys>
            <registryKey keyName="HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\Nls\">
                <registryValue name="1252" valueType="REG_SZ" value="c_1252.nls"/>
                <registryValue name="Path" valueType="REG_EXPAND_SZ" value="$(runtime.system32)\a $(b)"/>
                <registryValue name="Number" valueType="REG_DWORD" value="0xFFFFFFFE"/>
                <registryValue name="Long" valueType="REG_QWORD" value="0100000000000000"/>
                <registryValue name="Odd" valueType="FFFF0012" value="4100"/>
                <registryValue name="List" valueType="REG_MULTI_SZ" value="&quot;a&quot;,&quot;a&quot;,&quot;b&quot;&quot;c&quot;"/>
                <registryValue name="Alone" valueType="REG_MULTI_SZ" value="$(runtime.windows)\a, b"/>
                <registryValue name="Empty" valueType="REG_MULTI_SZ" value=""/>
                <registryValue name="List" valueType="REG_MULTI_SZ" operationHint="append" value="&quot;d&quot;"/>
            </registryKey>
            <registryKey keyName="HKEY_LOCAL_MACHINE\SYSTEM\DriverDatabase\X"/>
            <registryKey keyName="HKEY_CURRENT_USER\X"/>
            <registryKey keyName="HKEY_CLASSES_ROOT\CLSID\{1}"/>
            <registryKey keyName="HKEY_CLASSES_ROOT\.txt"/>
            <registryKey keyName="HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft"/>
        </registryKeys></assembly>"#;
        let system = settings(told, false, File::System);
        assert!(system.at(r"DriverDatabase\X").is_some() && system.keys.len() == 2);
        let key = system.at(r"ControlSet001\Control\Nls").unwrap();
        let has = |name: &str| key.value(name).unwrap().clone();
        assert_eq!(has("1252"), (TEXT, wide("c_1252.nls")));
        let path = wide(r"C:\Windows\System32\a $(b)");
        assert_eq!(has("Path"), (EXPANDING_TEXT, path));
        assert_eq!(has("Number"), word(u32::MAX - 1));
        assert_eq!(has("Long"), (LONG_NUMBER, 1u64.to_le_bytes().to_vec()));
        assert_eq!(has("Odd"), (0xFFFF_0012, vec![0x41, 0]));
        assert_eq!(has("List"), texts(["a", "a", "b\"c", "d"]));
        assert_eq!(has("Alone"), texts([r"C:\Windows\a, b"]));
        assert_eq!(has("Empty"), texts([""]));
        let software = settings(told, false, File::Software);
        for path in [r"Classes\CLSID\{1}", r"Classes\.txt", "Microsoft"] {
            assert!(software.at(path).is_some(), "{path}");
        }
        // Programs of 32 bits have lists of their own, but for what is the same for all.
        let software = settings(told, true, File::Software);
        for path in [
            r"Classes\WOW6432Node\CLSID\{1}",
            r"Classes\.txt",
            r"WOW6432Node\Microsoft",
        ] {
            assert!(software.at(path).is_some(), "{path}");
        }
        let short = with_folders("$(runtime.system32)", true);
        assert_eq!(short, r"C:\Windows\SysWOW64");
    }

    #[test]
    fn w_fr1_what_a_part_tells_of_itself_to_who_manages_the_system_is_named() {
        let told = r#"<assembly><mof name="$(runtime.wbem)\En-US\A.mfl"/><mof name="$(runtime.programFiles)\b.mof"/>
            <mof name="$(other)\c.mof"/></assembly>"#;
        let document = Document::parse(told).unwrap();
        let expected = [
            r"%windir%\system32\wbem\en-us\a.mfl",
            r"%programfiles%\b.mof",
        ];
        assert_eq!(managed(document.root_element()), expected);
    }

    #[test]
    fn w_fr1_a_key_has_the_rights_that_its_part_says() {
        let told = r#"<assembly><registryKeys>
            <registryKey keyName="HKLM\Software\A"><securityDescriptor name="Own"/></registryKey>
            <registryKey keyName="HKLM\Software\B"><securityDescriptor name="Above"/></registryKey>
            <registryKey keyName="HKLM\Software\A"/>
            </registryKeys><trustInfo><security><accessControl><securityDescriptorDefinitions>
            <securityDescriptorDefinition name="Own" sddl="D:P(A;CI;GA;;;SY)"/>
            <securityDescriptorDefinition name="Above" sddl="(inherit)"/>
            </securityDescriptorDefinitions></accessControl></security></trustInfo></assembly>"#;
        let software = settings(told, false, File::Software);
        let own = software.at("A").unwrap().rights.as_deref();
        assert_eq!(own, Some(&b"D:P(A;CI;GA;;;SY)"[..]));
        assert!(software.at("B").unwrap().rights.is_none());
    }

    #[test]
    fn w_fr4_what_can_be_set_has_what_it_is_when_nobody_did() {
        let told = r#"<assembly xmlns:wcm="w"><configuration><schema>
            <element name="Folders" default="\Windows \RPC&amp;#x20;Control" type="wcm:multiString"
                wcm:handler="regkey('HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\Session Manager')"/>
            <element name="On" default="true" type="xsd:boolean" wcm:legacyName="IsOn"
                wcm:handler="regkey('HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\Session Manager')"/>
            <element name="Not" type="xsd:boolean"
                wcm:handler="regkey('HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\Session Manager')"/>
            <element name="Elsewhere" default="1" type="xsd:int" wcm:handler="null()"/>
            <element name="Order" type="app:Bytes"
                wcm:handler="regkey('HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control')"/>
        </schema><metadata><elements><Order>
            <BL wcm:keyValue="Base">0100000002000000</BL><BL wcm:keyValue="Pointer Port">00</BL>
        </Order></elements></metadata></configuration></assembly>"#;
        let system = settings(told, false, File::System);
        let key = system.at(r"ControlSet001\Control\Session Manager").unwrap();
        let folders = texts([r"\Windows", r"\RPC Control"]);
        assert_eq!(key.value("Folders"), Some(&folders));
        assert_eq!(key.value("IsOn"), Some(&word(1)));
        assert_eq!(key.values.len(), 2);
        let order = system.at(r"ControlSet001\Control\Order").unwrap();
        let base = (BYTES, vec![1, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(order.value("Base"), Some(&base));
        assert_eq!(order.value("Pointer Port"), Some(&(BYTES, vec![0])));
    }

    #[test]
    fn w_fr4_what_is_set_of_a_type_is_a_key_with_what_is_in_the_type() {
        let told = r#"<assembly xmlns:wcm="w"><configuration><schema>
            <complexType name="OneType"><sequence><element default="0aFF" name="Blob" type="xsd:hexBinary"/>
                <element name="Unset" type="xsd:string"/></sequence></complexType>
            <element name="One" type="app:OneType" wcm:legacyName="4F65"
                wcm:handler="regkey('HKEY_LOCAL_MACHINE\SOFTWARE\Certificates')" wcm:accessControl="Some"/>
            <element name="Two" wcm:handler="regkey('HKEY_LOCAL_MACHINE\SOFTWARE\Certificates')">
                <complexType><element default="true" name="On" type="xsd:boolean"/></complexType></element>
            <element name="Asked" type="EmptyType" wcm:handler="regkey('HKEY_LOCAL_MACHINE\SOFTWARE\Lists')"/>
            <complexType name="EmptyType"><element name="Path" type="xsd:string"/></complexType>
            <element name="Whole" type="xsd:string" wcm:handler="regtree('HKLM\SOFTWARE\Whole\Of It')"/>
            <element name="Set" default="1" type="xsd:int" wcm:accessControl="Some"
                wcm:handler="regkey('HKEY_LOCAL_MACHINE\SOFTWARE\Set')"/>
        </schema></configuration><trustInfo><securityDescriptorDefinition name="Some" sddl="D:P(A;;KA;;;SY)"/>
        </trustInfo></assembly>"#;
        let all = settings(told, false, File::Software);
        let one = all.at(r"Certificates\4F65").unwrap();
        assert_eq!(one.value("Blob"), Some(&(BYTES, vec![10, 255])));
        assert_eq!(one.values.len(), 1);
        let two = all.at(r"Certificates\Two").unwrap();
        assert_eq!(two.value("On"), Some(&word(1)));
        // What nobody set is not there.
        assert!(all.at("Lists").unwrap().keys.is_empty());
        let whole = all.at(r"Whole\Of It").unwrap();
        assert!(whole.values.is_empty() && whole.keys.is_empty());
        // Who may do what with the key is said with the value.
        let rights = |key: &Settings| key.rights.as_deref().map(<[u8]>::to_vec);
        for (key, has_some) in [(one, true), (two, false), (all.at("Set").unwrap(), true)] {
            assert_eq!(
                rights(key).as_deref(),
                has_some.then_some(&b"D:P(A;;KA;;;SY)"[..])
            );
        }
    }

    #[test]
    fn w_fr4_a_part_is_one_more_of_what_others_set() {
        let member = |kind: &str, of: &str, inside: &str| {
            format!(
                r#"<categoryMembership><id typeName="{kind}"/>
                <categoryInstance subcategory="{of}">{inside}</categoryInstance></categoryMembership>"#
            )
        };
        let all = [
            member(
                "SvcHost",
                "netsvcs",
                r#"<serviceGroup position="last" serviceName="IKEEXT"/>"#,
            ),
            member(
                "Environment",
                "path",
                r#"<path name="%SystemRoot%\Wbem" position="last"/>"#,
            ),
            member(
                "Network",
                r"Order\ProviderOrder",
                r#"<providerOrder name="P9NP" position="first"/>"#,
            ),
            member("BootRecovery", "x", r#"<y name="z"/>"#),
        ];
        let told = format!(
            "<assembly><memberships>{}</memberships></assembly>",
            all.concat()
        );
        let (says, left) = says(&told, false);
        assert_eq!((says.len(), left), (3, 0));
        assert!(says.iter().all(|one| one.is_last));
        let mut both = [Settings::default(), Settings::default()];
        let environment = r"ControlSet001\Control\Session Manager\Environment";
        let order = r"ControlSet001\Control\NetworkProvider\Order";
        let groups = r"Microsoft\Windows NT\CurrentVersion\Svchost";
        both[0]
            .key(environment)
            .set("Path", EXPANDING_TEXT, wide(r"%SystemRoot%;"));
        both[0].key(order).text("ProviderOrder", "webclient");
        let (kind, had) = texts(["seclogon"]);
        both[1].key(groups).set("netsvcs", kind, had);
        // The second time adds nothing to the texts.
        for one in says
            .iter()
            .filter(|one| one.file == File::System)
            .chain(&says)
        {
            let of = usize::from(one.file == File::Software);
            one.clone().put(&mut both[of]);
        }
        let has = |of: usize, key: &str, name: &str| {
            both[of].at(key).unwrap().value(name).unwrap().clone()
        };
        assert_eq!(
            has(0, environment, "Path"),
            (EXPANDING_TEXT, wide(r"%SystemRoot%;%SystemRoot%\Wbem"))
        );
        assert_eq!(
            has(0, order, "ProviderOrder"),
            (TEXT, wide("P9NP,webclient"))
        );
        assert_eq!(has(1, groups, "netsvcs"), texts(["seclogon", "IKEEXT"]));
        assert!(
            super::says(Document::parse(&told).unwrap().root_element(), true, None)
                .0
                .is_empty()
        );
        assert_eq!(
            with_places(r"%systemdrive%\a %SystemRoot%"),
            r"C:\a C:\Windows"
        );
    }

    #[test]
    fn w_fr4_a_service_is_kept_as_the_system_keeps_it() {
        let told = r#"<assembly><memberships><categoryMembership><categoryInstance>
            <serviceData name="Own" displayName="@own,-1" errorControl="critical" start="delayedAuto"
                type="win32ShareProcess" imagePath="%SystemRoot%\own.exe" dependOnService="A, B,"
                sidType="restricted" launchProtected="windowsLight">
                <failureActions resetPeriod="86400"><actions>
                    <action delay="120000" type="restartService"/>
                </actions></failureActions>
                <serviceTrigger action="start" subtype="{53F56307-B6BF-11D0-94F2-00A0C91EFB8B}"
                    type="DeviceInterfaceArrival"><triggerData type="string" value="x"/></serviceTrigger>
            </serviceData>
        </categoryInstance></categoryMembership></memberships></assembly>"#;
        let system = settings(told, false, File::System);
        let key = system.at(r"ControlSet001\Services\Own").unwrap();
        let has = |name: &str| key.value(name).unwrap().clone();
        for (name, number) in [
            ("Type", 0x20),
            ("Start", 2),
            ("DelayedAutostart", 1),
            ("ErrorControl", 3),
            ("ServiceSidType", 3),
            ("LaunchProtected", 2),
        ] {
            assert_eq!(has(name), word(number), "{name}");
        }
        assert_eq!(has("DependOnService"), texts(["A", "B"]));
        let steps = [86400u32, 0, 0, 1, 20, 1, 120_000];
        let steps: Vec<u8> = steps.into_iter().flat_map(u32::to_le_bytes).collect();
        assert_eq!(has("FailureActions"), (BYTES, steps));
        let trigger = key.at(r"TriggerInfo\0").unwrap();
        assert_eq!(trigger.value("DataType0"), Some(&word(2)));
        let (_, guid) = trigger.value("GUID").unwrap();
        assert_eq!(guid[..8], [0x07, 0x63, 0xF5, 0x53, 0xBF, 0xB6, 0xD0, 0x11]);
        assert_eq!(guid[8..10], [0x94, 0xF2]);
    }

    #[test]
    fn w_fr4_what_the_edition_sets_is_instead_of_what_the_part_has() {
        let told = r#"<assembly><configuration><configurationSchema><schema>
            <element name="Mode" legacyName="Kept" default="1" type="xsd:unsignedInt"
                handler="regkey('HKEY_LOCAL_MACHINE\SOFTWARE\Set')"/>
            <element name="Unset" default="5" type="xsd:unsignedInt" handler="regkey('HKEY_LOCAL_MACHINE\SOFTWARE\Set')"/>
            <element name="Name" type="xsd:string" handler="regkey('HKEY_LOCAL_MACHINE\SOFTWARE\Set')"/>
        </schema></configurationSchema></configuration></assembly>"#;
        let set = [("Mode", "7"), ("Name", "x"), ("Kept", "9"), ("None", "2")];
        let set: Set = set.map(|(a, b)| (a.to_owned(), b.to_owned())).into();
        let document = Document::parse(told).unwrap();
        let (says, left) = super::says(document.root_element(), false, Some(&set));
        assert_eq!(left, 0);
        let mut settings = Settings::default();
        says.into_iter().for_each(|one| one.put(&mut settings));
        let key = settings.at("Set").unwrap();
        assert_eq!(key.values.len(), 3);
        assert_eq!(key.value("Kept"), Some(&word(7)));
        assert_eq!(key.value("Unset"), Some(&word(5)));
        assert_eq!(key.value("Name"), Some(&(TEXT, wide("x"))));
    }

    #[test]
    fn w_fr4_a_value_that_is_not_understood_is_counted_and_nothing_is_made_up() {
        let told = r#"<assembly><registryKeys><registryKey keyName="HKEY_LOCAL_MACHINE\SOFTWARE\A">
            <registryValue name="a" valueType="REG_DWORD" value="many"/>
            <registryValue name="b" valueType="REG_BINARY" value="123"/>
            <registryValue name="c" valueType="REG_OTHER" value=""/>
        </registryKey></registryKeys></assembly>"#;
        let (says, left) = says(told, false);
        assert_eq!((says.len(), says[0].values.len(), left), (1, 0, 3));
    }
}
