//! The host's cellular modem, lent to the guest for text messages: its SIM, its network and SMS.
//!
//! The guest's radio HAL shows the guest's telephony the host's SIM and network, hands it the
//! messages that arrive and gives the host those the guest's apps send. Messages cross as the
//! PDUs the network carries (3GPP TS 23.040), which both a modem and a guest's telephony speak. The
//! modem is never handed over: the host's own connection and its other programs keep it.
//!
//! [`Rules`] holds what does not depend on the host, as a state that is told what happened and
//! answers with the [`Step`]s to take. [`Cellular`] drives it with a host's [`HostModems`]. The
//! rules are:
//!
//! - A computer without a cellular adapter is never asked about a modem. One with an adapter says
//!   itself what changes ([`ModemEvent`]); nothing here asks twice, and nothing runs on a timer.
//! - A guest has telephony only when it was started with it, which [`Rules::starts_with_telephony`]
//!   decides: there is a SIM, and the user has not turned the feature off. A SIM that comes
//!   later is offered to the user once for each run of the guest ([`Step::OfferRestart`]).
//! - A message is handed to the guest until the guest says it has it, one at a time, and
//!   never again after that, also not in the guest's next run ([`Kept`]). Messages stay in the
//!   modem's own store, which other programs of the host read too, so what the guest has is
//!   remembered here, as hashes.
//! - A message of the guest's is given to the modem once. Whatever comes of it goes back to the guest, and
//!   nothing here sends it again.
//! - A delivery report reaches the guest only when it is certain which message it is about.
//! - While the host's user keeps programs from the messages, none crosses in either direction.
//! - Numbers, texts and what names a SIM are [`Private`] or in a [`Pdu`], and neither prints what
//!   it holds.

#[cfg(any(test, feature = "fake-modem"))]
pub mod fake;
#[cfg(windows)]
#[path = "cellular.mingw.rs"]
mod host;
mod messages;
mod reports;

#[cfg(windows)]
pub use host::Modems;
pub use messages::is_host_message;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use dsx_base::hex;
use reports::{Asking, Reports};
use sha2::{Digest as _, Sha256};

/// The longest PDU: a service centre's address (12 octets) and the longest message of TS 23.040.
pub const MAX_PDU: usize = 12 + 164;
/// The most messages of the guest's the modem has at once.
pub const MAX_SENDING: usize = 32;
/// The most messages that wait for the guest at once. A modem's store holds a few dozen.
pub const MAX_WAITING: usize = 256;
/// How many SIMs' messages are remembered, the one used last longest.
const MAX_SIMS: usize = 4;

/// Something about the user that no log may show. It prints as its length.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Private(String);

impl Private {
    pub fn new(text: impl Into<String>) -> Private {
        Private(text.into())
    }

    /// The text itself, for the guest or the modem.
    pub fn reveal(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Private {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({} characters)", self.0.chars().count())
    }
}

/// A message as the network carries it, with the service centre's address before it (TS 27.005).
/// It prints as its length.
#[derive(Clone, PartialEq, Eq)]
pub struct Pdu(Vec<u8>);

impl Pdu {
    /// The PDU in `bytes`, if they are as many as one has: the address, whose length the first
    /// octet says, and at least an octet of the message.
    pub fn new(bytes: Vec<u8>) -> Result<Pdu, String> {
        let address = 1 + usize::from(*bytes.first().unwrap_or(&0));
        if bytes.len() > MAX_PDU || address > 12 || bytes.len() <= address {
            return Err(format!("{} octets are not a message", bytes.len()));
        }
        Ok(Pdu(bytes))
    }

    /// All of it, the service centre's address first.
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// The message alone, without the service centre's address.
    pub fn message(&self) -> &[u8] {
        &self.0[1 + usize::from(self.0[0])..]
    }

    /// Whether it is a delivery report (SMS-STATUS-REPORT).
    fn is_report(&self) -> bool {
        self.message()[0] & 0b11 == 0b10
    }

    /// The same message under another reference (TP-MR), which one to send and a report have.
    fn with_reference(&self, reference: u8) -> Pdu {
        let at = 2 + usize::from(self.0[0]);
        let mut bytes = self.0.clone();
        if let Some(it) = bytes.get_mut(at) {
            *it = reference;
        }
        Pdu(bytes)
    }

    /// Whether it is one to send (SMS-SUBMIT), by the kind in its first octet.
    fn is_to_send(&self) -> bool {
        self.message()[0] & 0b11 == 0b01
    }
}

impl fmt::Debug for Pdu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({} octets)", self.0.len())
    }
}

/// The SIM in the host's modem.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Sim {
    /// The modem has not said yet, as when the computer has just started.
    #[default]
    Unknown,
    Absent,
    /// It waits for its PIN, which the host's own settings ask the user for.
    Locked,
    Ready,
}

impl Sim {
    fn present(self) -> bool {
        matches!(self, Sim::Locked | Sim::Ready)
    }
}

/// Whether the modem is on a network.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Registration {
    #[default]
    None,
    Searching,
    Denied,
    Home,
    Roaming,
}

/// The kind of network the modem is on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Technology {
    #[default]
    Unknown,
    Gsm,
    Umts,
    Lte,
    Nr,
}

/// What the host's modem is like now, as far as the host knows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModemState {
    pub sim: Sim,
    pub registration: Registration,
    pub technology: Technology,
    /// The network's country and network codes (MCC and MNC), as digits.
    pub operator: String,
    pub operator_name: String,
    /// From 0 to 31 (TS 27.007).
    pub signal: Option<u8>,
    /// What names the SIM (ICCID).
    pub sim_id: Private,
    /// What names its user to the network (IMSI).
    pub subscriber: Private,
    /// The SIM's own number, when the host knows it.
    pub number: Private,
    /// What names the modem (IMEI).
    pub device_id: Private,
}

/// A message the modem holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    /// Where the modem's store has it. `None` for one the host gives without storing it, which is
    /// not to be had again.
    pub index: Option<u32>,
    pub pdu: Pdu,
}

/// Why a message was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendFailure {
    /// The user keeps programs of the host from the messages, or turned the feature off.
    Refused,
    /// There is no modem, no SIM that may be used, or no network.
    NoService,
    /// It is not a message that can be sent.
    Malformed,
    /// The modem or the network did not take it, with the network's cause (TS 23.040) if it said one.
    Failed(Option<u32>),
}

/// What a modem reports by itself.
#[derive(Debug, Clone)]
pub enum ModemEvent {
    /// What it is like now: once after it was opened, and at each change.
    State(ModemState),
    /// A message arrived. A host may say so more than once for one message.
    Arrived(Received),
    /// Every received message in its store, as [`HostCellular::read_store`] asked for.
    Store(Vec<Received>),
    /// The store could not be read.
    StoreUnreadable(String),
    /// What came of the message given to [`HostCellular::send`] under `id`: the reference the
    /// modem gave it (TP-MR), or `None` where the host does not say it.
    Sent {
        id: u32,
        result: Result<Option<u8>, SendFailure>,
    },
}

/// Where a modem hands what it reports. It may be called on any thread, also from within a call
/// to the modem.
pub type ModemSink = Arc<dyn Fn(ModemEvent) + Send + Sync>;

/// What keeps a host's notification coming. Dropping it ends it.
pub type Watch = Box<dyn Send + Sync>;

/// What a host calls when something may have changed. It may be called on any thread.
pub type Changed = Arc<dyn Fn() + Send + Sync>;

/// An open modem of the host's. No call waits for the modem: what comes of it is reported to the
/// sink the modem was opened with. Dropping it ends everything it runs, and nothing is reported
/// after.
pub trait HostCellular: Send + Sync {
    /// Asks for the received messages in the modem's store, read or not.
    fn read_store(&self);
    /// Gives the modem a message to send, once.
    fn send(&self, id: u32, pdu: &Pdu);
}

/// Whether the host's user lets programs read and send messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Allowed,
    Denied,
}

/// How a host finds its modem.
pub trait HostModems: Send + Sync {
    /// Whether the computer has a cellular adapter, from the host's list of network adapters. The
    /// modem itself is not asked.
    fn adapter(&self) -> bool;
    /// Calls `changed` whenever that may have changed.
    fn watch_adapters(&self, changed: Changed) -> Result<Watch, String>;
    /// Opens the modem, which then reports its state and every change to `events`.
    fn open(&self, events: ModemSink) -> Result<Box<dyn HostCellular>, String>;
    /// Whether the user lets programs read and send messages. Asked only with a modem.
    fn access(&self) -> Access;
    /// Calls `changed` whenever that may have changed.
    fn watch_access(&self, changed: Changed) -> Result<Watch, String>;
}

type Hash = [u8; 32];

fn hash(parts: &[&[u8]]) -> Hash {
    let mut sha = Sha256::new();
    for part in parts {
        sha.update((part.len() as u64).to_le_bytes());
        sha.update(part);
    }
    sha.finalize().into()
}

/// What outlives a run of the guest and of the host's program: whether the computer had a SIM,
/// and which messages in the modem's store the guest has already. There is no message in it and no number,
/// only hashes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept {
    /// Whether there was a SIM when the modem last said so.
    pub had_sim: bool,
    /// For each SIM, the one used last at the end, the messages the guest has. One of which the
    /// store has two is in it twice.
    delivered: Vec<(Hash, Vec<Hash>)>,
}

impl Kept {
    /// As a file keeps it.
    pub fn to_text(&self) -> String {
        let mut text = format!("sim {}\n", if self.had_sim { "yes" } else { "no" });
        for (sim, messages) in &self.delivered {
            text += &format!("of {}\n", hex::encode(sim));
            for message in messages {
                text += &format!("has {}\n", hex::encode(message));
            }
        }
        text
    }

    /// What [`Kept::to_text`] wrote. A line that is none of its own is passed over: at worst a
    /// message comes twice.
    pub fn parse(text: &str) -> Kept {
        let mut kept = Kept::default();
        for line in text.lines() {
            let Some((word, value)) = line.split_once(' ') else {
                continue;
            };
            let named = || hex::decode(value).and_then(|bytes| Hash::try_from(bytes).ok());
            match word {
                "sim" => kept.had_sim = value == "yes",
                "of" => {
                    if let Some(sim) = named() {
                        kept.delivered.push((sim, Vec::new()));
                    }
                }
                "has" => {
                    if let (Some(message), Some((_, messages))) =
                        (named(), kept.delivered.last_mut())
                    {
                        messages.push(message);
                    }
                }
                _ => {}
            }
        }
        kept
    }

    /// The messages of `sim`, which becomes the one used last.
    fn of(&mut self, sim: Hash) -> &mut Vec<Hash> {
        let messages = match self.delivered.iter().position(|(it, _)| *it == sim) {
            Some(at) => self.delivered.remove(at).1,
            None => Vec::new(),
        };
        if self.delivered.len() >= MAX_SIMS {
            self.delivered.remove(0);
        }
        self.delivered.push((sim, messages));
        &mut self.delivered.last_mut().expect("one was just put there").1
    }
}

/// What the guest's radio HAL is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToGuest {
    /// What the modem is like. It is the first thing a radio HAL hears when it is there, and what
    /// reaches it before that was for the one before it: it passes it over.
    State(ModemState),
    /// A message for the guest, which answers with [`Rules::acknowledge`].
    Received { id: u32, pdu: Pdu },
    /// What came of the message the guest gave to [`Rules::send`] under `id`.
    Sent {
        id: u32,
        result: Result<u8, SendFailure>,
    },
}

/// What is to be done next, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Open the modem.
    Open,
    /// Let the modem go.
    Close,
    /// Ask the modem for the messages in its store.
    ReadStore,
    /// Give the modem a message.
    Send {
        id: u32,
        pdu: Pdu,
    },
    Tell(ToGuest),
    /// Keep this for the next run, in the place of what was kept before.
    Keep(Kept),
    /// Tell the user that there is a SIM, and that the guest can use it once it is started again.
    OfferRestart,
}

/// The run of the guest now.
#[derive(Debug, Default)]
struct Guest {
    /// Whether it was started with telephony.
    telephony: bool,
    /// Whether its radio HAL is there to be told things.
    listens: bool,
    offered: bool,
}

/// A message the guest is still to have.
#[derive(Debug)]
struct Waiting {
    /// The SIM it came to, and the message, as they are remembered.
    sim: Hash,
    message: Hash,
    received: Received,
    /// It is a delivery report that has the guest's reference already.
    resolved: bool,
}

/// A message the modem has to send.
struct Sending {
    /// The guest's number for it.
    guest: u32,
    asking: Option<Asking>,
    /// When the modem was given it.
    since: i64,
}

impl fmt::Debug for Sending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({})", self.guest)
    }
}

/// The host's clock, in seconds since 1970, which a delivery report's time is compared with.
#[derive(Debug)]
struct Clock(fn() -> i64);

impl Default for Clock {
    fn default() -> Clock {
        Clock(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs() as i64)
        })
    }
}

/// The rules at the head of this module. It is told what happened and answers with what to do.
#[derive(Debug, Default)]
pub struct Rules {
    /// The user has the feature on.
    on: bool,
    allowed: bool,
    adapter: bool,
    /// What the modem last said. `None` while there is no open modem.
    modem: Option<ModemState>,
    kept: Kept,
    guest: Option<Guest>,
    /// What the guest was last told of the modem.
    told: Option<ModemState>,
    /// Whether the store was asked for since the modem, its SIM and the user's leave were all there.
    store_asked: bool,
    /// The store as far as it was heard of: each message, and whether the guest has it.
    store: BTreeMap<u32, (Hash, bool)>,
    /// The places in the store that were heard of since it was asked for, which its answer may
    /// not know yet.
    heard: BTreeSet<u32>,
    /// What the guest is still to have, oldest first.
    waiting: VecDeque<Waiting>,
    /// The first of those is with the guest under this number.
    with_guest: Option<u32>,
    /// The guest has no room for messages until it says otherwise.
    full: bool,
    next_id: u32,
    /// The messages the modem has to send, by its number for each.
    sending: BTreeMap<u32, Sending>,
    reports: Reports,
    clock: Clock,
}

impl Rules {
    /// `on` is the user's setting, and `kept` what the last [`Step::Keep`] gave.
    pub fn new(on: bool, kept: Kept) -> Rules {
        Rules {
            on,
            kept,
            ..Rules::default()
        }
    }

    /// Whether a guest started now is to have telephony. A modem that has not said yet whether it has
    /// a SIM is taken for what it was the last time: it says so some seconds after the computer
    /// started, and the guest does not wait for it.
    pub fn starts_with_telephony(&self) -> bool {
        let sim = match &self.modem {
            Some(modem) if modem.sim != Sim::Unknown => modem.sim.present(),
            _ => self.adapter && self.kept.had_sim,
        };
        self.on && sim
    }

    /// The user turned the feature on or off. A guest that runs without telephony gets it when it
    /// is started again; one that runs with it sees the SIM go at once.
    pub fn set_on(&mut self, on: bool) -> Vec<Step> {
        self.on = on;
        self.settle()
    }

    /// Whether the computer has a cellular adapter now.
    pub fn set_adapter(&mut self, adapter: bool) -> Vec<Step> {
        if adapter == self.adapter {
            return Vec::new();
        }
        self.adapter = adapter;
        if adapter {
            return vec![Step::Open];
        }
        let mut steps = vec![Step::Close];
        steps.extend(self.modem_gone());
        steps
    }

    /// Whether the user lets programs of the host read and send messages.
    pub fn set_allowed(&mut self, allowed: bool) -> Vec<Step> {
        self.allowed = allowed;
        self.settle()
    }

    /// The modem went away, or could not be opened.
    pub fn modem_gone(&mut self) -> Vec<Step> {
        self.modem = None;
        let mut steps = self.sending_ended();
        steps.extend(self.settle());
        steps
    }

    /// The modem reported something.
    pub fn modem_said(&mut self, event: ModemEvent) -> Vec<Step> {
        match event {
            ModemEvent::State(state) => {
                let other_sim = self
                    .modem
                    .as_ref()
                    .is_some_and(|before| before.sim_id != state.sim_id);
                if other_sim {
                    self.forget_store();
                }
                let mut steps = Vec::new();
                if state.sim != Sim::Unknown && state.sim.present() != self.kept.had_sim {
                    self.kept.had_sim = state.sim.present();
                    steps.push(Step::Keep(self.kept.clone()));
                }
                self.modem = Some(state);
                steps.extend(self.settle());
                steps
            }
            ModemEvent::Arrived(received) => {
                // Until the store was asked for, what is in it comes with it. What is not in it
                // comes only now, and waits for a guest that is not there.
                let now = match received.index {
                    Some(_) => self.messages_open() && self.store_asked,
                    None => self.on && self.allowed && self.sim_ready(),
                };
                if now {
                    self.heard.extend(received.index);
                    self.take(received);
                }
                self.hand_over()
            }
            ModemEvent::Store(all) => {
                // One that was asked for before the user forbade it, or of a SIM that is gone.
                if !self.messages_open() || !self.store_asked {
                    return Vec::new();
                }
                let there: BTreeSet<u32> = all.iter().filter_map(|it| it.index).collect();
                for received in all {
                    self.take(received);
                }
                let heard = std::mem::take(&mut self.heard);
                self.store
                    .retain(|index, _| there.contains(index) || heard.contains(index));
                // What the store no longer has need not be remembered.
                let mut had: Vec<Hash> = self
                    .store
                    .values()
                    .filter(|(_, has)| *has)
                    .map(|(message, _)| *message)
                    .collect();
                had.sort_unstable();
                let mut steps = Vec::new();
                let sim = self.sim();
                let remembered = self.kept.of(sim);
                remembered.sort_unstable();
                if *remembered != had {
                    *remembered = had;
                    steps.push(Step::Keep(self.kept.clone()));
                }
                steps.extend(self.hand_over());
                steps
            }
            ModemEvent::StoreUnreadable(_) => Vec::new(),
            ModemEvent::Sent { id, result } => {
                let Some(sent) = self.sending.remove(&id) else {
                    return Vec::new();
                };
                let now = (self.clock.0)();
                let result =
                    result.map(|modems| self.reports.sent(sent.asking, modems, sent.since, now));
                let mut steps = vec![Step::Tell(ToGuest::Sent {
                    id: sent.guest,
                    result,
                })];
                // A report may have come before this word.
                steps.extend(self.hand_over());
                steps
            }
        }
    }

    /// The guest is started, with telephony or without. Its radio HAL is not there yet.
    pub fn guest_started(&mut self, telephony: bool) -> Vec<Step> {
        self.guest_ended();
        self.guest = Some(Guest {
            telephony,
            ..Guest::default()
        });
        self.settle()
    }

    /// Whether the guest that runs was started with telephony.
    pub fn guest_has_telephony(&self) -> bool {
        self.guest.as_ref().is_some_and(|guest| guest.telephony)
    }

    /// The guest ended.
    pub fn guest_ended(&mut self) {
        self.guest_stopped_listening();
        self.guest = None;
        // What arrives until the next one is there comes with the store.
        self.forget_store();
    }

    /// The guest's radio HAL is there, or there again: it is told what the modem is like, and then
    /// what waits for it.
    pub fn guest_listens(&mut self) -> Vec<Step> {
        self.guest_stopped_listening();
        let Some(guest) = self.guest.as_mut().filter(|guest| guest.telephony) else {
            return Vec::new();
        };
        guest.listens = true;
        self.settle()
    }

    /// The guest's radio HAL went away. A message it did not answer for is handed over again when it
    /// is back.
    pub fn guest_stopped_listening(&mut self) {
        if let Some(guest) = &mut self.guest {
            guest.listens = false;
        }
        self.told = None;
        self.with_guest = None;
        self.full = false;
        // The modem goes on, and nobody waits for what comes of it.
        self.sending.clear();
        self.reports.forget();
    }

    /// The guest answered for the message `id`: it has it, or it has no room for it and is not
    /// given another one before it says it has room ([`Rules::guest_has_room`]).
    pub fn acknowledge(&mut self, id: u32, has_it: bool) -> Vec<Step> {
        if self.with_guest != Some(id) {
            return Vec::new();
        }
        self.with_guest = None;
        if !has_it {
            self.full = true;
            return Vec::new();
        }
        let mut steps = self.first_is_done();
        steps.extend(self.hand_over());
        steps
    }

    /// The first message that waits is not handed over again, and that is remembered.
    fn first_is_done(&mut self) -> Vec<Step> {
        let Some(had) = self.waiting.pop_front() else {
            return Vec::new();
        };
        let Some(index) = had.received.index else {
            return Vec::new();
        };
        if let Some(stored) = self.store.get_mut(&index) {
            stored.1 = stored.1 || stored.0 == had.message;
        }
        self.kept.of(had.sim).push(had.message);
        vec![Step::Keep(self.kept.clone())]
    }

    /// The guest has room for messages again.
    pub fn guest_has_room(&mut self) -> Vec<Step> {
        self.full = false;
        self.hand_over()
    }

    /// An app of the guest's sends a message. The guest has asked its own rules whether the app
    /// may.
    pub fn send(&mut self, id: u32, pdu: Pdu) -> Vec<Step> {
        if !self.listens() {
            return Vec::new();
        }
        // A number still in use is the same request heard twice. The first one's end answers it.
        if self.sending.values().any(|it| it.guest == id) {
            return Vec::new();
        }
        let refused = if !pdu.is_to_send() {
            Some(SendFailure::Malformed)
        } else if !self.on || !self.allowed {
            Some(SendFailure::Refused)
        } else if !self.sim_ready() {
            Some(SendFailure::NoService)
        } else if self.sending.len() >= MAX_SENDING {
            Some(SendFailure::Failed(None))
        } else {
            None
        };
        if let Some(why) = refused {
            return vec![Step::Tell(ToGuest::Sent {
                id,
                result: Err(why),
            })];
        }
        // A number of its own: the guest counts anew when its radio HAL is there again, while the
        // modem may still have one of before.
        self.next_id = self.next_id.wrapping_add(1);
        let sending = Sending {
            guest: id,
            asking: Asking::of(&pdu),
            since: (self.clock.0)(),
        };
        self.sending.insert(self.next_id, sending);
        vec![Step::Send {
            id: self.next_id,
            pdu,
        }]
    }

    /// The guest gave something to send that is not a message.
    pub fn refuse(&mut self, id: u32) -> Vec<Step> {
        if !self.listens() {
            return Vec::new();
        }
        vec![Step::Tell(ToGuest::Sent {
            id,
            result: Err(SendFailure::Malformed),
        })]
    }

    fn listens(&self) -> bool {
        self.guest.as_ref().is_some_and(|guest| guest.listens)
    }

    fn sim_ready(&self) -> bool {
        self.modem
            .as_ref()
            .is_some_and(|modem| modem.sim == Sim::Ready)
    }

    /// Whether messages may cross at all now.
    fn messages_open(&self) -> bool {
        self.on && self.allowed && self.sim_ready() && self.guest_has_telephony()
    }

    /// The SIM now, as it is remembered.
    fn sim(&self) -> Hash {
        let id = self.modem.as_ref().map_or("", |it| it.sim_id.reveal());
        hash(&[b"sim", id.as_bytes()])
    }

    /// Forgets what was heard of the store, which is read again. What is in no store stays, and so
    /// does the message the guest has not answered for yet.
    fn forget_store(&mut self) {
        self.store_asked = false;
        self.store.clear();
        self.heard.clear();
        let mut with_guest = self.with_guest.is_some();
        self.waiting
            .retain(|it| std::mem::take(&mut with_guest) || it.received.index.is_none());
    }

    /// Everything the modem had to send ends without an answer from it.
    fn sending_ended(&mut self) -> Vec<Step> {
        std::mem::take(&mut self.sending)
            .into_values()
            .map(|it| {
                Step::Tell(ToGuest::Sent {
                    id: it.guest,
                    result: Err(SendFailure::NoService),
                })
            })
            .collect()
    }

    /// Takes in a message of the modem's, unless the guest has it or it waits already.
    fn take(&mut self, received: Received) {
        let sim = self.sim();
        let message = hash(&[&sim, received.pdu.bytes()]);
        if let Some(index) = received.index {
            if self.store.get(&index).is_some_and(|it| it.0 == message) {
                return;
            }
            // The guest has as many of it as are remembered, and each stands for one in the store.
            let remembered = self.kept.of(sim).iter().filter(|it| **it == message);
            let matched = self.store.values().filter(|it| **it == (message, true));
            let has = remembered.count() > matched.count();
            self.store.insert(index, (message, has));
            let waits = |it: &Waiting| it.message == message && it.received.index == Some(index);
            if has || self.waiting.iter().any(waits) {
                return;
            }
        }
        if self.waiting.len() < MAX_WAITING {
            self.waiting.push_back(Waiting {
                sim,
                message,
                received,
                resolved: false,
            });
        } else if let Some(index) = received.index {
            // It stays in the store, and comes with it the next time.
            self.store.remove(&index);
        }
    }

    /// Gives the guest the next message, if it has answered for the one before.
    fn hand_over(&mut self) -> Vec<Step> {
        if !self.messages_open() || !self.listens() || self.full || self.with_guest.is_some() {
            return Vec::new();
        }
        let mut steps = Vec::new();
        while let Some(next) = self.waiting.front_mut() {
            if next.received.pdu.is_report() && !next.resolved {
                // It may be about a message whose end the modem has not told yet, which it does.
                let report = &next.received.pdu;
                let mut asking = self.sending.values().filter_map(|it| it.asking.as_ref());
                if asking.any(|it| it.may_have(report)) {
                    return steps;
                }
                let Some(pdu) = self.reports.resolve(&next.received.pdu) else {
                    steps.extend(self.first_is_done());
                    continue;
                };
                next.received.pdu = pdu;
                next.resolved = true;
            }
            self.next_id = self.next_id.wrapping_add(1);
            self.with_guest = Some(self.next_id);
            steps.push(Step::Tell(ToGuest::Received {
                id: self.next_id,
                pdu: next.received.pdu.clone(),
            }));
            break;
        }
        steps
    }

    /// What follows from how everything is now.
    fn settle(&mut self) -> Vec<Step> {
        let mut steps = Vec::new();
        if !self.messages_open() {
            self.forget_store();
        }
        let sim = self.modem.as_ref().is_some_and(|it| it.sim.present());
        if let Some(guest) = &mut self.guest {
            if !guest.telephony && !guest.offered && sim && self.on {
                guest.offered = true;
                steps.push(Step::OfferRestart);
            }
        }
        if self.listens() {
            // Without a modem, or with the feature off, the guest sees a phone without a SIM.
            let state = match &self.modem {
                Some(modem) if self.on => modem.clone(),
                _ => ModemState {
                    sim: Sim::Absent,
                    ..ModemState::default()
                },
            };
            if self.told.as_ref() != Some(&state) {
                self.told = Some(state.clone());
                steps.push(Step::Tell(ToGuest::State(state)));
            }
            if self.messages_open() && !self.store_asked {
                self.store_asked = true;
                steps.push(Step::ReadStore);
            }
        }
        steps.extend(self.hand_over());
        steps
    }
}

/// What the subsystem does for [`Cellular`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    ToGuest(ToGuest),
    /// See [`Step::Keep`].
    Keep(Kept),
    /// See [`Step::OfferRestart`].
    OfferRestart,
    /// Something for the log, which names no message, number or SIM.
    Trouble(String),
}

/// Where [`Cellular`] hands what the subsystem is to do. It may be called on any thread, one call
/// at a time and in order, and may itself call [`Cellular`].
pub type SaidSink = Arc<dyn Fn(Said) + Send + Sync>;

/// The host's modem, driven by the [`Rules`].
pub struct Cellular {
    shared: Arc<Shared>,
    /// Tells of the computer's adapters.
    adapters: Option<Watch>,
}

struct Shared {
    host: Box<dyn HostModems>,
    said: SaidSink,
    held: Mutex<Held>,
}

struct Held {
    rules: Rules,
    todo: VecDeque<Step>,
    /// Somebody does what is in `todo`. What is added meanwhile, also by that thread, is done
    /// after it.
    busy: bool,
    modem: Option<Arc<dyn HostCellular>>,
    /// Which opening of the modem this is, so that what an earlier one still says is passed over.
    opening: u64,
    /// Nobody needs the modem any more.
    ended: bool,
    /// Tells of the user's leave, while there is a modem.
    access: Option<Watch>,
}

impl Cellular {
    /// `on` is the user's setting and `kept` the last [`Said::Keep`]. A computer without a cellular
    /// adapter is asked for nothing but whether it has one, now and when the host says that its
    /// adapters changed.
    pub fn new(host: Box<dyn HostModems>, on: bool, kept: Kept, said: SaidSink) -> Cellular {
        let shared = Arc::new(Shared {
            host,
            said,
            held: Mutex::new(Held {
                rules: Rules::new(on, kept),
                todo: VecDeque::new(),
                busy: false,
                modem: None,
                opening: 0,
                ended: false,
                access: None,
            }),
        });
        let adapters = shared.host.watch_adapters(changed(&shared, |shared| {
            let adapter = shared.host.adapter();
            shared.apply(|rules| rules.set_adapter(adapter));
        }));
        // After the watch began, so that no change is missed.
        let adapter = shared.host.adapter();
        shared.apply(|rules| rules.set_adapter(adapter));
        let adapters = match adapters {
            Ok(watch) => Some(watch),
            Err(why) => {
                (shared.said)(Said::Trouble(format!(
                    "a modem connected later will not be seen: {why}"
                )));
                None
            }
        };
        Cellular { shared, adapters }
    }

    /// See [`Rules::starts_with_telephony`].
    pub fn starts_with_telephony(&self) -> bool {
        self.shared.held().rules.starts_with_telephony()
    }

    /// See [`Rules::set_on`].
    pub fn set_on(&self, on: bool) {
        self.shared.apply(|rules| rules.set_on(on));
    }

    /// See [`Rules::guest_started`].
    pub fn guest_started(&self, telephony: bool) {
        self.shared.apply(|rules| rules.guest_started(telephony));
    }

    /// Whether the guest that runs was started with telephony.
    pub fn guest_has_telephony(&self) -> bool {
        self.shared.held().rules.guest_has_telephony()
    }

    /// See [`Rules::guest_ended`].
    pub fn guest_ended(&self) {
        let mut held = self.shared.held();
        held.rules.guest_ended();
        held.untold();
    }

    /// See [`Rules::guest_listens`].
    pub fn guest_listens(&self) {
        self.shared.apply(Rules::guest_listens);
    }

    /// See [`Rules::guest_stopped_listening`].
    pub fn guest_stopped_listening(&self) {
        let mut held = self.shared.held();
        held.rules.guest_stopped_listening();
        held.untold();
    }

    /// See [`Rules::acknowledge`].
    pub fn acknowledge(&self, id: u32, has_it: bool) {
        self.shared.apply(|rules| rules.acknowledge(id, has_it));
    }

    /// See [`Rules::guest_has_room`].
    pub fn guest_has_room(&self) {
        self.shared.apply(Rules::guest_has_room);
    }

    /// See [`Rules::send`].
    pub fn send(&self, id: u32, pdu: Pdu) {
        self.shared.apply(|rules| rules.send(id, pdu));
    }

    /// See [`Rules::refuse`].
    pub fn refuse(&self, id: u32) {
        self.shared.apply(|rules| rules.refuse(id));
    }
}

impl Drop for Cellular {
    fn drop(&mut self) {
        // Outside the lock, like every end of a host's watch: it may wait for a call that is on its
        // way here.
        drop(self.adapters.take());
        self.shared.held().ended = true;
        self.shared.close();
    }
}

impl Held {
    /// Drops what the guest was still to be told: it is gone, and the next one hears it anew.
    fn untold(&mut self) {
        self.todo.retain(|step| !matches!(step, Step::Tell(_)));
    }
}

/// A host's notification that does `then` while `shared` is there. A host may still hold it when
/// it is not.
fn changed(shared: &Arc<Shared>, then: fn(&Arc<Shared>)) -> Changed {
    let shared: Weak<Shared> = Arc::downgrade(shared);
    Arc::new(move || {
        if let Some(shared) = shared.upgrade() {
            then(&shared);
        }
    })
}

impl Shared {
    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells the rules something and does what they answer. The lock is not held while the host or
    /// the subsystem is called, so either may call back.
    fn apply(self: &Arc<Self>, tell: impl FnOnce(&mut Rules) -> Vec<Step>) {
        self.apply_held(|held| tell(&mut held.rules));
    }

    fn apply_held(self: &Arc<Self>, tell: impl FnOnce(&mut Held) -> Vec<Step>) {
        let mut held = self.held();
        let steps = tell(&mut held);
        held.todo.extend(steps);
        if held.busy {
            return;
        }
        held.busy = true;
        while let Some(step) = held.todo.pop_front() {
            drop(held);
            self.take(step);
            held = self.held();
        }
        held.busy = false;
    }

    fn take(self: &Arc<Self>, step: Step) {
        match step {
            Step::Open => self.open(),
            Step::Close => self.close(),
            Step::ReadStore => {
                if let Some(modem) = self.modem() {
                    modem.read_store();
                }
            }
            Step::Send { id, pdu } => {
                if let Some(modem) = self.modem() {
                    modem.send(id, &pdu);
                }
            }
            Step::Tell(told) => (self.said)(Said::ToGuest(told)),
            Step::Keep(kept) => (self.said)(Said::Keep(kept)),
            Step::OfferRestart => (self.said)(Said::OfferRestart),
        }
    }

    fn close(&self) {
        let (modem, access) = {
            let mut held = self.held();
            held.opening += 1;
            (held.modem.take(), held.access.take())
        };
        // Outside the lock: either may wait for a call that is on its way here.
        drop(modem);
        drop(access);
    }

    fn modem(&self) -> Option<Arc<dyn HostCellular>> {
        self.held().modem.clone()
    }

    fn open(self: &Arc<Self>) {
        let access = self.host.watch_access(changed(self, |shared| {
            let allowed = shared.host.access() == Access::Allowed;
            shared.apply(|rules| rules.set_allowed(allowed));
        }));
        let access = match access {
            Ok(watch) => Some(watch),
            Err(why) => {
                (self.said)(Said::Trouble(format!(
                    "a change of who may read messages will not be seen: {why}"
                )));
                None
            }
        };
        // What is not followed may not be used: the user may forbid it unseen.
        let allowed = access.is_some() && self.host.access() == Access::Allowed;
        let opening = {
            let mut held = self.held();
            held.opening += 1;
            let before = std::mem::replace(&mut held.access, access);
            let opening = held.opening;
            drop(held);
            drop(before);
            opening
        };
        self.apply(|rules| rules.set_allowed(allowed));
        let shared = Arc::downgrade(self);
        let events: ModemSink = Arc::new(move |event| {
            let Some(shared) = shared.upgrade() else {
                return;
            };
            if let ModemEvent::StoreUnreadable(why) = &event {
                (shared.said)(Said::Trouble(format!(
                    "the modem's stored messages could not be read: {why}"
                )));
            }
            shared.apply_held(|held| {
                if held.opening == opening {
                    held.rules.modem_said(event)
                } else {
                    Vec::new()
                }
            });
        });
        match self.host.open(events) {
            Ok(modem) => {
                // What the modem said while it was opened is done after this step, with the
                // modem in its place.
                let modem: Arc<dyn HostCellular> = Arc::from(modem);
                let mut held = self.held();
                let wanted = held.opening == opening && !held.ended;
                if wanted {
                    held.modem = Some(modem.clone());
                }
                drop(held);
                // Let go outside the lock when nobody needs it any more.
                drop(modem);
            }
            Err(why) => {
                (self.said)(Said::Trouble(format!("the modem did not open: {why}")));
                self.apply(Rules::modem_gone);
            }
        }
    }
}

#[cfg(test)]
mod tests;
