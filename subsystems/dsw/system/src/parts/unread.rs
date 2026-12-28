//! What the parts of a system say that nothing here reads, by the names of the elements and how many there are: what a new
//! system may still lack. What was looked at once and says nothing of a new system is told apart from what is not taken yet.

use std::collections::BTreeMap;

use roxmltree::{Document, Node};

/// The elements that are read, by their way from the top of a part's file. What is below one with `*` is read as well.
const READ: [&str; 47] = [
    "assemblyIdentity",
    "dependency/*",
    "configuration/configurationSchema/*",
    "configuration/metadata/elements/*",
    "registryKeys/registryKey/registryValue",
    "registryKeys/registryKey/securityDescriptor",
    "trustInfo/security/accessControl/securityDescriptorDefinitions/*",
    "memberships/categoryMembership/id",
    "memberships/categoryMembership/categoryInstance/filter",
    "memberships/categoryMembership/categoryInstance/path",
    "memberships/categoryMembership/categoryInstance/providerOrder",
    "memberships/categoryMembership/categoryInstance/serviceGroup",
    "memberships/categoryMembership/categoryInstance/serviceData/failureActions/actions/action",
    "memberships/categoryMembership/categoryInstance/serviceData/securityDescriptor",
    "memberships/categoryMembership/categoryInstance/serviceData/serviceTrigger/triggerData",
    "networkComponents/*",
    "directories/directory/securityDescriptor",
    "file/link",
    "file/gac",
    "appxRegistration",
    "timezoneAI",
    "mof",
    "firewallRule",
    "HTTPAI/AddUrl",
    "WinsockNameSpaceOnlineInstall",
    "WinsockTransportOnlineInstall/mappingRow",
    "WinsockTransportOnlineInstall/protocol/providerFlag",
    "WinsockTransportOnlineInstall/protocol/serviceFlag",
    "instrumentation/events/provider/channels/channel/logging/maxSize",
    "instrumentation/events/provider/channels/channel/logging/retention",
    "instrumentation/events/provider/channels/channel/logging/autoBackup",
    "instrumentation/events/provider/channels/channel/publishing/bufferSize",
    "instrumentation/events/provider/channels/channel/publishing/clockType",
    "instrumentation/events/provider/channels/channel/publishing/controlGuid",
    "instrumentation/events/provider/channels/channel/publishing/keywords",
    "instrumentation/events/provider/channels/channel/publishing/latency",
    "instrumentation/events/provider/channels/channel/publishing/level",
    "instrumentation/events/provider/channels/channel/publishing/maxBuffers",
    "instrumentation/events/provider/channels/channel/publishing/minBuffers",
    "instrumentation/events/provider/channels/importChannel",
    // Those above that are whole by themselves.
    "file",
    "configuration",
    "memberships/categoryMembership/categoryInstance/serviceData/failureActions",
    "memberships/categoryMembership/categoryInstance/serviceData/serviceTrigger",
    "directories/directory",
    "registryKeys/registryKey",
    "instrumentation/events/provider/channels/channel",
];

/// What says nothing of a new system: what a file is known by, which a volume has with the file; the words of a language,
/// which the programs have too; how an older system is brought here; how a part is taken away; and what a program says
/// of its events, which it has in itself. The rest are, one by one: what whoever puts updates in is to leave alone, or may
/// change; what is done to the disk that a computer starts from, and to the keys that lock it, where a guest has neither;
/// what happens before a system is copied to other computers, or set back; pictures of a menu that the host has its own of;
/// and answers of a file that somebody writes for an installer. Of the last ones: .NET makes programs of its libraries
/// ahead to be faster, and runs them without; the files with what a licence allows are where the system looks for them,
/// and it reads them itself; a package of a language lists its parts, for whoever takes it away; the names of the time
/// zones are in a library; and whom services may be is in the system, whose settings in the maker's image have none of it.
const NOTHING: [&str; 52] = [
    "registryKeys/registryKey/overridable",
    "registryKeys/registryKey/systemProtection",
    "registryKeys/registryKey/registryValue/systemProtection",
    "directories/directory/systemProtection",
    "file/systemProtection",
    "bfsvc",
    "fveUpdateAI",
    "SecureBoot",
    "imaging/*",
    "pbr/*",
    "cleanupCache",
    "Transforms/*",
    "memberships/categoryMembership/categoryInstance/shortCut/*",
    "unattendActions/*",
    "file/ngen",
    "sppInstaller",
    "languagePack/*",
    "timezoneresourceAI",
    "trustInfo/security/accessControl/trustees/*",
    "SetIEInstalledDateAI",
    "file/hash/*",
    "file/securityDescriptor",
    "file/signatureInfo/*",
    "file/infFile",
    "file/resfile/*",
    "file/dependencies/*",
    "file/windowClass",
    "localization/*",
    "deployment",
    "deconstructionTool/*",
    "migration/*",
    "rescache",
    "runtime",
    "noInheritable",
    "mvid",
    "feature/*",
    "containsSettings",
    "application/*",
    "compatibility/*",
    "description",
    "categoryDefinitions/*",
    "satelliteCategory/*",
    "languageCategory/*",
    "instrumentation/events/cmi",
    "instrumentation/events/provider/events/*",
    "instrumentation/events/provider/keywords/*",
    "instrumentation/events/provider/maps/*",
    "instrumentation/events/provider/tasks/*",
    "instrumentation/events/provider/templates/*",
    "instrumentation/templates/*",
    "instrumentation/events/messageTable/*",
    "trustInfo/security/requestedPrivileges/*",
];

/// What an element is here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Is {
    Read,
    /// It has some that are.
    OnTheWay,
    Unread,
}

fn is(way: &str) -> Is {
    let mut all = READ.iter().chain(&NOTHING);
    let is_it = |one: &str| match one.strip_suffix("/*") {
        Some(above) => {
            let below = way.strip_prefix(above);
            below.is_some_and(|below| below.is_empty() || below.starts_with('/'))
        }
        None => one == way,
    };
    if all.any(|one| is_it(one)) {
        return Is::Read;
    }
    let mut all = READ.iter().chain(&NOTHING);
    let has = all.any(|one| {
        one.strip_prefix(way)
            .is_some_and(|below| below.starts_with('/'))
    });
    if has {
        Is::OnTheWay
    } else {
        Is::Unread
    }
}

/// What the setting `one` of a schema says of where it is kept, where nothing here knows that: it was once taken for read
/// that a program's own settings are declared there, and no program that has any began.
fn unknown_place(one: Node) -> Option<String> {
    const KNOWN: [&str; 4] = ["regkey", "regtree", "winsxs", "null"];
    if one.tag_name().name() != "element" {
        return None;
    }
    let said = |name: &str| one.attributes().find(|it| it.name() == name);
    match said("handler").map(|it| it.value().trim()) {
        Some(how) if KNOWN.iter().any(|known| how.starts_with(known)) => None,
        Some(how) => Some(how.split('(').next().unwrap_or_default().to_owned()),
        // Without a value it says nothing of a new system.
        None if is_in_a_key(one) => None,
        None => said("default").map(|_| "nowhere".to_owned()),
    }
}

/// Whether `one` is in a type of which something is that is kept in a key: it is a value there.
fn is_in_a_key(one: Node) -> bool {
    let is_key = |one: Node| {
        let how = one.attributes().find(|it| it.name() == "handler");
        how.is_some_and(|how| how.value().trim().starts_with("regkey"))
    };
    let kind = |one: &Node| one.tag_name().name() == "complexType";
    let Some(kind) = one.ancestors().find(kind) else {
        return false;
    };
    let Some(name) = kind.attribute("name") else {
        return kind.parent().is_some_and(is_key);
    };
    let mut all = one.document().descendants();
    all.any(|one| {
        let of = one.attribute("type").unwrap_or_default();
        of.rsplit(':').next() == Some(name) && is_key(one)
    })
}

/// How many parts say something, and how often.
pub type Unread = BTreeMap<String, (usize, usize)>;

/// Counts in `into` what is unread in the part that `told` tells of.
pub fn count(told: &str, into: &mut Unread) -> Result<(), String> {
    fn look(node: Node, above: &str, found: &mut BTreeMap<String, usize>) {
        for one in node.children().filter(Node::is_element) {
            let name = one.tag_name().name();
            let way = match above {
                "" => name.to_owned(),
                above => format!("{above}/{name}"),
            };
            if let Some(how) = unknown_place(one) {
                *found.entry(format!("{way}, kept by {how}")).or_default() += 1;
            }
            if is(&way) == Is::Unread {
                *found.entry(way).or_default() += 1;
            } else {
                look(one, &way, found);
            }
        }
    }
    let document = Document::parse(told).map_err(|why| why.to_string())?;
    let mut found = BTreeMap::new();
    look(document.root_element(), "", &mut found);
    for (way, times) in found {
        let one = into.entry(way).or_default();
        *one = (one.0 + 1, one.1 + times);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr4_what_nobody_reads_of_a_part_is_counted_by_its_name() {
        let told = r#"<assembly><assemblyIdentity name="a"/>
            <file name="b"><hash><x/></hash><lodctr/><lodctr/></file>
            <registryKeys><registryKey keyName="e"><registryValue/><overridable/></registryKey></registryKeys>
            <instrumentation><counters><provider/></counters></instrumentation>
            <configuration><configurationSchema><schema><element handler="regkey('a')" default="1"/><element
                handler="winsxs()"/><element handler="regtree('b')"/><element name="c"/><element
                default="d"/><complexType name="t"><element default="e"/></complexType><element
                type="a:t" handler="regkey('f')"/><element handler="other('g')"/></schema></configurationSchema></configuration>
            <taskScheduler><Task><Actions/></Task></taskScheduler></assembly>"#;
        let mut all = Unread::new();
        count(told, &mut all).unwrap();
        count(told, &mut all).unwrap();
        let expected = [
            (
                "configuration/configurationSchema/schema/element, kept by nowhere",
                (2, 2),
            ),
            (
                "configuration/configurationSchema/schema/element, kept by other",
                (2, 2),
            ),
            ("file/lodctr", (2, 4)),
            ("instrumentation/counters", (2, 2)),
            ("taskScheduler", (2, 2)),
        ];
        let expected = expected.map(|(way, count)| (way.to_owned(), count));
        assert_eq!(all, BTreeMap::from(expected));
        assert!(count("<a", &mut all).is_err());
    }
}
