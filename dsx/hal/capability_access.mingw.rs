//! The user's privacy switches for a device (Settings, Privacy and security: Camera,
//! Location, Microphone), followed through Windows' own notification of a change to them.
//!
//! Windows keeps each switch as the `Value` of a key under the capability access manager's
//! consent store, for the user (`HKEY_CURRENT_USER`, with the switch for desktop apps in its
//! `NonPackaged` subkey) and for the machine (`HKEY_LOCAL_MACHINE`). Those are the values the
//! device paths read ([`switch_keys`]), so a write to one of them is exactly the change they
//! need to hear of. A [`ConsentWatch`] asks Windows to signal an event at each such write
//! (`RegNotifyChangeKeyValue`) and waits for it in the thread pool, so a device path learns of
//! a switch the moment it is flipped and never asks again on a timer, and no thread of its own
//! waits.
//!
//! The subkeys below those keys are not followed. Windows keeps one for each app that used
//! the device, and writes in it each time an app starts or stops using it
//! (`LastUsedTimeStart`, `LastUsedTimeStop`). The host itself is such an app: listing the cameras
//! opens each new one once to read its modes. Following those writes made each list look like
//! a change of the switches, which listed the cameras again, in a child process each time.

/// The consent store key of `capability` (`webcam`, `location`, `microphone`), under the
/// user's or the machine's root.
pub fn consent_key(capability: &str) -> String {
    format!(
        r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\{capability}"
    )
}

/// Which root a key of [`switch_keys`] is under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Root {
    /// The user this program runs as.
    User,
    /// Every signed-in user's, each under their SID: a service follows a user's keys there.
    Users,
    Machine,
}

/// The keys whose own values are the switches for `capability` under the consent store key
/// `base`: the user's switch, the user's switch for desktop apps, and the machine's. Each is
/// followed alone, never with its subkeys, where Windows records each app's use of the device.
pub fn switch_keys(base: &str) -> [(Root, String); 3] {
    [
        (Root::User, base.to_string()),
        (Root::User, format!(r"{base}\NonPackaged")),
        (Root::Machine, base.to_string()),
    ]
}

pub use system::{follow_with, Followed};
pub use system::{ConsentWatch, KeyWatch};

mod system {
    use std::ffi::c_void;
    use std::sync::Arc;

    use std::sync::Mutex;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};

    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegNotifyChangeKeyValue, RegOpenKeyExW, RegQueryInfoKeyW, HKEY,
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_NOTIFY, KEY_QUERY_VALUE,
        REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, REG_NOTIFY_THREAD_AGNOSTIC,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, RegisterWaitForSingleObject, UnregisterWaitEx, INFINITE, WT_EXECUTEDEFAULT,
    };

    use super::{consent_key, switch_keys, Root};

    /// What the thread pool's callback for one key reaches.
    struct Armed {
        key: HKEY,
        event: HANDLE,
        /// Whether a change in the key's subkeys counts too.
        subtree: bool,
        /// The changes that count (`REG_NOTIFY_CHANGE_*`).
        filter: u32,
        changed: Arc<dyn Fn() + Send + Sync>,
    }

    impl Armed {
        /// Asks Windows to signal the event at the next change of the kinds the watch counts,
        /// in the key (and its subkeys, when the watch takes them). A notification fires once,
        /// so this is done again after each. Thread agnostic, so the thread that asked may end
        /// before it fires.
        fn arm(&self) -> bool {
            // SAFETY: the key and the event this watch owns, asynchronously.
            unsafe {
                RegNotifyChangeKeyValue(
                    self.key,
                    i32::from(self.subtree),
                    self.filter | REG_NOTIFY_THREAD_AGNOSTIC,
                    self.event,
                    1,
                ) == 0
            }
        }
    }

    unsafe extern "system" fn written(context: *mut c_void, _timed_out: bool) {
        // SAFETY: the context is the `Armed` the watch boxed, which lives until the wait is
        // unregistered and every callback has returned.
        let armed = unsafe { &*(context as *const Armed) };
        armed.arm();
        (armed.changed)();
    }

    /// One key followed: its handles and the thread pool's wait on its event.
    pub struct Followed {
        wait: HANDLE,
        armed: *mut Armed,
    }

    // SAFETY: the wait may be unregistered, and the key asked about, from any thread; the
    // callback it holds is Send + Sync.
    unsafe impl Send for Followed {}

    impl Followed {
        /// Whether the followed key has been deleted since it was opened: Windows then answers
        /// every use of its handle with `ERROR_KEY_DELETED`, and a key made again under the same
        /// name is another key, which this watch does not hear.
        pub fn key_deleted(&self) -> bool {
            const ERROR_KEY_DELETED: u32 = 1018;
            // SAFETY: boxed in `follow_with` and freed only in Drop, so it is alive here.
            let key = unsafe { &*self.armed }.key;
            // SAFETY: an open key; nothing is asked for but whether it still answers.
            let status = unsafe {
                RegQueryInfoKeyW(
                    key,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            status == ERROR_KEY_DELETED
        }
    }

    impl Drop for Followed {
        fn drop(&mut self) {
            // SAFETY: the wait this registered; INVALID_HANDLE_VALUE returns only after a
            // callback in progress has finished, so the context and its handles are free.
            unsafe { UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE) };
            // SAFETY: boxed in `follow_with`, and no callback can use it any more.
            let armed = unsafe { Box::from_raw(self.armed) };
            // SAFETY: the key and the event `follow` opened.
            unsafe {
                RegCloseKey(armed.key);
                CloseHandle(armed.event);
            }
        }
    }

    /// Opens `path` under `root`, with `access` beside `KEY_NOTIFY`, and has the thread pool
    /// call `changed` after each change of the kinds `filter` names (`REG_NOTIFY_CHANGE_*`),
    /// in the key and, when `subtree` is set, its subkeys. `None` when the key is not there or
    /// cannot be followed.
    // `root` is a registry root (`HKEY_LOCAL_MACHINE` and the like) or a key the caller holds
    // open: a handle Windows checks itself, answering a bad one with an error, never memory
    // read through here.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn follow_with(
        root: HKEY,
        path: &str,
        subtree: bool,
        filter: u32,
        access: u32,
        changed: &Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Followed> {
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: a null-terminated path and a key handle to fill.
        let status =
            unsafe { RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_NOTIFY | access, &mut key) };
        if status != 0 || key.is_null() {
            return None;
        }
        // SAFETY: an unnamed auto-reset event, not signalled.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            // SAFETY: the key opened above.
            unsafe { RegCloseKey(key) };
            return None;
        }
        let armed = Box::into_raw(Box::new(Armed {
            key,
            event,
            subtree,
            filter,
            changed: Arc::clone(changed),
        }));
        // SAFETY: just boxed; nothing else reaches it yet.
        let first = unsafe { &*armed }.arm();
        let mut wait: HANDLE = std::ptr::null_mut();
        // SAFETY: a valid event, a callback with the right signature and a context that
        // outlives the wait (freed in Drop, after the wait is unregistered).
        let registered = first
            && unsafe {
                RegisterWaitForSingleObject(
                    &mut wait,
                    event,
                    Some(written),
                    armed as *const c_void,
                    INFINITE,
                    WT_EXECUTEDEFAULT,
                )
            } != 0;
        if !registered {
            // SAFETY: nothing else holds the context when the registration failed.
            let armed = unsafe { Box::from_raw(armed) };
            // SAFETY: the handles opened above.
            unsafe {
                RegCloseKey(armed.key);
                CloseHandle(armed.event);
            }
            return None;
        }
        Some(Followed { wait, armed })
    }

    /// A watch of one capability's privacy switches, the user's and the machine's. Dropping
    /// it stops the watch, after any call to the callback under way has returned, and drops
    /// the callback.
    pub struct ConsentWatch {
        _followed: Vec<Followed>,
        _desktop: Arc<DesktopSwitch>,
        hears_user: bool,
    }

    // SAFETY: the waits may be unregistered from any thread, and the callback is Send + Sync.
    unsafe impl Send for ConsentWatch {}

    /// The user's switch for desktop apps, followed while its key exists, and again on the key
    /// that takes its place when it is made or made again. Windows makes the key the first
    /// time a desktop app uses the device or the user flips that switch, which may come after
    /// the watch starts.
    struct DesktopSwitch {
        root: Root,
        path: String,
        changed: Arc<dyn Fn() + Send + Sync>,
        followed: Mutex<Option<Followed>>,
    }

    fn hkey(root: Root) -> HKEY {
        match root {
            Root::User => HKEY_CURRENT_USER,
            Root::Users => HKEY_USERS,
            Root::Machine => HKEY_LOCAL_MACHINE,
        }
    }

    impl DesktopSwitch {
        /// Follows the key as it stands now, unless the key followed is still the one there.
        /// Returns whether that changed which key is followed.
        fn follow(&self) -> bool {
            let mut followed = self
                .followed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if followed.as_ref().is_some_and(|f| !f.key_deleted()) {
                return false;
            }
            let was = followed.take().is_some();
            *followed = follow_with(
                hkey(self.root),
                &self.path,
                false,
                REG_NOTIFY_CHANGE_LAST_SET,
                KEY_QUERY_VALUE,
                &self.changed,
            );
            was || followed.is_some()
        }
    }

    /// One key's own values, followed from when the key is made if it is not there yet, and again
    /// when it is removed and made anew. The key it is made in has to be there.
    pub struct KeyWatch {
        _parent: Followed,
        _key: Arc<DesktopSwitch>,
    }

    // SAFETY: the waits may be unregistered from any thread, and the callback is Send + Sync.
    unsafe impl Send for KeyWatch {}
    // SAFETY: nothing is reached through a shared reference to it.
    unsafe impl Sync for KeyWatch {}

    impl KeyWatch {
        /// Calls `changed` from Windows' thread pool when a value of the key `name` in `parent`,
        /// under `root`, is written, and when the key is made or removed. `None` when `parent` cannot
        /// be followed.
        pub fn start(
            root: Root,
            parent: &str,
            name: &str,
            changed: Arc<dyn Fn() + Send + Sync>,
        ) -> Option<KeyWatch> {
            let key = Arc::new(DesktopSwitch {
                root,
                path: format!(r"{parent}\{name}"),
                changed: Arc::clone(&changed),
                followed: Mutex::new(None),
            });
            let moved = Arc::clone(&key);
            let appeared: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                if moved.follow() {
                    changed();
                }
            });
            // The parent first, so the key cannot appear unheard between the two.
            let parent = follow_with(
                hkey(root),
                parent,
                false,
                REG_NOTIFY_CHANGE_NAME,
                0,
                &appeared,
            )?;
            key.follow();
            Some(KeyWatch {
                _parent: parent,
                _key: key,
            })
        }
    }

    impl ConsentWatch {
        /// Whether the user's own switch is followed. A program in an app container may read the
        /// machine's switches and not the user's.
        pub fn hears_user(&self) -> bool {
            self.hears_user
        }

        /// Calls `changed` from Windows' thread pool each time the user's or the machine's
        /// switch for `capability` (`webcam`, `location`, `microphone`) may have changed. An
        /// app's use of the device, which Windows records below the switches, is not a change.
        /// An error when no switch can be followed.
        pub fn start(
            capability: &str,
            changed: impl Fn() + Send + Sync + 'static,
        ) -> Result<ConsentWatch, String> {
            ConsentWatch::start_at(&consent_key(capability), Arc::new(changed)).ok_or_else(|| {
                format!(
                    "Windows' {capability} privacy switches cannot be followed: {}",
                    std::io::Error::last_os_error()
                )
            })
        }

        /// Follows the switches of [`switch_keys`] under `base`. `None` when none can be.
        pub(crate) fn start_at(
            base: &str,
            changed: Arc<dyn Fn() + Send + Sync>,
        ) -> Option<ConsentWatch> {
            let [(user_root, user), (desktop_root, desktop), (machine_root, machine)] =
                switch_keys(base);
            let desktop = Arc::new(DesktopSwitch {
                root: desktop_root,
                path: desktop,
                changed: Arc::clone(&changed),
                followed: Mutex::new(None),
            });
            // The user's key is followed for its own values, and for a subkey made or removed
            // in it: the desktop apps' key appearing, which is then followed in turn.
            let on_user: Arc<dyn Fn() + Send + Sync> = {
                let (desktop, changed) = (Arc::clone(&desktop), Arc::clone(&changed));
                Arc::new(move || {
                    desktop.follow();
                    changed();
                })
            };
            let user = follow_with(
                hkey(user_root),
                &user,
                false,
                REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME,
                0,
                &on_user,
            );
            let machine = follow_with(
                hkey(machine_root),
                &machine,
                false,
                REG_NOTIFY_CHANGE_LAST_SET,
                0,
                &changed,
            );
            // After the user's key, so the desktop apps' key cannot appear unheard between the
            // two.
            let desktop_followed = desktop.follow();
            let hears_user = user.is_some();
            let followed: Vec<Followed> = [user, machine].into_iter().flatten().collect();
            if followed.is_empty() && !desktop_followed {
                return None;
            }
            Some(ConsentWatch {
                _followed: followed,
                _desktop: desktop,
                hears_user,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr26_the_switches_followed_are_the_ones_windows_keeps() {
        assert_eq!(
            consent_key("webcam"),
            r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam"
        );
        let base = consent_key("webcam");
        assert_eq!(
            switch_keys(&base),
            [
                (Root::User, base.clone()),
                (Root::User, format!(r"{base}\NonPackaged")),
                (Root::Machine, base.clone()),
            ]
        );
    }

    /// The fault behind the busy pointer: Windows records each app's use of the camera in a
    /// subkey of the switches (`NonPackaged\<program>` with `LastUsedTimeStart` and
    /// `LastUsedTimeStop`), and listing the cameras is such a use. A watch that heard those
    /// writes took each list for a change of the switches and listed again, in a new child
    /// process each time. Run against a key of its own under the user's root.
    #[test]
    fn fr26_a_use_of_the_camera_is_not_heard_as_a_change_of_its_switches() {
        use std::sync::mpsc;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        use windows_sys::Win32::System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
            KEY_ALL_ACCESS, REG_OPTION_NON_VOLATILE, REG_QWORD, REG_SZ,
        };

        const HEARD: Duration = Duration::from_secs(10);
        const QUIET: Duration = Duration::from_millis(500);

        fn wide(text: &str) -> Vec<u16> {
            text.encode_utf16().chain([0]).collect()
        }

        fn set(path: &str, name: &str, data: &[u8], kind: u32) {
            let mut key: HKEY = std::ptr::null_mut();
            let path = wide(path);
            // SAFETY: a NUL-terminated path and a key to fill, closed below.
            let made = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    path.as_ptr(),
                    0,
                    std::ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_ALL_ACCESS,
                    std::ptr::null(),
                    &mut key,
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(made, 0, "the test key could not be made");
            let name = wide(name);
            // SAFETY: an open key, a NUL-terminated name and data of the length given.
            let written = unsafe {
                RegSetValueExW(
                    key,
                    name.as_ptr(),
                    0,
                    kind,
                    data.as_ptr(),
                    data.len() as u32,
                )
            };
            // SAFETY: the key opened above.
            unsafe { RegCloseKey(key) };
            assert_eq!(written, 0, "the test value could not be written");
        }

        fn text(value: &str) -> Vec<u8> {
            wide(value).iter().flat_map(|c| c.to_le_bytes()).collect()
        }

        let root = format!(r"Software\DSX tests\consent-{}", std::process::id());
        let base = format!(r"{root}\webcam");
        let used = format!(r"{base}\NonPackaged\C:#Program Files#Subsystem#window-manager.exe");
        set(&base, "Value", &text("Allow"), REG_SZ);
        set(
            &format!(r"{base}\NonPackaged"),
            "Value",
            &text("Allow"),
            REG_SZ,
        );
        set(&used, "LastUsedTimeStop", &0u64.to_le_bytes(), REG_QWORD);

        let (tx, rx) = mpsc::channel::<()>();
        let tx = Mutex::new(tx);
        let watch = ConsentWatch::start_at(
            &base,
            Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            }),
        )
        .expect("the test switches are followed");

        // The camera is used, as each list of the cameras does: nothing is heard.
        set(&used, "LastUsedTimeStart", &1u64.to_le_bytes(), REG_QWORD);
        set(&used, "LastUsedTimeStop", &2u64.to_le_bytes(), REG_QWORD);
        let heard_use = rx.recv_timeout(QUIET).is_ok();

        // The switch for desktop apps flips: that is heard.
        set(
            &format!(r"{base}\NonPackaged"),
            "Value",
            &text("Deny"),
            REG_SZ,
        );
        let heard_desktop = rx.recv_timeout(HEARD).is_ok();
        while rx.try_recv().is_ok() {}
        // And the user's own switch.
        set(&base, "Value", &text("Deny"), REG_SZ);
        let heard_user = rx.recv_timeout(HEARD).is_ok();

        drop(watch);
        let root_w = wide(&root);
        // SAFETY: a NUL-terminated path under the user's root that this test made.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, root_w.as_ptr()) };

        assert!(
            !heard_use,
            "a use of the camera was heard as a change of its switches"
        );
        assert!(heard_desktop, "the switch for desktop apps was not heard");
        assert!(heard_user, "the user's switch was not heard");
    }
}
