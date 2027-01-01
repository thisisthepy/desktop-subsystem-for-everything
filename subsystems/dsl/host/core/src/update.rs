//! `dsl update`: finds the newest DSL, checks that the project made it, and has the host install
//! it as the user would by hand, with the administrator's approval the host asks for.
//!
//! The project signs a list for each release channel and kind of setup file, which names the
//! newest DSL, its setup file and that file's SHA-256. Reading and checking them, and the
//! download, are the core's ([`dsx_api::update`]). Nothing of a list is read before its signature
//! is checked, and no file is opened that is not the one of the list. Where the lists are and who
//! may sign them is part of the program, so nobody but the computer's administrator can change
//! it. A build that was given neither does not update itself.
//!
//! An update replaces DSL's programs, the kernel and the guest's first files. A distribution's
//! disks are not touched.

use std::fs::File;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use dsx_api::update::download::{download_checked, DownloadFailure, Expected, Fetch};
use dsx_api::update::parse_key;
use dsx_api::update::program::{
    decide, ProgramDecision, ProgramError, ProgramManifest, ReleaseChannel,
};
use dsx_api::update::program_lists::ProgramLists;
use ed25519_dalek::VerifyingKey;

use crate::fetch::web;
use crate::install::sum_of;
use crate::starting::Service;
use crate::{layout, versions};
use dsx_files::lock::Lock;

#[cfg(windows)]
#[path = "update.mingw.rs"]
mod host;
#[cfg(unix)]
#[path = "update.native.rs"]
mod host;

/// DSL's name in the core's messages.
const PRODUCT: &str = "DSL";

/// What the address of every list begins with; the list's name follows it.
const LISTS: Option<&str> = option_env!("DSL_UPDATE_LISTS");
/// Ed25519 public keys in hexadecimal, a space between two, any of which may sign the lists.
const KEYS: Option<&str> = option_env!("DSL_UPDATE_KEYS");
/// The channel this build was published on. Without it the version says it.
const CHANNEL: Option<&str> = option_env!("DSL_UPDATE_CHANNEL");

/// Where people find the releases.
const RELEASES: &str = "https://github.com/thisisthepy/desktop-subsystem-for-everything/releases";

/// The longest list or signature that is read. A list names one file, so a longer one is none.
const LONGEST_LIST: usize = 64 << 10;

const USAGE: &str = "usage: dsl update [--check [--json] | --stop]";

/// Where a newer DSL is looked for.
struct Source {
    channel: ReleaseChannel,
    stable: String,
    prerelease: String,
    keys: Vec<VerifyingKey>,
}

impl Source {
    /// Of this program, for this computer.
    fn own() -> Result<Source, String> {
        Source::of(LISTS, KEYS, CHANNEL)
    }

    /// Of a build that was given these. One without lists, or without the key they are signed with,
    /// cannot know whether there is a newer DSL, and says that and where the releases are.
    fn of(
        lists: Option<&str>,
        keys: Option<&str>,
        channel: Option<&str>,
    ) -> Result<Source, String> {
        let (Some(lists), Some(keys)) = (set(lists), set(keys)) else {
            let why = format!(
                "this build of DSL names no list of releases, so it cannot say whether there is a \
                 newer one; {RELEASES} has them, and your distributions stay when you install one"
            );
            return Err(ProgramError::Off(why).text(PRODUCT));
        };
        let channel = match set(channel) {
            Some(channel) => ReleaseChannel::parse(channel)?,
            None => ReleaseChannel::of_version(versions::DSL),
        };
        let keys: Result<_, _> = keys.split_whitespace().map(parse_key).collect();
        let kind = host::setup_kind();
        let list = |channel| list_name(lists, channel, kind);
        Ok(Source {
            channel,
            stable: list(ReleaseChannel::Stable),
            prerelease: list(ReleaseChannel::Prerelease),
            keys: keys.map_err(|why| why.to_string())?,
        })
    }

    /// The release that is newer than `running`; `None` when there is none.
    fn newer(
        &self,
        running: &str,
        fetch: &dyn Fetch,
    ) -> Result<Option<ProgramManifest>, ProgramError> {
        let lists = ProgramLists {
            product: PRODUCT,
            stable: Some(&self.stable),
            prerelease: Some(&self.prerelease),
            keys: &self.keys,
        };
        let mut unread = Vec::new();
        let (_, list) = lists.newest(self.channel, &Short(fetch), &mut |_, url, problem| {
            let why = ProgramError::from(problem.clone()).text(PRODUCT);
            unread.push(format!("{url}: {why}"));
        })?;
        // The other list was read. When none was, the error says why.
        for why in unread {
            eprintln!("dsl: {why}");
        }
        Ok(match decide(PRODUCT, running, &list)? {
            ProgramDecision::Install(_) => Some(list),
            ProgramDecision::NotNewer(_) => None,
        })
    }
}

/// The list of the releases of `channel` for setup files of `kind`, as the release workflow names it:
/// with the channel's name, and not as it is shown to people.
fn list_name(lists: &str, channel: ReleaseChannel, kind: &str) -> String {
    format!("{lists}program-{}-{kind}.json", channel.as_str())
}

/// A value of the build; an empty one, as a script gives for what it does not have, is none.
fn set(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

/// Fetches lists: a server that never ends one does not fill the memory.
struct Short<'a>(&'a dyn Fetch);

impl Fetch for Short<'_> {
    fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
        struct Bounded<'a>(&'a mut dyn Write, usize);
        impl Write for Bounded<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.1 = self
                    .1
                    .checked_sub(bytes.len())
                    .ok_or_else(|| io::Error::other(format!("longer than {LONGEST_LIST} bytes")))?;
                self.0.write_all(bytes)?;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                self.0.flush()
            }
        }
        self.0.fetch(url, &mut Bounded(out, LONGEST_LIST))
    }
}

/// A setup file that is the one of the list.
struct Setup {
    path: PathBuf,
    /// SHA-256 in lower-case hexadecimal.
    #[cfg_attr(windows, allow(dead_code))]
    sha256: String,
    /// Keeps the file as it was checked: on Windows nobody can write to it or replace it while
    /// this is open. On the other hosts the administrator's program checks its own copy.
    _held: File,
}

/// Downloads the setup file of `list` into `folder`, which it empties before.
fn download(
    folder: &Path,
    list: &ProgramManifest,
    fetch: &dyn Fetch,
) -> Result<Setup, ProgramError> {
    let at = |why: io::Error| ProgramError::Store(format!("{}: {why}", folder.display()));
    empty(folder).map_err(at)?;
    layout::make_folder(folder).map_err(at)?;
    let name = list.setup.file_name().ok_or_else(|| {
        ProgramError::BadList(format!("{} ends in no file's name", list.setup.url))
    })?;
    let path = folder.join(name);
    let expected = Expected {
        name,
        url: &list.setup.url,
        size: list.setup.size,
        sha256: &list.setup.sha256,
        list: "program list",
    };
    let checked = || {
        download_checked(&expected, &path, fetch, &mut |_| {}).map_err(|why| match why {
            DownloadFailure::Download(why) => ProgramError::Download(why),
            DownloadFailure::Store(why) => ProgramError::Store(why),
        })?;
        // Between its last byte and here another program could have changed it.
        let held = host::hold(&path).map_err(at)?;
        let sha256 = sum_of(&path).map_err(at)?;
        if !sha256.eq_ignore_ascii_case(list.setup.sha256.trim()) {
            let why = format!("{} changed after it was downloaded", path.display());
            return Err(ProgramError::Download(why));
        }
        Ok(Setup {
            path: path.clone(),
            sha256,
            _held: held,
        })
    };
    checked().inspect_err(|_| {
        let _ = empty(folder);
    })
}

fn empty(folder: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(folder) {
        Err(why) if why.kind() != io::ErrorKind::NotFound => Err(why),
        _ => Ok(()),
    }
}

/// Removes the setup file of an update that is over. One that still runs keeps it.
pub fn clean(state: &Path) {
    let folder = layout::update(state);
    if folder.is_dir() {
        if let Ok(Some(_alone)) = Lock::take(&layout::updating(state)) {
            let _ = empty(&folder);
        }
    }
}

/// `dsl update`, with the words after it.
pub fn run(state: &Path, words: &[&str]) -> Result<(), String> {
    let running = versions::DSL;
    let newer = || {
        let newer = Source::own()?.newer(running, &web());
        newer.map_err(|why| why.text(PRODUCT))
    };
    match words {
        ["--check"] => {
            match newer()? {
                Some(list) => println!(
                    "DSL {} is available, and {running} is installed; `dsl update` installs it",
                    list.version
                ),
                None => println!("DSL {running} is the newest"),
            }
            Ok(())
        }
        ["--check", "--json"] => {
            let newest = newer()?.map(|list| list.version);
            // Whoever installs it is asked first when it shuts something down.
            let stops = newest.is_some() && Runs::now(state).any();
            let answer = serde_json::json!({ "version": running, "newer": newest, "stops": stops });
            println!("{answer}");
            Ok(())
        }
        [] | ["--stop"] => {
            layout::make_folder(state).map_err(|why| format!("{}: {why}", state.display()))?;
            let path = layout::updating(state);
            let _alone = Lock::take(&path)
                .map_err(|why| format!("{}: {why}", path.display()))?
                .ok_or("another `dsl` is updating DSL")?;
            match newer()? {
                Some(list) => install(state, &list, !words.is_empty()),
                None => {
                    println!("DSL {running} is the newest");
                    Ok(())
                }
            }
        }
        _ => Err(USAGE.to_owned()),
    }
}

/// Downloads what `list` names and has the host install it.
fn install(state: &Path, list: &ProgramManifest, may_stop: bool) -> Result<(), String> {
    let mut consent = Consent {
        given: may_stop,
        runs: &|| Runs::now(state),
        ask: &ask,
    };
    // Before the download, so that nobody waits for it to be asked.
    consent.stop()?;
    eprintln!("dsl: downloading DSL {}", list.version);
    let folder = layout::update(state);
    let setup = download(&folder, list, &web()).map_err(|why| why.text(PRODUCT))?;
    // DSL may have been started meanwhile.
    let done = consent
        .stop()
        .and_then(|()| host::install(&setup, state, &list.version));
    if done.is_err() || host::ENDS_FIRST {
        drop(setup);
        let _ = empty(&folder);
    }
    done
}

/// The program that runs while a user's distributions do.
const SERVICE: &str = if cfg!(windows) {
    "dsl-hostd.exe"
} else {
    "dsl-hostd"
};

/// Whose distributions run. An update replaces the programs of every user of the computer, so it shuts
/// them all down.
#[derive(Clone, Copy)]
struct Runs {
    own: bool,
    others: bool,
}

impl Runs {
    fn now(state: &Path) -> Runs {
        // A service that does not understand this program runs as well.
        let own = Service::connect(state).map_or(true, |service| service.is_some());
        let all = dsx_setup::running::count(SERVICE).unwrap_or_else(|why| {
            eprintln!("dsl: whether another user's distributions run is not known: {why}");
            0
        });
        let others = all > usize::from(own);
        Runs { own, others }
    }

    fn any(self) -> bool {
        self.own || self.others
    }

    /// Who they are, for a sentence that goes on with what they do.
    fn whose(self) -> &'static str {
        match (self.own, self.others) {
            (true, true) => "Your distributions and those of another user of this computer",
            (false, true) => "Distributions of another user of this computer",
            _ => "Your distributions",
        }
    }
}

/// Whether the distributions that run may be shut down, which only the user says.
struct Consent<'a> {
    given: bool,
    runs: &'a dyn Fn() -> Runs,
    /// Asks the user; `None` when nobody is there to answer.
    ask: &'a dyn Fn(&str) -> Result<Option<bool>, String>,
}

impl Consent<'_> {
    /// Setup shuts them down itself, once the administrator approved it, so nothing is shut down
    /// here.
    fn stop(&mut self) -> Result<(), String> {
        if self.given {
            return Ok(());
        }
        let runs = (self.runs)();
        if !runs.any() {
            return Ok(());
        }
        let whose = runs.whose();
        match (self.ask)(&format!(
            "{whose} run. Shut them down and update DSL? [y/N] "
        ))? {
            Some(true) => {
                self.given = true;
                Ok(())
            }
            Some(false) => Err("DSL was not updated, and the distributions run on".to_owned()),
            None => Err(format!(
                "{whose} run, and an update shuts them down: `dsl update --stop`"
            )),
        }
    }
}

/// Asks the user in this terminal; `None` when nobody is there to answer.
pub(crate) fn ask(question: &str) -> Result<Option<bool>, String> {
    let input = io::stdin();
    if !input.is_terminal() || !io::stderr().is_terminal() {
        return Ok(None);
    }
    eprint!("{question}");
    let _ = io::stderr().flush();
    let mut answer = String::new();
    let read = input.lock().read_line(&mut answer);
    read.map_err(|why| why.to_string())?;
    let answer = answer.trim();
    Ok(Some(
        answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"),
    ))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashMap;

    use dsx_api::update::program::{SetupFile, FORMAT};
    use dsx_api::update::to_hex;
    use ed25519_dalek::{Signer, SigningKey};
    use sha2::{Digest, Sha256};

    use super::*;

    const LIST: &str = "https://dsl.invalid/program-prerelease.json";
    const SETUP: &str = "https://dsl.invalid/v0.2.0/setup-0.2.0.exe";

    struct Server(HashMap<String, Vec<u8>>);

    impl Fetch for Server {
        fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
            let body = self.0.get(url).ok_or("404")?;
            out.write_all(body).map_err(|why| why.to_string())?;
            Ok(body.len() as u64)
        }
    }

    /// A server with DSL 0.2.0, whose list `signer` signed.
    fn server(signer: &SigningKey, setup: &[u8]) -> Server {
        let list = ProgramManifest {
            format: FORMAT,
            version: "0.2.0".into(),
            setup: SetupFile {
                url: SETUP.into(),
                size: setup.len() as u64,
                sha256: to_hex(&Sha256::digest(setup)),
            },
        };
        let list = serde_json::to_vec(&list).unwrap();
        let signature = to_hex(&signer.sign(&list).to_bytes());
        Server(HashMap::from([
            (LIST.to_owned(), list),
            (format!("{LIST}.sig"), signature.into_bytes()),
            (SETUP.to_owned(), setup.to_vec()),
        ]))
    }

    fn source(key: &SigningKey) -> Source {
        Source {
            channel: ReleaseChannel::Prerelease,
            stable: "https://dsl.invalid/program-stable.json".into(),
            prerelease: LIST.into(),
            keys: vec![key.verifying_key()],
        }
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dsl-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder
    }

    #[test]
    fn l_fr17_the_lists_have_the_names_a_release_gives_them() {
        let name = |channel| list_name("https://dsl.invalid/", channel, "windows-x64");
        assert_eq!(
            name(ReleaseChannel::Prerelease),
            "https://dsl.invalid/program-prerelease-windows-x64.json"
        );
        assert_eq!(
            name(ReleaseChannel::Stable),
            "https://dsl.invalid/program-stable-windows-x64.json"
        );
    }

    #[test]
    fn l_fr17_a_build_without_the_key_never_says_that_it_is_the_newest() {
        let key = to_hex(SigningKey::from_bytes(&[3; 32]).verifying_key().as_bytes());
        let lists = "https://dsl.invalid/";
        // A script gives an empty value for what it does not have.
        for (lists, keys) in [
            (None, None),
            (Some(""), Some("")),
            (Some(lists), None),
            (Some(lists), Some("")),
            (None, Some(&*key)),
        ] {
            let said = Source::of(lists, keys, None).err().unwrap();
            assert!(said.contains("does not update itself"), "{said}");
            assert!(said.contains(RELEASES), "{said}");
        }
        let source = Source::of(Some(lists), Some(&key), Some("prerelease")).unwrap();
        assert_eq!(source.channel, ReleaseChannel::Prerelease);
        assert!(source.prerelease.starts_with(lists));
        // Not a key: nothing is trusted in its place.
        assert!(Source::of(Some(lists), Some("00"), None).is_err());
    }

    #[test]
    fn l_fr17_a_newer_dsl_is_found_and_downloaded_and_an_older_one_is_not() {
        let key = SigningKey::from_bytes(&[3; 32]);
        let server = server(&key, b"the new setup");
        let source = source(&key);
        assert_eq!(source.newer("0.2.0", &server), Ok(None));
        assert_eq!(source.newer("0.2.1", &server), Ok(None));
        let list = source.newer("0.1.0", &server).unwrap().unwrap();
        let folder = folder("newer");
        let setup = download(&folder, &list, &server).unwrap();
        assert_eq!(setup.path, folder.join("setup-0.2.0.exe"));
        assert_eq!(std::fs::read(&setup.path).unwrap(), b"the new setup");
        #[cfg(windows)]
        assert!(std::fs::write(&setup.path, "another").is_err());
        drop(setup);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn l_fr17_what_the_project_did_not_sign_is_not_installed() {
        let key = SigningKey::from_bytes(&[3; 32]);
        let other = SigningKey::from_bytes(&[4; 32]);
        let found = source(&key).newer("0.1.0", &server(&other, b"setup"));
        assert!(
            matches!(found, Err(ProgramError::BadSignature(_))),
            "{found:?}"
        );

        // The list is the project's, and the file is not the one it names.
        let mut server = server(&key, b"setup");
        let list = source(&key).newer("0.1.0", &server).unwrap().unwrap();
        for wrong in [&b"SETUP"[..], b"set", b"setup and more"] {
            server.0.insert(SETUP.into(), wrong.to_vec());
            let folder = folder("wrong");
            let taken = download(&folder, &list, &server);
            assert!(matches!(taken, Err(ProgramError::Download(_))));
            assert!(!folder.exists());
        }

        // Nor is a list without an end read to its end.
        server.0.insert(LIST.into(), vec![b' '; LONGEST_LIST + 1]);
        let found = source(&key).newer("0.1.0", &server);
        assert!(matches!(found, Err(ProgramError::Download(_))), "{found:?}");
    }

    #[test]
    fn l_fr17_distributions_that_run_are_shut_down_only_when_the_user_says_so() {
        let asked = Cell::new(0);
        let with = |given, runs: bool, answer: Option<bool>| {
            asked.set(0);
            let ask = |_: &str| {
                asked.set(asked.get() + 1);
                Ok(answer)
            };
            let mut consent = Consent {
                given,
                runs: &|| Runs {
                    own: runs,
                    others: false,
                },
                ask: &ask,
            };
            let done = consent.stop().and_then(|()| consent.stop());
            (done.is_ok(), asked.get())
        };
        assert_eq!(with(false, false, None), (true, 0));
        assert_eq!(with(true, true, None), (true, 0));
        assert_eq!(with(false, true, Some(true)), (true, 1));
        assert_eq!(with(false, true, Some(false)), (false, 1));
        assert_eq!(with(false, true, None), (false, 1));
    }

    #[test]
    fn l_fr17_who_updates_is_told_that_another_users_distributions_run() {
        let said = |own, others, answer| {
            let asked = Cell::new(String::new());
            let ask = |question: &str| {
                asked.set(question.to_owned());
                Ok(answer)
            };
            let mut consent = Consent {
                given: false,
                runs: &|| Runs { own, others },
                ask: &ask,
            };
            let done = consent.stop();
            (asked.take(), done)
        };
        for own in [false, true] {
            let (asked, done) = said(own, true, Some(false));
            assert!(asked.contains("another user"), "{asked}");
            assert_eq!(asked.contains("Your"), own, "{asked}");
            assert!(done.is_err());
            // Nobody is there to ask, so nothing of theirs is shut down.
            let why = said(own, true, None).1.unwrap_err();
            assert!(why.contains("another user") && why.contains("dsl update --stop"));
        }
        assert!(!said(true, false, Some(true)).0.contains("another"));
        assert_eq!(said(false, false, None), (String::new(), Ok(())));
    }

    #[test]
    fn l_fr17_a_setup_file_is_kept_while_an_update_is_under_way() {
        let state = folder("clean");
        let file = layout::update(&state).join("setup.exe");
        std::fs::create_dir_all(layout::update(&state)).unwrap();
        std::fs::write(&file, "setup").unwrap();
        let updating = Lock::take(&layout::updating(&state)).unwrap().unwrap();
        clean(&state);
        assert!(file.exists());
        drop(updating);
        clean(&state);
        assert!(!layout::update(&state).exists());
        std::fs::remove_dir_all(&state).unwrap();
    }
}
