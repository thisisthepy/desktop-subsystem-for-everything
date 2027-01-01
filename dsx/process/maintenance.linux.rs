//! Linux: a timer of the user's own systemd, or of the computer's, which also runs one whose day passed while the
//! computer was off. Without that systemd nothing is asked, and what nobody uses goes as the subsystem is used next.

use std::path::PathBuf;
use std::process::Command;

use super::{Run, Whose};
use dsx_files::feature_store::civil;

fn folder(whose: Whose) -> Result<PathBuf, String> {
    if whose == Whose::Computer {
        return Ok("/etc/systemd/system".into());
    }
    let own = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let home = || std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"));
    let config = own.filter(|path| path.is_absolute()).or_else(home);
    let config = config.ok_or("the user has no home folder")?;
    Ok(config.join("systemd/user"))
}

fn systemctl(whose: Whose, words: &[&str]) -> Result<(), String> {
    let own: &[&str] = match whose {
        Whose::User => &["--user"],
        Whose::Computer => &[],
    };
    let done = Command::new("systemctl")
        .args(own)
        .args(words)
        .output()
        .map_err(|why| format!("systemctl: {why}"))?;
    match done.status.success() {
        true => Ok(()),
        false => Err(String::from_utf8_lossy(&done.stderr).trim().to_owned()),
    }
}

/// A word of a command line as systemd reads it.
fn quoted(word: &str) -> String {
    let word = word.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{}\"", word.replace('%', "%%").replace('$', "$$"))
}

fn units(run: &Run) -> [(String, String); 2] {
    let program = run.of.program.display().to_string();
    let words = std::iter::once(&program).chain(&run.of.arguments);
    let line: Vec<String> = words.map(|word| quoted(word)).collect();
    let (year, month, day) = civil(run.day);
    let (name, what) = (&run.of.name, run.of.what);
    [
        (
            format!("{name}.service"),
            format!(
                "[Unit]\nDescription={what}\n[Service]\nType=oneshot\nNice=19\nIOSchedulingClass=idle\nExecStart={}\n",
                line.join(" ")
            ),
        ),
        (
            format!("{name}.timer"),
            format!(
                "[Unit]\nDescription={what}\n[Timer]\nOnCalendar={year:04}-{month:02}-{day:02} 00:00:00 UTC\n\
                 Persistent=true\n[Install]\nWantedBy=timers.target\n"
            ),
        ),
    ]
}

pub(super) fn ask(run: &Run) -> Result<(), String> {
    let (name, whose) = (&run.of.name, run.of.whose);
    let folder = folder(whose)?;
    let at = |why: std::io::Error| format!("{}: {why}", folder.display());
    std::fs::create_dir_all(&folder).map_err(at)?;
    for (unit, text) in units(run) {
        std::fs::write(folder.join(unit), text).map_err(at)?;
    }
    let timer = format!("{name}.timer");
    let done = systemctl(whose, &["daemon-reload"])
        .and_then(|()| systemctl(whose, &["enable", "--quiet", &timer]))
        // One that waits for another day goes by the new one.
        .and_then(|()| systemctl(whose, &["restart", &timer]));
    if done.is_err() {
        let _ = forget(name, whose);
    }
    done
}

pub(super) fn forget(name: &str, whose: Whose) -> Result<(), String> {
    let folder = folder(whose)?;
    let files = ["timer", "service"].map(|end| folder.join(format!("{name}.{end}")));
    if !files.iter().any(|file| file.exists()) {
        return Ok(());
    }
    // Where no systemd runs its links are all there is.
    let _ = systemctl(
        whose,
        &["disable", "--now", "--quiet", &format!("{name}.timer")],
    );
    let link = folder.join(format!("timers.target.wants/{name}.timer"));
    for file in files.iter().chain([&link]) {
        match std::fs::remove_file(file) {
            Err(why) if why.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{}: {why}", file.display()))
            }
            _ => {}
        }
    }
    let _ = systemctl(whose, &["daemon-reload"]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::for_a_test;
    use super::*;

    #[test]
    fn x_fr38_the_timer_is_for_one_day_and_names_the_program_as_it_is() {
        let [(service, runs), (timer, when)] = units(&Run {
            of: &for_a_test("/opt/a b/dsl", &["--state", "/home/a$/100%"], Whose::User),
            day: 20_814,
        });
        assert_eq!((service.as_str(), timer.as_str()), ("a.service", "a.timer"));
        assert!(runs.contains("ExecStart=\"/opt/a b/dsl\" \"--state\" \"/home/a$$/100%%\"\n"));
        assert!(when.contains("OnCalendar=2026-12-27 00:00:00 UTC\nPersistent=true\n"));
    }
}
