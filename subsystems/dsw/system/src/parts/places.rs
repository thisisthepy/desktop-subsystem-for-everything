//! Where the files of a part are in a system, and which folders it has made: what a new system has beside its settings.

use std::collections::HashMap;

use roxmltree::Node;

use super::chosen::below;
use super::says::with_folders;

/// The folders of the system whose files are taken from there, by whoever makes the guest's disk. A part's own files in
/// these need not be told of, but for what may be changed.
pub const FOLDERS: [&str; 6] = [
    "System32",
    "SysWOW64",
    "WinSxS",
    "Fonts",
    "INF",
    "SystemApps",
];

/// Something that a part puts at `path`, which is below the top of the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub path: String,
    pub is: Is,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Is {
    /// A folder, with what Windows calls its attributes, and who may do what in it as the part writes it (SDDL).
    Folder {
        attributes: u32,
        rights: Option<String>,
    },
    /// A file that is at this place in the folder of the parts. With `own` it is no other name of that one.
    File { part: String, own: Option<Own> },
}

/// How a file is that may be changed: one of its own, which holds what the part's does when a system is new. Whoever
/// writes to it does not change the part.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Own {
    /// What Windows calls its attributes, as the part writes them. The part's own file has none of them.
    pub attributes: u32,
    /// Who may do what with it, beside what the folder says (SDDL).
    pub rights: Option<String>,
}

/// What Windows calls the attributes that `words` say, as the parts write them.
fn attributes(words: Option<&str>) -> u32 {
    let words = words.unwrap_or_default().split_whitespace();
    let bit = |word: &str| match &*word.to_ascii_lowercase() {
        "readonly" => 1,
        "hidden" => 2,
        "system" => 4,
        "notcontentindexed" => 0x2000,
        _ => 0,
    };
    words.fold(0, |all, word| all | bit(word))
}

/// `said` below the top of the disk. `None` for one elsewhere.
fn below_top(said: &str, is_short: bool) -> Option<String> {
    let path = with_folders(said, is_short);
    let path = path
        .get(..2)
        .filter(|it| it.eq_ignore_ascii_case("C:"))
        .map(|_| path[2..].trim_matches('\\').to_owned())?;
    let is_name = |name: &str| !name.is_empty() && !name.contains(['$', ':', '/', '\t', '\n']);
    // `$` is in names such as `$Recycle.Bin`, and nowhere else but before a folder that is not known here.
    let is_known = !path.contains("$(")
        && path
            .split('\\')
            .all(|name| is_name(&name.replace('$', "_")));
    is_known.then_some(path)
}

/// Whether the file at `path` is in one of [`FOLDERS`].
fn is_taken(path: &str) -> bool {
    let mut names = path.split('\\');
    let is_system = names
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("Windows"));
    let folder = names.next().unwrap_or_default();
    is_system && FOLDERS.iter().any(|one| one.eq_ignore_ascii_case(folder))
}

/// Where the .NET library `file` of the part that `root` tells of is for all programs, which `shared` says. The folder is
/// by the processor it is for, and then by its name, its version, its language and its key. `None` for processors whose
/// folders nobody looked at yet.
fn of_all_programs(root: Node, shared: Node, file: Node) -> Option<String> {
    let id = below(root, "assemblyIdentity").next()?;
    let processor = shared.attribute("clrarch");
    let processor = processor.or(id.attribute("processorArchitecture"))?;
    let processor = match &*processor.to_ascii_lowercase() {
        "msil" => "MSIL",
        "amd64" => "64",
        "x86" | "wow64" => "32",
        _ => return None,
    };
    let version = shared.attribute("managedversion")?;
    let language = shared.attribute("managedculture").unwrap_or_default();
    let key = id.attribute("publicKeyToken")?;
    let is_new = (shared.attribute("clrversion")).is_some_and(|version| version.starts_with('4'));
    let (top, mark) = match is_new {
        true => (r"Microsoft.NET\assembly", "v4.0_"),
        false => ("assembly", ""),
    };
    let name = id.attribute("name")?;
    let last = file.attribute("name")?.rsplit('\\').next()?;
    Some(format!(
        r"Windows\{top}\GAC_{processor}\{name}\{mark}{version}_{language}_{key}\{last}"
    ))
}

/// What the part that `root` tells of has beside its settings. `file` is the file that tells of it.
pub fn places(root: Node, file: &str, is_short: bool) -> Vec<Place> {
    let part = file.trim_end_matches(".manifest");
    let mut all = Vec::new();
    let rights = root.descendants();
    let rights = rights.filter(|one| one.tag_name().name() == "securityDescriptorDefinition");
    let rights = rights.filter_map(|one| Some((one.attribute("name")?, one.attribute("sddl")?)));
    let rights: HashMap<&str, &str> = rights.collect();
    let rights_of = |one: Node| {
        let named = below(one, "securityDescriptor").find_map(|one| one.attribute("name"));
        let rights = named.and_then(|name| rights.get(name));
        rights.map(|one| (*one).to_owned())
    };
    for one in below(root, "file") {
        let said = |name: &str| one.attribute(name);
        // Other names of the same file: the .NET libraries are in the list of all programs' by these alone.
        for link in below(one, "link") {
            let path = link.attribute("destination");
            let path = path.and_then(|path| below_top(path, is_short));
            if let Some((path, name)) = path.filter(|path| !is_taken(path)).zip(said("name")) {
                let part = format!(r"{part}\{name}");
                all.push(Place {
                    path,
                    is: Is::File { part, own: None },
                });
            }
        }
        let shared = below(one, "gac").next();
        if let Some(path) = shared.and_then(|shared| of_all_programs(root, shared, one)) {
            let part = format!(r"{part}\{}", said("name").unwrap_or_default());
            all.push(Place {
                path,
                is: Is::File { part, own: None },
            });
        }
        let Some((folder, name)) = said("destinationPath").zip(said("name")) else {
            continue;
        };
        let path = below_top(&format!("{folder}\\{name}").replace(r"\\", r"\"), is_short);
        // One that may be changed was perhaps changed on this computer, and then only the part has it as it was.
        let may_change = said("writeableType").is_some();
        let Some(path) = path.filter(|path| may_change || !is_taken(path)) else {
            continue;
        };
        let part = format!(r"{part}\{name}");
        let own = may_change.then(|| Own {
            attributes: attributes(said("attributes")),
            rights: rights_of(one),
        });
        all.push(Place {
            path,
            is: Is::File { part, own },
        });
    }
    let folders = below(root, "directories").flat_map(|all| below(all, "directory"));
    for one in folders {
        let path = one.attribute("destinationPath");
        let Some(path) = path.and_then(|path| below_top(path, is_short)) else {
            continue;
        };
        all.push(Place {
            path,
            is: Is::Folder {
                attributes: attributes(one.attribute("attributes")),
                rights: rights_of(one),
            },
        });
    }
    all
}

/// All of them as they are kept: a line each.
pub fn kept(all: &[Place]) -> String {
    let lines = all.iter().map(|one| match &one.is {
        Is::Folder { attributes, rights } => {
            let rights = rights.as_deref().unwrap_or_default();
            format!("D\t{}\t{attributes}\t{rights}\n", one.path)
        }
        Is::File { part, own: None } => format!("F\t{}\t{part}\n", one.path),
        Is::File {
            part,
            own: Some(own),
        } => {
            let rights = own.rights.as_deref().unwrap_or_default();
            format!("O\t{}\t{part}\t{}\t{rights}\n", one.path, own.attributes)
        }
    });
    lines.collect()
}

/// What [`kept`] gave. `None` for a text that is no such one.
pub fn read(text: &str) -> Option<Vec<Place>> {
    let some = |rights: &str| Some(rights.to_owned()).filter(|rights| !rights.is_empty());
    let place = |line: &str| {
        let words: Vec<&str> = line.split('\t').collect();
        let (path, is) = match words[..] {
            ["D", path, attributes, rights] => {
                let attributes = attributes.parse().ok()?;
                let rights = some(rights);
                (path, Is::Folder { attributes, rights })
            }
            ["F", path, part] => (
                path,
                Is::File {
                    part: part.to_owned(),
                    own: None,
                },
            ),
            ["O", path, part, attributes, rights] => {
                let own = Some(Own {
                    attributes: attributes.parse().ok()?,
                    rights: some(rights),
                });
                let part = part.to_owned();
                (path, Is::File { part, own })
            }
            _ => return None,
        };
        let path = path.to_owned();
        Some(Place { path, is })
    };
    text.lines().map(place).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use roxmltree::Document;

    #[test]
    fn w_fr8_a_library_of_all_programs_is_where_these_look_for_it() {
        let told = |file: &str| {
            format!(
                r#"<assembly><assemblyIdentity name="A" processorArchitecture="amd64" publicKeyToken="1a"/><file
                    name="x\a.dll">{file}</file></assembly>"#
            )
        };
        for (file, path) in [
            (
                r#"<gac clrarch="msil" clrversion="4.0" managedversion="4.0.0.0"/>"#,
                Some(r"Windows\Microsoft.NET\assembly\GAC_MSIL\A\v4.0_4.0.0.0__1a\a.dll"),
            ),
            (
                r#"<gac managedversion="2.0.0.0" managedculture="ko"/>"#,
                Some(r"Windows\assembly\GAC_64\A\2.0.0.0_ko_1a\a.dll"),
            ),
            (r#"<gac clrarch="other" managedversion="2.0.0.0"/>"#, None),
            ("", None),
        ] {
            let told = told(file);
            let document = Document::parse(&told).unwrap();
            let all = places(document.root_element(), "part.manifest", false);
            let expected = path.map(|path| Place {
                path: path.to_owned(),
                is: Is::File {
                    part: r"part\x\a.dll".to_owned(),
                    own: None,
                },
            });
            assert_eq!(all, Vec::from_iter(expected));
        }
    }

    #[test]
    fn w_fr8_a_part_says_which_folders_and_files_a_new_system_has() {
        let told = r#"<assembly>
            <file name="explorer.exe" destinationPath="$(runtime.windows)\"/>
            <file name="a\b.dll" destinationPath="$(runtime.programFiles)\Common Files"/>
            <file name="c.dll" destinationPath="$(runtime.system32)\"><link
                destination="$(runtime.windows)\Microsoft.NET\assembly\c\c.dll"/><link
                destination="$(runtime.system32)\d\c.dll"/></file>
            <file name="d.dll"/>
            <file name="hosts" destinationPath="$(runtime.drivers)\etc\" writeableType="systemData"/>
            <file name="desktop.ini" destinationPath="$(runtime.programFiles)\" attributes="hidden system"
                writeableType="systemData"><securityDescriptor name="Own"/></file>
            <file name="e.dll" destinationPath="$(build.other)\x"/>
            <directories>
                <directory destinationPath="$(runtime.bootDrive)\$Recycle.Bin" attributes="readOnly hidden system notContentIndexed">
                    <securityDescriptor name="Own"/>
                </directory>
                <directory destinationPath="$(runtime.system32)\config\"/>
                <directory destinationPath="$(runtime.documentsSettings)" attributes="readOnly"/>
                <directory destinationPath="$(runtime.startup)"/>
                <directory destinationPath="$(runtime.programFilesX86)\x"/>
                <directory destinationPath="$(runtime.unknown)\x"/>
            </directories>
            <trustInfo><securityDescriptorDefinitions>
                <securityDescriptorDefinition name="Own" sddl="D:P(A;;GA;;;SY)"/>
            </securityDescriptorDefinitions></trustInfo></assembly>"#;
        let document = Document::parse(told).unwrap();
        let read_out =
            |is_short| places(document.root_element(), "x86_p_1_none_2.manifest", is_short);
        let folder = |path: &str, attributes, rights: Option<&str>| Place {
            path: path.to_owned(),
            is: Is::Folder {
                attributes,
                rights: rights.map(str::to_owned),
            },
        };
        let file = |path: &str, part: &str| Place {
            path: path.to_owned(),
            is: Is::File {
                part: format!(r"x86_p_1_none_2\{part}"),
                own: None,
            },
        };
        let own = |path: &str, part: &str, attributes, rights: Option<&str>| Place {
            path: path.to_owned(),
            is: Is::File {
                part: format!(r"x86_p_1_none_2\{part}"),
                own: Some(Own {
                    attributes,
                    rights: rights.map(str::to_owned),
                }),
            },
        };
        let all = read_out(false);
        assert_eq!(
            all,
            [
                file(r"Windows\explorer.exe", "explorer.exe"),
                file(r"Program Files\Common Files\a\b.dll", r"a\b.dll"),
                file(r"Windows\Microsoft.NET\assembly\c\c.dll", "c.dll"),
                own(r"Windows\System32\drivers\etc\hosts", "hosts", 0, None),
                own(
                    r"Program Files\desktop.ini",
                    "desktop.ini",
                    6,
                    Some("D:P(A;;GA;;;SY)")
                ),
                folder("$Recycle.Bin", 0x2007, Some("D:P(A;;GA;;;SY)")),
                folder(r"Windows\System32\config", 0, None),
                folder("Users", 1, None),
                folder(
                    r"ProgramData\Microsoft\Windows\Start Menu\Programs\Startup",
                    0,
                    None
                ),
                folder(r"Program Files (x86)\x", 0, None),
            ]
        );
        assert!(read_out(true).contains(&folder(r"Windows\SysWOW64\config", 0, None)));
        assert_eq!(read(&kept(&all)), Some(all));
        assert_eq!(read("X\ta"), None);
    }
}
