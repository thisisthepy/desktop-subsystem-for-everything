use crate::Agreed;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// Where a system of Apple's says which one it is, from the top of its system volume.
const VERSION: &str = "System/Library/CoreServices/SystemVersion.plist";

/// Which of Apple's systems.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum System {
    Ios,
    IPadOs,
    MacOs,
}

impl System {
    pub const ALL: [System; 3] = [System::Ios, System::IPadOs, System::MacOs];

    /// The name in the file of the user's choices. It never changes.
    pub fn key(self) -> &'static str {
        match self {
            System::Ios => "ios",
            System::IPadOs => "ipados",
            System::MacOs => "macos",
        }
    }

    pub fn from_key(key: &str) -> Option<System> {
        System::ALL.into_iter().find(|system| system.key() == key)
    }
}

impl fmt::Display for System {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            System::Ios => "iOS",
            System::IPadOs => "iPadOS",
            System::MacOs => "macOS",
        })
    }
}

/// A system of Apple's that the user brought, as a folder: a system volume that is mounted or was
/// unpacked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppleSystem {
    pub system: System,
    pub root: PathBuf,
    /// Such as `26.5`.
    pub version: String,
    /// Such as `25F71`.
    pub build: String,
}

/// Why what the user brought is not used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The file that says which system it is cannot be read.
    NotApples(String),
    /// It is another system than the one the user chose, by the name it gives itself.
    OtherSystem { theirs: String, chosen: System },
    /// The frameworks and the kernel are made for each other, and DSG's kernel is another's.
    OtherVersion { theirs: String, kernels: String },
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Refused::NotApples(why) => write!(f, "this is no system volume of Apple's: {why}"),
            Refused::OtherSystem { theirs, chosen } => {
                write!(f, "this is {theirs}, and {chosen} was chosen")
            }
            Refused::OtherVersion { theirs, kernels } => {
                write!(
                    f,
                    "this is version {theirs}, and DSG's kernel is that of version {kernels}"
                )
            }
        }
    }
}

impl std::error::Error for Refused {}

/// The version whose kernel DSG builds, from the one place that names it. It is named for macOS;
/// iOS and iPadOS of the same number are taken to have the same kernel source, which nobody has
/// checked yet.
pub fn kernels_version() -> &'static str {
    include_str!("../../../../../dsx/kernel/xnu/revision")
        .lines()
        .find_map(|line| line.strip_prefix("macos_version="))
        .expect("dsx/kernel/xnu/revision names a macos_version")
        .trim()
}

impl AppleSystem {
    /// Looks at which system is in `root`. It reads one file and changes nothing.
    pub fn open(_: Agreed, chosen: System, root: &Path) -> Result<AppleSystem, Refused> {
        let file = root.join(VERSION);
        let text = fs::read_to_string(&file)
            .map_err(|why| Refused::NotApples(format!("{}: {why}", file.display())))?;
        let value = |key| {
            value(&text, key).ok_or_else(|| Refused::NotApples(format!("{VERSION} has no {key}")))
        };
        let theirs = value("ProductName")?;
        let fits = match chosen {
            System::Ios => theirs == "iPhone OS",
            // An iPad's system gives itself either name.
            System::IPadOs => theirs == "iPhone OS" || theirs == "iPadOS",
            System::MacOs => theirs == "macOS",
        };
        if !fits {
            return Err(Refused::OtherSystem { theirs, chosen });
        }
        let (version, build) = (value("ProductVersion")?, value("ProductBuildVersion")?);
        let kernels = kernels_version();
        // 26.5.1 has the kernel of 26.5 or a small change of it. Whether it really fits is found
        // by running it.
        if version != kernels && !version.starts_with(&format!("{kernels}.")) {
            return Err(Refused::OtherVersion {
                theirs: version,
                kernels: kernels.into(),
            });
        }
        Ok(AppleSystem {
            system: chosen,
            root: root.into(),
            version,
            build,
        })
    }
}

/// The text after `key` in a property list written as XML.
fn value(plist: &str, key: &str) -> Option<String> {
    let (_, after) = plist.split_once(&format!("<key>{key}</key>"))?;
    let (value, _) = after
        .trim_start()
        .strip_prefix("<string>")?
        .split_once("</string>")?;
    Some(value.trim().into()).filter(|value: &String| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NOTICE;

    /// A folder with a file like Apple's, written here.
    fn volume(name: &str, version: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("dsg-layers-{}-{name}", std::process::id()));
        let file = root.join(VERSION);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let text = format!(
            "<plist><dict>\n<key>ProductName</key>\n<string>iPhone OS</string>\n<key>ProductBuildVersion</key>\n<string>1A1</string>\n\
             <key>ProductVersion</key>\n<string>{version}</string>\n</dict></plist>"
        );
        fs::write(file, text).unwrap();
        root
    }

    #[test]
    fn g_fr7_the_system_of_the_kernel_is_taken_and_another_is_refused() {
        let agreed = Agreed::from_answer(NOTICE, true).unwrap();
        let ours = volume("ours", kernels_version());
        assert_eq!(
            AppleSystem::open(agreed, System::Ios, &ours).unwrap().build,
            "1A1"
        );
        let mac = AppleSystem::open(agreed, System::MacOs, &ours).unwrap_err();
        assert!(matches!(mac, Refused::OtherSystem { .. }), "{mac}");
        let other = volume("other", "15.0");
        let refused = AppleSystem::open(agreed, System::Ios, &other).unwrap_err();
        assert!(matches!(refused, Refused::OtherVersion { .. }), "{refused}");
        let empty = AppleSystem::open(agreed, System::Ios, &other.join("nothing")).unwrap_err();
        assert!(matches!(empty, Refused::NotApples(_)), "{empty}");
        fs::remove_dir_all(ours).unwrap();
        fs::remove_dir_all(other).unwrap();
    }
}
