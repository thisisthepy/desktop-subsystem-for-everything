//! The computer's modem through Windows' mobile broadband API (`mbnapi`), the one that gives a
//! desktop program text messages as the network carries them.
//!
//! On a computer without a cellular adapter only its list of adapters is read, and only one
//! notification of a change in it is registered. The modem's objects are made when there is an adapter,
//! and dropped with it. Windows calls those objects on threads of its own, for every change of the
//! SIM, the network, the signal and the messages, so nothing here has a thread, and nothing asks
//! again.
//!
//! Windows' own programs read the same messages. None is deleted here, and none is read before
//! somebody asked for them, as reading one marks it as read.
//!
//! What Windows says when something fails is logged as its number alone: its texts could name
//! what they are about.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use dsx_base::hex;
use windows::core::{implement, IUnknown, Interface, Ref, BSTR, GUID, HRESULT};
use windows::Win32::Foundation::{
    ERROR_NOT_FOUND, ERROR_SERVICE_NOT_ACTIVE, E_ACCESSDENIED, E_HANDLE, E_INVALIDARG,
    E_MBN_BAD_SIM, E_MBN_NOT_REGISTERED, E_MBN_PACKET_SVC_DETACHED, E_MBN_PIN_REQUIRED,
    E_MBN_RADIO_POWER_OFF, E_MBN_SERVICE_NOT_ACTIVATED, E_MBN_SIM_NOT_INSERTED,
    E_MBN_SMS_FILTER_NOT_SUPPORTED, VARIANT_BOOL,
};
use windows::Win32::NetworkManagement::MobileBroadband::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoDecrementMTAUsage, CoIncrementMTAUsage, IConnectionPoint,
    IConnectionPointContainer, CLSCTX_ALL, CO_MTA_USAGE_COOKIE, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows_sys::Win32::Foundation::{HANDLE, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, FreeMibTable, GetIfTable2, NotifyIpInterfaceChange, IF_TYPE_WWANPP,
    IF_TYPE_WWANPP2, MIB_IF_TABLE2, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE,
};
use windows_sys::Win32::Networking::WinSock::AF_UNSPEC;
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_LOCAL_MACHINE, HKEY_USERS, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};

use super::{
    Access, Changed, HostCellular, HostModems, ModemEvent, ModemSink, ModemState, Pdu, Private,
    Received, Registration, SendFailure, Sim, Technology, Watch,
};
use crate::capability_access::{consent_key, KeyWatch, Root};

/// The switch of "Messaging" in Windows' privacy settings.
const MESSAGING: &str = "chat";
const POLICIES: &str = r"Software\Policies\Microsoft\Windows";
const APP_PRIVACY: &str = "AppPrivacy";

/// How this computer finds its modem, for the user with SID `user`.
pub struct Modems {
    user: String,
}

impl Modems {
    pub fn new(user: &str) -> Modems {
        Modems {
            user: user.to_owned(),
        }
    }

    /// The user's own consent store, which is in their hive: this program may be a service.
    fn consent_store(&self) -> String {
        format!(r"{}\{}", self.user, parent(&consent_key(MESSAGING)))
    }
}

/// The key the last one of `path` is in.
fn parent(path: &str) -> &str {
    path.rsplit_once('\\').map_or("", |(parent, _)| parent)
}

impl HostModems for Modems {
    fn adapter(&self) -> bool {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        // SAFETY: Windows writes where the table it made is.
        if unsafe { GetIfTable2(&mut table) } != NO_ERROR || table.is_null() {
            return false;
        }
        // SAFETY: a table of as many rows as it says, which is there until it is freed.
        let rows = unsafe {
            let rows = (&raw const (*table).Table).cast();
            std::slice::from_raw_parts::<windows_sys::Win32::NetworkManagement::IpHelper::MIB_IF_ROW2>(
                rows,
                (*table).NumEntries as usize,
            )
        };
        let found = rows
            .iter()
            .any(|row| matches!(row.Type, IF_TYPE_WWANPP | IF_TYPE_WWANPP2));
        // SAFETY: the table Windows made, once.
        unsafe { FreeMibTable(table.cast()) };
        found
    }

    fn watch_adapters(&self, changed: Changed) -> Result<Watch, String> {
        Ok(Box::new(Adapters::new(changed)?))
    }

    fn open(&self, events: ModemSink) -> Result<Box<dyn HostCellular>, String> {
        Ok(Box::new(Modem::open(events).map_err(|why| {
            format!("Windows does not give the modem ({})", number(why.code()))
        })?))
    }

    fn access(&self) -> Access {
        let policy = policy_number(
            &format!(r"{POLICIES}\{APP_PRIVACY}"),
            "LetAppsAccessMessaging",
        );
        let user = text(
            HKEY_USERS,
            &format!(r"{}\{MESSAGING}", self.consent_store()),
            "Value",
        );
        let machine = text(HKEY_LOCAL_MACHINE, &consent_key(MESSAGING), "Value");
        access_of(policy, [user.as_deref(), machine.as_deref()])
    }

    fn watch_access(&self, changed: Changed) -> Result<Watch, String> {
        let user = self.consent_store();
        let consent = consent_key(MESSAGING);
        let keys = [
            (Root::Users, user.as_str(), MESSAGING),
            (Root::Machine, parent(&consent), MESSAGING),
            (Root::Machine, POLICIES, APP_PRIVACY),
        ];
        let watches: Vec<KeyWatch> = keys
            .into_iter()
            .filter_map(|(root, parent, name)| {
                KeyWatch::start(root, parent, name, Arc::clone(&changed))
            })
            .collect();
        if watches.is_empty() {
            return Err("Windows' settings for messages cannot be followed".into());
        }
        Ok(Box::new(watches))
    }
}

/// Whether programs may have the messages, by the organization's policy (1 allows it and 2 forbids it,
/// whatever the user chose) and by the switches of the user and of the computer.
fn access_of(policy: Option<u32>, switches: [Option<&str>; 2]) -> Access {
    let denied = match policy {
        Some(1) => false,
        Some(2) => true,
        _ => switches
            .into_iter()
            .flatten()
            .any(|it| it.eq_ignore_ascii_case("deny")),
    };
    if denied {
        Access::Denied
    } else {
        Access::Allowed
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn text(root: HKEY, key: &str, name: &str) -> Option<String> {
    let (key, name) = (wide(key), wide(name));
    let mut value = [0u16; 64];
    let mut size = size_of_val(&value) as u32;
    // SAFETY: names that end with a zero, and room of the size given.
    let status = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let length = value.iter().position(|it| *it == 0)?;
    (status == NO_ERROR).then(|| String::from_utf16_lossy(&value[..length]))
}

fn policy_number(key: &str, name: &str) -> Option<u32> {
    let (key, name) = (wide(key), wide(name));
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: names that end with a zero, and room of the size given.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    (status == NO_ERROR).then_some(value)
}

/// Has Windows call when an adapter comes or goes.
struct Adapters {
    handle: HANDLE,
    /// What Windows calls with. It is there until Windows calls no more.
    changed: *mut Changed,
}

// SAFETY: the handle and the function may be used on any thread.
unsafe impl Send for Adapters {}
// SAFETY: nothing is changed but by dropping it.
unsafe impl Sync for Adapters {}

unsafe extern "system" fn adapters_changed(
    changed: *const c_void,
    _: *const MIB_IPINTERFACE_ROW,
    _: MIB_NOTIFICATION_TYPE,
) {
    // SAFETY: the function outlives the notification.
    unsafe { (*changed.cast::<Changed>())() }
}

impl Adapters {
    fn new(changed: Changed) -> Result<Adapters, String> {
        let mut this = Adapters {
            handle: std::ptr::null_mut(),
            changed: Box::into_raw(Box::new(changed)),
        };
        // SAFETY: Windows writes a handle, and calls with what `this` keeps until it is dropped.
        let error = unsafe {
            NotifyIpInterfaceChange(
                AF_UNSPEC,
                Some(adapters_changed),
                this.changed.cast(),
                false,
                &mut this.handle,
            )
        };
        if error != NO_ERROR {
            this.handle = std::ptr::null_mut();
            return Err(format!(
                "Windows tells of no change of an adapter ({error})"
            ));
        }
        Ok(this)
    }
}

impl Drop for Adapters {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: a handle of this one's. The call waits for a notification under way.
            unsafe { CancelMibChangeNotify2(self.handle) };
        }
        // SAFETY: made by `new`, and nobody calls it any more.
        drop(unsafe { Box::from_raw(self.changed) });
    }
}

/// Keeps the process's multithreaded apartment, which every thread that joined none is in. The
/// modem's objects live there, and Windows calls the sink in it.
struct Apartment(CO_MTA_USAGE_COOKIE);

impl Apartment {
    fn new() -> windows::core::Result<Apartment> {
        // SAFETY: balanced when this is dropped.
        Ok(Apartment(unsafe { CoIncrementMTAUsage() }?))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: the cookie `new` was given.
        let _ = unsafe { CoDecrementMTAUsage(self.0) };
    }
}

/// The modem as it is lent out. Dropping it ends Windows' calls.
struct Modem(Arc<Open>);

struct Open {
    events: ModemSink,
    closed: AtomicBool,
    /// Somebody asked for the messages, so what arrives is read.
    wanted: AtomicBool,
    /// The store could not be read when it was asked for.
    unread: AtomicBool,
    /// How often a change was heard of since somebody began to tell of it.
    telling: AtomicUsize,
    requests: Mutex<Requests>,
    advised: Mutex<Vec<(IConnectionPoint, u32)>>,
    /// The modem in use.
    current: Mutex<Option<IMbnInterface>>,
    manager: IMbnInterfaceManager,
    /// After everything that lives in it.
    _apartment: Apartment,
}

// SAFETY: the objects are of the multithreaded apartment, which `_apartment` keeps, and the
// threads that call here (the subsystem's, the thread pool's and Windows' own) are in it.
unsafe impl Send for Open {}
// SAFETY: as above; what changes is behind locks.
unsafe impl Sync for Open {}

/// What was asked of Windows, by the number Windows gave it.
#[derive(Default)]
struct Requests {
    waiting: Vec<(u32, Asked)>,
    /// Calls that have not returned their number yet.
    calls: usize,
    /// What Windows already answered to numbers that no call has returned yet.
    early: Vec<(u32, Answer)>,
}

enum Asked {
    Send {
        id: u32,
        reference: u8,
    },
    Read {
        what: MBN_SMS_FLAG,
        so_far: Vec<Received>,
    },
}

enum Answer {
    Sent(HRESULT),
    Read {
        messages: Vec<Received>,
        more: bool,
        status: HRESULT,
    },
}

impl Requests {
    /// What `answer` ends, if it is of a request of ours and the last to it.
    fn take(&mut self, request: u32, answer: Answer) -> Option<(Asked, HRESULT)> {
        let Some(at) = self.waiting.iter().position(|(it, _)| *it == request) else {
            if self.calls > 0 {
                self.early.push((request, answer));
            }
            return None;
        };
        let status = match answer {
            Answer::Sent(status) => status,
            Answer::Read {
                messages,
                more,
                status,
            } => {
                if let Asked::Read { so_far, .. } = &mut self.waiting[at].1 {
                    so_far.extend(messages);
                }
                if more && status.is_ok() {
                    return None;
                }
                status
            }
        };
        Some((self.waiting.remove(at).1, status))
    }

    /// A call returned: with the number of what was `asked`, or without one. Returns what has
    /// ended meanwhile.
    fn returned(&mut self, asked: Option<(u32, Asked)>) -> Option<(Asked, HRESULT)> {
        self.calls -= 1;
        let mut ended = None;
        if let Some((request, asked)) = asked {
            self.waiting.push((request, asked));
            let (ours, others) = std::mem::take(&mut self.early)
                .into_iter()
                .partition(|(it, _)| *it == request);
            self.early = others;
            for (request, answer) in ours {
                ended = self.take(request, answer).or(ended);
            }
        }
        if self.calls == 0 {
            // Those of other programs.
            self.early.clear();
        }
        ended
    }
}

fn locked<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Modem {
    fn open(events: ModemSink) -> windows::core::Result<Modem> {
        let apartment = Apartment::new()?;
        // SAFETY: a class of Windows' own, made in the apartment just kept.
        let manager: IMbnInterfaceManager =
            unsafe { CoCreateInstance(&MbnInterfaceManager, None, CLSCTX_ALL) }?;
        let open = Arc::new(Open {
            events,
            closed: AtomicBool::new(false),
            wanted: AtomicBool::new(false),
            unread: AtomicBool::new(false),
            telling: AtomicUsize::new(0),
            requests: Mutex::default(),
            advised: Mutex::default(),
            current: Mutex::new(None),
            manager,
            _apartment: apartment,
        });
        // From here on, dropping it ends the calls that began.
        let modem = Modem(open);
        modem.0.listen()?;
        // After that, so that a modem that comes meanwhile is not missed.
        modem.0.choose();
        modem.0.tell();
        Ok(modem)
    }
}

impl Drop for Modem {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::SeqCst);
        // Not under the lock: Windows may be calling just now.
        let advised = std::mem::take(&mut *locked(&self.0.advised));
        for (point, cookie) in advised {
            // SAFETY: what `listen` registered, once.
            let _ = unsafe { point.Unadvise(cookie) };
        }
    }
}

impl HostCellular for Modem {
    fn read_store(&self) {
        self.0.wanted.store(true, Ordering::SeqCst);
        self.0.read(MBN_SMS_FLAG_ALL);
    }

    fn send(&self, id: u32, pdu: &Pdu) {
        let asked = Asked::Send {
            id,
            reference: reference_of(pdu),
        };
        let text = BSTR::from(hex::encode(pdu.bytes()).to_uppercase());
        // As +CMGS counts it: without the service centre's address.
        let size = pdu.message().len() as u8;
        // SAFETY: a string of hexadecimal digits, and how many octets the message in it has.
        self.0
            .ask(asked, |sms| unsafe { sms.SmsSendPdu(&text, size) });
    }
}

/// The message's own number for itself (TP-MR). Windows does not say which one the modem used.
fn reference_of(pdu: &Pdu) -> u8 {
    pdu.message().get(1).copied().unwrap_or(0)
}

impl Open {
    fn listen(self: &Arc<Self>) -> windows::core::Result<()> {
        let container: IConnectionPointContainer = self.manager.cast()?;
        let sink: IMbnInterfaceManagerEvents = Sink(Arc::downgrade(self)).into();
        let sink: IUnknown = sink.cast()?;
        let kinds: [&GUID; 5] = [
            &IMbnInterfaceManagerEvents::IID,
            &IMbnInterfaceEvents::IID,
            &IMbnRegistrationEvents::IID,
            &IMbnSignalEvents::IID,
            &IMbnSmsEvents::IID,
        ];
        for kind in kinds {
            // SAFETY: the sink implements each of these, and ends with the registration.
            let (point, cookie) = unsafe {
                let point = container.FindConnectionPoint(kind)?;
                let cookie = point.Advise(&sink)?;
                (point, cookie)
            };
            locked(&self.advised).push((point, cookie));
        }
        Ok(())
    }

    fn report(&self, event: ModemEvent) {
        if !self.closed.load(Ordering::SeqCst) {
            (self.events)(event);
        }
    }

    /// Uses the first modem of a GSM kind there is. One that is in use stays.
    fn choose(&self) {
        // SAFETY: a call that returns an array of its own, or none when there is no modem.
        let found = unsafe { self.manager.GetInterfaces() }.ok();
        let modems = found
            .map(OwnedArray)
            .map(|it| objects::<IMbnInterface>(it.0));
        let modem = modems.into_iter().flatten().find(speaks_gsm);
        let mut current = locked(&self.current);
        if current.is_none() {
            *current = modem;
        }
    }

    /// Says what the modem is like now.
    fn tell(&self) {
        // Windows may call on two threads at once. The one that is here already looks once more, so
        // the last state told is the newest, and no call of Windows' waits for another.
        if self.telling.fetch_add(1, Ordering::SeqCst) > 0 {
            return;
        }
        loop {
            let seen = self.telling.load(Ordering::SeqCst);
            let modem = locked(&self.current).clone();
            let state = modem.as_ref().map(state).unwrap_or_default();
            self.report(ModemEvent::State(state));
            let done = self
                .telling
                .compare_exchange(seen, 0, Ordering::SeqCst, Ordering::SeqCst);
            if done.is_ok() {
                return;
            }
        }
    }

    /// A modem went away. Another one may be there.
    fn removed(&self, gone: &IMbnInterface) {
        // SAFETY: calls that return a string of their own.
        let id = |it: &IMbnInterface| unsafe { it.InterfaceID() }.ok();
        let current = locked(&self.current).clone();
        if current.is_some_and(|it| id(&it) != id(gone)) {
            return;
        }
        *locked(&self.current) = None;
        // What it was still asked for has no end any more.
        let waiting = std::mem::take(&mut locked(&self.requests).waiting);
        for (_, asked) in waiting {
            self.ended(asked, E_HANDLE);
        }
        self.choose();
        self.tell();
    }

    fn read(&self, what: MBN_SMS_FLAG) {
        let filter = MBN_SMS_FILTER {
            flag: what,
            messageIndex: MBN_MESSAGE_INDEX_NONE.0 as u32,
        };
        let asked = Asked::Read {
            what,
            so_far: Vec::new(),
        };
        // SAFETY: a filter that is there for the call.
        self.ask(asked, |sms| unsafe {
            sms.SmsRead(&filter, MBN_SMS_FORMAT_PDU)
        });
    }

    /// Asks the modem for something Windows answers later.
    fn ask(&self, asked: Asked, call: impl FnOnce(&IMbnSms) -> windows::core::Result<u32>) {
        let modem = locked(&self.current).clone();
        let sms = modem
            .ok_or(E_HANDLE.into())
            .and_then(|it| it.cast::<IMbnSms>());
        let sms = match sms {
            Ok(sms) => sms,
            Err(why) => return self.ended(asked, why.code()),
        };
        locked(&self.requests).calls += 1;
        // Not under the lock: Windows may answer on another thread before the call returns.
        let ended = match call(&sms) {
            Ok(request) => locked(&self.requests).returned(Some((request, asked))),
            Err(why) => {
                locked(&self.requests).returned(None);
                Some((asked, why.code()))
            }
        };
        if let Some((asked, status)) = ended {
            self.ended(asked, status);
        }
    }

    fn answered(&self, request: u32, answer: Answer) {
        let ended = locked(&self.requests).take(request, answer);
        if let Some((asked, status)) = ended {
            self.ended(asked, status);
        }
    }

    fn ended(&self, asked: Asked, status: HRESULT) {
        match asked {
            Asked::Send { id, reference } => {
                let result = if status.is_ok() {
                    Ok(reference)
                } else {
                    Err(failure_of(status))
                };
                self.report(ModemEvent::Sent { id, result });
            }
            Asked::Read { what, so_far } if status.is_ok() => {
                self.unread.store(false, Ordering::SeqCst);
                if what == MBN_SMS_FLAG_ALL {
                    self.report(ModemEvent::Store(so_far));
                } else {
                    for received in so_far {
                        self.report(ModemEvent::Arrived(received));
                    }
                }
            }
            // Every modem gives the new ones, and not every one all of them.
            Asked::Read { what, .. }
                if what == MBN_SMS_FLAG_ALL && status == E_MBN_SMS_FILTER_NOT_SUPPORTED =>
            {
                self.read(MBN_SMS_FLAG_NEW);
            }
            Asked::Read { .. } => {
                self.unread.store(true, Ordering::SeqCst);
                self.report(ModemEvent::StoreUnreadable(format!(
                    "Windows does not give the modem's messages ({})",
                    number(status)
                )));
            }
        }
    }

    /// Something changed in the modem's store.
    fn store_changed(&self, sms: &IMbnSms) {
        if !self.wanted.load(Ordering::SeqCst) {
            return;
        }
        // SAFETY: a call that returns numbers.
        let Ok(status) = (unsafe { sms.GetSmsStatus() }) else {
            return;
        };
        let new = status.flag & MBN_SMS_FLAG_NEW_MESSAGE.0 as u32 != 0;
        if new || self.unread.load(Ordering::SeqCst) {
            // All of them: one word of Windows' may stand for several that arrived together.
            self.read(MBN_SMS_FLAG_ALL);
        }
    }
}

fn number(status: HRESULT) -> String {
    format!("{:#010X}", status.0 as u32)
}

fn failure_of(status: HRESULT) -> SendFailure {
    const NO_SERVICE: [HRESULT; 8] = [
        E_MBN_SIM_NOT_INSERTED,
        E_MBN_BAD_SIM,
        E_MBN_PIN_REQUIRED,
        E_MBN_NOT_REGISTERED,
        E_MBN_RADIO_POWER_OFF,
        E_MBN_SERVICE_NOT_ACTIVATED,
        E_MBN_PACKET_SVC_DETACHED,
        E_HANDLE,
    ];
    if NO_SERVICE.contains(&status)
        || status == ERROR_NOT_FOUND.to_hresult()
        || status == ERROR_SERVICE_NOT_ACTIVE.to_hresult()
    {
        SendFailure::NoService
    } else if status == E_ACCESSDENIED {
        SendFailure::Refused
    } else if status == E_INVALIDARG {
        SendFailure::Malformed
    } else {
        SendFailure::Failed(None)
    }
}

/// An array Windows made for this program, freed with what is in it.
struct OwnedArray(*mut SAFEARRAY);

impl Drop for OwnedArray {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: an array of this one's.
            let _ = unsafe { SafeArrayDestroy(self.0) };
        }
    }
}

/// What `take` makes of each pointer in `array`, which has pointers of one kind in it.
fn each<T>(array: *const SAFEARRAY, take: impl Fn(&*mut c_void) -> Option<T>) -> Vec<T> {
    if array.is_null() {
        return Vec::new();
    }
    // SAFETY: an array of Windows', which has one dimension.
    let bounds = unsafe { (SafeArrayGetLBound(array, 1), SafeArrayGetUBound(array, 1)) };
    let (Ok(low), Ok(high)) = bounds else {
        return Vec::new();
    };
    let count = usize::try_from(i64::from(high) - i64::from(low) + 1).unwrap_or(0);
    let mut data: *mut c_void = std::ptr::null_mut();
    // SAFETY: Windows writes where the contents are; they are let go of below.
    if count == 0 || unsafe { SafeArrayAccessData(array, &mut data) }.is_err() {
        return Vec::new();
    }
    // SAFETY: as many pointers as the bounds say, there until they are let go of.
    let all = unsafe { std::slice::from_raw_parts(data.cast::<*mut c_void>(), count) };
    let taken = all.iter().filter_map(take).collect();
    // SAFETY: balances the call above.
    let _ = unsafe { SafeArrayUnaccessData(array) };
    taken
}

/// The objects in `array` that are a `T`.
fn objects<T: Interface>(array: *const SAFEARRAY) -> Vec<T> {
    each(array, |at| {
        // SAFETY: an object of the array's, or null, which is borrowed while the array is there.
        unsafe { IUnknown::from_raw_borrowed(at) }?.cast().ok()
    })
}

fn strings(array: *const SAFEARRAY) -> Vec<String> {
    each(array, |at| {
        // SAFETY: a string of the array's, or null, which is not freed here.
        let text = unsafe { std::mem::ManuallyDrop::new(BSTR::from_raw(at.cast())) };
        Some(text.to_string())
    })
}

/// The messages someone sent to this SIM, in `array`. A draft or a message sent from here is none.
fn messages(array: *const SAFEARRAY, stored: bool) -> Vec<Received> {
    let message = |it: IMbnSmsReadMsgPdu| {
        // SAFETY: calls that return numbers and a string of their own.
        let (index, status, pdu) = unsafe { (it.Index(), it.Status(), it.PduData()) };
        if stored && !matches!(status, Ok(MBN_MSG_STATUS_NEW | MBN_MSG_STATUS_OLD)) {
            return None;
        }
        Some(Received {
            index: if stored { Some(index.ok()?) } else { None },
            pdu: Pdu::new(hex::decode(&pdu.ok()?.to_string())?).ok()?,
        })
    };
    objects::<IMbnSmsReadMsgPdu>(array)
        .into_iter()
        .filter_map(message)
        .collect()
}

/// What only the modem itself says of itself.
#[derive(Default)]
struct Kind {
    gsm: bool,
    device_id: String,
}

fn kind(modem: &IMbnInterface) -> Option<Kind> {
    let mut caps = MBN_INTERFACE_CAPS::default();
    // SAFETY: Windows fills the structure in; its strings are this program's from then on.
    unsafe { modem.GetInterfaceCapability(&mut caps) }.ok()?;
    let own = std::mem::ManuallyDrop::into_inner;
    let device_id = own(caps.deviceID).to_string();
    for unused in [
        caps.customDataClass,
        caps.customBandClass,
        caps.manufacturer,
        caps.model,
        caps.firmwareInfo,
    ] {
        drop(own(unused));
    }
    Some(Kind {
        gsm: caps.cellularClass.0 & MBN_CELLULAR_CLASS_GSM.0 != 0,
        device_id,
    })
}

/// Whether the modem speaks what this program does. One that does not say yet may.
fn speaks_gsm(modem: &IMbnInterface) -> bool {
    kind(modem).is_none_or(|it| it.gsm)
}

fn sim_of(ready: MBN_READY_STATE) -> Sim {
    match ready {
        // One that was never activated is there all the same; its network says no.
        MBN_READY_STATE_INITIALIZED | MBN_READY_STATE_NOT_ACTIVATED => Sim::Ready,
        MBN_READY_STATE_SIM_NOT_INSERTED
        | MBN_READY_STATE_BAD_SIM
        | MBN_READY_STATE_NO_ESIM_PROFILE => Sim::Absent,
        MBN_READY_STATE_DEVICE_LOCKED | MBN_READY_STATE_DEVICE_BLOCKED => Sim::Locked,
        _ => Sim::Unknown,
    }
}

fn registration_of(state: MBN_REGISTER_STATE) -> Registration {
    match state {
        MBN_REGISTER_STATE_HOME => Registration::Home,
        MBN_REGISTER_STATE_ROAMING | MBN_REGISTER_STATE_PARTNER => Registration::Roaming,
        MBN_REGISTER_STATE_SEARCHING => Registration::Searching,
        MBN_REGISTER_STATE_DENIED => Registration::Denied,
        _ => Registration::None,
    }
}

/// The newest kind of network among those in `classes`. 5G beside an LTE network is LTE's to
/// everything but data.
fn technology_of(classes: u32) -> Technology {
    let any = |of: &[MBN_DATA_CLASS]| of.iter().any(|it| classes & it.0 as u32 != 0);
    if any(&[MBN_DATA_CLASS_5G_SA]) {
        Technology::Nr
    } else if any(&[MBN_DATA_CLASS_LTE, MBN_DATA_CLASS_5G_NSA]) {
        Technology::Lte
    } else if any(&[
        MBN_DATA_CLASS_UMTS,
        MBN_DATA_CLASS_HSDPA,
        MBN_DATA_CLASS_HSUPA,
    ]) {
        Technology::Umts
    } else if any(&[MBN_DATA_CLASS_GPRS, MBN_DATA_CLASS_EDGE]) {
        Technology::Gsm
    } else {
        Technology::Unknown
    }
}

/// The digits `text` begins with: a SIM's number may be filled up with an F.
fn digits(text: &str) -> &str {
    let end = text.find(|it: char| !it.is_ascii_digit());
    &text[..end.unwrap_or(text.len())]
}

/// What the modem is like now. What Windows does not know yet comes with a later word of it.
fn state(modem: &IMbnInterface) -> ModemState {
    let mut state = ModemState::default();
    // SAFETY: a call that returns a number.
    let ready = unsafe { modem.GetReadyState() };
    state.sim = ready.map_or(Sim::Unknown, sim_of);
    state.device_id = Private::new(kind(modem).unwrap_or_default().device_id);
    if state.sim == Sim::Ready || state.sim == Sim::Locked {
        // SAFETY: a call that returns an object of its own.
        if let Ok(who) = unsafe { modem.GetSubscriberInformation() } {
            // SAFETY: as above.
            let (sim, user, numbers) =
                unsafe { (who.SimIccID(), who.SubscriberID(), who.TelephoneNumbers()) };
            state.sim_id = Private::new(digits(&sim.unwrap_or_default().to_string()));
            state.subscriber = Private::new(digits(&user.unwrap_or_default().to_string()));
            let numbers = numbers.map(OwnedArray).map(|it| strings(it.0));
            let first = numbers
                .unwrap_or_default()
                .into_iter()
                .find(|it| !it.is_empty());
            state.number = Private::new(first.unwrap_or_default());
        }
    }
    if let Ok(network) = modem.cast::<IMbnRegistration>() {
        // SAFETY: calls that return numbers and strings of their own.
        let (registered, id, name, classes) = unsafe {
            (
                network.GetRegisterState(),
                network.GetProviderID(),
                network.GetProviderName(),
                network.GetCurrentDataClass(),
            )
        };
        state.registration = registered.map_or(Registration::None, registration_of);
        if matches!(
            state.registration,
            Registration::Home | Registration::Roaming
        ) {
            state.operator = digits(&id.unwrap_or_default().to_string()).to_owned();
            state.operator_name = name.unwrap_or_default().to_string();
            state.technology = technology_of(classes.unwrap_or_default());
        }
    }
    if let Ok(signal) = modem.cast::<IMbnSignal>() {
        // SAFETY: a call that returns a number: from 0 to 31, or 99 when it is not known.
        let heard = unsafe { signal.GetSignalStrength() }.ok();
        state.signal = heard
            .and_then(|it| u8::try_from(it).ok())
            .filter(|it| *it <= 31);
    }
    state
}

/// What Windows calls.
#[implement(
    IMbnInterfaceManagerEvents,
    IMbnInterfaceEvents,
    IMbnRegistrationEvents,
    IMbnSignalEvents,
    IMbnSmsEvents
)]
struct Sink(Weak<Open>);

type Heard = windows::core::Result<()>;

impl Sink {
    fn with(&self, then: impl FnOnce(&Open)) -> Heard {
        if let Some(open) = self.0.upgrade() {
            if !open.closed.load(Ordering::SeqCst) {
                then(&open);
            }
        }
        Ok(())
    }
}

impl IMbnInterfaceManagerEvents_Impl for Sink_Impl {
    fn OnInterfaceArrival(&self, _: Ref<IMbnInterface>) -> Heard {
        self.with(|open| {
            open.choose();
            open.tell();
        })
    }

    fn OnInterfaceRemoval(&self, gone: Ref<IMbnInterface>) -> Heard {
        let gone = gone.ok()?;
        self.with(|open| open.removed(gone))
    }
}

impl IMbnInterfaceEvents_Impl for Sink_Impl {
    fn OnInterfaceCapabilityAvailable(&self, _: Ref<IMbnInterface>) -> Heard {
        self.with(Open::tell)
    }

    fn OnSubscriberInformationChange(&self, _: Ref<IMbnInterface>) -> Heard {
        self.with(Open::tell)
    }

    fn OnReadyStateChange(&self, _: Ref<IMbnInterface>) -> Heard {
        self.with(Open::tell)
    }

    fn OnEmergencyModeChange(&self, _: Ref<IMbnInterface>) -> Heard {
        Ok(())
    }

    fn OnHomeProviderAvailable(&self, _: Ref<IMbnInterface>) -> Heard {
        Ok(())
    }

    fn OnPreferredProvidersChange(&self, _: Ref<IMbnInterface>) -> Heard {
        Ok(())
    }

    fn OnSetPreferredProvidersComplete(&self, _: Ref<IMbnInterface>, _: u32, _: HRESULT) -> Heard {
        Ok(())
    }

    fn OnScanNetworkComplete(&self, _: Ref<IMbnInterface>, _: u32, _: HRESULT) -> Heard {
        Ok(())
    }
}

impl IMbnRegistrationEvents_Impl for Sink_Impl {
    fn OnRegisterModeAvailable(&self, _: Ref<IMbnRegistration>) -> Heard {
        Ok(())
    }

    fn OnRegisterStateChange(&self, _: Ref<IMbnRegistration>) -> Heard {
        self.with(Open::tell)
    }

    fn OnPacketServiceStateChange(&self, _: Ref<IMbnRegistration>) -> Heard {
        self.with(Open::tell)
    }

    fn OnSetRegisterModeComplete(&self, _: Ref<IMbnRegistration>, _: u32, _: HRESULT) -> Heard {
        Ok(())
    }
}

impl IMbnSignalEvents_Impl for Sink_Impl {
    fn OnSignalStateChange(&self, _: Ref<IMbnSignal>) -> Heard {
        self.with(Open::tell)
    }
}

impl IMbnSmsEvents_Impl for Sink_Impl {
    fn OnSmsConfigurationChange(&self, _: Ref<IMbnSms>) -> Heard {
        Ok(())
    }

    fn OnSetSmsConfigurationComplete(&self, _: Ref<IMbnSms>, _: u32, _: HRESULT) -> Heard {
        Ok(())
    }

    fn OnSmsSendComplete(&self, _: Ref<IMbnSms>, request: u32, status: HRESULT) -> Heard {
        self.with(|open| open.answered(request, Answer::Sent(status)))
    }

    fn OnSmsReadComplete(
        &self,
        _: Ref<IMbnSms>,
        format: MBN_SMS_FORMAT,
        read: *const SAFEARRAY,
        more: VARIANT_BOOL,
        request: u32,
        status: HRESULT,
    ) -> Heard {
        self.with(|open| {
            let read = if format == MBN_SMS_FORMAT_PDU && status.is_ok() {
                messages(read, true)
            } else {
                Vec::new()
            };
            let answer = Answer::Read {
                messages: read,
                more: more.as_bool(),
                status,
            };
            open.answered(request, answer);
        })
    }

    fn OnSmsNewClass0Message(
        &self,
        _: Ref<IMbnSms>,
        format: MBN_SMS_FORMAT,
        read: *const SAFEARRAY,
    ) -> Heard {
        self.with(|open| {
            if format == MBN_SMS_FORMAT_PDU {
                for received in messages(read, false) {
                    open.report(ModemEvent::Arrived(received));
                }
            }
        })
    }

    fn OnSmsDeleteComplete(&self, _: Ref<IMbnSms>, _: u32, _: HRESULT) -> Heard {
        Ok(())
    }

    fn OnSmsStatusChange(&self, sms: Ref<IMbnSms>) -> Heard {
        let sms = sms.ok()?;
        self.with(|open| open.store_changed(sms))
    }
}

/// None of these reaches this computer's modem or its settings.
#[cfg(test)]
mod tests {
    use super::*;

    fn received(index: u32) -> Received {
        Received {
            index: Some(index),
            pdu: Pdu::new(vec![0, 4, 1]).unwrap(),
        }
    }

    fn read(messages: Vec<Received>, more: bool) -> Answer {
        Answer::Read {
            messages,
            more,
            status: HRESULT(0),
        }
    }

    fn asks_for_all() -> Asked {
        Asked::Read {
            what: MBN_SMS_FLAG_ALL,
            so_far: Vec::new(),
        }
    }

    #[test]
    fn fr62_the_hosts_messaging_switch_and_its_policy_apply() {
        for (policy, switches, access) in [
            (None, [None, None], Access::Allowed),
            (None, [Some("Allow"), Some("Allow")], Access::Allowed),
            (None, [Some("Deny"), Some("Allow")], Access::Denied),
            (None, [Some("Allow"), Some("Deny")], Access::Denied),
            (Some(0), [Some("Deny"), None], Access::Denied),
            (Some(1), [Some("Deny"), None], Access::Allowed),
            (Some(2), [Some("Allow"), Some("Allow")], Access::Denied),
        ] {
            assert_eq!(
                access_of(policy, switches),
                access,
                "{policy:?} {switches:?}"
            );
        }
        assert_eq!(parent(r"a\b\chat"), r"a\b");
    }

    #[test]
    fn fr62_what_windows_says_of_the_modem_is_what_the_guest_is_told() {
        assert_eq!(sim_of(MBN_READY_STATE_INITIALIZED), Sim::Ready);
        assert_eq!(sim_of(MBN_READY_STATE_DEVICE_LOCKED), Sim::Locked);
        assert_eq!(sim_of(MBN_READY_STATE_SIM_NOT_INSERTED), Sim::Absent);
        assert_eq!(sim_of(MBN_READY_STATE_NO_ESIM_PROFILE), Sim::Absent);
        // A modem that is only starting has not lost its SIM.
        assert_eq!(sim_of(MBN_READY_STATE_OFF), Sim::Unknown);
        assert_eq!(
            registration_of(MBN_REGISTER_STATE_PARTNER),
            Registration::Roaming
        );
        for (classes, technology) in [
            (0, Technology::Unknown),
            (1 | 2, Technology::Gsm),
            (2 | 4 | 8, Technology::Umts),
            (8 | 32, Technology::Lte),
            (32 | 64, Technology::Lte),
            (32 | 128, Technology::Nr),
        ] {
            assert_eq!(technology_of(classes), technology, "{classes}");
        }
        assert_eq!(digits("8900100000000000013F"), "8900100000000000013");
        assert_eq!(digits(""), "");
    }

    #[test]
    fn fr62_a_message_that_fails_says_why() {
        assert_eq!(failure_of(E_MBN_SIM_NOT_INSERTED), SendFailure::NoService);
        assert_eq!(
            failure_of(ERROR_NOT_FOUND.to_hresult()),
            SendFailure::NoService
        );
        assert_eq!(failure_of(E_ACCESSDENIED), SendFailure::Refused);
        assert_eq!(failure_of(E_INVALIDARG), SendFailure::Malformed);
        assert_eq!(failure_of(HRESULT(-1)), SendFailure::Failed(None));
        assert_eq!(number(E_MBN_SIM_NOT_INSERTED), "0x8054820A");
    }

    #[test]
    fn fr62_a_large_store_is_whole_when_its_last_part_is_there() {
        let mut requests = Requests {
            calls: 1,
            ..Requests::default()
        };
        assert!(requests.returned(Some((5, asks_for_all()))).is_none());
        assert!(requests.take(5, read(vec![received(1)], true)).is_none());
        let Some((Asked::Read { so_far, .. }, status)) =
            requests.take(5, read(vec![received(2)], false))
        else {
            panic!("the store was not whole");
        };
        assert!(status.is_ok());
        assert_eq!(so_far, vec![received(1), received(2)]);
        assert!(requests.take(5, read(vec![], false)).is_none());
    }

    #[test]
    fn fr62_an_answer_that_comes_before_the_calls_own_return_is_not_lost() {
        let mut requests = Requests {
            calls: 1,
            ..Requests::default()
        };
        assert!(requests.take(9, Answer::Sent(E_HANDLE)).is_none());
        assert!(requests.take(5, Answer::Sent(HRESULT(0))).is_none());
        let asked = Asked::Send {
            id: 3,
            reference: 7,
        };
        assert!(matches!(
            requests.returned(Some((5, asked))),
            Some((
                Asked::Send {
                    id: 3,
                    reference: 7
                },
                HRESULT(0)
            ))
        ));
        // What other programs asked for is not kept.
        assert!(requests.early.is_empty());
        assert!(requests.take(9, Answer::Sent(HRESULT(0))).is_none());
        assert!(requests.early.is_empty());
    }
}
