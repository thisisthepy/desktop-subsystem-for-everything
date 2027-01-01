//! Which distribution is meant: the one that is named, or the default one.
//!
//! The default is the one that was installed first until the user chooses another. The choice is a
//! file of the state, and it holds for as long as that distribution is installed: afterwards the
//! default is the first of the rest again.

use std::path::Path;

use crate::install;
use crate::layout;
use crate::systems::{desktop_of, kernel_of};

/// The distribution DSL opens when none is named; `None` when none is installed.
pub fn default_id(state: &Path) -> Option<String> {
    let installed = install::read_installed(state);
    let chosen = std::fs::read_to_string(layout::default_distribution(state)).unwrap_or_default();
    let chosen = Some(chosen.trim()).filter(|id| installed.contains(id));
    chosen.or(installed.default_target()).map(str::to_owned)
}

/// The distribution that `name` means, or the default one for no name. An error for a name that is
/// not installed says which ones are.
pub fn named(state: &Path, name: Option<&str>) -> Result<String, String> {
    let Some(name) = name else {
        return default_id(state).ok_or_else(none);
    };
    let installed = install::read_installed(state);
    if installed.contains(name) {
        return Ok(name.to_owned());
    }
    Err(match installed.ids() {
        [] => none(),
        ids => format!("{name} is not installed; installed: {}", ids.join(", ")),
    })
}

fn none() -> String {
    crate::kernel::NotStarted::NoDistribution.to_string()
}

/// Makes `id` the default from now on.
pub fn set_default(state: &Path, id: &str) -> Result<(), String> {
    let id = named(state, Some(id))?;
    if desktop_of(&id).is_some() {
        let whose = kernel_of(&id);
        return Err(format!(
            "{id} is a desktop of {whose}, and the default is a distribution"
        ));
    }
    let path = layout::default_distribution(state);
    dsx_files::file_write::replace_on_disk(&path, id.as_bytes(), "new")
        .map_err(|why| format!("{}: {why}", path.display()))
}

/// The distribution `id` is removed: installed again, it is one like the others.
pub fn forget(state: &Path, id: &str) -> Result<(), String> {
    let path = layout::default_distribution(state);
    if std::fs::read_to_string(&path).is_ok_and(|chosen| chosen.trim() == id) {
        std::fs::remove_file(&path).map_err(|why| format!("{}: {why}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr10_the_default_is_the_first_until_another_is_chosen() {
        let state = std::env::temp_dir().join(format!("dsl-default-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        std::fs::create_dir_all(&state).unwrap();
        let install = |ids: &str| std::fs::write(layout::installed(&state), ids).unwrap();
        assert_eq!(default_id(&state), None);
        assert!(named(&state, None).unwrap_err().contains("no distribution"));
        assert!(named(&state, Some("a"))
            .unwrap_err()
            .contains("no distribution"));

        install("a\nb\nc\n");
        assert_eq!(named(&state, None).as_deref(), Ok("a"));
        assert_eq!(named(&state, Some("b")).as_deref(), Ok("b"));
        // An unknown name shows the ones there are.
        assert!(named(&state, Some("d")).unwrap_err().contains("a, b, c"));
        assert!(set_default(&state, "d").is_err());
        set_default(&state, "b").unwrap();
        assert_eq!(default_id(&state).as_deref(), Some("b"));

        // It is removed: the first of the rest is the default, and stays it when another comes.
        install("a\nc\n");
        assert_eq!(default_id(&state).as_deref(), Some("a"));
        forget(&state, "a").unwrap();
        assert!(layout::default_distribution(&state).is_file());
        forget(&state, "b").unwrap();
        install("a\nb\n");
        assert_eq!(default_id(&state).as_deref(), Some("a"));
        std::fs::remove_dir_all(state).unwrap();
    }
}
