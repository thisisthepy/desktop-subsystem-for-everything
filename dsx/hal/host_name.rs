//! The host's name, which a guest of Linux's is called by: the computer's own, as far as Linux takes it.
//!
//! The host says when it changed; nothing asks it on a timer. How it is asked is its own (`host_name.mingw.rs`,
//! `host_name.linux.rs`, `host_name.macos.rs`).

use std::sync::{Arc, Mutex, PoisonError};

#[cfg(windows)]
#[path = "host_name.mingw.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "host_name.linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "host_name.macos.rs"]
mod host;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod host {
    //! No guest process runs on these hosts yet, so nobody asks.
    pub(super) struct Watch;

    impl Watch {
        pub(super) fn new(_: Box<dyn Fn() + Send + Sync>) -> std::io::Result<Self> {
            Ok(Self)
        }
    }

    pub(super) fn now() -> Option<String> {
        None
    }
}

/// The most bytes of a host's name in Linux.
const LONGEST: usize = 64;

/// `name` as Linux takes it for a computer's, by the rules by which WSL makes one of Windows' name (`CleanHostname` of
/// microsoft/WSL): the letters and digits of ASCII as they are, capitals too, hyphens, and one dot. A hyphen does not
/// begin it, nor follow a dot or another one, and neither ends it. All else is left out. `None` when nothing is left.
pub fn linux_name(name: &str) -> Option<String> {
    let mut made = String::new();
    let mut dot = false;
    for letter in name.chars() {
        let after = made.chars().last();
        match letter {
            '.' if !dot && !matches!(after, None | Some('-')) => dot = true,
            '-' if !matches!(after, None | Some('-' | '.')) => {}
            letter if letter.is_ascii_alphanumeric() => {}
            _ => continue,
        }
        made.push(letter);
    }
    made.truncate(LONGEST);
    made.truncate(made.trim_end_matches(['.', '-']).len());
    Some(made).filter(|made| !made.is_empty())
}

/// The host's name, as a guest of Linux's may have it. `None` when the host has none that it can.
pub fn now() -> Option<String> {
    linux_name(&host::now()?)
}

/// Follows the host's name until it is dropped.
pub struct Follow {
    /// `None` when the host tells of no change.
    _watch: Option<host::Watch>,
}

impl Follow {
    /// Calls `told` with the host's name, or `None` when it has none, before this returns, and each time that it is
    /// another than before, on a thread of the host's.
    pub fn new(told: impl FnMut(Option<&str>) + Send + 'static) -> Self {
        Self::of(host::Watch::new, now, told)
    }

    fn of(
        watch: impl FnOnce(Box<dyn Fn() + Send + Sync>) -> std::io::Result<host::Watch>,
        now: impl Fn() -> Option<String> + Send + Sync + 'static,
        told: impl FnMut(Option<&str>) + Send + 'static,
    ) -> Self {
        let last = Mutex::new((None::<Option<String>>, told));
        let look = Arc::new(move || {
            // One at a time, so that what was told last is what the host has.
            let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
            let (known, told) = &mut *last;
            let found = now();
            if known.as_ref() != Some(&found) {
                told(found.as_deref());
                *known = Some(found);
            }
        });
        // Before the first look, so that no change is missed.
        let again = Arc::clone(&look);
        let watch = watch(Box::new(move || again()))
            .inspect_err(|why| eprintln!("the host's name is not followed: {why}"))
            .ok();
        look();
        Self { _watch: watch }
    }
}

/// The computer's own name in one of a host of Unix's, which may have its domain behind it. Linux's kernel says
/// `(none)` for one that was never set.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn without_domain(name: &str) -> Option<String> {
    let name = name.trim();
    let own = name.split('.').next().unwrap_or_default();
    (name != "(none)" && !own.is_empty()).then(|| own.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn l_fr19_a_name_of_the_hosts_is_made_one_of_linux_as_wsl_makes_it() {
        for (of, made) in [
            ("DESKTOP-4F2K9QH", "DESKTOP-4F2K9QH"),
            ("Ana's_PC", "AnasPC"),
            ("-a--b-.c.d", "a-b-c.d"),
            (".a.-b.", "a.b"),
            ("ana의PC-", "anaPC"),
        ] {
            assert_eq!(linux_name(of).as_deref(), Some(made), "{of:?}");
        }
        assert_eq!(linux_name(&"a".repeat(70)), Some("a".repeat(64)));
        let cut = format!("{}-b", "a".repeat(63));
        assert_eq!(linux_name(&cut), Some("a".repeat(63)));
        for none in ["", "컴퓨터", "-._"] {
            assert_eq!(linux_name(none), None, "{none:?}");
        }
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn l_fr19_the_hosts_name_is_told_at_once_and_once_for_each_change() {
        let name = Arc::new(Mutex::new(Some("one".to_owned())));
        let (tell, told) = mpsc::channel();
        let changed = Arc::new(Mutex::new(None));
        let (set, own) = (Arc::clone(&name), Arc::clone(&changed));
        let _follow = Follow::of(
            move |changed| {
                *own.lock().unwrap() = Some(changed);
                Err(std::io::Error::other("a test's"))
            },
            move || name.lock().unwrap().clone(),
            move |name| tell.send(name.map(str::to_owned)).unwrap(),
        );
        assert_eq!(told.try_recv().unwrap().as_deref(), Some("one"));
        let change = |name: Option<&str>| {
            *set.lock().unwrap() = name.map(str::to_owned);
            (changed.lock().unwrap().as_ref().unwrap())();
            told.try_recv().ok()
        };
        assert_eq!(change(Some("one")), None);
        assert_eq!(change(Some("two")), Some(Some("two".to_owned())));
        assert_eq!(change(None), Some(None));
        assert_eq!(change(None), None);
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn l_fr19_the_host_says_its_name() {
        if let Some(name) = now() {
            assert_eq!(linux_name(&name), Some(name.clone()));
        }
        #[cfg(windows)]
        assert!(host::now().is_some());
        assert!(host::Watch::new(Box::new(|| ())).is_ok());
    }
}
