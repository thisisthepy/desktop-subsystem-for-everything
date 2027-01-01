//! What the `dsl` command does with one distribution: which one is meant, a shell of a user's in
//! it, its start and its end, how it is, and its settings.

use std::path::Path;

use dsl_base_protocol::settings::{user_name, ROOT};
use dsl_integration_protocol::{
    AttachedDisk, DistributionMemory, DistributionState, OpenShell, Variable,
};
use dsx_process::console::TerminalInput;
use dsx_process::session::SessionState;
use dsx_process::shell_client::{self, ShellReply, ShellStream};
use dsx_process::terminal::ShellSpec;
use serde_json::{json, Value};

use crate::choosing::{default_id, named};
use crate::distros::display_name;
use crate::first_user::{GIVEN_UP, NAME_NOT_TAKEN};
use crate::integration::opener;
use crate::integration::passed::passed;
use crate::integration::shell_folder::{Folder, Places};
use crate::own_settings::{self, Setting};
use crate::starting::{self, Service};
use crate::systems::{desktop_of, kernel_of};
use crate::windows::paths::Paths;
use crate::{
    command_line, data_files, disk_use, disks, features, first_user, install, layout, ssh,
    terminal_window,
};

/// The words after `dsl shell`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellWords<'a> {
    /// The distribution, or `None` for the default one.
    pub distribution: Option<&'a str>,
    /// Whose shell it is, or `None` for the distribution's default user.
    pub user: Option<&'a str>,
    /// The folder it starts in, or `None` for the current one.
    pub cd: Option<&'a str>,
    /// What it runs, or `None` for a login shell.
    pub command: Option<&'a [&'a str]>,
}

impl<'a> ShellWords<'a> {
    /// `None` for words that `dsl shell` does not take.
    pub fn parse(mut words: &'a [&'a str]) -> Option<ShellWords<'a>> {
        let mut asked = ShellWords::default();
        loop {
            let (given, value) = match words {
                [] => return Some(asked),
                ["--", command @ ..] if !command.is_empty() => {
                    asked.command = Some(command);
                    return Some(asked);
                }
                ["-d", id, ..] => (&mut asked.distribution, id),
                ["-u", user, ..] => (&mut asked.user, user),
                ["--cd", folder, ..] => (&mut asked.cd, folder),
                _ => return None,
            };
            if given.replace(value).is_some() {
                return None;
            }
            words = &words[2..];
        }
    }
}

/// The folder the shell starts in: what `--cd` names, and else the current folder, or the home
/// with a line that says why.
fn start_folder(state: &Path, id: &str, cd: Option<&str>) -> Result<Folder, String> {
    let places = Places::of(state, id);
    if let Some(cd) = cd {
        return places.chosen(cd);
    }
    let current = std::env::current_dir().map_err(|why| format!("the current folder: {why}"));
    let (folder, why) = places.current(current);
    if let Some(why) = why {
        eprintln!("dsl: the shell opens in your home folder: {why}");
    }
    Ok(folder)
}

/// A shell of `user`'s, or of the default user's for an empty name.
fn shell_of(id: &str, user: &str, command: String, spec: &ShellSpec, folder: Folder) -> OpenShell {
    let (rows, cols) = spec.size();
    OpenShell {
        request: 1,
        distribution: id.to_owned(),
        user: user.to_owned(),
        command,
        rows: rows.into(),
        cols: cols.into(),
        pty: spec.pty,
        folder: folder.at,
        folder_or_home: folder.or_home,
        variables: Vec::new(),
    }
}

/// Opens a shell in the terminal this program is in, and gives the code it ends with.
pub fn shell(state: &Path, asked: &ShellWords<'_>) -> Result<i32, String> {
    let id = named(state, asked.distribution)?;
    let user = asked.user.map(user_name).transpose()?.unwrap_or_default();
    // Before DSL is started: a folder that is not there opens nothing.
    let folder = start_folder(state, &id, asked.cd)?;
    if asked.command.is_none() && shell_client::here(Vec::new()).pty {
        first_user::set_up(state, &id)?;
    } else {
        first_user::wait(state, &id)?;
    }
    let command = asked.command.map(command_line::line).unwrap_or_default();
    let paths = Paths::new(state);
    let value_of = |name: &str| std::env::var(name).ok();
    let (variables, wrong) = passed(value_of, |path| paths.to_guest(&id, path));
    for why in wrong {
        eprintln!("dsl: {why}");
    }
    run_here(state, &id, &user, command, folder, variables)
}

/// Is the distribution `id` for one connection of the host's SSH, whose bytes are this program's input and
/// output, and gives the code its server ends with.
pub fn ssh(state: &Path, id: &str) -> Result<i32, String> {
    let id = named(state, Some(id))?;
    // Nobody can be asked here: this program's input is SSH's.
    if first_user::is_needed(state, &id) {
        return Err(format!(
            "{id} has no default user yet: open it once with `dsl shell -d {id}`"
        ));
    }
    run_here(state, &id, "", ssh::server(state)?, home(), Vec::new())
}

/// Has root of the distribution `id` run `command` in this terminal, and gives the code it ends with.
pub fn run_as_root(state: &Path, id: &str, command: String) -> Result<i32, String> {
    run_here(state, id, ROOT, command, home(), Vec::new())
}

fn run_here(
    state: &Path,
    id: &str,
    user: &str,
    command: String,
    folder: Folder,
    variables: Vec<Variable>,
) -> Result<i32, String> {
    data_files::tell_if_carried(state, id);
    let spec = shell_client::here(Vec::new());
    let mut asked = shell_of(id, user, command, &spec, folder);
    asked.variables = variables;
    let connection = opener::shell(state, asked)?;
    shell_client::run(connection, spec.pty)
}

/// Starts one distribution, the default one without a name, and returns once it is up.
pub fn start(state: &Path, name: Option<&str>) -> Result<(), String> {
    let id = named(state, name)?;
    data_files::tell_if_carried(state, &id);
    opener::start(state, &id)
}

/// Ends one distribution and its desktops, the default one without a name, and returns once it is off.
/// With the last one DSL ends too.
pub fn stop(state: &Path, name: Option<&str>, force: bool) -> Result<(), String> {
    let id = named(state, name)?;
    for id in install::read_installed(state).all_of(&id) {
        opener::stop(state, &id, force)?;
    }
    wait_if_over(state)
}

/// Ends every distribution without asking one, for `dsl stop --all --force`.
pub fn stop_all_by_force(state: &Path) -> Result<(), String> {
    for id in install::read_installed(state).ids() {
        opener::stop(state, id, true)?;
    }
    wait_if_over(state)
}

/// Sleeps until the service is gone, when it ends.
fn wait_if_over(state: &Path) -> Result<(), String> {
    let Some(mut service) = Service::connect(state)? else {
        return Ok(());
    };
    let over = |state| matches!(state, SessionState::Stopping | SessionState::Stopped);
    if service.status()?.is_some_and(|now| over(now.state)) {
        service.watch(|_| false)?;
    }
    Ok(())
}

/// Makes `user` the one whose shells open in the distribution `id`. In one that runs the user has
/// to be there; one that is off is not started for that.
pub fn set_default_user(state: &Path, id: &str, user: &str) -> Result<(), String> {
    let id = named(state, Some(id))?;
    let user = user_name(user)?;
    if is_up(state, &id)? {
        look_for(state, &id, &user)?;
    }
    first_user::choose(state, &id, &user)
}

fn is_up(state: &Path, id: &str) -> Result<bool, String> {
    Ok(state_of(state, id)? == Some(DistributionState::Running))
}

/// Whether nothing of the distribution `id` runs, nor is about to.
pub fn is_off(state: &Path, id: &str) -> Result<bool, String> {
    let now = state_of(state, id)?;
    Ok(now.is_none_or(|now| now == DistributionState::Stopped))
}

/// How the distribution `id` is; `None` when DSL does not run, or has nothing to say of it.
fn state_of(state: &Path, id: &str) -> Result<Option<DistributionState>, String> {
    let now = opener::watch_distributions(state)?.and_then(|mut told| told.next());
    let mut now = now.into_iter().flatten();
    Ok(now.find(|one| one.id == id).map(|one| one.state()))
}

/// An error when the distribution has no such user, or no shell opens for them.
fn look_for(state: &Path, id: &str, user: &str) -> Result<(), String> {
    said(state, id, user, "exit", None).map(drop)
}

/// What `command` says when root of the distribution runs it.
pub fn said_to_root(state: &Path, id: &str, command: &str) -> Result<String, String> {
    match said(state, id, ROOT, command, None)? {
        (0, text) => Ok(String::from_utf8_lossy(&text).into_owned()),
        (code, _) => Err(format!("`{command}` ended with {code} in {id}")),
    }
}

/// The most that is read of what a command says.
const MOST: usize = 4 << 20;

/// What `command` says and the code it ends with, when `user` of the distribution runs it and it reads
/// `typed`.
fn said(
    state: &Path,
    id: &str,
    user: &str,
    command: &str,
    typed: Option<&[u8]>,
) -> Result<(i32, Vec<u8>), String> {
    let spec = ShellSpec {
        command: Vec::new(),
        rows: 0,
        cols: 0,
        pty: false,
    };
    let asked = shell_of(id, user, command.to_owned(), &spec, home());
    let mut shell = ShellStream::new(opener::shell(state, asked)?);
    if let Some(typed) = typed {
        let input = shell.input()?;
        input.write(typed)?;
        input.end()?;
    }
    let mut text = Vec::new();
    loop {
        match shell.reply()? {
            ShellReply::Exited { code, error } => {
                return error.map_or(Ok((code, text)), Err);
            }
            ShellReply::Output {
                data,
                stderr: false,
            } if text.len() + data.len() <= MOST => {
                text.extend(data);
            }
            ShellReply::Output { stderr: true, .. } => {}
            ShellReply::Output { .. } => return Err(format!("{id} says too much")),
        }
    }
}

fn home() -> Folder {
    Folder {
        at: String::new(),
        or_home: true,
    }
}

/// Keeps that the first settings of the distribution `id`, or of DSL itself without one, were gone through or
/// left for later, so that the settings app does not open them by itself again.
pub fn guided(state: &Path, id: Option<&str>) -> Result<(), String> {
    let id = id.map(|id| named(state, Some(id))).transpose()?;
    layout::make_folder(state).map_err(|why| format!("{}: {why}", state.display()))?;
    let path = layout::guided(state, id.as_deref());
    dsx_files::file_write::replace_on_disk(&path, b"", "new")
        .map_err(|why| format!("{}: {why}", path.display()))
}

/// Opens a terminal window with a shell in the distribution `id`, which asks for its default user when
/// there is none, for the settings app.
pub fn open_terminal(state: &Path, id: &str) -> Result<(), String> {
    let id = named(state, Some(id))?;
    // One that does not start is told here, and not in a window that closes at once.
    opener::start(state, &id)?;
    terminal_window::open(state, &id)
}

/// Makes a user who may use `sudo` where the distribution has it, and asks for their password in
/// this terminal. The distribution's own programs do it, so nothing of it is kept here. A user who
/// has no password in the end is taken away again: `sudo` would refuse them for good.
pub fn add_user(state: &Path, id: &str, user: &str) -> Result<i32, String> {
    let id = named(state, Some(id))?;
    let command = add_user_line(&user_name(user)?);
    run_here(state, &id, ROOT, command, home(), Vec::new())
}

/// Makes a user as [`add_user`] does, whose password is given and not typed in a terminal, and gives the
/// code that ended with. `user` is a name of [`first_user::is_new_name`].
pub fn add_user_with(state: &Path, id: &str, user: &str, password: &str) -> Result<i32, String> {
    if password.is_empty() || password.contains(['\n', '\r', '\0']) {
        return Err("a password is one line that is not empty".to_owned());
    }
    let typed = format!("{user}:{password}\n");
    let line = add_user_with_line(user);
    said(state, id, ROOT, &line, Some(typed.as_bytes())).map(|(code, _)| code)
}

/// `chpasswd` reads the name and the password. Nothing else gets what is typed, and the line has none of it:
/// every program of the distribution may read the words another one was started with.
fn add_user_with_line(user: &str) -> String {
    format!(
        "shell=/bin/bash; [ -x $shell ] || shell=/bin/sh; \
         useradd -m -s $shell {user} < /dev/null || exit {NAME_NOT_TAKEN}; \
         for group in adm cdrom sudo dip plugdev wheel; do \
         if grep -q \"^$group:\" /etc/group; then usermod -a -G $group {user} < /dev/null; fi; done; \
         chpasswd || {{ userdel -r {user} < /dev/null > /dev/null 2>&1; exit {GIVEN_UP}; }}"
    )
}

fn add_user_line(user: &str) -> String {
    let user = format!("'{}'", user.replace('\'', r"'\''"));
    // `passwd` ignores the signals of its terminal, so Ctrl+C and a closed window end it here: the
    // shell hears them only while it waits for a program that runs beside it.
    // The groups are those a new user has in Ubuntu and Debian, of which `sudo` is the
    // administrators', and `wheel`, which is that elsewhere.
    format!(
        "shell=/bin/bash; [ -x $shell ] || shell=/bin/sh; \
         useradd -m -s $shell {user} || exit {NAME_NOT_TAKEN}; \
         exec 3<&0; asks=; \
         undo() {{ trap '' HUP INT TERM; exec 2>/dev/null; \
         if [ -n \"$asks\" ]; then kill -KILL $asks; wait $asks; echo; fi; \
         userdel -r {user} >/dev/null; exit {GIVEN_UP}; }}; \
         trap undo HUP INT TERM; \
         for group in adm cdrom sudo dip plugdev wheel; do \
         if grep -q \"^$group:\" /etc/group; then usermod -a -G $group {user} || undo; fi; done; \
         until passwd {user} <&3 3<&- & asks=$!; wait $asks; do asks=; \
         printf 'Try again? [y/N] '; read -r again || undo; \
         case $again in [yY]*) ;; *) undo;; esac; done"
    )
}

/// How one distribution is.
struct How {
    id: String,
    state: &'static str,
    problem: String,
    memory: Option<DistributionMemory>,
    /// The disks of the host that it was given.
    disks: Vec<AttachedDisk>,
}

/// How each distribution is, without starting anything.
fn how(state: &Path) -> Result<Vec<How>, String> {
    let told = opener::watch_distributions(state)?.and_then(|mut told| told.next());
    let told = told.unwrap_or_default();
    let on = told
        .iter()
        .any(|one| one.state() == DistributionState::Running);
    let used = if on {
        opener::memory(state)?
    } else {
        Vec::new()
    };
    let installed = install::read_installed(state);
    let one = |id: &String| {
        let known = told.iter().find(|one| one.id == *id);
        How {
            id: id.clone(),
            state: known.map_or("stopped", |one| crate::settings::word(one.state())),
            problem: known.map(|one| one.problem.clone()).unwrap_or_default(),
            memory: used.iter().find(|one| one.id == *id).cloned(),
            disks: known.map(|one| one.disks.clone()).unwrap_or_default(),
        }
    };
    Ok(installed.ids().iter().map(one).collect())
}

/// What `dsl status` says: how DSL is, and each distribution, or `only` one with its desktops. It starts
/// nothing.
pub fn status(state: &Path, only: Option<&str>, as_json: bool) -> Result<String, String> {
    let only = only.map(|id| named(state, Some(id))).transpose()?;
    let now = match Service::connect(state)? {
        Some(mut service) => service.status()?,
        None => None,
    };
    let (word, more) = match now {
        Some(now) => {
            let word = match now.state {
                SessionState::Starting => "starting",
                SessionState::Stopping => "stopping",
                SessionState::Stopped => "stopped",
                _ => "running",
            };
            (word, [now.problem, now.reason].concat())
        }
        None => ("stopped", starting::last_end(state)),
    };
    let mut how = how(state)?;
    // Counting the files of the others would be for nothing.
    how.retain(|one| {
        only.as_deref()
            .is_none_or(|id| kernel_of(&one.id) == kernel_of(id))
    });
    let default = default_id(state);
    let disk = |id: &str| {
        let folder = layout::distribution(state, id);
        disk_use::taken(&folder).map_err(|why| format!("{}: {why}", folder.display()))
    };
    let is_desktop = |one: &&How| desktop_of(&one.id).is_some();
    if as_json {
        let about = |one: &How| -> Result<Value, String> {
            Ok(json!({
                "id": one.id,
                "name": display_name(&one.id),
                "state": one.state,
                "problem": one.problem,
                "default": default.as_ref() == Some(&one.id),
                // None until the first opening set one up.
                "default_user": first_user::shown_settings(state, &one.id).default_user,
                "memory": one.memory.as_ref().map(|used| json!({
                    "private_kb": used.private_kb,
                    "shared_kb": used.shared_kb,
                    "anonymous_kb": used.anonymous_kb,
                    "file_kb": used.file_kb,
                })),
                "disk_bytes": disk(&one.id)?,
                "disks": disks::shown(&one.disks),
            }))
        };
        let mut distributions = Vec::new();
        for one in how.iter().filter(|one| !is_desktop(one)) {
            let its = how.iter().filter(is_desktop);
            let its = its.filter(|desktop| kernel_of(&desktop.id) == one.id);
            let mut distribution = about(one)?;
            distribution["desktops"] = its.map(about).collect::<Result<Vec<_>, _>>()?.into();
            distributions.push(distribution);
        }
        let all: Value = json!({
            "state": word,
            "detail": more,
            "distributions": distributions,
        });
        return Ok(all.to_string());
    }
    let mut lines = vec![word.to_owned()];
    lines.extend(Some(more).filter(|more| !more.is_empty()));
    for one in &how {
        let mark = if default.as_ref() == Some(&one.id) {
            "*"
        } else {
            " "
        };
        let memory = match &one.memory {
            Some(used) => format!(
                "memory {} private and {} shared ({} anonymous, {} of files), ",
                size(used.private_kb << 10),
                size(used.shared_kb << 10),
                size(used.anonymous_kb << 10),
                size(used.file_kb << 10)
            ),
            None => String::new(),
        };
        // One that the user made has no other name than its id.
        let name = Some(display_name(&one.id)).filter(|name| *name != one.id);
        let name = name.map(|name| format!("{name}, ")).unwrap_or_default();
        lines.push(format!(
            "{mark} {:<16} {:<8} {name}{}, {memory}disk {}",
            one.id,
            one.state,
            match first_user::shown_settings(state, &one.id).default_user {
                Some(user) => format!("user {user}"),
                None => "no user yet".to_owned(),
            },
            size(disk(&one.id)?)
        ));
        for given in &one.disks {
            let at = match given.places.is_empty() {
                true => format!("/dev/{}", given.name),
                false => given.places.join(", "),
            };
            lines.push(format!("  {} at {at}", given.disk));
        }
    }
    Ok(lines.join("\n"))
}

fn size(bytes: u64) -> String {
    let mib = bytes as f64 / f64::from(1 << 20);
    if mib < 1024.0 {
        format!("{mib:.1} MiB")
    } else {
        format!("{:.1} GiB", mib / 1024.0)
    }
}

/// The settings of the distribution `id`, a line for each: its value, and whether it was chosen
/// here.
pub fn options(state: &Path, id: &str) -> Result<String, String> {
    let id = named(state, Some(id))?;
    let (chosen, now) = (
        own_settings::chosen(state, &id),
        first_user::shown_settings(state, &id),
    );
    let lines = own_settings::shown().map(|setting| {
        let whose = if chosen.get(setting).is_some() {
            ""
        } else {
            " (not chosen here)"
        };
        let value = now.get(setting).unwrap_or_default();
        format!("{}={value}{whose}", setting.name())
    });
    let features = features::options(state, &id);
    let features = (features.iter()).map(|(name, value, _)| format!("{name}={value}"));
    Ok(lines.chain(features).collect::<Vec<_>>().join("\n"))
}

/// Has the setting `name` of the distribution `id` be `value`, or what it is without a choice for
/// `None`. The default user holds from the next shell on, and the others from the next start.
pub fn set_option(state: &Path, id: &str, name: &str, value: Option<&str>) -> Result<(), String> {
    let id = named(state, Some(id))?;
    if let Some(done) = features::set_option(state, &id, name, value) {
        return done;
    }
    let known = Setting::of_name(name).filter(|one| own_settings::shown().any(|it| it == *one));
    let setting = known.ok_or_else(|| {
        let names: Vec<_> = own_settings::shown().map(Setting::name).collect();
        format!("{name} is no setting; there are {}", names.join(", "))
    })?;
    match (setting, value) {
        (Setting::DefaultUser, Some(user)) => set_default_user(state, &id, user),
        _ => own_settings::choose(state, &id, setting, value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr12_cd_and_the_command_are_told_apart() {
        let parse = |words: &'static [&'static str]| ShellWords::parse(words);
        assert_eq!(parse(&[]), Some(ShellWords::default()));
        assert_eq!(parse(&["--cd", "~"]).unwrap().cd, Some("~"));
        let asked = parse(&["--cd", "/srv", "--", "pwd", "--cd"]).unwrap();
        assert_eq!(asked.cd, Some("/srv"));
        assert_eq!(asked.command, Some(&["pwd", "--cd"][..]));
        assert_eq!(parse(&["--cd"]), None);
        assert_eq!(parse(&["--"]), None);
        assert_eq!(parse(&["pwd"]), None);
    }

    #[test]
    fn l_fr10_the_distribution_and_the_user_are_named_before_the_command() {
        let words = ["-u", "ana", "-d", "b", "--", "id", "-u"];
        let asked = ShellWords::parse(&words).unwrap();
        assert_eq!((asked.distribution, asked.user), (Some("b"), Some("ana")));
        assert_eq!(asked.command, Some(&["id", "-u"][..]));
        assert_eq!(ShellWords::parse(&["-d", "a", "-d", "b"]), None);
        assert_eq!(ShellWords::parse(&["-u"]), None);
    }

    /// The folder of a state with two distributions.
    fn two(name: &str) -> std::path::PathBuf {
        let state = std::env::temp_dir().join(format!("dsl-do-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        for id in ["a", "b"] {
            std::fs::create_dir_all(layout::distribution(&state, id)).unwrap();
        }
        std::fs::write(layout::installed(&state), "a\nb\n").unwrap();
        state
    }

    #[test]
    fn l_fr10_a_shell_of_an_unknown_distribution_starts_nothing_and_shows_the_known() {
        let state = two("unknown");
        let asked = ShellWords::parse(&["-d", "c"]).unwrap();
        let why = shell(&state, &asked).unwrap_err();
        assert!(why.contains("a, b"), "{why}");
        assert!(!layout::ended(&state).exists());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr13_the_status_says_all_are_off_and_starts_nothing() {
        let state = two("status");
        crate::choosing::set_default(&state, "b").unwrap();
        set_default_user(&state, "a", "ana").unwrap();
        let said: Value = serde_json::from_str(&status(&state, None, true).unwrap()).unwrap();
        assert_eq!(said["state"], "stopped");
        let [a, b] = [0, 1].map(|at| said["distributions"][at].clone());
        assert_eq!((&a["id"], &a["state"]), (&json!("a"), &json!("stopped")));
        assert_eq!(
            (&a["default"], &b["default"]),
            (&json!(false), &json!(true))
        );
        assert_eq!(a["default_user"], "ana");
        assert_eq!(b["default_user"], Value::Null);
        assert_eq!(a["memory"], Value::Null);
        assert!(a["disk_bytes"].is_u64());
        let said = status(&state, None, false).unwrap();
        assert!(said.contains("* b") && said.contains("  a"), "{said}");
        // A desktop with a file system of its own is one of its distribution's.
        std::fs::create_dir_all(layout::distribution(&state, "a+zorin-18-core")).unwrap();
        std::fs::write(layout::installed(&state), "a\nb\na+zorin-18-core\n").unwrap();
        let said: Value = serde_json::from_str(&status(&state, None, true).unwrap()).unwrap();
        assert_eq!(said["distributions"].as_array().unwrap().len(), 2);
        let desktops = |at: usize| said["distributions"][at]["desktops"].as_array().unwrap();
        assert_eq!(desktops(0)[0]["id"], "a+zorin-18-core");
        assert!(desktops(1).is_empty());
        let only = status(&state, Some("a"), true).unwrap();
        let only: Value = serde_json::from_str(&only).unwrap();
        assert_eq!(only["distributions"], json!([said["distributions"][0]]));
        // Ending one that is off does nothing.
        stop(&state, Some("a"), false).unwrap();
        stop_all_by_force(&state).unwrap();
        assert!(stop(&state, Some("c"), false).is_err());
        assert!(!layout::ended(&state).exists() && !layout::log(&state).exists());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr2_the_status_has_each_distributions_name() {
        let state = two("names");
        std::fs::create_dir_all(layout::distribution(&state, "ubuntu-26.04")).unwrap();
        std::fs::write(layout::installed(&state), "a\nubuntu-26.04\n").unwrap();
        let said = status(&state, None, false).unwrap();
        let line = |id: &str| said.lines().find(|line| line.contains(id)).unwrap();
        assert!(
            line("ubuntu-26.04").contains(" Ubuntu 26.04 LTS, "),
            "{said}"
        );
        assert!(line("* a").contains("stopped  no user yet"), "{said}");
        assert!(!said.contains("Server"), "{said}");
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr19_the_command_changes_a_setting_of_one_distribution() {
        let state = two("option");
        set_option(&state, "a", "host-name", Some("work")).unwrap();
        assert!(options(&state, "a").unwrap().contains("host-name=work"));
        assert!(!options(&state, "b").unwrap().contains("work"));
        set_option(&state, "a", "host-name", None).unwrap();
        assert!(!options(&state, "a").unwrap().contains("work"));
        let why = set_option(&state, "a", "memory", Some("4GB")).unwrap_err();
        assert!(why.contains("host-name"), "{why}");
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr11_a_users_name_is_one_word_of_the_line_that_makes_them() {
        assert!(user_name("a b").is_err() && user_name("-x").is_err());
        let line = add_user_line("a;b'c");
        let (all, quoted) = (
            line.matches("a;b").count(),
            line.matches(r"'a;b'\''c'").count(),
        );
        assert!(all == quoted && quoted > 0, "{line}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn l_fr11_a_password_that_is_given_is_read_by_chpasswd_alone() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};

        let state = two("given");
        let write = |name: &str, text: &str| {
            let place = state.join(name);
            std::fs::write(&place, format!("#!/bin/sh\n{text}\n")).unwrap();
            std::fs::set_permissions(&place, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        for name in ["useradd", "usermod", "userdel"] {
            write(name, "echo \"$* $(cat)\" > \"$0.told\"");
        }
        let path = format!("{}:{}", state.display(), std::env::var("PATH").unwrap());
        let run = || {
            let mut started = Command::new("/bin/sh")
                .args(["-c", &add_user_with_line("ana")])
                .env("PATH", &path)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let mut typed = started.stdin.take().unwrap();
            typed.write_all(b"ana:a pass:word\n").unwrap();
            drop(typed);
            started.wait().unwrap().code()
        };
        let told = |name: &str| std::fs::read_to_string(state.join(format!("{name}.told")));
        write("chpasswd", "cat > \"$0.told\"");
        assert_eq!(run(), Some(0));
        assert_eq!(told("chpasswd").unwrap(), "ana:a pass:word\n");
        assert_eq!(told("useradd").unwrap(), "-m -s /bin/bash ana \n");
        assert!(told("userdel").is_err());
        write("chpasswd", "exit 1");
        assert_eq!(run(), Some(GIVEN_UP));
        assert_eq!(told("userdel").unwrap(), "-r ana \n");
        std::fs::remove_dir_all(state).unwrap();
    }

    /// The line with programs of the test's in place of the distribution's. Its `passwd` ignores
    /// the terminal's signals, as the real one does, and ends once it read a line.
    #[cfg(target_os = "linux")]
    #[test]
    fn l_fr11_ctrl_c_at_the_password_gives_up_and_takes_the_user_away() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};

        let state = two("give-up");
        let write = |name: &str, text: &str| {
            let place = state.join(name);
            std::fs::write(&place, format!("#!/bin/sh\n{text}\n")).unwrap();
            std::fs::set_permissions(&place, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        for name in ["useradd", "usermod", "userdel"] {
            write(name, "echo \"$*\" > \"$0.told\"");
        }
        write("passwd", "trap '' HUP INT TERM; echo asks; read -r typed");
        let path = format!("{}:{}", state.display(), std::env::var("PATH").unwrap());
        let start = || {
            let mut started = Command::new("/bin/sh")
                .args(["-c", &add_user_line("ana")])
                .env("PATH", &path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut said = BufReader::new(started.stdout.take().unwrap());
            let mut line = String::new();
            said.read_line(&mut line).unwrap();
            assert_eq!(line, "asks\n");
            (started, said)
        };
        let taken_away = state.join("userdel.told");

        let (mut started, said) = start();
        let mut keys = started.stdin.take().unwrap();
        keys.write_all(b"a password\n").unwrap();
        assert_eq!(started.wait().unwrap().code(), Some(0));
        assert!(!taken_away.exists());
        drop(said);

        let (mut started, _said) = start();
        // SAFETY: a signal to a child that was not waited for.
        unsafe { libc::kill(started.id() as libc::pid_t, libc::SIGINT) };
        // Nothing was typed, and the input stays open until the program ended.
        let keys = started.stdin.take();
        assert_eq!(started.wait().unwrap().code(), Some(GIVEN_UP));
        drop(keys);
        assert_eq!(std::fs::read_to_string(taken_away).unwrap(), "-r ana\n");
        std::fs::remove_dir_all(state).unwrap();
    }
}
