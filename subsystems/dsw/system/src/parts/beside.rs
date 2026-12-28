//! Libraries that are there in more than one version, side by side: where the system's loader finds which version of one a
//! program gets. A program names a library with the first two numbers of its version, and the settings name the whole
//! version for these. Who installs a part writes that down, and no part says it.

use super::chosen::{below, shortened, Id, MOST_OF_A_LANGUAGE, MOST_OF_A_NAME, NEUTRAL};
use super::says::{File, Says};
use dsw_nt::settings::{wide, Settings, BYTES, TEXT};
use roxmltree::{Document, Node};

/// Where it is, in the settings of the programs.
pub const WINNERS: &str = r"Microsoft\Windows\CurrentVersion\SideBySide\Winners";

/// Where the words are that a program may say of itself: by the part that brings them, what they are of, and below it all
/// of them.
const WORDS: &str = r"Microsoft\Windows\CurrentVersion\SMI\WinSxS Settings";
const OF: &str = "targetNamespace";
const ALL: &str = "Settings";

/// The number of `text` in small letters, as the names of parts have it: of each four letters one goes to each of four sums.
fn number(text: &str) -> u64 {
    let mut sums = [0u32; 4];
    for (index, unit) in text.to_lowercase().encode_utf16().enumerate() {
        let sum = &mut sums[index % 4];
        *sum = sum.wrapping_mul(0x1003F).wrapping_add(unit.into());
    }
    let sums = sums.into_iter().map(u64::from);
    sums.fold(0, next)
}

/// One more in a row of numbers.
fn next(all: u64, one: u64) -> u64 {
    all.wrapping_mul(0x1_FFFF_FFF7).wrapping_add(one)
}

/// What tells a part from all others: the last word of its name. With `version`, of that version alone.
fn mark(id: &Id, kind: Option<&str>, scope: Option<&str>, version: Option<&str>) -> String {
    let language = Some(&*id.language).filter(|one| *one != NEUTRAL);
    let all = [
        ("name", Some(&*id.name)),
        ("culture", language),
        ("type", kind),
        ("version", version),
        ("publicKeyToken", Some(&*id.key)),
        ("processorArchitecture", Some(&*id.processor)),
        ("versionScope", scope),
    ];
    let all = all
        .into_iter()
        .filter_map(|(name, said)| Some((name, said.filter(|it| !it.is_empty())?)));
    let sum = all.fold(0, |sum, (name, said)| {
        next(sum, next(number(name), number(said)))
    });
    format!("{sum:016x}")
}

/// The folder of all versions of the part `id`, by the name that the settings have for it.
fn folder(id: &Id, kind: Option<&str>, scope: Option<&str>) -> String {
    let language = match &*id.language {
        NEUTRAL => "none".to_owned(),
        language => shortened(language, MOST_OF_A_LANGUAGE),
    };
    let key = if id.key.is_empty() { "none" } else { &id.key };
    let name = shortened(&id.name, MOST_OF_A_NAME);
    let mark = mark(id, kind, scope, None);
    format!("{}_{name}_{key}_{language}_{mark}", id.processor)
}

/// The first two numbers of `version`.
fn first_two(version: &str) -> Option<String> {
    let mut numbers = version.splitn(3, '.');
    Some(format!("{}.{}", numbers.next()?, numbers.next()?))
}

/// The words that the part `id` has for the settings of programs, such as that one knows of screens with small dots. A
/// program that says one of these of itself does not begin where nothing says that there is such a word.
pub fn words(id: &Id, root: Node<'_, '_>) -> Option<Says> {
    const HOW: &str = "winsxs";
    let named = below(root, "assemblyIdentity").next()?;
    let version = named.attribute("version")?;
    let schema = below(root, "configuration")
        .flat_map(|one| below(one, "configurationSchema"))
        .flat_map(|one| below(one, "schema"));
    let is_word = |one: &Node| {
        let mut said = one.attributes().filter(|it| it.name() == "handler");
        said.any(|it| it.value().trim().starts_with(HOW))
    };
    schema.into_iter().find_map(|schema| {
        let all = below(schema, "element").filter(is_word);
        let all: Vec<_> = all
            .filter_map(|one| {
                let kind = one.attribute("type")?;
                Some((one.attribute("name")?.to_owned(), (TEXT, wide(kind))))
            })
            .collect();
        let of = schema.attribute("targetNamespace")?;
        let folder = folder(id, named.attribute("type"), named.attribute("versionScope"));
        let key = format!(r"{WORDS}\{folder}\{version}");
        (!all.is_empty()).then(|| {
            let mut says = Says::of(File::Software, format!(r"{key}\{ALL}"), all);
            says.above = Some((key, OF.to_owned(), (TEXT, wide(of))));
            says
        })
    })
}

/// What the program with this manifest names and `software` does not have: words of its own settings, and libraries that
/// are there side by side. With any of them missing it does not begin.
pub fn lacks(manifest: &str, processor: &str, software: &Settings) -> Result<Vec<String>, String> {
    const OF_SETTINGS: &str = "http://schemas.microsoft.com/SMI/";
    let document = Document::parse(manifest).map_err(|why| why.to_string())?;
    let mut all = Vec::new();
    let nothing = Settings::default();
    let known = software.at(WORDS).unwrap_or(&nothing);
    let versions = known.keys.values().flat_map(|part| part.keys.values());
    let versions: Vec<&Settings> = versions.collect();
    for one in document.descendants().filter(Node::is_element) {
        let name = one.tag_name();
        if let Some(of) = name.namespace().filter(|of| of.starts_with(OF_SETTINGS)) {
            let is_there = versions.iter().any(|version| {
                version.value(OF) == Some(&(TEXT, wide(of)))
                    && version
                        .at(ALL)
                        .and_then(|all| all.value(name.name()))
                        .is_some()
            });
            if !is_there {
                all.push(format!("the word {} of {of}", name.name()));
            }
        }
        if name.name() != "dependentAssembly" {
            continue;
        }
        let Some(named) = below(one, "assemblyIdentity").next() else {
            continue;
        };
        let said = |name: &str| {
            let said = named.attribute(name).filter(|said| *said != "*");
            said.map(str::to_lowercase)
        };
        let id = Id {
            name: said("name").unwrap_or_default(),
            key: said("publicKeyToken").unwrap_or_default(),
            processor: said("processorArchitecture").unwrap_or(processor.to_owned()),
            language: said("language").unwrap_or(NEUTRAL.to_owned()),
        };
        let first = named.attribute("version").and_then(first_two);
        let folder = folder(&id, named.attribute("type"), None);
        let first = first.unwrap_or_default();
        if software
            .at(&format!(r"{WINNERS}\{folder}\{first}"))
            .is_none()
        {
            all.push(format!("the library {} {first}", id.name));
        }
    }
    Ok(all)
}

/// What is to be set for the part `id`, which the element `named` names, where programs name it as one that is side by side.
pub fn winner(id: &Id, named: Node<'_, '_>) -> Option<Says> {
    let kind = named.attribute("type")?;
    if !kind.to_ascii_lowercase().starts_with("win32") {
        return None;
    }
    let version = named.attribute("version")?;
    let first = first_two(version)?;
    let part = folder(id, Some(kind), named.attribute("versionScope"));
    let values = vec![
        (String::new(), (TEXT, wide(version))),
        // It is there.
        (version.to_owned(), (BYTES, vec![1])),
    ];
    Some(Says::of(
        File::Software,
        format!(r"{WINNERS}\{part}\{first}"),
        values,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr1_what_a_program_names_is_known_before_it_begins() {
        const PART: &str = r#"<assembly xmlns:xsd="x"><assemblyIdentity name="Microsoft-Windows-Settings"
            version="10.0.26100.1" processorArchitecture="amd64" language="neutral" versionScope="nonSxS"
            publicKeyToken="31bf3856ad364e35"/><configuration xmlns:wcm="w"><configurationSchema>
            <xsd:schema targetNamespace="http://schemas.microsoft.com/SMI/2005/WindowsSettings">
            <xsd:element name="dpiAware" type="xsd:string" wcm:handler="winsxs()"/>
            <xsd:element name="Other" type="xsd:string" wcm:handler="null()"/>
            </xsd:schema></configurationSchema></configuration></assembly>"#;
        const PROGRAM: &str = r#"<assembly xmlns="urn:a" xmlns:three="urn:b"><dependency><dependentAssembly>
            <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
                processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly>
            </dependency><three:application><three:windowsSettings
                xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings"><dpiAware>true</dpiAware>
            </three:windowsSettings></three:application></assembly>"#;
        let mut software = Settings::default();
        let missing = lacks(PROGRAM, "amd64", &software).unwrap();
        assert_eq!(missing.len(), 2, "{missing:?}");

        let document = Document::parse(PART).unwrap();
        let root = document.root_element();
        let id = below(root, "assemblyIdentity").next().and_then(Id::of);
        words(&id.unwrap(), root).unwrap().put(&mut software);
        // The name that the maker's settings have for this part.
        let part = "amd64_microsoft-windows-settings_31bf3856ad364e35_none_5e7b0013834d1c8b";
        let version = software
            .at(&format!(r"{WORDS}\{part}\10.0.26100.1"))
            .unwrap();
        let of = "http://schemas.microsoft.com/SMI/2005/WindowsSettings";
        assert_eq!(version.value(OF), Some(&(TEXT, wide(of))));
        let all = version.at(ALL).unwrap();
        assert_eq!(all.value("dpiAware"), Some(&(TEXT, wide("xsd:string"))));
        assert_eq!(all.values.len(), 1);
        let missing = lacks(PROGRAM, "amd64", &software).unwrap();
        assert_eq!(
            missing,
            ["the library microsoft.windows.common-controls 6.0"]
        );

        let told = r#"<assemblyIdentity name="Microsoft.Windows.Common-Controls" version="6.0.26100.1591" type="win32"/>"#;
        let common = Id {
            name: "microsoft.windows.common-controls".to_owned(),
            key: "6595b64144ccf1df".to_owned(),
            processor: "amd64".to_owned(),
            language: NEUTRAL.to_owned(),
        };
        let document = Document::parse(told).unwrap();
        let there = winner(&common, document.root_element()).unwrap();
        there.put(&mut software);
        assert_eq!(lacks(PROGRAM, "amd64", &software).unwrap(), [""; 0]);
    }

    #[test]
    fn w_fr4_a_library_is_found_by_the_name_that_the_makers_settings_have_for_it() {
        let id = |name: &str, language: &str| Id {
            name: name.to_owned(),
            key: "6595b64144ccf1df".to_owned(),
            processor: "amd64".to_owned(),
            language: language.to_owned(),
        };
        // The last words of the names of two files that every one of these systems has.
        let common = id("microsoft.windows.common-controls", NEUTRAL);
        let of_file = mark(&common, Some("win32"), None, Some("6.0.26100.1591"));
        assert_eq!(of_file, "3e0fac18e32dc903");
        let words = id("microsoft.windows.common-controls.resources", "af-za");
        let of_file = mark(&words, Some("win32"), None, Some("5.82.26100.1591"));
        assert_eq!(of_file, "09dcf860e16ed1d2");

        let told = r#"<assemblyIdentity name="Microsoft.Windows.Common-Controls" version="6.0.26100.1591" type="win32"/>"#;
        let document = Document::parse(told).unwrap();
        let mut settings = Settings::default();
        let winner = winner(&common, document.root_element()).unwrap();
        winner.put(&mut settings);
        let part = "amd64_microsoft.windows.common-controls_6595b64144ccf1df_none_62fe57338acfab7a";
        let key = settings.at(&format!(r"{WINNERS}\{part}\6.0")).unwrap();
        assert_eq!(key.value(""), Some(&(TEXT, wide("6.0.26100.1591"))));
        assert_eq!(key.value("6.0.26100.1591"), Some(&(BYTES, vec![1])));
        // What no program names in this way.
        let told = told.replace("win32", "driver");
        let document = Document::parse(&told).unwrap();
        assert!(super::winner(&common, document.root_element()).is_none());
    }
}
