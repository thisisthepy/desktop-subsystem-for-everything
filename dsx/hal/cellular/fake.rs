//! A modem a test plays: its SIM, what arrives, what it is asked for and what comes of that.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use super::{
    Access, Changed, HostCellular, HostModems, ModemEvent, ModemSink, ModemState, Pdu, Private,
    Received, Registration, SendFailure, Sim, Technology, Watch,
};

/// A state with a SIM on its home network.
pub fn at_home() -> ModemState {
    ModemState {
        sim: Sim::Ready,
        registration: Registration::Home,
        technology: Technology::Lte,
        operator: "00101".into(),
        operator_name: "Test network".into(),
        signal: Some(20),
        sim_id: Private::new("8900100000000000013"),
        subscriber: Private::new("001010000000001"),
        number: Private::new("+15550100"),
        device_id: Private::new("004400000000001"),
    }
}

/// What was asked of the host, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    Adapter,
    Access,
    Open,
    ReadStore,
    Send(Pdu),
    /// The modem was let go.
    Closed,
}

#[derive(Default)]
struct Played {
    adapter: bool,
    denied: bool,
    state: ModemState,
    store: Vec<Received>,
    asked: Vec<Asked>,
    /// What comes of the next messages. One more than are here waits for [`FakeModem::sent`].
    ends: Vec<Result<u8, SendFailure>>,
    unanswered: Vec<u32>,
    events: Option<ModemSink>,
    adapters: Weak<Changed>,
    accesses: Weak<Changed>,
}

/// The computer and its modem, as the test plays them. A clone plays the same one.
#[derive(Clone, Default)]
pub struct FakeModem(Arc<Mutex<Played>>);

impl FakeModem {
    /// A computer without a modem.
    pub fn new() -> FakeModem {
        FakeModem::default()
    }

    /// A computer with a modem in this state.
    pub fn with(state: ModemState) -> FakeModem {
        let modem = FakeModem::default();
        {
            let mut played = modem.played();
            played.adapter = true;
            played.state = state;
        }
        modem
    }

    fn played(&self) -> MutexGuard<'_, Played> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn report(&self, event: ModemEvent) {
        // The lock is not held: what is told may ask the modem for something at once.
        let events = self.played().events.clone();
        if let Some(events) = events {
            events(event);
        }
    }

    /// A modem is connected or taken away.
    pub fn plug(&self, adapter: bool) {
        self.played().adapter = adapter;
        self.adapters_changed();
    }

    /// The host says that its network adapters changed, whether they did or not.
    pub fn adapters_changed(&self) {
        let changed = self.played().adapters.upgrade();
        if let Some(changed) = changed {
            changed();
        }
    }

    /// The user lets programs read messages, or forbids it.
    pub fn allow(&self, allowed: bool) {
        self.played().denied = !allowed;
        let changed = self.played().accesses.upgrade();
        if let Some(changed) = changed {
            changed();
        }
    }

    pub fn set_state(&self, state: ModemState) {
        self.played().state = state.clone();
        self.report(ModemEvent::State(state));
    }

    /// A message arrives and is stored. The modem reports it.
    pub fn arrives(&self, index: u32, pdu: &Pdu) {
        self.stores(index, pdu);
        self.reports(index);
    }

    /// A message is in the store, and nothing is said of it.
    pub fn stores(&self, index: u32, pdu: &Pdu) {
        let mut played = self.played();
        played.store.retain(|it| it.index != Some(index));
        played.store.push(Received {
            index: Some(index),
            pdu: pdu.clone(),
        });
    }

    /// The modem reports the stored message once more.
    pub fn reports(&self, index: u32) {
        let stored = self
            .played()
            .store
            .iter()
            .find(|it| it.index == Some(index))
            .cloned();
        if let Some(received) = stored {
            self.report(ModemEvent::Arrived(received));
        }
    }

    /// A message arrives that the host stores nowhere.
    pub fn passes(&self, pdu: &Pdu) {
        self.report(ModemEvent::Arrived(Received {
            index: None,
            pdu: pdu.clone(),
        }));
    }

    /// The store no longer has the message.
    pub fn deletes(&self, index: u32) {
        self.played().store.retain(|it| it.index != Some(index));
    }

    /// What comes of the next message that is sent.
    pub fn next_ends(&self, result: Result<u8, SendFailure>) {
        self.played().ends.push(result);
    }

    /// What comes of the oldest message that waits for its end.
    pub fn sent(&self, result: Result<u8, SendFailure>) {
        let mut played = self.played();
        if played.unanswered.is_empty() {
            return;
        }
        let id = played.unanswered.remove(0);
        drop(played);
        let result = result.map(Some);
        self.report(ModemEvent::Sent { id, result });
    }

    /// What was asked of the host since the last call.
    pub fn asked(&self) -> Vec<Asked> {
        std::mem::take(&mut self.played().asked)
    }
}

/// Keeps a notification coming for as long as the test's [`Watch`] is held.
fn watch(changed: Changed) -> (Weak<Changed>, Watch) {
    let held = Arc::new(changed);
    (Arc::downgrade(&held), Box::new(held))
}

impl HostModems for FakeModem {
    fn adapter(&self) -> bool {
        let mut played = self.played();
        played.asked.push(Asked::Adapter);
        played.adapter
    }

    fn watch_adapters(&self, changed: Changed) -> Result<Watch, String> {
        let (told, held) = watch(changed);
        self.played().adapters = told;
        Ok(held)
    }

    fn open(&self, events: ModemSink) -> Result<Box<dyn HostCellular>, String> {
        let state = {
            let mut played = self.played();
            played.asked.push(Asked::Open);
            played.events = Some(events.clone());
            played.state.clone()
        };
        events(ModemEvent::State(state));
        Ok(Box::new(Opened(self.clone())))
    }

    fn access(&self) -> Access {
        let mut played = self.played();
        played.asked.push(Asked::Access);
        if played.denied {
            Access::Denied
        } else {
            Access::Allowed
        }
    }

    fn watch_access(&self, changed: Changed) -> Result<Watch, String> {
        let (told, held) = watch(changed);
        self.played().accesses = told;
        Ok(held)
    }
}

struct Opened(FakeModem);

impl HostCellular for Opened {
    fn read_store(&self) {
        let store = {
            let mut played = self.0.played();
            played.asked.push(Asked::ReadStore);
            played.store.clone()
        };
        self.0.report(ModemEvent::Store(store));
    }

    fn send(&self, id: u32, pdu: &Pdu) {
        let mut played = self.0.played();
        played.asked.push(Asked::Send(pdu.clone()));
        if played.ends.is_empty() {
            played.unanswered.push(id);
            return;
        }
        let result = played.ends.remove(0);
        drop(played);
        let result = result.map(Some);
        self.0.report(ModemEvent::Sent { id, result });
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        let mut played = self.0.played();
        played.asked.push(Asked::Closed);
        played.events = None;
    }
}
