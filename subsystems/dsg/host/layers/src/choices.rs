use crate::{Layer, Maker, System};
use std::collections::BTreeSet;

/// Whose each layer is. Apple's layers all come from one system, because its frameworks are made
/// for each other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choices {
    system: System,
    apples: BTreeSet<Layer>,
}

/// What a choice changes, to be shown to the user before it is done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub to: Maker,
    /// The layer that was asked for and every other that has to go with it.
    pub layers: Vec<Layer>,
}

impl Choices {
    /// Every layer is Galapagos's. `system` is where Apple's would come from.
    pub fn new(system: System) -> Choices {
        let apples = BTreeSet::new();
        Choices { system, apples }
    }

    pub fn system(&self) -> System {
        self.system
    }

    pub fn maker(&self, layer: Layer) -> Maker {
        match self.apples.contains(&layer) {
            true => Maker::Apple,
            false => Maker::Galapagos,
        }
    }

    /// Whether a file of Apple's is needed at all.
    pub fn any_of_apples(&self) -> bool {
        !self.apples.is_empty()
    }

    /// What has to change for `layer` to be `to`'s. Nothing is changed yet.
    pub fn change(&self, layer: Layer, to: Maker) -> Change {
        let mut found = BTreeSet::from([layer]);
        loop {
            let more: Vec<Layer> = Layer::ALL
                .into_iter()
                .filter(|other| !found.contains(other))
                .filter(|other| match to {
                    Maker::Apple => found
                        .iter()
                        .any(|one| one.needs(self.system).contains(other)),
                    Maker::Galapagos => other
                        .needs(self.system)
                        .iter()
                        .any(|one| found.contains(one)),
                })
                .collect();
            if more.is_empty() {
                break;
            }
            found.extend(more);
        }
        let layers = found.into_iter().filter(|one| self.maker(*one) != to);
        Change {
            to,
            layers: layers.collect(),
        }
    }

    /// Does what the user saw and confirmed.
    pub fn apply(&mut self, change: &Change) {
        for layer in &change.layers {
            match change.to {
                Maker::Apple => self.apples.insert(*layer),
                Maker::Galapagos => self.apples.remove(layer),
            };
        }
    }

    /// The system on the first line, and one line for each layer that is Apple's.
    pub fn to_text(&self) -> String {
        let keys = self.apples.iter().map(|layer| layer.key());
        let lines = std::iter::once(self.system.key()).chain(keys);
        lines.map(|line| format!("{line}\n")).collect()
    }

    /// What `to_text` wrote. A name that nobody knows is refused, so that a newer version's choice
    /// is not lost without a word.
    pub fn from_text(text: &str) -> Result<Choices, String> {
        let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
        let first = lines.next().unwrap_or_default();
        let system =
            System::from_key(first).ok_or_else(|| format!("no system is named {first:?}"))?;
        let mut apples = BTreeSet::new();
        for line in lines {
            let layer =
                Layer::from_key(line).ok_or_else(|| format!("no layer is named {line:?}"))?;
            apples.insert(layer);
        }
        Ok(Choices { system, apples })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g_fr9_every_layer_is_galapagoss_until_the_user_chooses() {
        let choices = Choices::new(System::Ios);
        assert!(!choices.any_of_apples());
        for layer in Layer::ALL {
            assert_eq!(choices.maker(layer), Maker::Galapagos);
        }
    }

    #[test]
    fn g_fr9_layers_that_have_to_change_too_are_said_before_anything_changes() {
        let mut choices = Choices::new(System::Ios);
        let change = choices.change(Layer::Desktop, Maker::Apple);
        assert!(change.layers.contains(&Layer::MobileApps));
        assert!(!change.layers.contains(&Layer::DesktopApps));
        assert!(change.layers.contains(&Layer::Base));
        assert!(!choices.any_of_apples());
        choices.apply(&change);
        for layer in Layer::ALL
            .into_iter()
            .filter(|one| choices.maker(*one) == Maker::Apple)
        {
            for needed in layer.needs(System::Ios) {
                assert_eq!(
                    choices.maker(*needed),
                    Maker::Apple,
                    "{layer:?} needs {needed:?}"
                );
            }
        }
    }

    #[test]
    fn g_fr9_another_desktop_leaves_the_other_layers_as_they_are() {
        let mut choices = Choices::new(System::Ios);
        let all = choices.change(Layer::Desktop, Maker::Apple);
        choices.apply(&all);
        let back = choices.change(Layer::Desktop, Maker::Galapagos);
        assert_eq!(back.layers, [Layer::Desktop]);
        choices.apply(&back);
        assert_eq!(choices.maker(Layer::MobileApps), Maker::Apple);
        assert_eq!(
            choices.change(Layer::Desktop, Maker::Apple).layers,
            [Layer::Desktop]
        );
    }

    #[test]
    fn g_fr9_no_layer_of_apples_stays_on_one_that_went() {
        let mut choices = Choices::new(System::Ios);
        for layer in Layer::ALL {
            let change = choices.change(layer, Maker::Apple);
            choices.apply(&change);
        }
        let back = choices.change(Layer::Base, Maker::Galapagos);
        choices.apply(&back);
        assert_eq!(choices.maker(Layer::Services), Maker::Apple);
        assert_eq!(choices.maker(Layer::Store), Maker::Galapagos);
    }

    #[test]
    fn g_fr9_a_choice_is_kept_as_text() {
        let mut choices = Choices::new(System::Ios);
        let change = choices.change(Layer::Web, Maker::Apple);
        choices.apply(&change);
        assert_eq!(Choices::from_text(&choices.to_text()), Ok(choices));
        assert!(Choices::from_text("ios\nholograms\n").is_err());
    }

    #[test]
    fn g_fr9_macos_brings_the_screens_of_desktop_apps_instead() {
        let change = Choices::new(System::MacOs).change(Layer::Desktop, Maker::Apple);
        assert!(change.layers.contains(&Layer::DesktopApps));
        assert!(!change.layers.contains(&Layer::MobileApps));
    }
}
