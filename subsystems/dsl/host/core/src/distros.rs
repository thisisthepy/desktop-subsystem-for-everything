//! The distributions DSL offers and the ones a user installed.
//!
//! Every host installs Ubuntu by default. Each distribution is a user space only, and runs on a kernel process of its own,
//! which is DSL's kernel for all of them. Any of them, the default
//! too, can be removed.
//!
//! Which image each distribution comes from, and its SHA-256, is `distros/pins`.

use std::fmt;

use crate::desktops::DESKTOPS;
use crate::systems::{desktop_of, kernel_of};

/// The pinned images, one per line: `<id> <processor> <kind> <sha256> <download> <disk> <url>`.
pub const PINS: &str = include_str!("../../../distros/pins");

/// A distribution DSL offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offered {
    /// Its id, which names its namespace, and its folder.
    pub id: &'static str,
    /// Its name as people know it.
    pub name: &'static str,
    /// Whether a new install has it.
    pub default: bool,
    /// What it calls itself: the `ID` of its `os-release`.
    pub release: &'static str,
}

/// What DSL offers, the default first. All but Zorin OS are those of
/// `.github/scripts/readme/dsl-versions.toml`; the newest Ubuntu is the default.
pub const OFFERED: &[Offered] = &[
    Offered {
        id: "ubuntu-26.04",
        name: "Ubuntu 26.04 LTS",
        default: true,
        release: "ubuntu",
    },
    Offered {
        id: "ubuntu-24.04",
        name: "Ubuntu 24.04 LTS",
        default: false,
        release: "ubuntu",
    },
    Offered {
        id: "debian-13",
        name: "Debian 13",
        default: false,
        release: "debian",
    },
    Offered {
        id: "fedora-45",
        name: "Fedora Linux 45",
        default: false,
        release: "fedora",
    },
    Offered {
        id: "zorin-18-core",
        name: "Zorin OS 18 Core",
        default: false,
        release: "zorin",
    },
];

/// The processor an image is built for, which is the host's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Processor {
    X86_64,
    Arm64,
}

impl Processor {
    /// The host's own processor.
    pub const fn host() -> Self {
        if cfg!(target_arch = "aarch64") {
            Processor::Arm64
        } else {
            Processor::X86_64
        }
    }

    fn name(self) -> &'static str {
        match self {
            Processor::X86_64 => "x86_64",
            Processor::Arm64 => "arm64",
        }
    }
}

/// One pinned image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub id: String,
    pub processor: String,
    /// `rootfs`, `iso` or `wsl`.
    pub kind: String,
    pub sha256: String,
    pub url: String,
    /// How many bytes the image is.
    pub download: u64,
    /// The most bytes the disk made of it takes.
    pub disk: u64,
}

/// The pinned images.
pub fn pins() -> Vec<Pin> {
    PINS.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            Some(Pin {
                id: words.next()?.to_owned(),
                processor: words.next()?.to_owned(),
                kind: words.next()?.to_owned(),
                sha256: words.next()?.to_owned(),
                download: words.next()?.parse().ok()?,
                disk: words.next()?.parse().ok()?,
                url: words.next()?.to_owned(),
            })
        })
        .collect()
}

/// The image of a distribution for a processor, if there is one.
pub fn pin(id: &str, processor: Processor) -> Option<Pin> {
    pins()
        .into_iter()
        .find(|pin| pin.id == id && pin.processor == processor.name())
}

/// The image of a distribution that DSL offers for a processor.
pub fn offered_pin(id: &str, processor: Processor) -> Result<Pin, Refused> {
    pin(id, processor)
        .filter(|_| OFFERED.iter().any(|offered| offered.id == id))
        .ok_or_else(|| Refused::Unknown(id.to_owned()))
}

/// The distribution whose publisher's image has this sum, for a processor.
pub fn pin_of_sum(sha256: &str, processor: Processor) -> Option<Pin> {
    pins()
        .into_iter()
        .find(|pin| pin.sha256 == sha256 && pin.processor == processor.name())
}

/// What DSL offers on a processor: a distribution with no image for it is not offered there.
pub fn offered_on(processor: Processor) -> Vec<Offered> {
    OFFERED
        .iter()
        .copied()
        .filter(|offered| pin(offered.id, processor).is_some())
        .collect()
}

/// Why a change to the installed distributions was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// DSL offers no distribution of that id, or none for this processor.
    Unknown(String),
    AlreadyInstalled(String),
    NotInstalled(String),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::Unknown(id) => {
                write!(f, "DSL has no distribution called {id} for this computer")
            }
            Refused::AlreadyInstalled(id) => write!(f, "{id} is installed already"),
            Refused::NotInstalled(id) => write!(f, "{id} is not installed"),
        }
    }
}

/// The distributions a user installed, in the order they were installed. It is kept as one
/// id per line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Installed {
    ids: Vec<String>,
}

impl Installed {
    /// What a new install has.
    pub fn first(processor: Processor) -> Self {
        Installed {
            ids: offered_on(processor)
                .into_iter()
                .filter(|offered| offered.default)
                .map(|offered| offered.id.to_owned())
                .collect(),
        }
    }

    pub fn parse(text: &str) -> Self {
        let mut ids: Vec<String> = Vec::new();
        for id in text.lines().map(str::trim).filter(|id| !id.is_empty()) {
            if !ids.iter().any(|known| known == id) {
                ids.push(id.to_owned());
            }
        }
        Installed { ids }
    }

    pub fn to_text(&self) -> String {
        self.ids.iter().map(|id| format!("{id}\n")).collect()
    }

    /// All of them, with the desktops that have a file system of their own.
    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    /// The distributions alone.
    pub fn distributions(&self) -> impl Iterator<Item = &String> {
        self.ids.iter().filter(|id| desktop_of(id).is_none())
    }

    /// The system `id`, and before it, of a distribution, those of its desktops: what has to end or go so
    /// that nothing of it is left.
    pub fn all_of(&self, id: &str) -> Vec<String> {
        let is_its = |one: &&String| *one != id && kernel_of(one) == id;
        let desktops = self.ids.iter().filter(is_its);
        desktops.cloned().chain([id.to_owned()]).collect()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.ids.iter().any(|known| known == id)
    }

    pub fn add(&mut self, id: &str, processor: Processor) -> Result<(), Refused> {
        self.add_own(&offered_pin(id, processor)?.id)
    }

    /// Adds a distribution or a desktop of one by its name. Names that differ only in large and small letters are one,
    /// as they are one folder on most hosts.
    pub fn add_own(&mut self, name: &str) -> Result<(), Refused> {
        if self
            .ids
            .iter()
            .any(|known| known.eq_ignore_ascii_case(name))
        {
            return Err(Refused::AlreadyInstalled(name.to_owned()));
        }
        let distribution = kernel_of(name);
        if distribution != name && !self.contains(distribution) {
            return Err(Refused::NotInstalled(distribution.to_owned()));
        }
        self.ids.push(name.to_owned());
        Ok(())
    }

    /// Removes a distribution, the default one too.
    pub fn remove(&mut self, id: &str) -> Result<(), Refused> {
        let before = self.ids.len();
        self.ids.retain(|known| known != id);
        if self.ids.len() == before {
            return Err(Refused::NotInstalled(id.to_owned()));
        }
        Ok(())
    }

    /// The distribution a command goes to when it names none: the first installed.
    pub fn default_target(&self) -> Option<&str> {
        self.distributions().next().map(String::as_str)
    }
}

/// The name a distribution is shown by, or a desktop of one that has a file system of its own.
pub fn display_name(id: &str) -> String {
    if let Some(desktop) = desktop_of(id) {
        let desktop = DESKTOPS.iter().find(|one| one.id == desktop);
        let name = desktop.map_or(id, |one| one.name);
        return format!("{name} ({})", display_name(kernel_of(id)));
    }
    OFFERED
        .iter()
        .find(|offered| offered.id == id)
        .map(|offered| offered.name.to_owned())
        .unwrap_or_else(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr2_ubuntu_is_the_default_on_every_processor() {
        for processor in [Processor::X86_64, Processor::Arm64] {
            let first = Installed::first(processor);
            assert_eq!(first.ids().len(), 1);
            assert!(first.ids()[0].starts_with("ubuntu-"));
        }
    }

    #[test]
    fn l_fr2_ubuntu_is_shown_by_its_name_alone() {
        assert_eq!(display_name("ubuntu-26.04"), "Ubuntu 26.04 LTS");
        assert_eq!(display_name("ubuntu-24.04"), "Ubuntu 24.04 LTS");
        assert!(!OFFERED.iter().any(|one| one.name.contains("Server")));
    }

    #[test]
    fn x_fr39_a_desktop_belongs_to_a_distribution_that_is_there() {
        let mut installed = Installed::first(Processor::X86_64);
        let first = installed.ids()[0].clone();
        assert!(installed.add_own("other+zorin-18-core").is_err());
        let zorin = format!("{first}+zorin-18-core");
        installed.add_own(&zorin).unwrap();
        assert_eq!(installed.distributions().collect::<Vec<_>>(), [&first]);
        assert_eq!(installed.all_of(&first), [zorin.clone(), first.clone()]);
        assert_eq!(installed.all_of(&zorin).len(), 1);
        assert_eq!(display_name(&zorin), "Zorin OS 18 Core (Ubuntu 26.04 LTS)");
    }

    #[test]
    fn l_fr2_the_default_can_be_removed() {
        let mut installed = Installed::first(Processor::X86_64);
        let id = installed.ids()[0].clone();
        installed.remove(&id).unwrap();
        assert!(installed.ids().is_empty());
        assert_eq!(installed.remove(&id), Err(Refused::NotInstalled(id)));
    }

    #[test]
    fn l_fr2_more_distributions_can_be_added_once() {
        let mut installed = Installed::first(Processor::X86_64);
        installed.add("zorin-18-core", Processor::X86_64).unwrap();
        assert_eq!(
            installed.add("zorin-18-core", Processor::X86_64),
            Err(Refused::AlreadyInstalled("zorin-18-core".into()))
        );
        // Zorin OS has no arm64 image, so it is not offered there.
        let mut arm = Installed::first(Processor::Arm64);
        assert!(arm.add("zorin-18-core", Processor::Arm64).is_err());
        assert_eq!(Installed::parse(&installed.to_text()), installed);
    }

    #[test]
    fn l_fr9_l_fr26_every_listed_distribution_has_an_image_for_both_processors() {
        let versions = include_str!("../../../../../.github/scripts/readme/dsl-versions.toml");
        let values = |key: &str| -> Vec<&str> {
            let lines = versions.lines().filter_map(|line| line.strip_prefix(key));
            lines
                .filter_map(|line| line.strip_prefix(" = \"")?.strip_suffix('"'))
                .collect()
        };
        let (ids, labels) = (values("id"), values("label"));
        assert_eq!(ids.len(), labels.len());
        for (id, label) in ids.iter().zip(labels) {
            assert!(pin(id, Processor::X86_64).is_some(), "{id} x86_64");
            assert!(pin(id, Processor::Arm64).is_some(), "{id} arm64");
            let offered = OFFERED.iter().find(|one| one.id == *id);
            assert_eq!(offered.map(|one| one.name), Some(label));
        }
        for family in ["ubuntu-", "debian-", "fedora-"] {
            assert!(ids.iter().any(|id| id.starts_with(family)), "{family}");
        }
    }

    #[test]
    fn l_fr2_every_pin_has_a_full_sum() {
        for pin in pins() {
            assert_eq!(pin.sha256.len(), 64, "{}", pin.id);
            assert!(pin.sha256.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(pin.url.starts_with("https://"));
        }
    }
}
