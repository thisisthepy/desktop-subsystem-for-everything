//! How Windows asks the person at the computer for their consent: Windows Hello, a password prompt and User
//! Account Control. Who asks, in which words, and what an answer is worth is the subsystem's to say.
//!
//! - Windows Hello signs with a key of the account's, by a name that the subsystem gives ([`sign`]), after its
//!   own check of the person. Whoever decides can check the signature ([`verify_hello_signature`]).
//! - The credential prompt gives what was typed ([`credentials`]), for the account or for any other name.
//! - User Account Control has a program run with an administrator's rights ([`elevate`]).
//!
//! Hello's own dialog has no words of the asker's, so [`ConsentWindow`] says who asks and what for. All of it
//! belongs in a program in the user's session with one thread, which these keep its messages handled on.

use std::path::Path;

use dsx_base::secret::{wipe, Password};
use dsx_base::user::OwnedHandle;
use dsx_process::pipe::wide;
use windows::core::HSTRING;
use windows::Security::Credentials::{
    KeyCredential, KeyCredentialCreationOption, KeyCredentialManager, KeyCredentialStatus,
};
use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};
use windows_future::{AsyncOperationCompletedHandler, IAsyncOperation};
use windows_sys::Win32::Foundation::{ERROR_CANCELLED, ERROR_LOGON_FAILURE, HWND};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};

/// Why nobody consented.
#[derive(Debug)]
pub enum Ended {
    /// The person refused or dismissed it.
    Refused,
    /// It could not be shown; the detail says why.
    Unavailable(String),
}

/// A key Windows Hello made: its public key, and its signature of the challenge.
pub type NewKey = (Vec<u8>, Vec<u8>);

/// What Windows Hello did with a request.
#[derive(Debug)]
pub enum Hello<T> {
    Done(T),
    /// The person chose their password instead of Hello.
    PrefersPassword,
}

/// What was typed into the credential prompt: the name (`DOMAIN\\name`, `name@domain` or `name`), the domain when
/// the prompt gave it apart, and the password.
pub struct Typed {
    pub user: String,
    pub domain: String,
    pub password: Password,
}

/// Whose password is asked for.
#[derive(Debug, Clone, Copy)]
pub enum Whose<'a> {
    /// The account's that this program runs as, as Windows knows it.
    Account,
    /// One that only the asker knows. `was_wrong` has the prompt say that the one before did not match.
    Named { name: &'a str, was_wrong: bool },
}

/// How a program that was to run elevated went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elevated {
    /// It ran, and ended with this code.
    Ended(u32),
    /// The person said no.
    Refused,
    /// Windows could not run it so, for another reason.
    NotShown,
}

/// Whether User Account Control is on, from the `EnableLUA` policy value as the registry holds
/// it (`None` when it cannot be read): on unless it is 0, as Windows has it by default.
pub fn uac_on(enable_lua: Option<u32>) -> bool {
    enable_lua != Some(0)
}

/// Whether User Account Control elevates an administrator without asking, from the
/// `ConsentPromptBehaviorAdmin` policy value as the registry holds it (`None` when it cannot
/// be read). 0 is "Elevate without prompting": no dialog appears at all. Every other value
/// shows one, and so does a value that cannot be read, as Windows asks by default.
pub fn silent_elevation(consent_prompt_behavior_admin: Option<u32>) -> bool {
    consent_prompt_behavior_admin == Some(0)
}

/// Whether an administrator's elevation on this computer shows no dialog: User Account
/// Control is off, or it elevates administrators without asking. Both values are read from
/// the registry at each request.
pub fn elevates_without_dialog(
    enable_lua: Option<u32>,
    consent_prompt_behavior_admin: Option<u32>,
) -> bool {
    !uac_on(enable_lua) || silent_elevation(consent_prompt_behavior_admin)
}

/// The User Account Control policy value `name` (`EnableLUA`, `ConsentPromptBehaviorAdmin`)
/// as the registry holds it now, or `None` when it cannot be read.
pub fn policy_value(name: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD,
    };
    let key = wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System");
    let value = wide(name);
    let mut data = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: NUL-terminated names and a DWORD buffer of the size given.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(data)
}

/// Runs `program` elevated with `parameters`, which brings up the UAC prompt with its name and icon, and
/// waits for its end.
pub fn elevate(program: &Path, parameters: &str) -> Elevated {
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    // SAFETY: this thread's COM, which the shell needs; kept for the life of the program.
    unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    let verb = wide("runas");
    let file = wide(&program.to_string_lossy());
    let parameters = wide(parameters);
    // SAFETY: plain data, zero is its documented initial state.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = parameters.as_ptr();
    info.nShow = SW_HIDE;
    // SAFETY: a filled structure whose strings outlive the call.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let error = std::io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
            Elevated::Refused
        } else {
            Elevated::NotShown
        };
    }
    if info.hProcess.is_null() {
        return Elevated::NotShown;
    }
    let process = OwnedHandle(info.hProcess);
    // SAFETY: the elevated process's handle, owned above.
    unsafe { WaitForSingleObject(process.0, u32::MAX) };
    let mut code = 0;
    // SAFETY: the same handle, and an out pointer that outlives the call.
    if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 {
        return Elevated::NotShown;
    }
    Elevated::Ended(code)
}

/// Whether `signature` is the Windows Hello key `public_key`'s signature of `message`.
/// Hello keys are RSA, their public part an X.509 SubjectPublicKeyInfo, and they sign with
/// RSASSA-PKCS1-v1_5 over SHA-256.
pub fn verify_hello_signature(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
    use windows_sys::Win32::Security::Cryptography::{
        BCryptDestroyKey, BCryptHash, BCryptVerifySignature, CryptDecodeObjectEx,
        CryptImportPublicKeyInfoEx2, BCRYPT_KEY_HANDLE, BCRYPT_PAD_PKCS1,
        BCRYPT_PKCS1_PADDING_INFO, BCRYPT_SHA256_ALGORITHM, BCRYPT_SHA256_ALG_HANDLE,
        CERT_PUBLIC_KEY_INFO, CRYPT_DECODE_ALLOC_FLAG, PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
        X509_PUBLIC_KEY_INFO,
    };
    let (Ok(key_len), Ok(message_len), Ok(signature_len)) = (
        u32::try_from(public_key.len()),
        u32::try_from(message.len()),
        u32::try_from(signature.len()),
    ) else {
        return false;
    };
    let mut info: *mut CERT_PUBLIC_KEY_INFO = std::ptr::null_mut();
    let mut info_len = 0u32;
    // SAFETY: the key's bytes, of their length; Windows allocates the decoded structure,
    // freed below.
    let decoded = unsafe {
        CryptDecodeObjectEx(
            X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
            X509_PUBLIC_KEY_INFO,
            public_key.as_ptr(),
            key_len,
            CRYPT_DECODE_ALLOC_FLAG,
            std::ptr::null(),
            (&mut info as *mut *mut CERT_PUBLIC_KEY_INFO).cast(),
            &mut info_len,
        )
    } != 0;
    if !decoded || info.is_null() {
        return false;
    }
    let mut key: BCRYPT_KEY_HANDLE = std::ptr::null_mut();
    // SAFETY: the structure decoded above; the key handle is destroyed below.
    let imported = unsafe {
        CryptImportPublicKeyInfoEx2(X509_ASN_ENCODING, info, 0, std::ptr::null(), &mut key)
    } != 0;
    // SAFETY: the structure CryptDecodeObjectEx allocated, freed once.
    unsafe { LocalFree(info as HLOCAL) };
    if !imported || key.is_null() {
        return false;
    }
    let mut hash = [0u8; 32];
    // SAFETY: the SHA-256 pseudo-handle, the message of its length and a buffer of 32 bytes.
    let hashed = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            message.as_ptr(),
            message_len,
            hash.as_mut_ptr(),
            hash.len() as u32,
        )
    } == 0;
    let padding = BCRYPT_PKCS1_PADDING_INFO {
        pszAlgId: BCRYPT_SHA256_ALGORITHM,
    };
    // SAFETY: the imported key, its padding, the hash and the signature of their lengths.
    let verified = hashed
        && unsafe {
            BCryptVerifySignature(
                key,
                (&padding as *const BCRYPT_PKCS1_PADDING_INFO).cast(),
                hash.as_ptr(),
                hash.len() as u32,
                signature.as_ptr(),
                signature_len,
                BCRYPT_PAD_PKCS1,
            )
        } == 0;
    // SAFETY: the key imported above, destroyed once.
    unsafe { BCryptDestroyKey(key) };
    verified
}

fn hello_error(error: windows::core::Error) -> Ended {
    Ended::Unavailable(format!("Windows Hello: {error}"))
}
/// What a Hello `status` means; `Ok(None)` for a key that is not there.
fn status_of(status: KeyCredentialStatus) -> Result<Option<Hello<()>>, Ended> {
    if status == KeyCredentialStatus::Success {
        Ok(Some(Hello::Done(())))
    } else if status == KeyCredentialStatus::NotFound {
        Ok(None)
    } else if status == KeyCredentialStatus::UserPrefersPassword {
        Ok(Some(Hello::PrefersPassword))
    } else if status == KeyCredentialStatus::UserCanceled {
        Err(Ended::Refused)
    } else if status == KeyCredentialStatus::SecurityDeviceLocked {
        Err(Ended::Unavailable(
            "Windows Hello is locked after too many tries".to_string(),
        ))
    } else {
        Err(Ended::Unavailable(format!(
            "Windows Hello answered with status {}",
            status.0
        )))
    }
}
/// Whether Windows Hello or a PIN is enrolled for the user this program runs as, or
/// why Windows cannot say.
pub fn hello_enrolled() -> Result<bool, String> {
    match finish(KeyCredentialManager::IsSupportedAsync()) {
        Ok(supported) => Ok(supported),
        Err(Ended::Unavailable(why)) => Err(why),
        Err(Ended::Refused) => Err("the question was cancelled".to_string()),
    }
}
/// Whether Windows Hello is set up for this account. No when Windows cannot say, and
/// the credential prompt asks instead.
pub fn hello_supported() -> bool {
    match finish(KeyCredentialManager::IsSupportedAsync()) {
        Ok(supported) => supported,
        Err(Ended::Unavailable(why)) => {
            eprintln!("Windows Hello cannot be asked, so a password is asked for: {why}");
            false
        }
        Err(Ended::Refused) => false,
    }
}
/// The account's key `name`, or `None` when Windows Hello no longer has it.
pub fn open_key(name: &str) -> Result<Option<KeyCredential>, Ended> {
    let found = finish(KeyCredentialManager::OpenAsync(&HSTRING::from(name)))?;
    match status_of(found.Status().map_err(hello_error)?)? {
        None => Ok(None),
        Some(_) => found.Credential().map(Some).map_err(hello_error),
    }
}
/// Makes the account's key `name` through Windows Hello, replacing any old one, and has it
/// sign `message`: its public key and the signature.
pub fn new_key(name: &str, message: &[u8]) -> Result<Hello<NewKey>, Ended> {
    let made = finish(KeyCredentialManager::RequestCreateAsync(
        &HSTRING::from(name),
        KeyCredentialCreationOption::ReplaceExisting,
    ))?;
    match status_of(made.Status().map_err(hello_error)?)? {
        Some(Hello::Done(())) => {}
        Some(Hello::PrefersPassword) => return Ok(Hello::PrefersPassword),
        None => return Err(Ended::Unavailable("Windows Hello made no key".to_string())),
    }
    let key = made.Credential().map_err(hello_error)?;
    let public_key = bytes_of(
        &key.RetrievePublicKeyWithDefaultBlobType()
            .map_err(hello_error)?,
    )?;
    Ok(match sign(&key, message)? {
        Hello::Done(signature) => Hello::Done((public_key, signature)),
        Hello::PrefersPassword => Hello::PrefersPassword,
    })
}
/// Has Windows Hello sign `message` with `key`, which asks the person first.
pub fn sign(key: &KeyCredential, message: &[u8]) -> Result<Hello<Vec<u8>>, Ended> {
    let writer = DataWriter::new().map_err(hello_error)?;
    writer.WriteBytes(message).map_err(hello_error)?;
    let data = writer.DetachBuffer().map_err(hello_error)?;
    let signed = finish(key.RequestSignAsync(&data))?;
    match status_of(signed.Status().map_err(hello_error)?)? {
        Some(Hello::Done(())) => Ok(Hello::Done(bytes_of(
            &signed.Result().map_err(hello_error)?,
        )?)),
        Some(Hello::PrefersPassword) => Ok(Hello::PrefersPassword),
        None => Ok(Hello::PrefersPassword),
    }
}
fn bytes_of(buffer: &IBuffer) -> Result<Vec<u8>, Ended> {
    let length = buffer.Length().map_err(hello_error)?;
    let reader = DataReader::FromBuffer(buffer).map_err(hello_error)?;
    let mut bytes = vec![0u8; length as usize];
    reader.ReadBytes(&mut bytes).map_err(hello_error)?;
    Ok(bytes)
}

/// Waits for `operation` while this thread handles its window's messages, so the
/// window with the app's name stays drawn; Windows' completion of the operation ends
/// the wait, with no polling.
fn finish<T: windows_core::RuntimeType + 'static>(
    operation: windows::core::Result<IAsyncOperation<T>>,
) -> Result<T, Ended> {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, PostThreadMessageW, TranslateMessage, MSG, WM_QUIT,
    };
    let operation = operation.map_err(hello_error)?;
    // SAFETY: a plain query.
    let thread = unsafe { GetCurrentThreadId() };
    let done = AsyncOperationCompletedHandler::<T>::new(move |_, _| {
        // SAFETY: a message to this program's own thread, which ends its loop below.
        unsafe { PostThreadMessageW(thread, WM_QUIT, 0, 0) };
        Ok(())
    });
    operation.SetCompleted(&done).map_err(hello_error)?;
    loop {
        // SAFETY: plain data, zero is its documented initial state.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: a message for any window of this thread; it waits without polling.
        if unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } <= 0 {
            break;
        }
        // SAFETY: the message just taken.
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    operation.GetResults().map_err(hello_error)
}

/// A window of this program, in front, with the app's name and icon in its title bar
/// and the sentence in it, that the dialogs belong to.
/// Taken down when dropped.
pub struct ConsentWindow(HWND, Option<windows_sys::Win32::Graphics::Gdi::HFONT>);
impl ConsentWindow {
    /// `icon` is the number of this program's group of icons.
    pub fn new(caption: &str, message: &str, icon: u16) -> Result<ConsentWindow, String> {
        use windows_sys::Win32::Graphics::Gdi::{CreateFontIndirectW, HFONT};
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, GetClientRect, GetSystemMetrics, LoadIconW, SendMessageW,
            SetForegroundWindow, SystemParametersInfoW, ICON_BIG, ICON_SMALL, NONCLIENTMETRICSW,
            SM_CXSCREEN, SM_CYSCREEN, SPI_GETNONCLIENTMETRICS, WM_SETFONT, WM_SETICON, WS_CAPTION,
            WS_CHILD, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
        };
        // The dialog class, so the window has a dialog's background and draws no text
        // of its own; the sentence is a static control in it.
        let class = wide("#32770");
        let static_class = wide("STATIC");
        let title = wide(caption);
        let text = wide(message);
        // SAFETY: this program's own module.
        let module = unsafe { GetModuleHandleW(std::ptr::null()) };
        // SAFETY: plain queries.
        let (dpi, screen_x, screen_y) = unsafe {
            (
                GetDpiForSystem().max(96) as i32,
                GetSystemMetrics(SM_CXSCREEN),
                GetSystemMetrics(SM_CYSCREEN),
            )
        };
        let scaled = |n: i32| n * dpi / 96;
        let (width, height) = (scaled(460), scaled(170));
        // SAFETY: a system window class and NUL-terminated strings that outlive the
        // call; the window is destroyed when dropped.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP | WS_CAPTION | WS_VISIBLE,
                (screen_x - width) / 2,
                (screen_y - height) / 2,
                width,
                height,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                module,
                std::ptr::null(),
            )
        };
        if window.is_null() {
            return Err(format!(
                "no window for the question: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: plain data, zero is its documented initial state.
        let mut client: windows_sys::Win32::Foundation::RECT = unsafe { std::mem::zeroed() };
        // SAFETY: the window made above and a RECT to fill.
        unsafe { GetClientRect(window, &mut client) };
        let margin = scaled(16);
        // SAFETY: the window made above as parent, and strings that outlive the call.
        let sentence = unsafe {
            CreateWindowExW(
                0,
                static_class.as_ptr(),
                text.as_ptr(),
                WS_CHILD | WS_VISIBLE,
                margin,
                margin,
                (client.right - 2 * margin).max(1),
                (client.bottom - 2 * margin).max(1),
                window,
                std::ptr::null_mut(),
                module,
                std::ptr::null(),
            )
        };
        // The sentence in the font Windows uses for its own messages.
        // SAFETY: plain data, zero is its documented initial state.
        let mut metrics: NONCLIENTMETRICSW = unsafe { std::mem::zeroed() };
        metrics.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
        // SAFETY: a get action that fills the structure of the size given.
        let read = unsafe {
            SystemParametersInfoW(
                SPI_GETNONCLIENTMETRICS,
                metrics.cbSize,
                (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
                0,
            )
        } != 0;
        let font: Option<HFONT> = if read && !sentence.is_null() {
            // SAFETY: the font Windows described; deleted when the window is dropped.
            let font = unsafe { CreateFontIndirectW(&metrics.lfMessageFont) };
            if !font.is_null() {
                // SAFETY: the static control made above and the font made here.
                unsafe { SendMessageW(sentence, WM_SETFONT, font as usize, 1) };
            }
            Some(font).filter(|font| !font.is_null())
        } else {
            None
        };
        // The icon group by its resource number, as MAKEINTRESOURCE gives it.
        let icon_name = usize::from(icon) as *const u16;
        // SAFETY: this program's module and its own icon resource.
        let icon = unsafe { LoadIconW(module, icon_name) };
        if !icon.is_null() {
            // SAFETY: a window this thread made, and an icon loaded above.
            unsafe {
                SendMessageW(window, WM_SETICON, ICON_BIG as usize, icon as isize);
                SendMessageW(window, WM_SETICON, ICON_SMALL as usize, icon as isize);
            }
        }
        // SAFETY: the same window.
        unsafe { SetForegroundWindow(window) };
        Ok(ConsentWindow(window, font))
    }
}
impl ConsentWindow {
    /// What a dialog over it belongs to.
    pub fn handle(&self) -> HWND {
        self.0
    }
}

impl Drop for ConsentWindow {
    fn drop(&mut self) {
        use windows_sys::Win32::Graphics::Gdi::DeleteObject;
        use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;
        // SAFETY: a window this thread made, destroyed once with its static control.
        unsafe { DestroyWindow(self.0) };
        if let Some(font) = self.1 {
            // SAFETY: the font made for the window, no longer used by it.
            unsafe { DeleteObject(font) };
        }
    }
}

/// Asks for a name and its password in Windows' credential prompt, over `window`, and returns what was typed.
/// Nothing here checks them; the password's copies are wiped.
pub fn credentials(
    window: HWND,
    caption: &str,
    message: &str,
    whose: Whose<'_>,
) -> Result<Typed, Ended> {
    use windows_sys::Win32::Security::Credentials::{
        CredUIPromptForWindowsCredentialsW, CredUnPackAuthenticationBufferW,
        CREDUIWIN_ENUMERATE_CURRENT_USER, CREDUIWIN_GENERIC, CREDUI_INFOW,
        CRED_PACK_PROTECTED_CREDENTIALS,
    };
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    let caption = wide(caption);
    let text = wide(message);
    let info = CREDUI_INFOW {
        cbSize: std::mem::size_of::<CREDUI_INFOW>() as u32,
        hwndParent: window,
        pszMessageText: text.as_ptr(),
        pszCaptionText: caption.as_ptr(),
        hbmBanner: std::ptr::null_mut(),
    };
    let (flags, packed, known, before) = match whose {
        Whose::Account => (
            CREDUIWIN_ENUMERATE_CURRENT_USER,
            CRED_PACK_PROTECTED_CREDENTIALS,
            Vec::new(),
            0,
        ),
        Whose::Named { name, was_wrong } => {
            let before = if was_wrong { ERROR_LOGON_FAILURE } else { 0 };
            (CREDUIWIN_GENERIC, 0, packed_name(name), before)
        }
    };
    let mut package = 0u32;
    let mut buffer: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut size = 0u32;
    // SAFETY: a filled structure whose strings outlive the call; the buffer it hands
    // back is cleared and freed below.
    let status = unsafe {
        CredUIPromptForWindowsCredentialsW(
            &info,
            before,
            &mut package,
            known.as_ptr().cast(),
            known.len() as u32,
            &mut buffer,
            &mut size,
            std::ptr::null_mut(),
            flags,
        )
    };
    if status == ERROR_CANCELLED {
        return Err(Ended::Refused);
    }
    if status != 0 {
        return Err(Ended::Unavailable(format!(
            "the credential prompt failed: {}",
            std::io::Error::from_raw_os_error(status as i32)
        )));
    }
    let mut user = [0u16; 514];
    let mut domain = [0u16; 256];
    let mut password = [0u16; 512];
    let (mut user_len, mut domain_len, mut password_len) = (514u32, 256u32, 512u32);
    // SAFETY: the buffer the prompt gave, of its size, and output buffers of the sizes
    // given. The protected password is decrypted here, in the account's own session,
    // as only this account can.
    let unpacked = unsafe {
        CredUnPackAuthenticationBufferW(
            packed,
            buffer,
            size,
            user.as_mut_ptr(),
            &mut user_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            password.as_mut_ptr(),
            &mut password_len,
        )
    } != 0;
    // SAFETY: the prompt's buffer, cleared before it is freed once.
    unsafe {
        std::ptr::write_bytes(buffer.cast::<u8>(), 0, size as usize);
        CoTaskMemFree(buffer);
    }
    let text_of = |buffer: &[u16]| {
        let end = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..end])
    };
    let given = unpacked.then(|| {
        let end = password
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(password.len());
        // UTF-8 into a buffer that never grows, so no copy of the password is left
        // behind in memory a reallocation freed. One UTF-16 unit is at most 3 bytes.
        let mut typed = Vec::with_capacity(end * 3);
        for unit in char::decode_utf16(password[..end].iter().copied()) {
            let mut utf8 = [0u8; 4];
            let unit = unit.unwrap_or(char::REPLACEMENT_CHARACTER);
            typed.extend_from_slice(unit.encode_utf8(&mut utf8).as_bytes());
            wipe(&mut utf8);
        }
        Typed {
            user: text_of(&user),
            domain: text_of(&domain),
            password: Password::new(typed),
        }
    });
    for unit in password.iter_mut() {
        // A volatile write, so the wipe is not optimised away.
        // SAFETY: a valid element of the buffer.
        unsafe { std::ptr::write_volatile(unit, 0) };
    }
    given.ok_or_else(|| Ended::Unavailable("the credentials could not be read".to_string()))
}

/// `name` as the credential prompt takes what is known before; empty where Windows does not pack it, and the
/// name is typed then.
fn packed_name(name: &str) -> Vec<u8> {
    use windows_sys::Win32::Security::Credentials::CredPackAuthenticationBufferW;
    let (name, none) = (wide(name), [0u16]);
    let mut size = 0u32;
    // SAFETY: strings that end with a zero, and a question for the size alone.
    unsafe {
        CredPackAuthenticationBufferW(
            0,
            name.as_ptr(),
            none.as_ptr(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    let mut packed = vec![0u8; size as usize];
    // SAFETY: the same strings, and a buffer of the size that was said.
    let done = unsafe {
        CredPackAuthenticationBufferW(
            0,
            name.as_ptr(),
            none.as_ptr(),
            packed.as_mut_ptr(),
            &mut size,
        )
    };
    packed.truncate(if done == 0 { 0 } else { size as usize });
    packed
}
