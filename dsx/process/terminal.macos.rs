//! macOS: a subsystem's profiles for the Terminal app, one `.terminal` settings file each.
//! Terminal has no folder it reads profiles from by itself, so the files go in the product's
//! own folder, and opening one (from the product's menu or the Finder) imports the profile and
//! opens a window running its command.
//!
//! Opening the same file again imports it again, under a name with a number behind it, and Apple's
//! guide to Terminal promises nothing else. So beside each settings file lies a script with the
//! same command, and [`open`] hands over the settings once and the script from then on.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::TerminalProfile;

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A shell command for Terminal: each argument in single quotes.
fn shell_command(command: &[String]) -> String {
    command
        .iter()
        .map(|a| format!("'{}'", a.replace('\'', r"'\''")))
        .collect::<Vec<_>>()
        .join(" ")
}

/// What the window of `profile` runs.
fn window_command(profile: &TerminalProfile) -> String {
    format!(
        "cd {} && exec {}",
        match profile.starting_folder.strip_prefix('~') {
            // The home folder, which only an unquoted `~` or `$HOME` names.
            Some(rest) => format!("\"$HOME\"{}", shell_command(&[rest.to_string()])),
            None => shell_command(std::slice::from_ref(&profile.starting_folder)),
        },
        shell_command(&profile.command)
    )
}

/// The `.terminal` settings of `profile`: its name, the command it runs, and the folder it
/// starts in.
pub fn settings_plist(profile: &TerminalProfile) -> String {
    let command = window_command(profile);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n\
\t<key>name</key>\n\t<string>{}</string>\n\
\t<key>type</key>\n\t<string>Window Settings</string>\n\
\t<key>CommandString</key>\n\t<string>{}</string>\n\
\t<key>RunCommandAsShell</key>\n\t<false/>\n\
\t<key>ProfileCurrentVersion</key>\n\t<real>2.07</real>\n\
</dict>\n</plist>\n",
        xml(&profile.name),
        xml(&command)
    )
}

/// The file name of `profile`'s settings.
pub fn file_name(profile: &TerminalProfile) -> String {
    let safe: String = profile
        .name
        .chars()
        .map(|c| if c == '/' || c == ':' { '-' } else { c })
        .collect();
    format!("{safe}.terminal")
}

/// The script beside the settings file at `path`, which Terminal runs in a window of its own.
fn script(path: &Path) -> PathBuf {
    path.with_extension("command")
}

/// The file that says that Terminal was given the settings file at `path`.
fn given(path: &Path) -> PathBuf {
    path.with_extension("given")
}

/// Whether `settings`, which Terminal keeps, have a profile with this name.
fn has_profile(settings: &str, name: &str) -> bool {
    settings.contains(&format!("<key>{}</key>", xml(name)))
}

/// Terminal's own settings, or nothing when they cannot be read.
fn terminals_settings() -> String {
    std::process::Command::new("/usr/bin/defaults")
        .args(["export", "com.apple.Terminal", "-"])
        .output()
        .map(|said| String::from_utf8_lossy(&said.stdout).into_owned())
        .unwrap_or_default()
}

/// What Terminal is to open for the settings file at `path`: that file the first time, which adds
/// the profile, and the script once Terminal has it.
fn to_open(path: &Path, settings: &str) -> PathBuf {
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    if given(path).exists() || has_profile(settings, &name) {
        script(path)
    } else {
        path.to_owned()
    }
}

/// Writes one settings file and its script for each profile in `folder`, and removes those there
/// that are no profile's any more.
pub fn write_in(folder: &Path, profiles: &[TerminalProfile]) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let wanted: Vec<String> = profiles.iter().map(file_name).collect();
    if let Ok(entries) = std::fs::read_dir(folder) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let stem = [".terminal", ".command", ".given"]
                .iter()
                .find_map(|kind| name.strip_suffix(kind));
            if stem.is_some_and(|stem| !wanted.contains(&format!("{stem}.terminal"))) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let mut written = Vec::new();
    for (profile, name) in profiles.iter().zip(wanted) {
        let path = folder.join(name);
        let failed = |e: std::io::Error| format!("{}: {e}", path.display());
        std::fs::write(&path, settings_plist(profile)).map_err(failed)?;
        let script = script(&path);
        let lines = format!("#!/bin/sh\n{}\n", window_command(profile));
        std::fs::write(&script, lines).map_err(failed)?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .map_err(failed)?;
        written.push(path);
    }
    Ok(written)
}

/// The settings files in `folder` with their profiles' names, the newest version first: what
/// a menu offers to open.
pub fn written_in(folder: &Path) -> Vec<(String, PathBuf)> {
    let mut files: Vec<(String, PathBuf)> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            Some((name.strip_suffix(".terminal")?.to_string(), entry.path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files
}

/// Opens the settings file at `path` in the Terminal app, as a double click in the Finder
/// does: Terminal adds the profile to its own and opens a window that runs its command. When
/// Terminal has the profile already, it only opens such a window.
pub fn open(path: &Path) -> Result<(), String> {
    let opens = to_open(path, &terminals_settings());
    let status = std::process::Command::new("/usr/bin/open")
        .args(["-b", "com.apple.Terminal"])
        .arg(&opens)
        .status()
        .map_err(|e| format!("the Terminal app could not be asked: {e}"))?;
    if status.success() {
        // Terminal may take a moment to keep the profile, and the menu may be used again by then.
        std::fs::write(given(path), "").map_err(|e| format!("{}: {e}", path.display()))
    } else {
        Err(format!(
            "the Terminal app did not open {} ({status})",
            path.display()
        ))
    }
}

/// Removes the settings files in `folder`, and the folder when nothing else is in it.
pub fn remove_in(folder: &Path) -> Result<(), String> {
    if !folder.exists() {
        return Ok(());
    }
    write_in(folder, &[])?;
    // Refused while it holds a file of the user's own, which stays.
    let _ = std::fs::remove_dir(folder);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::profile;

    #[test]
    fn fr46_the_profiles_written_are_the_ones_a_menu_offers() {
        let folder = std::env::temp_dir().join(format!("dsx-terminal-{}", std::process::id()));
        let of = |label: &str| profile("DSL", label, vec!["dsl".into()], "", "~");
        write_in(&folder, &[of("Ubuntu 24"), of("Ubuntu 26")]).unwrap();
        let names = |folder: &Path| -> Vec<String> {
            written_in(folder)
                .into_iter()
                .map(|(name, _)| name)
                .collect()
        };
        assert_eq!(names(&folder), ["Ubuntu 26 (DSL)", "Ubuntu 24 (DSL)"]);
        // A version that is offered no longer goes from the folder, and so from the menu.
        write_in(&folder, &[of("Ubuntu 26")]).unwrap();
        assert_eq!(names(&folder), ["Ubuntu 26 (DSL)"]);
        remove_in(&folder).unwrap();
        assert!(!folder.exists() && names(&folder).is_empty());
    }

    #[test]
    fn fr46_terminal_is_given_a_profile_once_and_opens_a_window_each_time() {
        let folder = std::env::temp_dir().join(format!("dsx-terminal-once-{}", std::process::id()));
        let of = |label: &str| profile("DSL", label, vec!["dsl".into(), "shell".into()], "", "~");
        let ubuntu = of("Ubuntu 26");
        let files = write_in(&folder, std::slice::from_ref(&ubuntu)).unwrap();
        let settings = |name: &str| format!("<dict>\n<key>{name}</key>\n<dict/>\n</dict>");
        // Another profile of Terminal's changes nothing.
        assert_eq!(to_open(&files[0], &settings("Basic")), files[0]);
        // One that Terminal has, from an earlier installation too.
        let script = folder.join("Ubuntu 26 (DSL).command");
        assert_eq!(to_open(&files[0], &settings("Ubuntu 26 (DSL)")), script);
        let runs = std::fs::read_to_string(&script).unwrap();
        assert_eq!(runs, format!("#!/bin/sh\n{}\n", window_command(&ubuntu)));
        assert_eq!(
            std::fs::metadata(&script).unwrap().permissions().mode() & 0o777,
            0o755
        );
        // One that it was given and may not have kept yet, also after the files were written again.
        std::fs::write(given(&files[0]), "").unwrap();
        write_in(&folder, &[ubuntu]).unwrap();
        assert_eq!(to_open(&files[0], ""), script);
        // Nothing stays of a version that is offered no longer.
        write_in(&folder, &[of("Ubuntu 28")]).unwrap();
        assert!(!script.exists() && !given(&files[0]).exists());
        remove_in(&folder).unwrap();
        assert!(!folder.exists());
    }

    #[test]
    fn fr46_a_terminal_profile_runs_the_shell_command() {
        let p = profile(
            "DSL",
            "Ubuntu",
            vec![
                "/Applications/DSL.app/Contents/MacOS/dsl".into(),
                "shell".into(),
            ],
            "",
            "~",
        );
        let plist = settings_plist(&p);
        assert!(plist.contains("<string>Ubuntu (DSL)</string>"));
        assert!(plist.contains("exec '/Applications/DSL.app/Contents/MacOS/dsl' 'shell'"));
    }
}
