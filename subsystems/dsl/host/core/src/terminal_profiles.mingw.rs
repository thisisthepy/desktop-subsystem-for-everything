//! Windows: a JSON fragment in the user's own folder of them, since distributions are one user's.
//! <https://learn.microsoft.com/windows/terminal/json-fragment-extensions>

use std::path::Path;

use dsx_base::user_folders::{own_folder, UserFolder};
use dsx_files::file_write::replace_if_changed;
use dsx_process::terminal::host::{fragment_folder_in, remove_in, write_in, FRAGMENT_FILE};
use dsx_process::terminal::{fragment_json, TerminalProfile};

use super::PRODUCT;
use crate::{layout, publisher};

/// A picture beside the fragment, which is where the terminal looks for it from its version 1.24
/// on. An older one shows its own. A distribution whose publisher gave it one has that instead, by its id.
const ICON: &str = "dsl.png";
const PICTURE: &[u8] = include_bytes!("../../packaging/windows/setup-ui/assets/logo.png");

/// The end of the name of a distribution's own picture.
const OWN_ICON: &str = ".ico";

pub fn follow(state: &Path, dsl: &Path, ids: &[String]) -> Result<(), String> {
    let folder = fragment_folder_in(&own_folder(UserFolder::LocalAppData)?, PRODUCT);
    follow_in(&folder, state, dsl, ids)
}

fn follow_in(folder: &Path, state: &Path, dsl: &Path, ids: &[String]) -> Result<(), String> {
    if ids.is_empty() {
        return remove_in(folder);
    }
    let profiles: Vec<TerminalProfile> = ids.iter().map(|id| of(state, dsl, id)).collect();
    let before = std::fs::read_to_string(folder.join(FRAGMENT_FILE));
    if before.is_ok_and(|before| before == fragment_json(&profiles)) {
        return Ok(());
    }
    // The pictures first: a terminal that starts now reads the fragment as soon as it is there.
    let at = |why: std::io::Error| format!("{}: {why}", folder.display());
    std::fs::create_dir_all(folder).map_err(at)?;
    replace_if_changed(&folder.join(ICON), PICTURE, "new").map_err(at)?;
    for (id, profile) in ids.iter().zip(&profiles) {
        if profile.icon != ICON {
            let icon = std::fs::read(layout::icon(state, id)).map_err(at)?;
            replace_if_changed(&folder.join(&profile.icon), &icon, "new").map_err(at)?;
        }
    }
    write_in(folder, &profiles)?;
    // Those of distributions that are gone.
    for file in std::fs::read_dir(folder).map_err(at)?.flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        if name.ends_with(OWN_ICON) && !profiles.iter().any(|profile| profile.icon == name) {
            std::fs::remove_file(file.path()).map_err(at)?;
        }
    }
    Ok(())
}

fn of(state: &Path, dsl: &Path, id: &str) -> TerminalProfile {
    let icon = match layout::icon(state, id).is_file() {
        true => format!("{id}{OWN_ICON}"),
        false => ICON.to_owned(),
    };
    TerminalProfile {
        look: publisher::read(state, id).look,
        ..super::of(dsl, None, id, &icon, "%USERPROFILE%")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::distros::display_name;

    #[test]
    fn l_fr6_each_distribution_has_a_profile_until_it_is_removed() {
        let folder = std::env::temp_dir().join(format!("dsl-profiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let dsl = Path::new(r"C:\Program Files\DSL\dsl.exe");
        let names = |ids: &[&str]| {
            let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
            follow_in(&folder, Path::new("none"), dsl, &ids).unwrap();
            let Ok(text) = std::fs::read(folder.join(FRAGMENT_FILE)) else {
                return Vec::new();
            };
            let fragment: serde_json::Value = serde_json::from_slice(&text).unwrap();
            let profiles = fragment["profiles"].as_array().unwrap().clone();
            profiles
                .iter()
                .map(|one| one["name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let named = |id| format!("{} (DSL)", display_name(id));
        let (ubuntu, zorin) = (named("ubuntu-24.04"), named("zorin-18-core"));
        assert!(ubuntu.starts_with("Ubuntu"), "{ubuntu}");
        assert_eq!(names(&["ubuntu-24.04"]), [&*ubuntu]);
        assert!(folder.join(ICON).is_file());
        assert_eq!(
            names(&["ubuntu-24.04", "zorin-18-core"]),
            [&*ubuntu, &*zorin]
        );
        assert_eq!(names(&["zorin-18-core"]), [&*zorin]);
        assert!(names(&[]).is_empty());
        assert!(!folder.exists());
    }

    #[test]
    fn l_fr6_a_profile_opens_its_own_distribution_in_the_home() {
        let dsl = Path::new(r"C:\Program Files\DSL\dsl.exe");
        let made = of(Path::new("none"), dsl, "ubuntu-24.04");
        assert_eq!(
            dsx_process::terminal::command_line(&made.command),
            r#""C:\Program Files\DSL\dsl.exe" shell -d ubuntu-24.04 --cd ~"#
        );
    }

    #[test]
    fn l_fr26_a_profile_has_the_picture_and_the_look_of_its_publisher() {
        let state = std::env::temp_dir().join(format!("dsl-look-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let place = layout::distribution(&state, "mine");
        std::fs::create_dir_all(&place).unwrap();
        let mut found = publisher::Found {
            icon: Some(publisher::tests::icon(publisher::tests::PNG)),
            ..publisher::Found::default()
        };
        found.publisher.look.settings = vec![("tabColor".into(), "\"#fff\"".into())];
        found.publisher.look.schemes = vec![r#"{"name":"Own"}"#.into()];
        publisher::keep(&place, &found).unwrap();
        let (folder, dsl) = (state.join("fragments"), Path::new("dsl.exe"));
        let follow = |ids: &[&str]| {
            let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
            follow_in(&folder, &state, dsl, &ids).unwrap();
            let text = std::fs::read(folder.join(FRAGMENT_FILE)).unwrap();
            serde_json::from_slice::<serde_json::Value>(&text).unwrap()
        };
        let fragment = follow(&["mine", "ubuntu-24.04"]);
        let [mine, ubuntu] = [&fragment["profiles"][0], &fragment["profiles"][1]];
        assert_eq!(
            (&mine["icon"], &mine["tabColor"]),
            (&"mine.ico".into(), &"#fff".into())
        );
        assert_eq!(
            (&ubuntu["icon"], &ubuntu["tabColor"]),
            (&ICON.into(), &().into())
        );
        assert_eq!(fragment["schemes"][0]["name"], "Own");
        assert_eq!(std::fs::read(folder.join("mine.ico")).ok(), found.icon);
        assert!(follow(&["ubuntu-24.04"])["schemes"].is_null());
        assert!(!folder.join("mine.ico").exists() && folder.join(ICON).is_file());
        std::fs::remove_dir_all(state).unwrap();
    }
}
