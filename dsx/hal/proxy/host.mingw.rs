//! What Windows says of the way to a destination.
//!
//! WinHTTP takes the user's settings, and those of the network or the administrator, as the
//! programs of Windows do. It has a script fetched and run by a service of its own, which keeps
//! what it fetched, so asking costs about a millisecond.

use super::Way;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, GlobalFree, ERROR_IO_PENDING, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpCreateProxyResolver, WinHttpDetectAutoProxyConfigUrl,
    WinHttpFreeProxyResult, WinHttpGetProxyForUrlEx, WinHttpGetProxyResult, WinHttpOpen,
    WinHttpSetStatusCallback, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_AUTOPROXY_ALLOW_AUTOCONFIG,
    WINHTTP_AUTOPROXY_ALLOW_CM, WINHTTP_AUTOPROXY_ALLOW_STATIC, WINHTTP_AUTOPROXY_OPTIONS,
    WINHTTP_AUTO_DETECT_TYPE_DHCP, WINHTTP_AUTO_DETECT_TYPE_DNS_A,
    WINHTTP_CALLBACK_FLAG_GETPROXYFORURL_COMPLETE, WINHTTP_CALLBACK_FLAG_REQUEST_ERROR,
    WINHTTP_CALLBACK_STATUS_GETPROXYFORURL_COMPLETE, WINHTTP_CALLBACK_STATUS_REQUEST_ERROR,
    WINHTTP_FLAG_ASYNC, WINHTTP_PROXY_RESULT, WINHTTP_PROXY_RESULT_ENTRY,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE,
    HKEY_USERS, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, RRF_RT_ANY,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE,
};

/// How long a script may take to be found and fetched the first time.
const PATIENCE: Duration = Duration::from_secs(30);

// How a proxy is spoken to, as `winhttp.h` numbers it.
const INTERNET_SCHEME_HTTP: i32 = 1;
const INTERNET_SCHEME_SOCKS: i32 = 4;

/// What is on the way to `url`, the first choice first. Nothing is, when Windows cannot say: its
/// own programs go there directly then.
pub fn ways(url: &str) -> Vec<Way> {
    let found = ask(url).unwrap_or_default();
    if found.is_empty() {
        vec![Way::Direct]
    } else {
        found
    }
}

fn session() -> Option<*mut c_void> {
    static SESSION: OnceLock<usize> = OnceLock::new();
    let session = *SESSION.get_or_init(|| {
        // SAFETY: no name, and no proxy for what nobody sends over it.
        unsafe {
            WinHttpOpen(
                std::ptr::null(),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                WINHTTP_FLAG_ASYNC,
            ) as usize
        }
    });
    (session != 0).then_some(session as *mut c_void)
}

/// Those that wait for an answer, by the number Windows is given for each. Windows may call with a
/// number again after its answer, also of a question that it did not take.
static ASKING: Mutex<BTreeMap<usize, Sender<Option<Vec<Way>>>>> = Mutex::new(BTreeMap::new());

fn asking() -> MutexGuard<'static, BTreeMap<usize, Sender<Option<Vec<Way>>>>> {
    ASKING.lock().unwrap_or_else(|held| held.into_inner())
}

fn ask(url: &str) -> Option<Vec<Way>> {
    static ASKED: AtomicUsize = AtomicUsize::new(1);
    let url: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let mut resolver = std::ptr::null_mut();
    // SAFETY: the session is open, and the call writes a handle, which is closed below.
    if unsafe { WinHttpCreateProxyResolver(session()?, &mut resolver) } != 0 {
        return None;
    }
    let (tell, told) = mpsc::channel();
    let number = ASKED.fetch_add(1, Ordering::Relaxed);
    asking().insert(number, tell);
    let events =
        WINHTTP_CALLBACK_FLAG_GETPROXYFORURL_COMPLETE | WINHTTP_CALLBACK_FLAG_REQUEST_ERROR;
    let options = WINHTTP_AUTOPROXY_OPTIONS {
        dwFlags: WINHTTP_AUTOPROXY_ALLOW_AUTOCONFIG
            | WINHTTP_AUTOPROXY_ALLOW_STATIC
            | WINHTTP_AUTOPROXY_ALLOW_CM,
        fAutoLogonIfChallenged: 1,
        ..Default::default()
    };
    // SAFETY: the handle is open until the last call here, and the address ends with a zero.
    // Without a callback no answer is heard, which the time limit is for.
    let found = unsafe {
        WinHttpSetStatusCallback(resolver, Some(came), events, 0);
        let begun = WinHttpGetProxyForUrlEx(resolver, url.as_ptr(), &options, number);
        let found = (begun == ERROR_IO_PENDING)
            .then(|| told.recv_timeout(PATIENCE).ok().flatten())
            .flatten();
        WinHttpCloseHandle(resolver);
        found
    };
    asking().remove(&number);
    found
}

unsafe extern "system" fn came(
    resolver: *mut c_void,
    number: usize,
    what: u32,
    _: *mut c_void,
    _: u32,
) {
    let Some(tell) = asking().get(&number).cloned() else {
        return;
    };
    let _ = match what {
        // SAFETY: Windows says so.
        WINHTTP_CALLBACK_STATUS_GETPROXYFORURL_COMPLETE => tell.send(unsafe { result(resolver) }),
        WINHTTP_CALLBACK_STATUS_REQUEST_ERROR => tell.send(None),
        _ => return,
    };
}

/// # Safety
///
/// Windows said that `resolver` has a result.
unsafe fn result(resolver: *mut c_void) -> Option<Vec<Way>> {
    let mut found = WINHTTP_PROXY_RESULT::default();
    // SAFETY: the caller's contract. The entries are there until they are freed.
    unsafe {
        if WinHttpGetProxyResult(resolver, &mut found) != 0 {
            return None;
        }
        let ways = if found.cEntries == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(found.pEntries, found.cEntries as usize)
                .iter()
                .filter_map(|entry| way(entry))
                .collect()
        };
        WinHttpFreeProxyResult(&mut found);
        Some(ways)
    }
}

/// `None` for a proxy that this cannot speak to.
///
/// # Safety
///
/// `entry` is one Windows filled.
unsafe fn way(entry: &WINHTTP_PROXY_RESULT_ENTRY) -> Option<Way> {
    if entry.fProxy == 0 {
        return Some(Way::Direct);
    }
    if entry.pwszProxy.is_null() {
        return None;
    }
    // SAFETY: the caller's contract: the name ends with a zero.
    let name = unsafe {
        let length = (0..)
            .take_while(|&at| *entry.pwszProxy.add(at) != 0)
            .count();
        String::from_utf16(std::slice::from_raw_parts(entry.pwszProxy, length)).ok()?
    };
    match entry.ProxyScheme {
        INTERNET_SCHEME_HTTP => Some(Way::Http(name, entry.ProxyPort)),
        INTERNET_SCHEME_SOCKS => Some(Way::Socks(name, entry.ProxyPort)),
        _ => None,
    }
}

/// Whether a user's settings send connections through a proxy: one set by hand, a script, or
/// one the network names when the settings say to look for it.
pub struct Proxied {
    user: String,
    /// The network and the settings that the last look was for, and what it found. Looking for
    /// a script that the network names takes a while, so it is done once for each.
    looked: Mutex<Option<(Vec<IpAddr>, u32, bool)>>,
    _watch: Option<Watch>,
}

// What the settings of a connection say, as `wininet.h` numbers it.
const PROXY_TYPE_PROXY: u32 = 2;
const PROXY_TYPE_AUTO_PROXY_URL: u32 = 4;
const PROXY_TYPE_AUTO_DETECT: u32 = 8;

const SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
const POLICIES: &str = r"SOFTWARE\Policies\Microsoft\Windows\CurrentVersion\Internet Settings";

impl Proxied {
    /// Follows the settings of `user`, by the user's security identifier, and calls `changed`
    /// on a thread of its own when they, or the administrator's, change.
    pub fn new(user: &str, changed: impl Fn() + Send + 'static) -> Self {
        Self {
            user: user.to_owned(),
            looked: Mutex::new(None),
            _watch: Watch::new(user, changed),
        }
    }

    /// Whether connections go through a proxy on the network the host has `addresses` on.
    pub fn now(&self, addresses: &[IpAddr]) -> bool {
        let flags = self.flags();
        if flags & (PROXY_TYPE_PROXY | PROXY_TYPE_AUTO_PROXY_URL) != 0 {
            return true;
        }
        if flags & PROXY_TYPE_AUTO_DETECT == 0 {
            return false;
        }
        let mut looked = self.looked.lock().unwrap_or_else(|held| held.into_inner());
        if let Some((network, was, found)) = looked.as_ref() {
            if network == addresses && *was == flags {
                return *found;
            }
        }
        let found = named_by_network();
        *looked = Some((addresses.to_vec(), flags, found));
        found
    }

    /// What the settings say.
    fn flags(&self) -> u32 {
        // The administrator may have the computer's settings hold for every user.
        let per_user = read(HKEY_LOCAL_MACHINE, POLICIES, "ProxySettingsPerUser")
            .and_then(|it| {
                it.get(..4)
                    .map(|it| u32::from_le_bytes(it.try_into().unwrap_or_default()))
            })
            .is_none_or(|it| it != 0);
        let path = format!(r"{SETTINGS}\Connections");
        let found = if per_user {
            read(
                HKEY_USERS,
                &format!(r"{}\{path}", self.user),
                "DefaultConnectionSettings",
            )
        } else {
            read(HKEY_LOCAL_MACHINE, &path, "DefaultConnectionSettings")
        };
        flags(found.as_deref())
    }
}

/// What the settings of a connection say, as Windows stores them. Windows looks for a proxy when
/// the user never changed them.
fn flags(settings: Option<&[u8]>) -> u32 {
    match settings {
        Some(bytes) => (bytes.get(8..12))
            .and_then(|it| it.try_into().ok())
            .map_or(0, u32::from_le_bytes),
        None => PROXY_TYPE_AUTO_DETECT,
    }
}

/// Whether the network names a script for proxies, as Windows looks for one.
fn named_by_network() -> bool {
    let mut url: *mut u16 = std::ptr::null_mut();
    // SAFETY: the call writes an address that is freed below.
    let found = unsafe {
        WinHttpDetectAutoProxyConfigUrl(
            WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A,
            &mut url,
        )
    } != 0;
    if !url.is_null() {
        // SAFETY: what the call gave, once.
        unsafe { GlobalFree(url.cast()) };
    }
    found
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A value of a key, as it is stored.
fn read(root: HKEY, path: &str, name: &str) -> Option<Vec<u8>> {
    let (path, name) = (wide(path), wide(name));
    let mut length = 0;
    // SAFETY: names that end with a zero; the first call writes the length alone.
    let status = unsafe {
        RegGetValueW(
            root,
            path.as_ptr(),
            name.as_ptr(),
            RRF_RT_ANY,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut length,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let mut bytes = vec![0u8; length as usize];
    // SAFETY: room of the length given.
    let status = unsafe {
        RegGetValueW(
            root,
            path.as_ptr(),
            name.as_ptr(),
            RRF_RT_ANY,
            std::ptr::null_mut(),
            bytes.as_mut_ptr().cast(),
            &mut length,
        )
    };
    bytes.truncate(length as usize);
    (status == ERROR_SUCCESS).then_some(bytes)
}

/// Has Windows say when a key of the settings changes, on a thread that waits for nothing else.
struct Watch {
    stop: HANDLE,
    thread: Option<std::thread::JoinHandle<()>>,
}

// SAFETY: an event's handle may be used from any thread.
unsafe impl Send for Watch {}
// SAFETY: nothing is changed but by dropping it.
unsafe impl Sync for Watch {}

/// An open key, closed when dropped.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: a key of this one's.
        unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    /// The key at `path`, or the nearest one above it there is, so that one made later is heard.
    fn nearest(root: HKEY, mut path: &str) -> Option<Self> {
        loop {
            let wide = wide(path);
            let mut key = std::ptr::null_mut();
            // SAFETY: a name that ends with a zero, and a handle to write.
            if unsafe { RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_NOTIFY, &mut key) }
                == ERROR_SUCCESS
            {
                return Some(Self(key));
            }
            path = &path[..path.rfind('\\')?];
        }
    }
}

/// An event, closed when dropped.
struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: an event of this one's.
        unsafe { CloseHandle(self.0) };
    }
}

impl Event {
    fn new() -> Option<Self> {
        // SAFETY: an unnamed event that is reset when a wait ends.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        (!event.is_null()).then_some(Self(event))
    }
}

// SAFETY: an event's handle may be used from any thread.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Send for Key {}

impl Watch {
    fn new(user: &str, changed: impl Fn() + Send + 'static) -> Option<Self> {
        let keys: Vec<(Key, Event)> = [
            Key::nearest(HKEY_USERS, &format!(r"{user}\{SETTINGS}")),
            Key::nearest(HKEY_LOCAL_MACHINE, SETTINGS),
            Key::nearest(HKEY_LOCAL_MACHINE, POLICIES),
        ]
        .into_iter()
        .flatten()
        .filter_map(|key| Some((key, Event::new()?)))
        .collect();
        let stop = Event::new()?;
        let stop_handle = stop.0;
        let thread = std::thread::Builder::new()
            .name("proxy settings".into())
            .stack_size(64 << 10)
            .spawn(move || {
                let stop = stop;
                let arm = |(key, event): &(Key, Event)| {
                    // SAFETY: an open key and an event of this thread's; it is said once.
                    unsafe {
                        RegNotifyChangeKeyValue(
                            key.0,
                            1,
                            REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
                            event.0,
                            1,
                        )
                    }
                };
                for key in &keys {
                    arm(key);
                }
                let mut waits: Vec<HANDLE> = keys.iter().map(|(_, event)| event.0).collect();
                waits.push(stop.0);
                loop {
                    // SAFETY: events that are open until this thread ends.
                    let woken = unsafe {
                        WaitForMultipleObjects(waits.len() as u32, waits.as_ptr(), 0, INFINITE)
                    };
                    let Some(key) = keys.get(woken.wrapping_sub(WAIT_OBJECT_0) as usize) else {
                        return;
                    };
                    arm(key);
                    changed();
                }
            })
            .ok()?;
        Some(Self {
            stop: stop_handle,
            thread: Some(thread),
        })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: the thread's event, which is open until it ends.
        unsafe { SetEvent(self.stop) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr28_windows_says_what_is_on_the_way_to_a_destination() {
        // What it is depends on the computer; that there is a way does not.
        assert!(!ways("https://example.com:443/").is_empty());
        assert!(!ways("http://localhost:80/").is_empty());
        assert_eq!(ways("no address"), [Way::Direct]);
    }

    #[test]
    fn fr28_the_settings_say_whether_a_proxy_is_set_a_script_or_one_to_look_for() {
        // A version, a counter, then what is on, as Windows writes them.
        let settings = |on: u32| [&[0x46, 0, 0, 0, 1, 0, 0, 0][..], &on.to_le_bytes()].concat();
        assert_eq!(flags(Some(&settings(1))), 1);
        assert_eq!(flags(Some(&settings(1 | PROXY_TYPE_PROXY))), 3);
        assert_eq!(flags(Some(&settings(PROXY_TYPE_AUTO_PROXY_URL))), 4);
        assert_eq!(flags(None), PROXY_TYPE_AUTO_DETECT);
        assert_eq!(flags(Some(&[0x46, 0, 0])), 0);
    }
}
