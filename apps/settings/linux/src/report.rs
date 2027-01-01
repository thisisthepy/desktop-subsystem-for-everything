//! What a subsystem's program says of its installed systems, and the words that change them.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

use crate::texts::Texts;

/// One line of `settings --json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Report {
    /// Of the subsystem.
    pub version: String,
    /// The subsystem runs, and did not answer its own program.
    pub unreachable: bool,
    pub instances: Vec<Instance>,
    /// What can be installed.
    #[serde(default)]
    pub offered: Vec<Offered>,
    /// Whether the first settings were gone through or left for later. A program that says nothing of them
    /// is of before.
    #[serde(default = "yes")]
    pub guided: bool,
    /// The name that is offered for the first user of a system.
    #[serde(default)]
    pub offered_user: String,
}

fn yes() -> bool {
    true
}

impl Report {
    pub fn parse(line: &str) -> Option<Report> {
        serde_json::from_str(line).ok()
    }
}

/// A system that can be installed: how many bytes come to this computer for it, whether the rest of it comes
/// piece by piece, and what it begins with.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Offered {
    pub id: String,
    pub name: String,
    pub default: bool,
    pub download: u64,
    pub in_pieces: bool,
    pub first: Instance,
}

/// What a system takes of this computer, as `status <id> --json` says it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Usage {
    #[serde(rename = "disk_bytes")]
    pub disk: u64,
    /// None while it does not run.
    pub memory: Option<Memory>,
    /// The desktops that have files and programs of their own.
    pub desktops: Vec<Part>,
}

/// In KiB. What several programs share is counted once.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Memory {
    pub private_kb: u64,
    pub shared_kb: u64,
    pub anonymous_kb: u64,
    pub file_kb: u64,
}

impl Memory {
    pub fn all_kb(&self) -> u64 {
        self.private_kb + self.shared_kb
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Part {
    pub name: String,
    #[serde(rename = "disk_bytes")]
    pub disk: u64,
    pub memory: Option<Memory>,
}

impl Usage {
    pub fn parse(printed: &str) -> Result<Usage, String> {
        #[derive(Deserialize)]
        struct Answer {
            distributions: Vec<Usage>,
        }
        let answer: Answer = serde_json::from_str(printed).map_err(|why| why.to_string())?;
        let mut all = answer.distributions.into_iter();
        all.next()
            .ok_or_else(|| "the system is not there".to_owned())
    }
}

/// The version of the kernel in what `--version` prints; empty when it is not there.
pub fn kernel_of(printed: &str) -> &str {
    let mut lines = printed.lines();
    lines
        .find_map(|line| line.strip_prefix("kernel "))
        .unwrap_or_default()
}

/// One installed system.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub sandbox: bool,
    /// Whether this one opens when none is named.
    pub default: bool,
    pub state: String,
    pub problem: String,
    pub options: Vec<Setting>,
    pub shares: Vec<Share>,
    pub folders: Vec<String>,
    pub ports: Vec<Port>,
    /// None for a system that was installed whole.
    #[serde(default)]
    pub features: Option<Features>,
    /// Those it has, and those it can have.
    #[serde(default)]
    pub desktops: Vec<Desktop>,
    /// Where its files are.
    #[serde(default)]
    pub location: String,
    /// The most that its files may take, in bytes.
    #[serde(default)]
    pub limit: Option<u64>,
    /// Whether its first settings were gone through or left for later.
    #[serde(default = "yes")]
    pub guided: bool,
    /// The disks of the computer's that it has while it runs.
    #[serde(default)]
    pub disks: Vec<AttachedDisk>,
}

/// A disk of the computer's, or the file of one, that the user gave a system.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AttachedDisk {
    pub disk: String,
    pub name: String,
    pub places: Vec<String>,
}

impl AttachedDisk {
    /// Where the system has it: what of it is mounted, or the disk itself.
    pub fn place(&self) -> String {
        match self.places.is_empty() {
            true => format!("/dev/{}", self.name),
            false => self.places.join(", "),
        }
    }

    /// The words that have the computer have it back.
    pub fn detach(&self) -> Vec<String> {
        words(&["unmount", &self.disk])
    }
}

/// A desktop of a system, whose kernel it shares. One that keeps the system's programs is a part of it, and
/// any other has files and a state of its own.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Desktop {
    pub id: String,
    pub name: String,
    pub recommended: bool,
    pub added: bool,
    pub keeps_programs: bool,
    /// Empty for one that is a part of its system or is not added.
    pub state: String,
    pub problem: String,
    /// What has to be known of it before it is added, by the language.
    #[serde(default)]
    pub notice: Option<BTreeMap<String, String>>,
}

impl Desktop {
    /// Whose programs it has, and what the subsystem's program says of it in the app's language, or in
    /// English.
    pub fn about(&self, texts: &Texts) -> String {
        let own = texts.get(match self.keeps_programs {
            true => "Desktop_Same",
            false => "Desktop_Apart",
        });
        let notice = self.notice.as_ref();
        let notice = notice.and_then(|all| all.get(texts.language()).or_else(|| all.get("en")));
        match notice {
            Some(notice) => format!("{own}\n{notice}"),
            None => own,
        }
    }

    /// How it is, and whether the programs that are installed in the system are in it: that is known
    /// before it is added.
    pub fn text(&self, texts: &Texts) -> String {
        let mut lines = Vec::new();
        if self.added && self.state.is_empty() {
            lines.push(texts.get("Desktop_Added"));
        } else if self.added {
            lines.push(texts.get(&format!("State_{}", self.state)));
        } else if self.recommended {
            lines.push(texts.get("Desktop_Recommended"));
        }
        if !self.problem.is_empty() {
            lines.push(self.problem.clone());
        }
        lines.push(self.about(texts));
        lines.join("\n")
    }

    /// Whether its files are deleted with it, which the user is told before.
    pub fn deletes_files(&self) -> bool {
        self.added && !self.keeps_programs
    }
}

/// What a system comes with, piece by piece: its features, and how they go.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Features {
    /// How many bytes it takes to start, and how many are of no feature.
    pub always: u64,
    pub shared: u64,
    pub options: Vec<Setting>,
    #[serde(rename = "features")]
    pub all: Vec<Feature>,
    pub offline: Offline,
}

/// Whether everything is to be on this computer, for use without the internet, and how many of its bytes are.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Offline {
    pub on: bool,
    pub here: u64,
    pub whole: u64,
}

impl Offline {
    /// What turning it on brings, how far that is, or that it is done. `size` writes a number of bytes.
    pub fn text(&self, texts: &Texts, size: impl Fn(u64) -> String) -> String {
        let whole = size(self.whole);
        match self.on {
            false => {
                let left = size(self.whole.saturating_sub(self.here));
                texts.fill("Offline_Off", &[&left])
            }
            true if self.here < self.whole => {
                texts.fill("Offline_Coming", &[&size(self.here), &whole])
            }
            true => texts.fill("Offline_All", &[&whole]),
        }
    }
}

/// A feature of a system: a package it comes with. The sizes are in bytes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Feature {
    pub name: String,
    /// `none`, `as used`, `all` or `always`.
    pub state: String,
    /// The user chose it, so it does not go by itself.
    pub chosen: bool,
    pub size: u64,
    /// How much comes back when it is removed, and how much comes when it is added.
    pub frees: u64,
    pub comes: u64,
    /// As `2026-12-27`.
    pub last_used: Option<String>,
}

/// A setting of a system: a switch, which is `on` or `off`, or a text.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Setting {
    pub name: String,
    pub switch: bool,
    pub value: String,
}

/// The host's drives or one of its standard folders, and whether the system sees it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Share {
    pub name: String,
    pub on: bool,
}

/// A port of a system, and where the host's programs reach it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Port {
    pub port: u16,
    /// Whether it is of UDP; of TCP otherwise, and where nothing is said of it.
    #[serde(default)]
    pub udp: bool,
    pub program: String,
    pub listening: bool,
    pub open: bool,
    pub host_port: u16,
    pub taken: bool,
    pub changeable: bool,
}

impl Instance {
    /// How it is, and that it is a sandbox when it is one.
    pub fn state_text(&self, texts: &Texts) -> String {
        let state = texts.get(&format!("State_{}", self.state));
        if self.sandbox {
            texts.fill("Item_Name", &[&texts.get("Sandbox"), &state])
        } else {
            state
        }
    }

    /// The settings of a page, by their names. One that no page names is on the first page, so that a newer
    /// program's is not lost.
    pub fn options_of(&self, page: Page) -> Vec<Setting> {
        let its = |one: &&Setting| Page::of_option(&one.name) == page;
        self.options.iter().filter(its).cloned().collect()
    }

    /// The most that its files may take, as it is typed; empty without a limit.
    pub fn limit_text(&self) -> String {
        match self.limit {
            None => String::new(),
            Some(limit) if limit % (1 << 30) == 0 => format!("{}GB", limit >> 30),
            Some(limit) if limit % (1 << 20) == 0 => format!("{}MB", limit >> 20),
            Some(limit) => limit.to_string(),
        }
    }

    /// The words that limit its files to what was typed; `None` when that is the limit already.
    pub fn limit_to(&self, typed: &str) -> Option<Vec<String>> {
        let typed = typed.trim();
        let limit = if typed.is_empty() { "none" } else { typed };
        (typed != self.limit_text()).then(|| words(&["limit", &self.id, limit]))
    }

    /// The folder of its own that it has in `folder`.
    pub fn place_in(&self, folder: &str) -> String {
        Path::new(folder).join(&self.id).display().to_string()
    }

    /// The words that take its files there.
    pub fn move_to(&self, folder: &str) -> Vec<String> {
        words(&["move", &self.id, &self.place_in(folder)])
    }

    /// The words that write all its files to a file, compressed as the end of its name says.
    pub fn back_up(&self, file: &str) -> Vec<String> {
        let name = file.to_lowercase();
        let mut all = words(&["export", &self.id, file]);
        if name.ends_with(".gz") || name.ends_with(".tgz") {
            all.push("--gzip".to_owned());
        } else if name.ends_with(".xz") {
            all.push("--xz".to_owned());
        }
        // The page asked the user first when it runs.
        all.push("--stop".to_owned());
        all
    }

    /// The words that start it, shut it down, remove it, open a terminal in it, say what it takes, or keep
    /// that its first settings were gone through.
    pub fn simply(&self, what: &str) -> Vec<String> {
        words(&[what, &self.id])
    }

    pub fn usage(&self) -> Vec<String> {
        words(&["status", &self.id, "--json"])
    }

    /// The words that make this system the one that opens when none is named.
    pub fn make_default(&self) -> Vec<String> {
        words(&["set-default", &self.id])
    }

    /// The words that open a terminal window, which asks for the default user.
    pub fn set_up_user(&self) -> Vec<String> {
        words(&["set-up-user", &self.id])
    }

    /// The words that turn a setting on or off.
    pub fn turn(&self, setting: &str, on: bool) -> Vec<String> {
        words(&["option", &self.id, setting, on_or_off(on)])
    }

    /// The words that give a setting the text that was typed; `None` when it has that already. An
    /// empty one is what it is without a choice, except for a command, which there is then none of.
    pub fn set(&self, setting: &Setting, typed: &str) -> Option<Vec<String>> {
        let typed = typed.trim();
        let value = if typed.is_empty() && setting.name != "boot-command" {
            "--reset"
        } else {
            typed
        };
        (typed != setting.value).then(|| words(&["option", &self.id, &setting.name, value]))
    }

    /// The words that add a feature, or remove it.
    pub fn feature(&self, name: &str, adds: bool) -> Vec<String> {
        words(&[
            "features",
            &self.id,
            if adds { "add" } else { "remove" },
            name,
        ])
    }

    /// The words that add a desktop, or remove it.
    pub fn desktop(&self, id: &str, adds: bool) -> Vec<String> {
        words(&["desktop", &self.id, if adds { "add" } else { "remove" }, id])
    }

    /// The words that remove every feature that came by itself.
    pub fn remove_unchosen(&self) -> Vec<String> {
        words(&["features", &self.id, "remove", "--unchosen"])
    }

    /// The words that share a folder of the host's, by its name or its path, or end that.
    pub fn share(&self, what: &str, on: bool) -> Vec<String> {
        words(&["share", &self.id, what, on_or_off(on)])
    }

    /// The words that open or close a port. The host's port stays the one chosen.
    pub fn open(&self, port: &Port, on: bool) -> Vec<String> {
        words(&["port", &self.id, &port.word(), on_or_off(on)])
    }

    /// The words that give a port the number that was typed on the host; `None` when it has that
    /// already, and an error for what is no port.
    pub fn move_port(
        &self,
        port: &Port,
        typed: &str,
        texts: &Texts,
    ) -> Result<Option<Vec<String>>, String> {
        let typed = typed.trim();
        let digits = !typed.is_empty() && typed.bytes().all(|byte| byte.is_ascii_digit());
        let number = typed.parse::<u16>().ok();
        match number.filter(|number| digits && *number != 0) {
            None => Err(texts.get("Port_Invalid")),
            Some(number) if number == port.host_port => Ok(None),
            Some(number) => Ok(Some(words(&[
                "port",
                &self.id,
                &port.word(),
                on_or_off(port.open),
                &number.to_string(),
            ]))),
        }
    }
}

impl Features {
    /// Those that are on this computer, or every one that `search` finds.
    pub fn found(&self, search: &str) -> Vec<&Feature> {
        let search = search.trim().to_lowercase();
        let is_found = |one: &&Feature| match search.is_empty() {
            true => one.size > 0,
            false => one.name.to_lowercase().contains(&search),
        };
        self.all.iter().filter(is_found).collect()
    }

    /// Whether any came by itself.
    pub fn has_unchosen(&self) -> bool {
        !self.offline.on && self.all.iter().any(|one| one.size > 0 && !one.chosen)
    }
}

impl Feature {
    /// How it is, whose choice that was, and when it was used last, a day that `date` writes.
    pub fn text(&self, texts: &Texts, date: impl Fn(&str) -> String) -> String {
        let mut text = texts.get(&format!("Feature_{}", self.state));
        if self.chosen && self.state != "always" {
            text = texts.fill("Item_Name", &[&text, &texts.get("Feature_Chosen")]);
        }
        if let Some(day) = &self.last_used {
            let last = texts.fill("Feature_Last", &[&date(day)]);
            text = texts.fill("Item_Name", &[&text, &last]);
        }
        text
    }

    pub fn offers_add(&self) -> bool {
        matches!(self.state.as_str(), "none" | "as used")
    }

    pub fn offers_remove(&self) -> bool {
        matches!(self.state.as_str(), "as used" | "all")
    }
}

impl Setting {
    pub fn title(&self, texts: &Texts) -> String {
        texts.get(&format!("Option_{}", self.name))
    }

    /// Whether this is the default user, and nobody is yet.
    pub fn needs_user(&self) -> bool {
        self.name == "default-user" && self.value.is_empty()
    }
}

impl Port {
    pub fn title(&self, texts: &Texts) -> String {
        let protocol = if self.udp { "UDP" } else { "TCP" };
        texts.fill("Port_Name", &[&format!("{} ({protocol})", self.port)])
    }

    /// The word a subsystem's program knows it by.
    fn word(&self) -> String {
        format!("{}{}", self.port, if self.udp { "/udp" } else { "" })
    }

    /// What tells it from the others of its system.
    pub fn id(&self) -> (u16, bool) {
        (self.port, self.udp)
    }

    /// Who listens, and that another program of the host has the port.
    pub fn text(&self, texts: &Texts) -> String {
        let who = if self.listening {
            texts.fill("Port_Listening", &[&self.program])
        } else {
            texts.get("Port_Idle")
        };
        if !self.taken {
            return who;
        }
        let taken = texts.fill("Port_Taken", &[&self.host_port.to_string()]);
        format!("{who}\n{taken}")
    }
}

/// The pages of a system, in the order the sidebar lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    General,
    Desktops,
    User,
    Folders,
    Network,
    Features,
    Storage,
    Memory,
    Updates,
    About,
}

impl Page {
    pub const ALL: [Page; 10] = [
        Page::General,
        Page::Desktops,
        Page::User,
        Page::Folders,
        Page::Network,
        Page::Features,
        Page::Storage,
        Page::Memory,
        Page::Updates,
        Page::About,
    ];

    /// Its title, by its text's key.
    pub fn title(self) -> &'static str {
        match self {
            Page::General => "Page_General",
            Page::Desktops => "Desktops_Title",
            Page::User => "Page_User",
            Page::Folders => "Folders_Title",
            Page::Network => "Page_Network",
            Page::Features => "Features_Title",
            Page::Storage => "Page_Storage",
            Page::Memory => "Page_Memory",
            Page::Updates => "Page_Updates",
            Page::About => "Page_About",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Page::General => "go-home-symbolic",
            Page::Desktops => "video-display-symbolic",
            Page::User => "avatar-default-symbolic",
            Page::Folders => "folder-symbolic",
            Page::Network => "network-wired-symbolic",
            Page::Features => "view-app-grid-symbolic",
            Page::Storage => "drive-harddisk-symbolic",
            Page::Memory => "drive-harddisk-solidstate-symbolic",
            Page::Updates => "software-update-available-symbolic",
            Page::About => "help-about-symbolic",
        }
    }

    /// Whether it has anything for this system.
    pub fn is_shown(self, instance: &Instance) -> bool {
        match self {
            Page::Desktops => !instance.desktops.is_empty(),
            Page::Features => instance.features.is_some() || !instance.options_of(self).is_empty(),
            _ => true,
        }
    }

    fn of_option(name: &str) -> Page {
        match name {
            "default-user" => Page::User,
            "host-name" | "hosts-file" | "resolv-conf" | "proxy" => Page::Network,
            "cuda-runtime" => Page::Features,
            _ => Page::General,
        }
    }
}

fn on_or_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

fn words(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}
