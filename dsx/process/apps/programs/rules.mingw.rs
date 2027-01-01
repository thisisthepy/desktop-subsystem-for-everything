//! The rules of the firewall for the programs of apps, one set for each app under its own name.
//! [`dsx_setup::firewall`] decides who may connect.

use std::path::{Path, PathBuf};

use dsx_setup::firewall::{self, Network, Rules};

/// The name of an app's rule for `network`, of the subsystem `mark` ([`super::Subsystem::mark`]). It never
/// starts with the app's own words: Windows reads a name that starts with `@` as the place of a text in some
/// file.
pub fn rule_name(mark: &str, app: &str, network: Network) -> String {
    // Windows keeps a rule as text with `|` between its parts.
    format!("{mark}: {} ({})", app.replace('|', " "), network.words())
}

/// The name of the rule `name` once its app is called `app`, or none for a rule that the user made
/// or named.
pub fn renamed(mark: &str, name: &str, app: &str) -> Option<String> {
    let network = Network::ALL.into_iter().find(|network| {
        name.starts_with(&format!("{mark}: ")) && name.ends_with(&format!("({})", network.words()))
    })?;
    Some(rule_name(mark, app, network))
}

/// The rules of a subsystem's apps.
pub struct AppRules {
    pub mark: &'static str,
    /// What the rules say of themselves ([`Rules::description`]).
    pub description: String,
}

impl super::Rules for AppRules {
    /// Rules that were there before, as when an app is installed again after its folder was lost,
    /// stay as they are.
    fn make(&self, program: &Path, app: &str) -> Result<(), String> {
        firewall::make(&Rules {
            program,
            name: &|network| rule_name(self.mark, app, network),
            description: &self.description,
        })
        .map(|_| ())
    }

    fn follow(&self, from: &Path, to: &Path, app: &str) -> Result<(), String> {
        firewall::follow(from, to, |name| renamed(self.mark, name, app))
    }

    fn remove(&self, programs: &[PathBuf]) -> Result<(), String> {
        let programs: Vec<&Path> = programs.iter().map(PathBuf::as_path).collect();
        firewall::remove(&programs)
    }
}
