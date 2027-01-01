//! What an edition sets otherwise than the parts that it shares with others. A system has a file for each edition that can
//! be made of its parts, in the words of an answer file for an installer: by the name of a part, what of it is to be set.
//! Whoever sets the edition of a system goes through it. It has nothing of a licence, and no key of a product.

use std::collections::HashMap;

use roxmltree::Document;

use super::chosen::{below, Id};

/// Where the file of an edition is, in the system's folder.
pub fn file(edition: &str) -> String {
    format!("servicing/Editions/{edition}Edition.xml")
}

/// What is set of one part, by the names that the part has for it.
pub type Set = HashMap<String, String>;

/// What an edition sets, by the name and the processor of the part, both in small letters.
#[derive(Debug, Default)]
pub struct Sets(HashMap<[String; 2], Set>);

impl Sets {
    pub fn read(told: &str) -> Result<Sets, String> {
        let document = Document::parse(told).map_err(|why| why.to_string())?;
        let mut all: HashMap<[String; 2], Set> = HashMap::new();
        for pass in below(document.root_element(), "settings") {
            for part in below(pass, "component") {
                let said = |name: &str| part.attribute(name).map(str::to_lowercase);
                let id = said("name").zip(said("processorArchitecture"));
                let (name, processor) = id.ok_or("it sets something of a part without a name")?;
                let set = all.entry([name, processor]).or_default();
                for one in part.children().filter(|one| one.is_element()) {
                    // One with others in it is set by these, and no edition has one.
                    if one.children().any(|one| one.is_element()) {
                        let what = one.tag_name().name();
                        return Err(format!("{what} is of a kind that is unknown here"));
                    }
                    let name = one.tag_name().name().to_owned();
                    set.insert(name, one.text().unwrap_or_default().to_owned());
                }
            }
        }
        Ok(Sets(all))
    }

    /// What is set of the part `id`, if anything is.
    pub fn of(&self, id: &Id) -> Option<&Set> {
        self.0.get(&[id.name.clone(), id.processor.clone()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr4_an_edition_says_by_a_parts_name_what_it_sets() {
        let told = r#"<unattend xmlns="urn:schemas-microsoft-com:unattend"><settings pass="offlineServicing">
            <component name="A-Part" processorArchitecture="amd64"><Start>2</Start><Empty></Empty></component>
            <component name="A-Part" processorArchitecture="amd64"><Other>x</Other></component>
            <component name="A-Part" processorArchitecture="x86"><Start>3</Start></component>
        </settings></unattend>"#;
        let sets = Sets::read(told).unwrap();
        let of = |processor: &str| {
            let id = Id {
                name: "a-part".to_owned(),
                key: String::new(),
                processor: processor.to_owned(),
                language: String::new(),
            };
            let set = sets.of(&id)?;
            let mut all: Vec<_> = set.iter().map(|(a, b)| (&**a, &**b)).collect();
            all.sort();
            Some(format!("{all:?}"))
        };
        let expected = r#"[("Empty", ""), ("Other", "x"), ("Start", "2")]"#;
        assert_eq!(of("amd64").as_deref(), Some(expected));
        assert_eq!(of("x86").as_deref(), Some(r#"[("Start", "3")]"#));
        assert_eq!(of("arm64"), None);
        let nested = told.replace("<Start>3</Start>", "<Start><A>3</A></Start>");
        assert!(Sets::read(&nested).unwrap_err().contains("Start"));
    }
}
