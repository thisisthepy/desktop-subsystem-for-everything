//! Which browser of a distribution opens a link.
//!
//! `$BROWSER` leads to [`PLACE`] in every program that DSL starts, and so does `xdg-open` where a
//! distribution has none. Both look here each time, so a browser that is installed later is found by
//! the next link. Only when there is none is the host asked, for a web link alone.

use dsx_base::desktop_entry::{group, list, value};

use crate::apps::{data_folders, entries, program, MAX_ENTRY};
use crate::exec::{commands, Target};
use crate::tree::Tree;
use crate::user::language;

/// What `$BROWSER` is: a link to [`crate::units::PROGRAM`], which goes by the name it is started by.
pub const PLACE: &str = "/run/dsl/browser";

/// The name of [`PLACE`].
pub const NAME: &str = "browser";

/// The desktops' own way to open something, by its name and where a distribution has it.
pub const XDG_OPEN: &str = "xdg-open";
pub const XDG_OPEN_PLACE: &str = "/usr/bin/xdg-open";

/// What tells all that a user's own systemd starts.
pub const ENVIRONMENT: (&str, &str) = (
    "/run/environment.d/60-dsl-links.conf",
    "BROWSER=/run/dsl/browser\n",
);

/// Debian's name for the graphical browser that the packages, or the administrator, chose.
const ALTERNATIVE: &str = "/usr/bin/x-www-browser";

/// The command by which the distribution's default browser opens `target`, or `None` without one. That is
/// the one the user or the distribution chose, then the packages' own, then any that says it opens web
/// links. A browser of the terminal counts only when it was chosen. `config` is the user's folder of settings.
pub fn own(tree: &dyn Tree, home: &str, config: &str, target: &Target) -> Option<Vec<String>> {
    let is_plain =
        matches!(target, Target::Url(url) if url.to_ascii_lowercase().starts_with("http:"));
    let kind = if is_plain {
        "x-scheme-handler/http"
    } else {
        "x-scheme-handler/https"
    };
    let data = data_folders(home);
    let all = entries(tree, &data);
    let language = language(tree);
    let line = |id: &str, is_chosen: bool| {
        let path = all.get(id)?;
        let text = tree.text(path, MAX_ENTRY)?;
        let is = |key: &str| value(&text, key).is_some_and(|value| value == "true");
        let opens = || {
            let kinds = group(&text, "Desktop Entry").find(|(key, _)| *key == "MimeType");
            kinds.is_some_and(|(_, kinds)| list(kinds).iter().any(|one| one == kind))
        };
        if is("Hidden") || !is_chosen && (is("Terminal") || !opens()) {
            return None;
        }
        if value(&text, "TryExec").is_some_and(|name| program(tree, &name).is_none()) {
            return None;
        }
        let targets = std::slice::from_ref(target);
        let mut line = commands(&text, path, "", targets, &language)
            .ok()?
            .into_iter()
            .next()?;
        line[0] = program(tree, &line[0])?;
        Some(line)
    };
    let below = data.iter().map(|folder| format!("{folder}/applications"));
    let places = [config.to_owned(), "/etc/xdg".to_owned()].into_iter();
    let chosen = places.chain(below).find_map(|folder| {
        let text = tree.text(&format!("{folder}/mimeapps.list"), MAX_ENTRY)?;
        let found = group(&text, "Default Applications")
            .filter(|(key, _)| *key == kind)
            .flat_map(|(_, ids)| list(ids))
            .find_map(|id| line(&id, true));
        found
    });
    let packages = || {
        let argument = match target {
            Target::File(path) => path.clone(),
            Target::Url(url) => url.clone(),
        };
        (tree.runs(ALTERNATIVE)).then(|| vec![ALTERNATIVE.to_owned(), argument])
    };
    chosen
        .or_else(packages)
        .or_else(|| all.keys().find_map(|id| line(id, false)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::fake::Files;

    const URL: &str = "https://example.com/a?b=c";

    fn found(files: &Files) -> Option<Vec<String>> {
        let target = Target::parse(URL).unwrap();
        own(files, "/home/ana", "/home/ana/.config", &target)
    }

    fn browser(name: &str, more: &str) -> (String, String) {
        let kinds = "text/html;x-scheme-handler/http;x-scheme-handler/https;";
        (
            format!("/usr/share/applications/{name}.desktop"),
            format!("[Desktop Entry]\nType=Application\nName={name}\nExec={name} %u\nMimeType={kinds}\n{more}"),
        )
    }

    fn with(files: Files, name: &str, more: &str) -> Files {
        let (path, text) = browser(name, more);
        files
            .with(&path, text)
            .with(&format!("/usr/bin/{name}"), "")
    }

    #[test]
    fn l_fr24_a_distribution_without_a_browser_has_none() {
        let files = Files::default().with(
            "/usr/share/applications/vim.desktop",
            "[Desktop Entry]\nExec=vim %F\nMimeType=text/plain;\n",
        );
        assert_eq!(found(&files), None);
        // It is there by name alone: its program is not.
        let (path, text) = browser("gone", "");
        assert_eq!(found(&files.with(&path, text)), None);
        for more in ["Terminal=true\n", "Hidden=true\n", "TryExec=other\n"] {
            assert_eq!(found(&with(Files::default(), "lynx", more)), None, "{more}");
        }
    }

    #[test]
    fn l_fr24_a_browser_that_is_installed_opens_the_link() {
        let files = with(Files::default(), "firefox", "");
        assert_eq!(found(&files).unwrap(), ["/usr/bin/firefox", URL]);
        // One of Debian's names is what its administrator chose.
        let files = files.with(ALTERNATIVE, "");
        assert_eq!(found(&files).unwrap(), [ALTERNATIVE, URL]);
    }

    #[test]
    fn l_fr24_the_browser_that_was_chosen_comes_first() {
        let files = with(with(Files::default(), "firefox", ""), "zen", "")
            .with(ALTERNATIVE, "")
            .with(
                "/usr/share/applications/mimeapps.list",
                "[Default Applications]\nx-scheme-handler/https=firefox.desktop\n",
            );
        assert_eq!(found(&files).unwrap()[0], "/usr/bin/firefox");
        // The user's own choice; what is not installed any more is passed over.
        let files = files.with(
            "/home/ana/.config/mimeapps.list",
            "[Default Applications]\nx-scheme-handler/https=gone.desktop;zen.desktop;\n",
        );
        assert_eq!(found(&files).unwrap()[0], "/usr/bin/zen");
    }
}
