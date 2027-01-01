//! The settings of one distribution: what each is called, what it may be, and which value counts.
//!
//! A value comes from two places. The user chooses one on the host, in the settings app or with
//! the `dsl` command. The distribution's `/etc/wsl.conf` gives a first value for what was not
//! chosen there. The file is the guest's, so it is not trusted: it decides what is the guest's own,
//! and of what opens the host to the guest it can only turn something off ([`effective`]).

use crate::types::Settings;

/// Where a distribution has its file.
pub const FILE: &str = "/etc/wsl.conf";

/// The most bytes of that file that are read.
pub const MOST: usize = 64 << 10;

/// Who a distribution's user is until another is set.
pub const ROOT: &str = "root";

/// One setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Setting {
    DefaultUser,
    BootCommand,
    HostName,
    HostsFile,
    ResolvConf,
    TimeZone,
    Drives,
    WindowsPrograms,
    WindowsPath,
    CudaRuntime,
    Proxy,
}

use Setting::*;

impl Setting {
    pub const ALL: [Setting; 11] = [
        DefaultUser,
        BootCommand,
        HostName,
        HostsFile,
        ResolvConf,
        TimeZone,
        Drives,
        WindowsPrograms,
        WindowsPath,
        CudaRuntime,
        Proxy,
    ];

    /// What the `dsl` command, the settings app and the file on the host call it.
    pub fn name(self) -> &'static str {
        match self {
            DefaultUser => "default-user",
            BootCommand => "boot-command",
            HostName => "host-name",
            HostsFile => "hosts-file",
            ResolvConf => "resolv-conf",
            TimeZone => "time-zone",
            Drives => "drives",
            WindowsPrograms => "windows-programs",
            WindowsPath => "windows-path",
            CudaRuntime => "cuda-runtime",
            Proxy => "proxy",
        }
    }

    pub fn of_name(name: &str) -> Option<Setting> {
        Setting::ALL.into_iter().find(|one| one.name() == name)
    }

    /// Its section and its key in `/etc/wsl.conf`.
    fn in_file(self) -> (&'static str, &'static str) {
        match self {
            DefaultUser => ("user", "default"),
            BootCommand => ("boot", "command"),
            HostName => ("network", "hostname"),
            HostsFile => ("network", "generateHosts"),
            ResolvConf => ("network", "generateResolvConf"),
            TimeZone => ("time", "useWindowsTimezone"),
            Drives => ("automount", "enabled"),
            WindowsPrograms => ("interop", "enabled"),
            WindowsPath => ("interop", "appendWindowsPath"),
            // WSL has the section, and nothing like it in there.
            CudaRuntime => ("gpu", "cudaRuntime"),
            // WSL has it in the file of the host's, for all of its distributions.
            Proxy => ("network", "autoProxy"),
        }
    }

    /// Whether it is on or off, and no text.
    pub fn is_switch(self) -> bool {
        !matches!(self, DefaultUser | BootCommand | HostName)
    }
}

fn switch(value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "true" | "1" => Ok(true),
        "off" | "false" | "0" => Ok(false),
        _ => Err("it is on or off".to_owned()),
    }
}

/// A user's name as a distribution may have it.
pub fn user_name(name: &str) -> Result<String, String> {
    let odd = |c: char| c.is_control() || c.is_whitespace() || [':', '/', ','].contains(&c);
    if name.is_empty() || name.len() > 256 || name.starts_with('-') || name.contains(odd) {
        return Err(format!("{name:?} is no user's name"));
    }
    Ok(name.to_owned())
}

/// A name the kernel and the programs that read it take for a computer's.
fn host_name(name: &str) -> Result<String, String> {
    let label = |label: &str| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && (label.bytes()).all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    if name.len() > 64 || !name.split('.').all(label) {
        return Err(format!("{name:?} is no computer's name"));
    }
    Ok(name.to_owned())
}

fn command(line: &str) -> Result<String, String> {
    if line.len() > 8192 || line.contains(char::is_control) {
        return Err("it is one line of at most 8192 bytes".to_owned());
    }
    Ok(line.to_owned())
}

impl Settings {
    /// Gives `setting` the value `value` says. An error says why it cannot have it, and changes
    /// nothing.
    pub fn set(&mut self, setting: Setting, value: &str) -> Result<(), String> {
        match setting {
            DefaultUser => self.default_user = Some(user_name(value)?),
            BootCommand => self.boot_command = Some(command(value)?),
            HostName => self.host_name = Some(host_name(value)?),
            HostsFile => self.hosts_file = Some(switch(value)?),
            ResolvConf => self.resolv_conf = Some(switch(value)?),
            TimeZone => self.time_zone = Some(switch(value)?),
            Drives => self.drives = Some(switch(value)?),
            WindowsPrograms => self.windows_programs = Some(switch(value)?),
            WindowsPath => self.windows_path = Some(switch(value)?),
            CudaRuntime => self.cuda_runtime = Some(switch(value)?),
            Proxy => self.proxy = Some(switch(value)?),
        }
        Ok(())
    }

    /// The value of `setting`, as [`Settings::set`] takes it.
    pub fn get(&self, setting: Setting) -> Option<&str> {
        let word = |on: Option<bool>| on.map(|on| if on { "on" } else { "off" });
        match setting {
            DefaultUser => self.default_user.as_deref(),
            BootCommand => self.boot_command.as_deref(),
            HostName => self.host_name.as_deref(),
            HostsFile => word(self.hosts_file),
            ResolvConf => word(self.resolv_conf),
            TimeZone => word(self.time_zone),
            Drives => word(self.drives),
            WindowsPrograms => word(self.windows_programs),
            WindowsPath => word(self.windows_path),
            CudaRuntime => word(self.cuda_runtime),
            Proxy => word(self.proxy),
        }
    }

    /// The values of these that are allowed: what another program sent is not trusted to be.
    pub fn checked(&self) -> Settings {
        let mut checked = Settings::default();
        for setting in Setting::ALL {
            if let Some(value) = self.get(setting) {
                let _ = checked.set(setting, value);
            }
        }
        checked
    }
}

/// What joins the names of a distribution and of a desktop of it that has a file system of its own.
pub const JOINS: char = '+';

/// Whether the system `id` is such a desktop, which runs on the kernel of its distribution.
pub fn is_desktop(id: &str) -> bool {
    id.contains(JOINS)
}

/// The host name of the distribution `id` with these settings: without one the computer it runs on
/// names it, as `host` says, which every distribution there then has, as in WSL. Where `host` says
/// none that can be one, its id names it, whose dots would part it as a domain's. A desktop's id
/// has a `+`, which no name of a host has.
pub fn host_name_of(id: &str, settings: &Settings, host: Option<&str>) -> String {
    let host = || host.and_then(|name| host_name(name).ok());
    (settings.host_name.clone())
        .or_else(host)
        .unwrap_or_else(|| id.replace(['.', JOINS], "-"))
}

/// What the host's SSH calls the system `id`: a `+` stands for something else in the names that editors make
/// of it.
pub fn ssh_name(id: &str) -> String {
    format!("{}.dsl", id.replace(JOINS, "."))
}

/// `settings` of a desktop with files of its own, which is added to a distribution: one that was
/// given no name has `distribution`, the name that was set for that one, if one was.
pub fn with_name_of(mut settings: Settings, distribution: Option<&str>) -> Settings {
    let named = || distribution.and_then(|name| host_name(name).ok());
    settings.host_name = settings.host_name.take().or_else(named);
    settings
}

/// The values a distribution runs with, of what the user chose on the host and what its own file
/// says. Every one but `host_name` has a value: without one the computer names it
/// ([`host_name_of`]).
pub fn effective(chosen: &Settings, first: &Settings, sandbox: bool) -> Settings {
    let text = |chosen: &Option<String>, first: &Option<String>| {
        let set = |text: &&String| !text.is_empty();
        let chosen = chosen.as_ref();
        // One that was chosen to be empty is not the file's.
        let value = chosen.or(first.as_ref().filter(set));
        value.cloned()
    };
    let own = |chosen: Option<bool>, first: Option<bool>| Some(chosen.or(first).unwrap_or(true));
    // The file turns it off, and never on.
    let opens = |chosen: Option<bool>, first: Option<bool>| {
        chosen.unwrap_or(!sandbox && first != Some(false))
    };
    let programs = !sandbox && opens(chosen.windows_programs, first.windows_programs);
    let user = text(&chosen.default_user, &first.default_user);
    Settings {
        default_user: Some(user.unwrap_or_else(|| ROOT.to_owned())),
        boot_command: Some(text(&chosen.boot_command, &first.boot_command).unwrap_or_default()),
        host_name: text(&chosen.host_name, &first.host_name),
        hosts_file: own(chosen.hosts_file, first.hosts_file),
        resolv_conf: own(chosen.resolv_conf, first.resolv_conf),
        time_zone: own(chosen.time_zone, first.time_zone),
        drives: Some(opens(chosen.drives, first.drives)),
        windows_programs: Some(programs),
        windows_path: Some(programs && opens(chosen.windows_path, first.windows_path)),
        cuda_runtime: own(chosen.cuda_runtime, first.cuda_runtime),
        proxy: own(chosen.proxy, first.proxy),
    }
}

/// What `text`, a distribution's `/etc/wsl.conf`, says, and what is wrong with the rest of it: a
/// line for each setting that DSL does not have or whose value it cannot take.
pub fn read(text: &str) -> (Settings, Vec<String>) {
    let (mut settings, mut wrong) = (Settings::default(), Vec::new());
    for line in lines(text) {
        let (section, key, value) = match line {
            Ok(line) => line,
            Err(why) => {
                wrong.push(why);
                continue;
            }
        };
        let name = shown(&format!("{section}.{key}"));
        let known = Setting::ALL.into_iter().find(|one| {
            let (of, called) = one.in_file();
            of.eq_ignore_ascii_case(&section) && called.eq_ignore_ascii_case(&key)
        });
        match known {
            None => wrong.push(format!("{name} is not a setting of DSL's")),
            // As a value that is not there.
            Some(_) if value.is_empty() => {}
            Some(setting) => {
                if let Err(why) = settings.set(setting, &value) {
                    wrong.push(format!("{name} is not taken: {why}"));
                }
            }
        }
    }
    (settings, wrong)
}

/// The settings in a file such as `/etc/wsl.conf`: the section, the key and the value of each, or what is
/// wrong with a line.
pub fn lines(text: &str) -> Vec<Result<(String, String, String), String>> {
    let (mut all, mut section) = (Vec::new(), String::new());
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
            section = name.0.trim().to_owned();
            continue;
        }
        all.push(match line.split_once('=') {
            Some((key, value)) => Ok((section.clone(), key.trim().to_owned(), plain(value))),
            None => Err(format!("{} is no setting", shown(line))),
        });
    }
    all
}

/// A name of the guest's as a line of the log may have it.
fn shown(name: &str) -> String {
    name.chars()
        .take(100)
        .collect::<String>()
        .escape_debug()
        .collect()
}

/// A value without the quotes around parts of it and the comment after it, both of which a
/// backslash takes the meaning from.
fn plain(value: &str) -> String {
    let (mut plain, mut quoted) = (String::new(), false);
    // The length up to the last character that a blank at the end does not count with.
    let mut kept = 0;
    let mut letters = value.trim().chars();
    while let Some(letter) = letters.next() {
        match letter {
            '"' => quoted = !quoted,
            '#' if !quoted => break,
            '\\' => match letters.next() {
                Some(next @ ('"' | '#' | '\\')) => plain.push(next),
                next => {
                    plain.push('\\');
                    plain.extend(next);
                }
            },
            letter => plain.push(letter),
        }
        if quoted || !letter.is_whitespace() {
            kept = plain.len();
        }
    }
    plain.truncate(kept);
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(values: &[(Setting, &str)]) -> Settings {
        let mut settings = Settings::default();
        for (setting, value) in values {
            settings.set(*setting, value).unwrap();
        }
        settings
    }

    #[test]
    fn l_fr19_the_distributions_own_file_gives_the_first_values() {
        let text = "# mine\n[user]\ndefault = ana # me\n\n[Network]\nhostName=\"work.box\"\n\
                    generatehosts = FALSE\n[boot]\ncommand = \"echo \\\"a # b\\\"\"\n\
                    [automount]\nenabled=false\n[interop]\nenabled = true\n";
        let (first, wrong) = read(text);
        assert_eq!(wrong, Vec::<String>::new());
        assert_eq!(
            first,
            of(&[
                (DefaultUser, "ana"),
                (HostName, "work.box"),
                (HostsFile, "off"),
                (BootCommand, "echo \"a # b\""),
                (Drives, "off"),
                (WindowsPrograms, "on"),
            ])
        );
        let runs = effective(&Settings::default(), &first, false);
        assert_eq!(runs.default_user.as_deref(), Some("ana"));
        assert_eq!(runs.drives, Some(false));
        // What the user chose on the host wins, whichever way.
        let chosen = of(&[(DefaultUser, "root"), (Drives, "on"), (HostsFile, "on")]);
        let runs = effective(&chosen, &first, false);
        assert_eq!(runs.default_user.as_deref(), Some("root"));
        assert_eq!((runs.drives, runs.hosts_file), (Some(true), Some(true)));
    }

    #[test]
    fn l_fr19_a_distribution_has_the_hosts_time_zone_unless_it_says_otherwise() {
        let runs = |chosen: &Settings, first: &Settings| effective(chosen, first, false).time_zone;
        let nothing = Settings::default();
        assert_eq!(runs(&nothing, &nothing), Some(true));
        let (first, wrong) = read("[time]\nuseWindowsTimezone=false\n");
        assert_eq!((wrong.len(), runs(&nothing, &first)), (0, Some(false)));
        assert_eq!(runs(&of(&[(TimeZone, "on")]), &first), Some(true));
    }

    #[test]
    fn lfr8_the_hosts_cuda_runtime_is_a_programs_unless_someone_says_otherwise() {
        let runs = |chosen: &Settings, first: &Settings| effective(chosen, first, false);
        let nothing = Settings::default();
        assert_eq!(runs(&nothing, &nothing).cuda_runtime, Some(true));
        let (first, wrong) = read("[gpu]\ncudaRuntime=false\n");
        assert_eq!(wrong.len(), 0);
        assert_eq!(runs(&nothing, &first).cuda_runtime, Some(false));
        let chosen = of(&[(CudaRuntime, "on")]);
        assert_eq!(runs(&chosen, &first).cuda_runtime, Some(true));
    }

    #[test]
    fn l_fr27_a_distribution_goes_by_the_hosts_proxy_unless_it_says_otherwise() {
        let runs = |chosen: &Settings, first: &Settings| effective(chosen, first, false).proxy;
        let nothing = Settings::default();
        assert_eq!(runs(&nothing, &nothing), Some(true));
        let (first, wrong) = read("[network]\nautoProxy=false\n");
        assert_eq!((wrong.len(), runs(&nothing, &first)), (0, Some(false)));
        assert_eq!(runs(&of(&[(Proxy, "on")]), &first), Some(true));
        assert_eq!(runs(&of(&[(Proxy, "off")]), &nothing), Some(false));
    }

    #[test]
    fn l_fr19_a_file_of_the_guests_never_opens_the_host() {
        let all = "[automount]\nenabled=true\n[interop]\nenabled=true\nappendWindowsPath=true\n";
        let (file, _) = read(all);
        // Off on the host stays off.
        let off = of(&[(Drives, "off"), (WindowsPrograms, "off")]);
        let runs = effective(&off, &file, false);
        assert_eq!(runs.drives, Some(false));
        assert_eq!(runs.windows_programs, Some(false));
        assert_eq!(runs.windows_path, Some(false));
        // A sandbox starts with everything off, and there Windows programs have no way on.
        let runs = effective(&Settings::default(), &file, true);
        assert_eq!(
            (runs.drives, runs.windows_programs),
            (Some(false), Some(false))
        );
        let on = of(&[(Drives, "on"), (WindowsPrograms, "on"), (WindowsPath, "on")]);
        let runs = effective(&on, &file, true);
        assert_eq!(runs.drives, Some(true));
        assert_eq!(runs.windows_programs, Some(false));
        assert_eq!(runs.windows_path, Some(false));
    }

    #[test]
    fn l_fr19_what_is_wrong_in_a_file_is_named_and_the_rest_counts() {
        let text = "[user]\ndefault=a b\n[wsl2]\nmemory=4GB\n[network]\nhostname=-x-\n\
                    generateResolvConf=perhaps\ngenerateHosts=false\nodd\x1b[2J\n[boot]\nsystemd=true\n";
        let (first, wrong) = read(text);
        assert_eq!(first, of(&[(HostsFile, "off")]));
        for name in [
            "user.default",
            "wsl2.memory",
            "network.hostname",
            "network.generateResolvConf",
            "odd",
            "boot.systemd",
        ] {
            assert!(wrong.iter().any(|line| line.starts_with(name)), "{name}");
        }
        assert_eq!(wrong.len(), 6);
        assert!(wrong.iter().all(|line| !line.contains(char::is_control)));
    }

    #[test]
    fn l_fr19_a_distribution_is_called_as_the_computer_unless_a_name_was_chosen() {
        let none = Settings::default();
        for id in ["ubuntu-26.04", "zorin+18"] {
            assert_eq!(host_name_of(id, &none, Some("ANA-PC")), "ANA-PC");
        }
        let chosen = of(&[(HostName, "work")]);
        assert_eq!(host_name_of("a-1.2", &chosen, Some("ANA-PC")), "work");
        // Without a name of the computer's that can be one, the id names it.
        for host in [None, Some(""), Some("a b")] {
            assert_eq!(host_name_of("a+1.2", &none, host), "a-1-2");
        }
    }

    #[test]
    fn l_fr19_a_desktop_has_the_name_of_its_distribution_unless_it_was_given_one() {
        let named = |own: Settings, of| with_name_of(own, of).host_name;
        let none = Settings::default;
        assert_eq!(named(none(), Some("work")).as_deref(), Some("work"));
        let own = of(&[(HostName, "play")]);
        assert_eq!(named(own, Some("work")).as_deref(), Some("play"));
        // Without one there, the computer's names both.
        assert_eq!(named(none(), None), None);
        assert_eq!(named(none(), Some("a b")), None);
    }

    #[test]
    fn l_fr19_a_value_that_another_program_sent_is_checked() {
        let sent = Settings {
            default_user: Some("a:b".into()),
            host_name: Some("a/b".into()),
            boot_command: Some("a\nb".into()),
            drives: Some(false),
            ..Settings::default()
        };
        assert_eq!(sent.checked(), of(&[(Drives, "off")]));
    }
}
