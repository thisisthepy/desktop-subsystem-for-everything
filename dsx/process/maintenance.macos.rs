//! macOS: an agent of the user's launchd, or a daemon of the computer's, which also runs one whose day passed while the computer slept. A
//! calendar of launchd's has no year: the run takes the agent away. The agent of each day has a label of its
//! own, as the run that asks for the next one is itself one that launchd still knows.

use std::path::PathBuf;
use std::process::Command;

use dsx_base::app_bundle::{plist_strings, xml_escape};

use super::{Run, Whose};
use dsx_files::feature_store::civil;

fn agents(whose: Whose) -> Result<PathBuf, String> {
    if whose == Whose::Computer {
        return Ok("/Library/LaunchDaemons".into());
    }
    let home = std::env::var_os("HOME").ok_or("the user has no home folder")?;
    Ok(PathBuf::from(home).join("Library/LaunchAgents"))
}

/// The label of the agent for a day, in a file of that name.
fn label(run: &Run) -> String {
    format!("{}.{}", run.of.name, run.day)
}

/// Whether `label` is one of the agents of `name`.
fn is_of(label: &str, name: &str) -> bool {
    let day = label
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('.'));
    day.is_some_and(|day| !day.is_empty() && day.bytes().all(|byte| byte.is_ascii_digit()))
}

fn launchctl(words: &[&str]) -> Result<(), String> {
    let done = Command::new("/bin/launchctl")
        .args(words)
        .output()
        .map_err(|why| why.to_string())?;
    match done.status.success() {
        true => Ok(()),
        false => Err(String::from_utf8_lossy(&done.stderr).trim().to_owned()),
    }
}

fn domain(whose: Whose) -> String {
    match whose {
        Whose::Computer => "system".to_owned(),
        // SAFETY: has no arguments and cannot fail.
        Whose::User => format!("gui/{}", unsafe { libc::getuid() }),
    }
}

fn agent(run: &Run) -> String {
    let program = run.of.program.display().to_string();
    let words: Vec<&String> = std::iter::once(&program).chain(&run.of.arguments).collect();
    let (_, month, day) = civil(run.day);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>{}</string>\n\
         {}\
         <key>StartCalendarInterval</key><dict>\
         <key>Month</key><integer>{month}</integer><key>Day</key><integer>{day}</integer>\
         <key>Hour</key><integer>12</integer><key>Minute</key><integer>0</integer></dict>\n\
         <key>ProcessType</key><string>Background</string>\n\
         </dict></plist>\n",
        xml_escape(&label(run)),
        plist_strings("ProgramArguments", &words)
    )
}

pub(super) fn ask(run: &Run) -> Result<(), String> {
    let whose = run.of.whose;
    forget(&run.of.name, whose)?;
    let agents = agents(whose)?;
    let path = agents.join(format!("{}.plist", label(run)));
    let at = |why: std::io::Error| format!("{}: {why}", path.display());
    std::fs::create_dir_all(&agents).map_err(at)?;
    std::fs::write(&path, agent(run)).map_err(at)?;
    // One who is signed in from afar only has it with the next sign-in.
    let _ = launchctl(&["bootstrap", &domain(whose), &path.display().to_string()]);
    Ok(())
}

pub(super) fn forget(name: &str, whose: Whose) -> Result<(), String> {
    let agents = agents(whose)?;
    let Ok(files) = std::fs::read_dir(&agents) else {
        return Ok(());
    };
    // launchd would end the run that asks for this with its agent, which it forgets as the user signs out.
    let own = std::env::var("XPC_SERVICE_NAME").unwrap_or_default();
    for file in files.flatten() {
        let file = file.file_name().to_string_lossy().into_owned();
        let Some(label) = file.strip_suffix(".plist").filter(|it| is_of(it, name)) else {
            continue;
        };
        let path = agents.join(&file);
        std::fs::remove_file(&path).map_err(|why| format!("{}: {why}", path.display()))?;
        if label != own {
            let _ = launchctl(&["bootout", &format!("{}/{label}", domain(whose))]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::for_a_test;
    use super::*;

    #[test]
    fn x_fr38_the_agent_is_for_one_day_and_names_the_program_as_it_is() {
        let agent = agent(&Run {
            of: &for_a_test("/Applications/A & B/dsl", &["tidy"], Whose::User),
            day: 20_814,
        });
        assert!(agent.contains("<key>Label</key><string>a.20814</string>"));
        assert!(is_of("a.20814", "a") && !is_of("a-1.20814", "a") && !is_of("a.b", "a"));
        assert!(agent.contains("<string>/Applications/A &amp; B/dsl</string>"));
        assert!(agent
            .contains("<key>Month</key><integer>12</integer><key>Day</key><integer>27</integer>"));
    }
}
