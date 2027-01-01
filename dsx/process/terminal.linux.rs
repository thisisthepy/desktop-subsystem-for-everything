//! Linux: a subsystem's profiles for Konsole, the one terminal program of a Linux desktop that
//! reads profiles from a folder: every `*.profile` file in `konsole` of the user's data folder is in
//! its menu of new tabs. The others keep theirs among the user's own settings, where another
//! program has nothing to write.
//!
//! A user may change a profile in Konsole, which writes to the same file. So a file whose command
//! is right stays as it is, and only files whose command is the subsystem's own are removed.

use std::io;
use std::path::{Path, PathBuf};

use dsx_base::desktop_entry::escape;

use super::TerminalProfile;

const ENDING: &str = "profile";
const COMMAND: &str = "Command=";

/// Where Konsole reads the user's profiles, below the user's data folder.
pub fn folder_in(data: &Path) -> PathBuf {
    data.join("konsole")
}

/// Whether the user has Konsole: its folder is there, or its program is in one of `programs`.
pub fn is_used(data: &Path, programs: impl IntoIterator<Item = PathBuf>) -> bool {
    folder_in(data).is_dir()
        || programs
            .into_iter()
            .any(|folder| folder.join("konsole").is_file())
}

/// One word of a command, which Konsole splits as a shell does.
fn word(word: &str) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "/-_.+=:,@~".contains(c);
    match !word.is_empty() && word.chars().all(is_plain) {
        true => word.to_owned(),
        false => format!("'{}'", word.replace('\'', r"'\''")),
    }
}

fn command(words: &[String]) -> String {
    let words: Vec<String> = words.iter().map(|one| word(one)).collect();
    format!("{COMMAND}{}", escape(&words.join(" ")))
}

fn text(profile: &TerminalProfile) -> String {
    format!(
        "[General]\n{}\nIcon={}\nName={}\nParent=FALLBACK/\n",
        command(&profile.command),
        escape(&profile.icon),
        escape(&profile.name),
    )
}

fn file_name(profile: &TerminalProfile) -> String {
    format!("{}.{ENDING}", profile.name.replace('/', "-"))
}

/// The line of a profile's file that says what it runs.
fn command_of(text: &str) -> Option<&str> {
    text.lines().find(|line| line.starts_with(COMMAND))
}

/// Has the profiles in `folder` that run `program` be `profiles` and no others.
pub fn write_in(folder: &Path, program: &str, profiles: &[TerminalProfile]) -> Result<(), String> {
    let at = |path: &Path, why: io::Error| format!("{}: {why}", path.display());
    let own = command(&[program.to_owned()]);
    let is_own = |line: &str| {
        line.strip_prefix(&own)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    };
    let wanted: Vec<String> = profiles.iter().map(file_name).collect();
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries.collect::<io::Result<Vec<_>>>(),
        Err(why) if why.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(why) => Err(why),
    };
    for entry in entries.map_err(|why| at(folder, why))? {
        let path = entry.path();
        let is_wanted = wanted.iter().any(|name| **name == *entry.file_name());
        if is_wanted || path.extension().is_none_or(|ending| ending != ENDING) {
            continue;
        }
        // One that cannot be read is not one that was written here.
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        if command_of(&text).is_some_and(is_own) {
            std::fs::remove_file(&path).map_err(|why| at(&path, why))?;
        }
    }
    for (profile, name) in profiles.iter().zip(wanted) {
        let path = folder.join(name);
        let there = std::fs::read_to_string(&path).unwrap_or_default();
        if command_of(&there) != Some(command(&profile.command).as_str()) {
            dsx_files::file_write::replace_in_new_folder(&path, text(profile).as_bytes(), "new")
                .map_err(|why| at(&path, why))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::profile;

    const DSL: &str = "/usr/lib/dsl/bin/dsl";

    fn of(id: &str) -> TerminalProfile {
        let command = [DSL, "shell", "-d", id, "--cd", "~"].map(str::to_owned);
        profile("DSL", id, command.into(), "dsl", "~")
    }

    fn data(name: &str) -> PathBuf {
        let data = std::env::temp_dir().join(format!("dsx-konsole-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        data
    }

    fn names(folder: &Path) -> Vec<String> {
        let entries = std::fs::read_dir(folder).unwrap();
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn l_fr6_konsole_has_the_profiles_and_the_users_own_stay() {
        let data = data("follow");
        let folder = folder_in(&data);
        write_in(&folder, DSL, &[of("one"), of("two")]).unwrap();
        assert_eq!(names(&folder), ["one (DSL).profile", "two (DSL).profile"]);
        assert_eq!(
            std::fs::read_to_string(folder.join("one (DSL).profile")).unwrap(),
            "[General]\nCommand=/usr/lib/dsl/bin/dsl shell -d one --cd ~\nIcon=dsl\n\
             Name=one (DSL)\nParent=FALLBACK/\n"
        );
        // The user's own, one of a program with a longer name, and one that the user changed.
        std::fs::write(folder.join("Mine.profile"), "[General]\nCommand=/bin/zsh\n").unwrap();
        let other = "[General]\nCommand=/usr/lib/dsl/bin/dsl-other shell\n";
        std::fs::write(folder.join("Other.profile"), other).unwrap();
        let changed = text(&of("two")) + "\n[Appearance]\nColorScheme=Mine\n";
        std::fs::write(folder.join("two (DSL).profile"), &changed).unwrap();
        write_in(&folder, DSL, &[of("two")]).unwrap();
        assert_eq!(
            names(&folder),
            ["Mine.profile", "Other.profile", "two (DSL).profile"]
        );
        let two = std::fs::read_to_string(folder.join("two (DSL).profile")).unwrap();
        assert_eq!(two, changed);
        write_in(&folder, DSL, &[]).unwrap();
        assert_eq!(names(&folder), ["Mine.profile", "Other.profile"]);
        std::fs::remove_dir_all(&data).unwrap();
        // Nothing to remove makes no folder.
        write_in(&folder, DSL, &[]).unwrap();
        assert!(!data.exists());
    }

    #[test]
    fn l_fr6_a_user_without_konsole_is_seen() {
        let data = data("used");
        let programs = data.join("bin");
        std::fs::create_dir_all(&programs).unwrap();
        assert!(!is_used(&data, [programs.clone()]));
        std::fs::write(programs.join("konsole"), "").unwrap();
        assert!(is_used(&data, [programs]));
        std::fs::create_dir_all(folder_in(&data)).unwrap();
        assert!(is_used(&data, []));
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn l_fr6_a_word_with_a_space_stays_one_word() {
        let words = ["/a b/dsl", "it's", "~"].map(str::to_owned);
        assert_eq!(command(&words), r"Command='/a b/dsl' 'it'\\''s' ~");
    }
}
