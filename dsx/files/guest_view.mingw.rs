//! The guest file view on Windows: one file system at `\\dsx\Android`, made with WinFsp, that
//! every program opens by path.
//!
//! The same path serves every Windows account, and each request goes to the guest of the account
//! that made it: the account of the process that opens a file decides whose guest it reaches, and
//! everything done with the open file after that goes to the same guest. So an account sees only
//! its own Android there, and no other account reaches it. Opening a file of an account whose
//! Android is starting waits for it; one whose Android is stopped is refused and does not start it,
//! since Explorer and indexers open the path as well as the user.
//!
//! What may be done with a file is the guest's to decide (see the module above), so the file
//! system's own security lets everyone do everything, and the guest refuses what its user may
//! not do. Nothing is cached on the host: every read and every listing asks the guest, so the
//! host never shows one account's data to another, and what the guest changes shows at once.

use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard};

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetSecurityDescriptorLength, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::{
    check_name, errno, open, Attr, Change, Errno, Fid, Guests, Linked, Time, REMOVE_FOLDER, ROOT,
};
use crate::winfsp::{
    self, volume_flag, Api, Boolean, DirInfo, FileInfo, FileSystem, Interface, NtStatus, Pwstr,
    VolumeInfo, VolumeParams,
};

/// Where the file view is, as a program opens it.
pub const LOCATION: &str = r"\\dsx\Android";

/// Everyone may do everything: the guest decides.
const SECURITY: &str = "O:WDG:WDD:P(A;;FA;;;WD)";

mod status {
    use super::NtStatus;
    pub const SUCCESS: NtStatus = 0;
    pub const BUFFER_OVERFLOW: NtStatus = 0x8000_0005_u32 as i32;
    pub const INVALID_PARAMETER: NtStatus = 0xC000_000D_u32 as i32;
    pub const INVALID_DEVICE_REQUEST: NtStatus = 0xC000_0010_u32 as i32;
    pub const END_OF_FILE: NtStatus = 0xC000_0011_u32 as i32;
    pub const ACCESS_DENIED: NtStatus = 0xC000_0022_u32 as i32;
    pub const OBJECT_NAME_INVALID: NtStatus = 0xC000_0033_u32 as i32;
    pub const OBJECT_NAME_NOT_FOUND: NtStatus = 0xC000_0034_u32 as i32;
    pub const OBJECT_NAME_COLLISION: NtStatus = 0xC000_0035_u32 as i32;
    pub const OBJECT_PATH_NOT_FOUND: NtStatus = 0xC000_003A_u32 as i32;
    pub const DISK_FULL: NtStatus = 0xC000_007F_u32 as i32;
    pub const DEVICE_NOT_CONNECTED: NtStatus = 0xC000_009D_u32 as i32;
    pub const MEDIA_WRITE_PROTECTED: NtStatus = 0xC000_00A2_u32 as i32;
    pub const FILE_IS_A_DIRECTORY: NtStatus = 0xC000_00BA_u32 as i32;
    pub const NOT_SUPPORTED: NtStatus = 0xC000_00BB_u32 as i32;
    pub const DIRECTORY_NOT_EMPTY: NtStatus = 0xC000_0101_u32 as i32;
    pub const NOT_A_DIRECTORY: NtStatus = 0xC000_0103_u32 as i32;
    pub const IO_DEVICE_ERROR: NtStatus = 0xC000_0185_u32 as i32;
}

/// What Windows is told when the guest refuses or fails.
pub fn status_of(error: Errno) -> NtStatus {
    match error {
        errno::ENOENT => status::OBJECT_NAME_NOT_FOUND,
        errno::ENOTDIR => status::OBJECT_PATH_NOT_FOUND,
        errno::EACCES | errno::EPERM => status::ACCESS_DENIED,
        errno::EEXIST => status::OBJECT_NAME_COLLISION,
        errno::EISDIR => status::FILE_IS_A_DIRECTORY,
        errno::ENOTEMPTY => status::DIRECTORY_NOT_EMPTY,
        errno::ENOSPC => status::DISK_FULL,
        errno::EROFS => status::MEDIA_WRITE_PROTECTED,
        errno::ENAMETOOLONG => status::OBJECT_NAME_INVALID,
        errno::EINVAL => status::INVALID_PARAMETER,
        errno::EOPNOTSUPP => status::NOT_SUPPORTED,
        errno::ENOTCONN => status::DEVICE_NOT_CONNECTED,
        _ => status::IO_DEVICE_ERROR,
    }
}

/// `FILE_ATTRIBUTE_DIRECTORY` and `FILE_ATTRIBUTE_NORMAL`.
const FOLDER: u32 = 0x10;
const NORMAL: u32 = 0x80;

/// The access rights that read or write a file's content.
const READ_DATA: u32 = 0x0001 | 0x0020;
const WRITE_DATA: u32 = 0x0002 | 0x0004;

/// Seconds from 1601, where Windows counts from, to 1970.
const FROM_1601: u64 = 11_644_473_600;

/// A guest's time as Windows counts it: 100 ns steps since 1601.
pub fn file_time(time: Time) -> u64 {
    (time.seconds + FROM_1601) * 10_000_000 + time.nanos / 100
}

/// A Windows time as the guest's.
pub fn guest_time(time: u64) -> Time {
    let steps = time.saturating_sub(FROM_1601 * 10_000_000);
    Time {
        seconds: steps / 10_000_000,
        nanos: steps % 10_000_000 * 100,
    }
}

/// What Windows is told of a guest's file.
pub fn file_info(attr: &Attr) -> FileInfo {
    FileInfo {
        file_attributes: if attr.is_folder() { FOLDER } else { NORMAL },
        reparse_tag: 0,
        allocation_size: attr.size.div_ceil(4096) * 4096,
        file_size: attr.size,
        creation_time: file_time(attr.modified),
        last_access_time: file_time(attr.accessed),
        last_write_time: file_time(attr.modified),
        change_time: file_time(attr.changed),
        index_number: attr.id,
        hard_links: 0,
        ea_size: 0,
    }
}

/// The names of a path WinFsp gives (`\a\b`), each checked as a guest's name.
pub fn names_of(path: &str) -> Result<Vec<String>, Errno> {
    let names: Vec<String> = path
        .split('\\')
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    for name in &names {
        check_name(name)?;
    }
    Ok(names)
}

/// How a file was opened in the guest.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    /// Not at all: only its attributes are asked for (a folder is opened for each listing).
    None,
    Read,
    ReadWrite,
}

/// One open file, as WinFsp keeps it for us.
struct Opened {
    user: String,
    server: Arc<Linked>,
    names: Mutex<Vec<String>>,
    fid: Fid,
    folder: bool,
    access: Access,
    /// A listing of the folder, made when a program begins to read it.
    listing: Mutex<Vec<(String, FileInfo)>>,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a callback has of the file system.
struct State {
    guests: Arc<Guests>,
    api: &'static Api,
    security: Vec<u8>,
    /// What the file system calls itself: the guest's name.
    label: String,
}

/// The name after `\\dsx\` that a guest's files are shown under. A subsystem with several guests
/// (Linux distributions, say) gives each a file system of its own name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownAs(String);

impl ShownAs {
    /// `name` is one part of a path; it is refused when it could not be, or is too long for
    /// WinFsp's volume prefix.
    pub fn new(name: &str) -> Result<ShownAs, String> {
        let fits = (1..=64).contains(&name.len())
            && !name.starts_with('.')
            && (name.bytes()).all(|byte| byte.is_ascii_alphanumeric() || b"-_.+".contains(&byte));
        if fits {
            Ok(ShownAs(name.to_string()))
        } else {
            Err(format!("{name:?} cannot be the name of a guest's files"))
        }
    }

    /// Where the files are, for the user to open.
    pub fn location(&self) -> String {
        format!(r"\\dsx\{}", self.0)
    }

    fn prefix(&self) -> String {
        format!(r"\dsx\{}", self.0)
    }

    /// The first guest a computer had under `\\dsx`.
    fn first() -> ShownAs {
        ShownAs(FIRST.to_string())
    }
}

/// The name in [`LOCATION`].
const FIRST: &str = "Android";

/// The file system at one name under `\\dsx`, until dropped.
pub struct GuestDrive {
    api: &'static Api,
    fs: *mut FileSystem,
    state: *mut State,
}

// WinFsp's file system object is used from any thread; the state is shared read-only.
unsafe impl Send for GuestDrive {}
unsafe impl Sync for GuestDrive {}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// A terminated UTF-16 string WinFsp gives.
unsafe fn text(pointer: Pwstr) -> String {
    if pointer.is_null() {
        return String::new();
    }
    let mut length = 0;
    while *pointer.add(length) != 0 {
        length += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(pointer, length))
}

fn security_descriptor() -> Result<Vec<u8>, String> {
    let sddl = wide(SECURITY);
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: the string is terminated and the descriptor is freed below.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if made == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: a valid self-relative descriptor, copied before it is freed.
    unsafe {
        let length = GetSecurityDescriptorLength(descriptor) as usize;
        let copy = std::slice::from_raw_parts(descriptor.cast::<u8>(), length).to_vec();
        LocalFree(descriptor);
        Ok(copy)
    }
}

/// The account (its SID) of the process `pid`.
fn account_of(pid: u32) -> Option<String> {
    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: a handle this function opened.
            unsafe { CloseHandle(self.0) };
        }
    }
    // SAFETY: each handle is closed when dropped; the buffers are this function's own.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let process = Handle(process);
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(process.0, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = Handle(token);
        let mut buffer = [0u64; 64];
        let mut size = 0;
        if GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            std::mem::size_of_val(&buffer) as u32,
            &mut size,
        ) == 0
        {
            return None;
        }
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut sid = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid) == 0 {
            return None;
        }
        let account = text(sid);
        LocalFree(sid.cast());
        Some(account)
    }
}

impl GuestDrive {
    /// Puts the file system at [`LOCATION`]; requests reach the guests in `guests`.
    pub fn start(guests: Arc<Guests>) -> Result<GuestDrive, String> {
        GuestDrive::start_as(&ShownAs::first(), guests)
    }

    /// Puts the file system at `shown`'s name.
    pub fn start_as(shown: &ShownAs, guests: Arc<Guests>) -> Result<GuestDrive, String> {
        let api = winfsp::api()?;
        let security = security_descriptor()
            .map_err(|why| format!("the file view's security cannot be made: {why}"))?;
        let mut params: VolumeParams = unsafe { std::mem::zeroed() };
        params.version = std::mem::size_of::<VolumeParams>() as u16;
        params.sector_size = 4096;
        params.sectors_per_allocation_unit = 1;
        params.max_component_length = super::MAX_NAME as u16;
        params.volume_serial_number = 0x6473_7861;
        // Nothing is kept on the host (see the module's notes): every question goes to the
        // guest.
        params.file_info_timeout = 0;
        params.flags = volume_flag::CASE_SENSITIVE_SEARCH
            | volume_flag::CASE_PRESERVED_NAMES
            | volume_flag::UNICODE_ON_DISK
            | volume_flag::PERSISTENT_ACLS
            | volume_flag::UM_FILE_CONTEXT_IS_USER_CONTEXT2
            | volume_flag::FLUSH_AND_PURGE_ON_CLEANUP;
        for (slot, unit) in params.prefix.iter_mut().zip(shown.prefix().encode_utf16()) {
            *slot = unit;
        }
        for (slot, unit) in params.file_system_name.iter_mut().zip("dsx".encode_utf16()) {
            *slot = unit;
        }
        let interface: &'static Interface = Box::leak(Box::new(Interface {
            get_volume_info: Some(get_volume_info),
            get_security_by_name: Some(get_security_by_name),
            create: Some(create),
            open: Some(open_file),
            overwrite: Some(overwrite),
            cleanup: Some(cleanup),
            close: Some(close),
            read: Some(read),
            write: Some(write),
            flush: Some(flush),
            get_file_info: Some(get_file_info),
            set_basic_info: Some(set_basic_info),
            set_file_size: Some(set_file_size),
            can_delete: Some(can_delete),
            rename: Some(rename),
            get_security: Some(get_security),
            read_directory: Some(read_directory),
            ..Interface::default()
        }));
        let device = wide(winfsp::NET_DEVICE_NAME);
        let mut fs = std::ptr::null_mut();
        // SAFETY: the parameters and the interface outlive the file system (the interface is
        // never freed: there is one for the process).
        let made = unsafe { (api.create)(device.as_ptr().cast_mut(), &params, interface, &mut fs) };
        if made != status::SUCCESS {
            return Err(format!(
                "WinFsp cannot make the file view (status {made:#x})"
            ));
        }
        let state = Box::into_raw(Box::new(State {
            guests,
            api,
            security,
            label: shown.0.clone(),
        }));
        // SAFETY: the file system was just made, and the state lives until it is deleted.
        unsafe {
            (*fs).user_context = state.cast();
            let started = (api.start_dispatcher)(fs, 0);
            if started != status::SUCCESS {
                (api.delete)(fs);
                drop(Box::from_raw(state));
                return Err(format!(
                    "WinFsp cannot serve the file view (status {started:#x})"
                ));
            }
        }
        Ok(GuestDrive { api, fs, state })
    }
}

impl Drop for GuestDrive {
    fn drop(&mut self) {
        // SAFETY: stopped and deleted once; no callback runs after the dispatcher stops.
        unsafe {
            (self.api.stop_dispatcher)(self.fs);
            (self.api.delete)(self.fs);
            drop(Box::from_raw(self.state));
        }
    }
}

/// The file view for as long as the service runs: started at once when WinFsp is installed, and
/// otherwise as soon as WinFsp's package is installed, which Windows says by the change of its
/// registry key ([`winfsp::InstallWatch`]). `say` is told why it is not shown yet.
pub struct ShownDrive {
    // Ended first, so nothing starts the drive while it is let go of.
    _watch: Option<winfsp::InstallWatch>,
    drive: Arc<Mutex<Option<GuestDrive>>>,
}

impl ShownDrive {
    pub fn start(guests: Arc<Guests>, say: Arc<dyn Fn(&str) + Send + Sync>) -> ShownDrive {
        ShownDrive::start_as(ShownAs::first(), guests, say)
    }

    /// The file view at `shown`'s name.
    pub fn start_as(
        shown: ShownAs,
        guests: Arc<Guests>,
        say: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> ShownDrive {
        let (name, location) = (shown.0.clone(), shown.location());
        let drive: Arc<Mutex<Option<GuestDrive>>> = Arc::default();
        let show = {
            let (drive, say) = (Arc::clone(&drive), Arc::clone(&say));
            let (name, location) = (name.clone(), location.clone());
            move || {
                let mut on = lock(&drive);
                if on.is_some() || !winfsp::installed() {
                    return;
                }
                match GuestDrive::start_as(&shown, Arc::clone(&guests)) {
                    Ok(started) => *on = Some(started),
                    Err(why) => say(&format!(
                        "{name}'s files cannot be shown at {location}: {why}"
                    )),
                }
            }
        };
        show();
        let watch = if lock(&drive).is_some() {
            None
        } else {
            // With WinFsp there, `show` has said why it could not.
            if !winfsp::installed() {
                say(&format!(
                    "{name}'s files are shown at {location} once WinFsp is installed"
                ));
            }
            winfsp::InstallWatch::start(Box::new(show))
                .inspect_err(|why| say(&format!("WinFsp's installation cannot be watched: {why}")))
                .ok()
        };
        ShownDrive {
            _watch: watch,
            drive,
        }
    }

    /// Whether the file view is shown now.
    pub fn shown(&self) -> bool {
        lock(&self.drive).is_some()
    }
}

unsafe fn state<'a>(fs: *mut FileSystem) -> &'a State {
    &*(*fs).user_context.cast::<State>()
}

unsafe fn opened<'a>(context: *mut c_void) -> &'a Opened {
    &*context.cast::<Opened>()
}

/// Runs `work` on the guest's server of `opened`, and forgets the server when it says the
/// guest is gone.
fn ask<T>(
    state: &State,
    user: &str,
    server: &Arc<Linked>,
    work: impl FnOnce(&mut super::Client<Box<dyn super::Stream>>) -> Result<T, Errno>,
) -> Result<T, Errno> {
    let result = work(&mut lock(server));
    if result.as_ref().err() == Some(&errno::ENOTCONN) {
        state.guests.gone(user, server);
    }
    result
}

/// The server of the guest of the process that asked for the running operation.
fn caller(state: &State) -> Result<(String, Arc<Linked>), Errno> {
    // SAFETY: called on a dispatcher thread, during an operation.
    let pid = unsafe { (state.api.operation_process_id)() };
    let user = account_of(pid).ok_or(errno::EACCES)?;
    let server = state.guests.of(&user)?;
    Ok((user, server))
}

fn result(outcome: Result<(), Errno>) -> NtStatus {
    match outcome {
        Ok(()) => status::SUCCESS,
        Err(error) => status_of(error),
    }
}

fn attr_of(
    client: &mut super::Client<Box<dyn super::Stream>>,
    names: &[String],
) -> Result<Attr, Errno> {
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let fid = client.walk(&names)?;
    let attr = client.getattr(fid);
    let _ = client.clunk(fid);
    attr
}

fn walk(
    client: &mut super::Client<Box<dyn super::Stream>>,
    names: &[String],
) -> Result<Fid, Errno> {
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    client.walk(&names)
}

unsafe extern "system" fn get_volume_info(fs: *mut FileSystem, info: *mut VolumeInfo) -> NtStatus {
    let state = state(fs);
    let space = state
        .guests
        .latest()
        .and_then(|server| lock(&server).statfs(ROOT).ok())
        .unwrap_or_default();
    let block = u64::from(space.block);
    let info = &mut *info;
    info.total_size = space.blocks * block;
    info.free_size = space.available * block;
    let label: Vec<u16> = (state.label.encode_utf16())
        .take(info.volume_label.len())
        .collect();
    info.volume_label[..label.len()].copy_from_slice(&label);
    info.volume_label_length = (label.len() * 2) as u16;
    status::SUCCESS
}

unsafe fn give_security(state: &State, descriptor: *mut c_void, size: *mut usize) -> NtStatus {
    if size.is_null() {
        return status::SUCCESS;
    }
    let needed = state.security.len();
    if descriptor.is_null() {
        *size = needed;
        return status::SUCCESS;
    }
    if *size < needed {
        *size = needed;
        return status::BUFFER_OVERFLOW;
    }
    std::ptr::copy_nonoverlapping(state.security.as_ptr(), descriptor.cast(), needed);
    *size = needed;
    status::SUCCESS
}

unsafe extern "system" fn get_security_by_name(
    fs: *mut FileSystem,
    name: Pwstr,
    attributes: *mut u32,
    descriptor: *mut c_void,
    size: *mut usize,
) -> NtStatus {
    let state = state(fs);
    let found = names_of(&text(name)).and_then(|names| {
        let (user, server) = caller(state)?;
        let attr = ask(state, &user, &server, |client| attr_of(client, &names));
        if attr.is_err() {
            // No open follows, so no close says that the server is not needed.
            drop(server);
            state.guests.unused(&user);
        }
        attr
    });
    match found {
        Ok(attr) => {
            if !attributes.is_null() {
                *attributes = file_info(&attr).file_attributes;
            }
            give_security(state, descriptor, size)
        }
        Err(error) => status_of(error),
    }
}

fn split(names: &[String]) -> Result<(&[String], &str), Errno> {
    match names.split_last() {
        Some((leaf, parent)) => Ok((parent, leaf)),
        None => Err(errno::EEXIST),
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create(
    fs: *mut FileSystem,
    name: Pwstr,
    options: u32,
    _granted: u32,
    _attributes: u32,
    _descriptor: *mut c_void,
    _allocation: u64,
    context: *mut *mut c_void,
    info: *mut FileInfo,
) -> NtStatus {
    let state = state(fs);
    let folder = options & winfsp::FILE_DIRECTORY_FILE != 0;
    let made = names_of(&text(name)).and_then(|names| {
        let (user, server) = caller(state)?;
        let (fid, attr) = ask(state, &user, &server, |client| {
            let (parent, leaf) = split(&names)?;
            let at = walk(client, parent)?;
            let fid = if folder {
                let made = client.mkdir(at, leaf, 0o770);
                let fid = made.and_then(|()| client.walk_from(at, &[leaf]));
                let _ = client.clunk(at);
                fid?
            } else {
                let flags = open::READ_WRITE | open::CREATE | open::EXCLUSIVE;
                if let Err(error) = client.create(at, leaf, flags, 0o660) {
                    let _ = client.clunk(at);
                    return Err(error);
                }
                at
            };
            match client.getattr(fid) {
                Ok(attr) => Ok((fid, attr)),
                Err(error) => {
                    let _ = client.clunk(fid);
                    Err(error)
                }
            }
        })?;
        Ok(Opened {
            user,
            server,
            names: Mutex::new(names),
            fid,
            folder,
            access: if folder {
                Access::None
            } else {
                Access::ReadWrite
            },
            listing: Mutex::default(),
        }
        .into_info(attr))
    });
    finish_open(made, context, info)
}

impl Opened {
    fn into_info(self, attr: Attr) -> (Opened, FileInfo) {
        (self, file_info(&attr))
    }
}

unsafe fn finish_open(
    made: Result<(Opened, FileInfo), Errno>,
    context: *mut *mut c_void,
    info: *mut FileInfo,
) -> NtStatus {
    match made {
        Ok((opened, file)) => {
            *info = file;
            *context = Box::into_raw(Box::new(opened)).cast();
            status::SUCCESS
        }
        Err(error) => status_of(error),
    }
}

unsafe extern "system" fn open_file(
    fs: *mut FileSystem,
    name: Pwstr,
    _options: u32,
    granted: u32,
    context: *mut *mut c_void,
    info: *mut FileInfo,
) -> NtStatus {
    let state = state(fs);
    let made = names_of(&text(name)).and_then(|names| {
        let (user, server) = caller(state)?;
        let (fid, attr, access) = ask(state, &user, &server, |client| {
            let fid = walk(client, &names)?;
            let opened = client.getattr(fid).and_then(|attr| {
                if attr.is_folder() {
                    return Ok((attr, Access::None));
                }
                let (wants_write, wants_read) =
                    (granted & WRITE_DATA != 0, granted & READ_DATA != 0);
                if wants_write {
                    match client.open(fid, open::READ_WRITE) {
                        Ok(()) => return Ok((attr, Access::ReadWrite)),
                        // A program that asked for all it may have gets what the guest
                        // allows, as Windows' own maximum access does.
                        Err(errno::EACCES | errno::EPERM | errno::EROFS) if wants_read => {}
                        Err(error) => return Err(error),
                    }
                }
                if wants_write || wants_read {
                    client.open(fid, open::READ)?;
                    return Ok((attr, Access::Read));
                }
                Ok((attr, Access::None))
            });
            match opened {
                Ok((attr, access)) => Ok((fid, attr, access)),
                Err(error) => {
                    let _ = client.clunk(fid);
                    Err(error)
                }
            }
        })?;
        Ok(Opened {
            user,
            server,
            names: Mutex::new(names),
            fid,
            folder: attr.is_folder(),
            access,
            listing: Mutex::default(),
        }
        .into_info(attr))
    });
    finish_open(made, context, info)
}

unsafe fn on_opened(
    fs: *mut FileSystem,
    context: *mut c_void,
    work: impl FnOnce(&mut super::Client<Box<dyn super::Stream>>, &Opened) -> Result<(), Errno>,
) -> NtStatus {
    let (state, opened) = (state(fs), opened(context));
    result(ask(state, &opened.user, &opened.server, |client| {
        work(client, opened)
    }))
}

unsafe fn give_info(
    client: &mut super::Client<Box<dyn super::Stream>>,
    opened: &Opened,
    info: *mut FileInfo,
) -> Result<(), Errno> {
    let attr = client.getattr(opened.fid)?;
    if !info.is_null() {
        *info = file_info(&attr);
    }
    Ok(())
}

unsafe extern "system" fn overwrite(
    fs: *mut FileSystem,
    context: *mut c_void,
    _attributes: u32,
    _replace: Boolean,
    _allocation: u64,
    info: *mut FileInfo,
) -> NtStatus {
    on_opened(fs, context, |client, opened| {
        client.setattr(
            opened.fid,
            Change {
                size: Some(0),
                ..Change::default()
            },
        )?;
        give_info(client, opened, info)
    })
}

/// Removes the file of `opened` in the guest.
fn remove(
    client: &mut super::Client<Box<dyn super::Stream>>,
    opened: &Opened,
) -> Result<(), Errno> {
    let names = lock(&opened.names).clone();
    let (parent, leaf) = split(&names).map_err(|_| errno::EACCES)?;
    let at = walk(client, parent)?;
    let flags = if opened.folder { REMOVE_FOLDER } else { 0 };
    let removed = client.unlink(at, leaf, flags);
    let _ = client.clunk(at);
    removed
}

unsafe extern "system" fn cleanup(
    fs: *mut FileSystem,
    context: *mut c_void,
    _name: Pwstr,
    flags: u32,
) {
    if flags & winfsp::CLEANUP_DELETE == 0 {
        return;
    }
    // WinFsp sets the flag only on the last cleanup of a file still marked for deletion, so a
    // mark taken back never reaches here.
    on_opened(fs, context, remove);
}

unsafe extern "system" fn close(fs: *mut FileSystem, context: *mut c_void) {
    let state = state(fs);
    let opened = Box::from_raw(context.cast::<Opened>());
    let _ = ask(state, &opened.user, &opened.server, |client| {
        client.clunk(opened.fid)
    });
    let user = opened.user.clone();
    drop(opened);
    state.guests.unused(&user);
}

unsafe extern "system" fn read(
    fs: *mut FileSystem,
    context: *mut c_void,
    buffer: *mut c_void,
    offset: u64,
    length: u32,
    transferred: *mut u32,
) -> NtStatus {
    let opened_file = opened(context);
    if opened_file.access == Access::None {
        return status::INVALID_DEVICE_REQUEST;
    }
    let out = std::slice::from_raw_parts_mut(buffer.cast::<u8>(), length as usize);
    let mut done = 0usize;
    let status = on_opened(fs, context, |client, opened| {
        while done < out.len() {
            let count = (out.len() - done).min(client.most() as usize) as u32;
            let data = client.read(opened.fid, offset + done as u64, count)?;
            if data.is_empty() {
                break;
            }
            out[done..done + data.len()].copy_from_slice(&data);
            done += data.len();
        }
        Ok(())
    });
    *transferred = done as u32;
    if status == status::SUCCESS && done == 0 && length > 0 {
        return status::END_OF_FILE;
    }
    status
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn write(
    fs: *mut FileSystem,
    context: *mut c_void,
    buffer: *mut c_void,
    offset: u64,
    length: u32,
    to_end: Boolean,
    constrained: Boolean,
    transferred: *mut u32,
    info: *mut FileInfo,
) -> NtStatus {
    if opened(context).access != Access::ReadWrite {
        return status::ACCESS_DENIED;
    }
    let data = std::slice::from_raw_parts(buffer.cast::<u8>(), length as usize);
    let mut done = 0usize;
    let status = on_opened(fs, context, |client, opened| {
        let size = client.getattr(opened.fid)?.size;
        let (start, data) = if to_end != 0 {
            (size, data)
        } else if constrained != 0 {
            let room = size.saturating_sub(offset).min(data.len() as u64) as usize;
            (offset, &data[..room])
        } else {
            (offset, data)
        };
        while done < data.len() {
            let wrote = client.write(opened.fid, start + done as u64, &data[done..])?;
            if wrote == 0 {
                return Err(errno::EIO);
            }
            done += wrote as usize;
        }
        give_info(client, opened, info)
    });
    *transferred = done as u32;
    status
}

unsafe extern "system" fn flush(
    fs: *mut FileSystem,
    context: *mut c_void,
    info: *mut FileInfo,
) -> NtStatus {
    // The volume as a whole: the guest writes its files back itself.
    if context.is_null() {
        return status::SUCCESS;
    }
    on_opened(fs, context, |client, opened| {
        if opened.access == Access::ReadWrite {
            client.fsync(opened.fid)?;
        }
        give_info(client, opened, info)
    })
}

unsafe extern "system" fn get_file_info(
    fs: *mut FileSystem,
    context: *mut c_void,
    info: *mut FileInfo,
) -> NtStatus {
    on_opened(fs, context, |client, opened| {
        give_info(client, opened, info)
    })
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn set_basic_info(
    fs: *mut FileSystem,
    context: *mut c_void,
    _attributes: u32,
    _creation: u64,
    accessed: u64,
    written: u64,
    _changed: u64,
    info: *mut FileInfo,
) -> NtStatus {
    on_opened(fs, context, |client, opened| {
        let change = Change {
            accessed: (accessed != 0).then(|| guest_time(accessed)),
            modified: (written != 0).then(|| guest_time(written)),
            ..Change::default()
        };
        if change != Change::default() {
            client.setattr(opened.fid, change)?;
        }
        give_info(client, opened, info)
    })
}

unsafe extern "system" fn set_file_size(
    fs: *mut FileSystem,
    context: *mut c_void,
    size: u64,
    allocation: Boolean,
    info: *mut FileInfo,
) -> NtStatus {
    on_opened(fs, context, |client, opened| {
        // Space set aside is the guest's own business; only a smaller one cuts the file.
        let cut = allocation == 0 || client.getattr(opened.fid)?.size > size;
        if cut {
            client.setattr(
                opened.fid,
                Change {
                    size: Some(size),
                    ..Change::default()
                },
            )?;
        }
        give_info(client, opened, info)
    })
}

/// Asked when a program marks the file for deletion. Nothing is removed yet: the mark can still
/// be taken back, and the file goes only when the last handle is cleaned up with the mark set
/// ([`cleanup`]). A folder that still holds names is refused now, as Windows refuses it.
unsafe extern "system" fn can_delete(
    fs: *mut FileSystem,
    context: *mut c_void,
    _name: Pwstr,
) -> NtStatus {
    on_opened(fs, context, |client, opened| {
        if opened.folder && !folder_is_empty(client, opened.fid)? {
            return Err(errno::ENOTEMPTY);
        }
        Ok(())
    })
}

/// Whether the folder `fid` names holds nothing but `.` and `..`.
fn folder_is_empty(
    client: &mut super::Client<Box<dyn super::Stream>>,
    fid: Fid,
) -> Result<bool, Errno> {
    let folder = client.clone_fid(fid)?;
    let empty = client
        .open(folder, open::READ | open::DIRECTORY)
        .and_then(|()| client.readdir(folder, 0))
        .map(|entries| entries.iter().all(|e| e.name == "." || e.name == ".."));
    let _ = client.clunk(folder);
    empty
}

unsafe extern "system" fn rename(
    fs: *mut FileSystem,
    context: *mut c_void,
    _name: Pwstr,
    new_name: Pwstr,
    replace: Boolean,
) -> NtStatus {
    let new = match names_of(&text(new_name)) {
        Ok(names) => names,
        Err(error) => return status_of(error),
    };
    on_opened(fs, context, |client, opened| {
        let old = lock(&opened.names).clone();
        let (from, old_leaf) = split(&old).map_err(|_| errno::EACCES)?;
        let (to, new_leaf) = split(&new).map_err(|_| errno::EACCES)?;
        if let Ok(target) = walk(client, &new) {
            let attr = client.getattr(target);
            let _ = client.clunk(target);
            // Windows replaces a file only when asked to, and never a folder.
            if replace == 0 {
                return Err(errno::EEXIST);
            }
            if attr?.is_folder() {
                return Err(errno::EACCES);
            }
        }
        let from = walk(client, from)?;
        let renamed = walk(client, to).and_then(|to| {
            let renamed = client.rename(from, old_leaf, to, new_leaf);
            let _ = client.clunk(to);
            renamed
        });
        let _ = client.clunk(from);
        renamed?;
        *lock(&opened.names) = new.clone();
        Ok(())
    })
}

unsafe extern "system" fn get_security(
    fs: *mut FileSystem,
    _context: *mut c_void,
    descriptor: *mut c_void,
    size: *mut usize,
) -> NtStatus {
    give_security(state(fs), descriptor, size)
}

/// The names of the folder of `opened` with what Windows is told of each, in name order.
fn listing(
    client: &mut super::Client<Box<dyn super::Stream>>,
    opened: &Opened,
) -> Result<Vec<(String, FileInfo)>, Errno> {
    let folder = client.clone_fid(opened.fid)?;
    let listed = client
        .open(folder, open::READ | open::DIRECTORY)
        .and_then(|()| {
            let mut entries = Vec::new();
            let mut offset = 0;
            loop {
                let came = client.readdir(folder, offset)?;
                let Some(last) = came.last() else {
                    break;
                };
                offset = last.next;
                entries.extend(came);
            }
            Ok(entries)
        });
    let _ = client.clunk(folder);
    let mut listing = Vec::new();
    for entry in listed? {
        if entry.name == "." || entry.name == ".." {
            continue;
        }
        let attr = client
            .walk_from(opened.fid, &[entry.name.as_str()])
            .and_then(|fid| {
                let attr = client.getattr(fid);
                let _ = client.clunk(fid);
                attr
            });
        match attr {
            Ok(attr) => listing.push((entry.name, file_info(&attr))),
            // Listed but not reachable: a name the guest's user cannot look into.
            Err(_) => listing.push((
                entry.name,
                FileInfo {
                    file_attributes: if entry.folder { FOLDER } else { NORMAL },
                    index_number: entry.id,
                    ..FileInfo::default()
                },
            )),
        }
    }
    // The top of the tree has no folders above it; every other folder has `.` and `..`.
    if !lock(&opened.names).is_empty() {
        let here = client.getattr(opened.fid).map(|attr| file_info(&attr))?;
        listing.push((".".into(), here));
        listing.push(("..".into(), here));
    }
    listing.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(listing)
}

unsafe extern "system" fn read_directory(
    fs: *mut FileSystem,
    context: *mut c_void,
    _pattern: Pwstr,
    marker: Pwstr,
    buffer: *mut c_void,
    length: u32,
    transferred: *mut u32,
) -> NtStatus {
    let (state, opened) = (state(fs), opened(context));
    if !opened.folder {
        return status::NOT_A_DIRECTORY;
    }
    let after = (!marker.is_null()).then(|| text(marker));
    if after.is_none() {
        match ask(state, &opened.user, &opened.server, |client| {
            listing(client, opened)
        }) {
            Ok(made) => *lock(&opened.listing) = made,
            Err(error) => return status_of(error),
        }
    }
    let listing = lock(&opened.listing);
    let start = match &after {
        Some(after) => listing.partition_point(|(name, _)| name.as_str() <= after.as_str()),
        None => 0,
    };
    *transferred = 0;
    // One entry with its name, on 8-byte bounds as WinFsp keeps them.
    let mut entry =
        vec![0u64; (std::mem::size_of::<DirInfo>() + 2 * (super::MAX_NAME + 1)) / 8 + 1];
    for (name, info) in &listing[start..] {
        let units: Vec<u16> = name.encode_utf16().collect();
        let head = entry.as_mut_ptr().cast::<DirInfo>();
        std::ptr::write_bytes(entry.as_mut_ptr(), 0, entry.len());
        (*head).size = (std::mem::size_of::<DirInfo>() + units.len() * 2) as u16;
        (*head).file_info = *info;
        let name_at = entry
            .as_mut_ptr()
            .cast::<u8>()
            .add(std::mem::size_of::<DirInfo>())
            .cast::<u16>();
        std::ptr::copy_nonoverlapping(units.as_ptr(), name_at, units.len());
        if (state.api.add_dir_info)(head, buffer, length, transferred) == 0 {
            return status::SUCCESS;
        }
    }
    (state.api.add_dir_info)(std::ptr::null_mut(), buffer, length, transferred);
    status::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr29_times_go_between_the_guest_and_windows_unchanged() {
        let time = Time {
            seconds: 1_766_000_000,
            nanos: 123_456_700,
        };
        assert_eq!(guest_time(file_time(time)), time);
        assert_eq!(file_time(Time::default()), FROM_1601 * 10_000_000);
    }

    #[test]
    fn x_fr22_each_guest_has_a_name_of_its_own() {
        let shown = ShownAs::new("ubuntu-26.04").unwrap();
        assert_eq!(shown.location(), r"\\dsx\ubuntu-26.04");
        assert_eq!(shown.prefix(), r"\dsx\ubuntu-26.04");
        // A system that shares the kernel of another is named after both.
        let shown = ShownAs::new("ubuntu-26.04+zorin-18-core").unwrap();
        assert_eq!(shown.location(), r"\\dsx\ubuntu-26.04+zorin-18-core");
        assert_eq!(ShownAs::first().location(), LOCATION);
        for name in ["", "..", ".x", r"a\b", "a/b", "a b"] {
            assert!(ShownAs::new(name).is_err(), "{name}");
        }
    }

    #[test]
    fn fr29_a_path_from_windows_is_checked_name_by_name() {
        assert_eq!(names_of(r"\").unwrap(), Vec::<String>::new());
        assert_eq!(
            names_of(r"\sdcard\Download").unwrap(),
            ["sdcard", "Download"]
        );
        assert_eq!(names_of(r"\sdcard\..\data"), Err(errno::EINVAL));
    }

    #[test]
    fn fr29_the_guests_refusals_reach_windows_as_its_own() {
        assert_eq!(status_of(errno::EACCES), status::ACCESS_DENIED);
        assert_eq!(status_of(errno::EROFS), status::MEDIA_WRITE_PROTECTED);
        assert_eq!(status_of(errno::ENOENT), status::OBJECT_NAME_NOT_FOUND);
        assert_eq!(status_of(errno::ENOTCONN), status::DEVICE_NOT_CONNECTED);
    }

    #[test]
    fn fr29_a_folder_is_shown_as_a_folder_with_the_guests_times() {
        let attr = Attr {
            mode: super::super::S_IFDIR | 0o771,
            size: 3,
            id: 9,
            modified: Time {
                seconds: 1,
                nanos: 0,
            },
            ..Attr::default()
        };
        let info = file_info(&attr);
        assert_eq!(info.file_attributes, FOLDER);
        assert_eq!(info.index_number, 9);
        assert_eq!(info.allocation_size, 4096);
        assert_eq!(info.last_write_time, (1 + FROM_1601) * 10_000_000);
    }
}
