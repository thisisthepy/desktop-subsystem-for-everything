//! The users of a Windows host: their SIDs, their tokens and the sessions they are signed in to.
//!
//! A service that runs as SYSTEM acts for the user a guest belongs to: it opens their files with
//! their rights and starts their programs in their session. Each layer that does reaches the user
//! through these.

use std::io;

use windows_sys::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_FILE_NOT_FOUND, ERROR_PRIVILEGE_NOT_HELD, ERROR_SUCCESS, HANDLE,
    HLOCAL,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, PSID, TOKEN_QUERY, TOKEN_USER};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, HKEY_LOCAL_MACHINE, KEY_READ,
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSActive, WTSConnected, WTSDisconnected, WTSEnumerateSessionsW, WTSFreeMemory,
    WTSQueryUserToken, WTS_SESSION_INFOW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

#[path = "ordinary_token.mingw.rs"]
mod ordinary_token;
pub use ordinary_token::ordinary_token;

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

/// A kernel handle this process owns, closed when it is dropped.
pub struct OwnedHandle(pub HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: an owned handle, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

// SAFETY: kernel handles may be used from any thread.
unsafe impl Send for OwnedHandle {}
// SAFETY: the handle is only passed to kernel calls, which may run on several threads at once.
unsafe impl Sync for OwnedHandle {}

/// The user SID of this process, in the same form the local API's named pipe reports its clients.
pub fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: our own process token, opened for query only.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(last_error());
    }
    token_user_sid(&OwnedHandle(token))
}

/// Whether this computer still has the account with the SID `sid`: Windows keeps a profile for each that
/// signed in, and forgets it as the account's files are removed. One that cannot be asked about counts as
/// there.
pub fn has_profile(sid: &str) -> bool {
    let place = format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid}");
    let place: Vec<u16> = place.encode_utf16().chain([0]).collect();
    let mut key = std::ptr::null_mut();
    // SAFETY: a name that ends with a zero, and an out pointer; the key is closed once.
    let opened = unsafe {
        let opened = RegOpenKeyExW(HKEY_LOCAL_MACHINE, place.as_ptr(), 0, KEY_READ, &mut key);
        if opened == ERROR_SUCCESS {
            RegCloseKey(key);
        }
        opened
    };
    opened != ERROR_FILE_NOT_FOUND
}

/// The user SID of the process `id`, as an `S-1-...` string.
pub fn process_user_sid(id: u32) -> io::Result<String> {
    // SAFETY: opened for query only, closed by OwnedHandle.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id) };
    if process.is_null() {
        return Err(last_error());
    }
    let process = OwnedHandle(process);
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: a process handle with query access.
    if unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) } == 0 {
        return Err(last_error());
    }
    token_user_sid(&OwnedHandle(token))
}

/// The user SID in `token`, as an `S-1-...` string.
pub fn token_user_sid(token: &OwnedHandle) -> io::Result<String> {
    sid_of_token(token.0)
}

/// The user SID in the raw token handle `token`, without taking ownership of it.
// A handle is not a pointer this code reads: Windows checks it and fails the call on a bad one.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn sid_of_token(token: HANDLE) -> io::Result<String> {
    let mut needed = 0u32;
    // SAFETY: a size query.
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8).max(1)];
    // SAFETY: the buffer holds at least `needed` bytes, aligned for TOKEN_USER.
    if unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(last_error());
    }
    // SAFETY: the buffer holds a TOKEN_USER.
    unsafe { text_of_sid((*(buffer.as_ptr() as *const TOKEN_USER)).User.Sid) }
}

/// A SID in its text form.
///
/// # Safety
///
/// `sid` is a valid SID.
pub unsafe fn text_of_sid(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: the caller gives a valid SID; the string is freed below.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(last_error());
    }
    // SAFETY: a NUL-terminated string from LocalAlloc, freed once.
    let sid = unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text as HLOCAL);
        value
    };
    Ok(sid)
}

/// One of the user's Windows sessions.
pub struct UserSession {
    pub id: u32,
    pub active: bool,
    pub token: OwnedHandle,
}

/// The sessions the user with SID `sid` is signed in to. An error when this process may not ask.
pub fn sessions_of(sid: &str) -> io::Result<Vec<UserSession>> {
    let mut list: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: this server (a null handle), and out pointers that outlive the call.
    if unsafe { WTSEnumerateSessionsW(std::ptr::null_mut(), 0, 1, &mut list, &mut count) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Windows returned `count` entries at `list`, freed below.
    let infos = unsafe { std::slice::from_raw_parts(list, count as usize) };
    let mut sessions = Vec::new();
    let mut refused = None;
    for info in infos {
        let usable = [WTSActive, WTSConnected, WTSDisconnected].contains(&info.State);
        if !usable {
            continue;
        }
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: an out pointer that outlives the call.
        if unsafe { WTSQueryUserToken(info.SessionId, &mut token) } == 0 {
            let error = io::Error::last_os_error();
            // Most other failures just mean that no one is signed in to that session.
            if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32) {
                refused = Some(error);
            }
            continue;
        }
        let token = OwnedHandle(token);
        if token_user_sid(&token).is_ok_and(|user| user == sid) {
            sessions.push(UserSession {
                id: info.SessionId,
                active: info.State == WTSActive,
                token,
            });
        }
    }
    // SAFETY: the list WTSEnumerateSessionsW allocated, freed once; `infos` is not used after.
    unsafe { WTSFreeMemory(list.cast()) };
    match refused {
        Some(error) => Err(error),
        None => Ok(sessions),
    }
}

/// The token of the user with SID `sid` from a session they are signed in to, the active one
/// first. An error when they are signed in nowhere, or this process may not ask.
pub fn user_token(sid: &str) -> io::Result<OwnedHandle> {
    let mut sessions = sessions_of(sid)?;
    sessions.sort_by_key(|session| !session.active);
    sessions
        .into_iter()
        .next()
        .map(|session| session.token)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{sid} is not signed in to any session"),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr41_an_account_that_is_gone_is_told_from_one_that_is_there() {
        assert!(has_profile(&current_user_sid().unwrap()));
        assert!(!has_profile("S-1-5-21-1-2-3-4000000000"));
    }
}
