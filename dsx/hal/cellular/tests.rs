use std::sync::{Arc, Mutex};

use super::fake::{at_home, Asked, FakeModem};
use super::*;

/// The subsystem around the modem: it hears what is said and starts guests.
struct Subsystem {
    cellular: Cellular,
    said: Arc<Mutex<Vec<Said>>>,
}

impl Subsystem {
    fn new(modem: &FakeModem) -> Subsystem {
        Subsystem::again(modem, true, Kept::default())
    }

    fn again(modem: &FakeModem, on: bool, kept: Kept) -> Subsystem {
        let said = Arc::<Mutex<Vec<Said>>>::default();
        let sink: SaidSink = {
            let said = said.clone();
            Arc::new(move |it| said.lock().unwrap().push(it))
        };
        Subsystem {
            cellular: Cellular::new(Box::new(modem.clone()), on, kept, sink),
            said,
        }
    }

    /// Starts a guest as the subsystem does, whose radio HAL is there if it has one.
    fn start(&self) -> bool {
        let telephony = self.cellular.starts_with_telephony();
        self.cellular.guest_started(telephony);
        if telephony {
            self.cellular.guest_listens();
        }
        telephony
    }

    fn said(&self) -> Vec<Said> {
        std::mem::take(&mut self.said.lock().unwrap())
    }

    /// The messages the guest was handed since the last look.
    fn handed(&self) -> Vec<(u32, Pdu)> {
        self.said()
            .into_iter()
            .filter_map(|it| match it {
                Said::ToGuest(ToGuest::Received { id, pdu }) => Some((id, pdu)),
                _ => None,
            })
            .collect()
    }

    /// Takes every message that is handed over, as a guest with room does. Returns them, and what
    /// is to be kept.
    fn takes_all(&self) -> (Vec<Pdu>, Option<Kept>) {
        let (mut taken, mut kept) = (Vec::new(), None);
        loop {
            let said = self.said();
            if said.is_empty() {
                return (taken, kept);
            }
            for it in said {
                match it {
                    Said::ToGuest(ToGuest::Received { id, pdu }) => {
                        taken.push(pdu);
                        self.cellular.acknowledge(id, true);
                    }
                    Said::Keep(it) => kept = Some(it),
                    _ => {}
                }
            }
        }
    }
}

/// A message from the network (SMS-DELIVER) with the service centre +15550199.
fn deliver(first: u8, coding: u8, data: &[u8]) -> Pdu {
    let mut bytes = vec![0x05, 0x91, 0x51, 0x55, 0x10, 0x99];
    // Without more to come; from +15550123; no protocol identifier; the coding; a time.
    bytes.extend([first, 0x08, 0x91, 0x51, 0x55, 0x10, 0x32, 0x00, coding]);
    bytes.extend([0x62, 0x21, 0x62, 0x21, 0x00, 0x00, 0x00]);
    bytes.push(data.len() as u8);
    bytes.extend(data);
    Pdu::new(bytes).unwrap()
}

/// One of 8 bit data, which names itself.
fn message(text: &str) -> Pdu {
    deliver(0x04, 0x04, text.as_bytes())
}

/// A message to send (SMS-SUBMIT) to +15550123, with the service centre the SIM names.
fn submit(text: &str) -> Pdu {
    let mut bytes = vec![
        0x00, 0x01, 0x00, 0x08, 0x91, 0x51, 0x55, 0x10, 0x32, 0x00, 0x04,
    ];
    bytes.push(text.len() as u8);
    bytes.extend(text.as_bytes());
    Pdu::new(bytes).unwrap()
}

fn without_sim() -> ModemState {
    ModemState {
        sim: Sim::Absent,
        ..ModemState::default()
    }
}

#[test]
fn fr62_without_a_sim_nothing_of_telephony_is_there() {
    let without_modem = Subsystem::new(&FakeModem::new());
    assert!(!without_modem.start());
    let without = Subsystem::new(&FakeModem::with(without_sim()));
    assert!(!without.start());
    // Such a guest is told nothing, whatever says it is its radio HAL.
    without.cellular.guest_listens();
    without.cellular.send(1, submit("no"));
    assert_eq!(without.said(), []);

    assert!(Subsystem::new(&FakeModem::with(at_home())).start());
    let locked = ModemState {
        sim: Sim::Locked,
        ..at_home()
    };
    assert!(Subsystem::new(&FakeModem::with(locked)).start());
    let off = Subsystem::again(&FakeModem::with(at_home()), false, Kept::default());
    assert!(!off.start());
}

#[test]
fn fr62_a_modem_that_has_not_spoken_yet_is_taken_for_what_it_was() {
    let modem = FakeModem::with(ModemState::default());
    let first = Subsystem::new(&modem);
    assert!(!first.start());
    modem.set_state(at_home());
    let kept = first
        .said()
        .into_iter()
        .find_map(|it| match it {
            Said::Keep(kept) => Some(kept),
            _ => None,
        })
        .unwrap();
    assert!(kept.had_sim);

    modem.set_state(ModemState::default());
    let next = Subsystem::again(&modem, true, kept.clone());
    assert!(next.start());
    // The computer without its modem has no SIM, whatever it had.
    let gone = Subsystem::again(&FakeModem::new(), true, kept);
    assert!(!gone.start());
}

#[test]
fn fr62_the_modem_is_never_polled() {
    let nothing = FakeModem::new();
    let subsystem = Subsystem::new(&nothing);
    subsystem.start();
    nothing.adapters_changed();
    subsystem.cellular.set_on(false);
    subsystem.cellular.set_on(true);
    // Once at first, and once when the host said that something changed.
    assert_eq!(nothing.asked(), [Asked::Adapter, Asked::Adapter]);

    let modem = FakeModem::with(at_home());
    let subsystem = Subsystem::new(&modem);
    assert!(subsystem.start());
    assert_eq!(
        modem.asked(),
        [Asked::Adapter, Asked::Access, Asked::Open, Asked::ReadStore]
    );
    modem.arrives(1, &message("one"));
    let state = ModemState {
        signal: Some(3),
        ..at_home()
    };
    modem.set_state(state.clone());
    modem.set_state(state);
    subsystem.takes_all();
    // The radio HAL comes back: the store is known.
    subsystem.cellular.guest_stopped_listening();
    subsystem.cellular.guest_listens();
    assert_eq!(modem.asked(), []);
}

#[test]
fn fr62_a_received_sms_arrives_once() {
    // One message, one in two parts, and one in UCS-2.
    let messages = [
        message("one"),
        deliver(0x44, 0x04, &[5, 0, 3, 7, 2, 1, b'a']),
        deliver(0x44, 0x04, &[5, 0, 3, 7, 2, 2, b'b']),
        deliver(0x04, 0x08, &[0xc5, 0x48, 0xb1, 0x55]),
    ];
    let modem = FakeModem::with(at_home());
    // It came while the guest was off.
    modem.stores(1, &messages[0]);
    let subsystem = Subsystem::new(&modem);
    subsystem.start();
    for (index, message) in (2..).zip(&messages[1..]) {
        modem.arrives(index, message);
        modem.reports(index);
    }

    // One at a time, and again when the guest went away before it said it has it.
    let first = subsystem.handed();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].1, messages[0]);
    subsystem.cellular.guest_stopped_listening();
    // Too late to count.
    subsystem.cellular.acknowledge(first[0].0, true);
    assert_eq!(subsystem.handed(), []);
    subsystem.cellular.guest_listens();
    let (taken, kept) = subsystem.takes_all();
    assert_eq!(taken, messages);

    // The modem still has them, and says so again.
    modem.reports(3);
    assert_eq!(subsystem.handed(), []);

    // The next run, from what a file kept, is handed only what is new.
    let kept = Kept::parse(&kept.unwrap().to_text());
    drop(subsystem);
    modem.arrives(5, &message("new"));
    let next = Subsystem::again(&modem, true, kept);
    next.start();
    let (taken, _) = next.takes_all();
    assert_eq!(taken, [message("new")]);
}

#[test]
fn fr62_what_arrives_between_two_runs_of_the_guest_is_handed_to_the_next() {
    let modem = FakeModem::with(at_home());
    let subsystem = Subsystem::new(&modem);
    subsystem.start();
    modem.arrives(1, &message("before"));
    assert_eq!(subsystem.takes_all().0, [message("before")]);
    subsystem.cellular.guest_ended();
    modem.arrives(2, &message("meanwhile"));
    modem.passes(&message("in no store"));
    subsystem.start();
    let (mut taken, _) = subsystem.takes_all();
    taken.sort_by_key(|it| it.bytes().len());
    assert_eq!(taken, [message("meanwhile"), message("in no store")]);
}

#[test]
fn fr62_two_equal_messages_are_two() {
    let modem = FakeModem::with(at_home());
    let subsystem = Subsystem::new(&modem);
    subsystem.start();
    modem.arrives(1, &message("same"));
    modem.arrives(2, &message("same"));
    let (taken, kept) = subsystem.takes_all();
    assert_eq!(taken.len(), 2);

    drop(subsystem);
    modem.stores(3, &message("same"));
    let next = Subsystem::again(&modem, true, kept.unwrap());
    next.start();
    assert_eq!(next.takes_all().0.len(), 1);
}

#[test]
fn fr62_what_the_store_no_longer_has_is_forgotten() {
    let modem = FakeModem::with(at_home());
    let subsystem = Subsystem::new(&modem);
    subsystem.start();
    modem.arrives(1, &message("gone"));
    modem.arrives(2, &message("stays"));
    let kept = subsystem.takes_all().1.unwrap();
    assert_eq!(kept.to_text().matches("has ").count(), 2);

    drop(subsystem);
    modem.deletes(1);
    let next = Subsystem::again(&modem, true, kept);
    next.start();
    let (taken, kept) = next.takes_all();
    assert_eq!(taken, []);
    assert_eq!(kept.unwrap().to_text().matches("has ").count(), 1);
}

#[test]
fn fr62_a_message_that_arrives_before_the_store_answers_is_remembered() {
    let mut rules = Rules::new(true, Kept::default());
    rules.set_adapter(true);
    rules.set_allowed(true);
    rules.modem_said(ModemEvent::State(at_home()));
    rules.guest_started(true);
    assert!(rules.guest_listens().contains(&Step::ReadStore));
    let received = Received {
        index: Some(9),
        pdu: message("quick"),
    };
    let handed = rules.modem_said(ModemEvent::Arrived(received.clone()));
    let [Step::Tell(ToGuest::Received { id, .. })] = handed[..] else {
        panic!("{handed:?}");
    };
    assert_eq!(rules.acknowledge(id, true).len(), 1);
    // The answer was on its way before the message was there.
    assert_eq!(rules.modem_said(ModemEvent::Store(Vec::new())), []);
    assert_eq!(rules.modem_said(ModemEvent::Arrived(received)), []);
    assert_eq!(rules.kept.to_text().matches("has ").count(), 1);
}

#[test]
fn fr62_a_guest_without_room_gets_the_message_when_it_has_some() {
    let modem = FakeModem::with(at_home());
    let subsystem = Subsystem::new(&modem);
    subsystem.start();
    modem.arrives(1, &message("one"));
    let (id, _) = subsystem.handed()[0].clone();
    subsystem.cellular.acknowledge(id, false);
    modem.arrives(2, &message("two"));
    assert_eq!(subsystem.handed(), []);
    subsystem.cellular.guest_has_room();
    assert_eq!(subsystem.takes_all().0, [message("one"), message("two")]);
}

#[test]
fn fr62_a_message_no_store_has_waits_for_the_guest() {
    let modem = FakeModem::with(at_home());
    let subsystem = Subsystem::new(&modem);
    modem.passes(&message("notice"));
    subsystem.start();
    assert_eq!(subsystem.takes_all().0, [message("notice")]);
    // The SIM is away for a moment before the guest has the next one.
    modem.passes(&message("another"));
    let handed = subsystem.handed();
    modem.set_state(without_sim());
    modem.set_state(at_home());
    subsystem.cellular.acknowledge(handed[0].0, true);
    assert_eq!(subsystem.handed(), []);
}

#[test]
fn fr62_a_message_is_not_handed_over_twice_when_the_sim_is_away_for_a_moment() {
    let modem = FakeModem::with(at_home());
    let subsystem = Subsystem::new(&modem);
    subsystem.start();
    modem.arrives(1, &message("one"));
    let handed = subsystem.handed();
    modem.set_state(without_sim());
    modem.set_state(at_home());
    assert_eq!(subsystem.handed(), []);
    subsystem.cellular.acknowledge(handed[0].0, true);
    assert_eq!(subsystem.handed(), []);
}

#[test]
fn fr62_a_message_is_sent_once_and_its_end_comes_back() {
    let modem = FakeModem::with(at_home());
    let subsystem = Subsystem::new(&modem);
    subsystem.start();
    modem.asked();
    subsystem.said();

    subsystem.cellular.send(7, submit("hello"));
    // The same request heard twice.
    subsystem.cellular.send(7, submit("hello"));
    assert_eq!(modem.asked(), [Asked::Send(submit("hello"))]);
    assert_eq!(subsystem.said(), []);
    modem.sent(Ok(42));
    let sent = |id, result| Said::ToGuest(ToGuest::Sent { id, result });
    assert_eq!(subsystem.said(), [sent(7, Ok(42))]);

    // A failure goes back, and nothing is sent again.
    let failure = Err(SendFailure::Failed(Some(38)));
    modem.next_ends(failure);
    subsystem.cellular.send(8, submit("again"));
    assert_eq!(modem.asked(), [Asked::Send(submit("again"))]);
    assert_eq!(subsystem.said(), [sent(8, failure)]);

    // What is no message to send does not reach the modem.
    subsystem.cellular.send(9, message("received"));
    assert_eq!(modem.asked(), []);
    assert_eq!(subsystem.said(), [sent(9, Err(SendFailure::Malformed))]);

    // The modem is taken away before it answered.
    subsystem.cellular.send(10, submit("last"));
    modem.plug(false);
    let said = subsystem.said();
    assert_eq!(said[0], sent(10, Err(SendFailure::NoService)));
    assert!(modem.asked().contains(&Asked::Closed));
    subsystem.cellular.send(11, submit("none"));
    assert_eq!(subsystem.said(), [sent(11, Err(SendFailure::NoService))]);
}

#[test]
fn fr62_the_end_of_a_message_of_before_is_not_told_for_one_of_now() {
    let modem = FakeModem::with(at_home());
    let subsystem = Subsystem::new(&modem);
    subsystem.start();
    subsystem.cellular.send(1, submit("before"));
    // The radio HAL is a new process, and counts from the start.
    subsystem.cellular.guest_stopped_listening();
    subsystem.cellular.guest_listens();
    subsystem.cellular.send(1, submit("now"));
    subsystem.said();
    modem.sent(Err(SendFailure::Failed(None)));
    assert_eq!(subsystem.said(), []);
    modem.sent(Ok(1));
    let told = ToGuest::Sent {
        id: 1,
        result: Ok(1),
    };
    assert_eq!(subsystem.said(), [Said::ToGuest(told)]);
}

#[test]
fn fr62_the_hosts_messaging_switch_applies() {
    let modem = FakeModem::with(at_home());
    let subsystem = Subsystem::new(&modem);
    subsystem.start();
    modem.allow(false);
    modem.asked();
    subsystem.said();

    modem.arrives(1, &message("kept back"));
    subsystem.cellular.send(1, submit("kept back"));
    let refused = ToGuest::Sent {
        id: 1,
        result: Err(SendFailure::Refused),
    };
    assert_eq!(subsystem.said(), [Said::ToGuest(refused)]);
    assert_eq!(modem.asked(), []);

    // It goes on without another start of the guest.
    modem.allow(true);
    assert_eq!(subsystem.takes_all().0, [message("kept back")]);
    modem.next_ends(Ok(1));
    subsystem.cellular.send(2, submit("now"));
    assert!(modem.asked().contains(&Asked::Send(submit("now"))));

    // The feature turned off: the guest sees the SIM go, and no message crosses.
    subsystem.said();
    subsystem.cellular.set_on(false);
    assert_eq!(
        subsystem.said(),
        [Said::ToGuest(ToGuest::State(without_sim()))]
    );
    modem.arrives(2, &message("off"));
    assert_eq!(subsystem.handed(), []);
}

#[test]
fn fr62_a_sim_inserted_later_is_offered() {
    let modem = FakeModem::with(without_sim());
    let subsystem = Subsystem::new(&modem);
    assert!(!subsystem.start());
    modem.set_state(at_home());
    modem.set_state(without_sim());
    modem.set_state(at_home());
    let offers = |said: Vec<Said>| said.iter().filter(|it| **it == Said::OfferRestart).count();
    assert_eq!(offers(subsystem.said()), 1);

    // Started again, it has telephony, and there is nothing to offer.
    subsystem.cellular.guest_ended();
    assert!(subsystem.start());
    assert_eq!(offers(subsystem.said()), 0);

    // A modem connected later does the same.
    let modem = FakeModem::new();
    let subsystem = Subsystem::new(&modem);
    assert!(!subsystem.start());
    modem.plug(true);
    modem.set_state(at_home());
    assert_eq!(offers(subsystem.said()), 1);

    // Not to a user who turned the feature off.
    let modem = FakeModem::with(without_sim());
    let off = Subsystem::again(&modem, false, Kept::default());
    off.start();
    modem.set_state(at_home());
    assert_eq!(offers(off.said()), 0);
}

#[test]
fn fr62_messages_are_never_logged() {
    let state = at_home();
    let pdu = message("a secret");
    let printed = format!(
        "{state:?} {:?} {:?} {:?}",
        Step::Send {
            id: 1,
            pdu: pdu.clone()
        },
        Said::ToGuest(ToGuest::State(state.clone())),
        ModemEvent::Store(vec![Received {
            index: Some(1),
            pdu: pdu.clone()
        }]),
    );
    for private in [
        &state.sim_id,
        &state.subscriber,
        &state.number,
        &state.device_id,
    ] {
        assert!(!printed.contains(private.reveal()), "{printed}");
    }
    assert!(!printed.contains("secret"), "{printed}");
    assert!(
        !printed.contains(&hex::encode(&pdu.bytes()[..4])),
        "{printed}"
    );
    assert!(printed.contains(&format!("({} octets)", pdu.bytes().len())));

    // Nor is any of it kept in a file.
    let modem = FakeModem::with(state.clone());
    let subsystem = Subsystem::new(&modem);
    subsystem.start();
    modem.arrives(1, &pdu);
    let kept = subsystem.takes_all().1.unwrap().to_text();
    assert!(!kept.contains(state.sim_id.reveal()), "{kept}");
    assert!(!kept.contains(&hex::encode(b"secret")), "{kept}");
}

#[test]
fn fr62_only_what_is_as_long_as_a_message_is_one() {
    assert!(Pdu::new(Vec::new()).is_err());
    // The address goes on past the end.
    assert!(Pdu::new(vec![3, 0x91, 0x51]).is_err());
    assert!(Pdu::new(vec![0]).is_err());
    assert!(Pdu::new(vec![12; 40]).is_err());
    assert!(Pdu::new(vec![0; MAX_PDU + 1]).is_err());
    let pdu = Pdu::new(vec![1, 0x91, 0x01, 0x00]).unwrap();
    assert_eq!(pdu.message(), [0x01, 0x00]);
}

#[test]
fn fr62_what_the_radio_hal_says_and_hears_crosses_as_messages() {
    use dsx_protocol::control::{self, envelope::Body};
    let modem = FakeModem::with(at_home());
    let subsystem = Subsystem::new(&modem);
    subsystem.cellular.guest_started(true);
    let listening = |listening| Body::CellularListening(control::CellularListening { listening });
    let told = || -> Vec<Body> {
        let said = subsystem.said();
        said.iter()
            .filter_map(|it| match it {
                Said::ToGuest(told) => Some(told.to_control()),
                _ => None,
            })
            .collect()
    };

    assert!(subsystem.cellular.heard(&listening(true)));
    let state = &told()[0];
    assert!(is_host_message(state));
    let Body::HostCellular(state) = state else {
        panic!("{state:?}");
    };
    assert_eq!(state.sim(), control::CellularSim::Ready);
    assert_eq!(state.registration(), control::CellularRegistration::Home);
    assert_eq!(state.technology(), control::CellularTechnology::Lte);
    assert_eq!((state.has_signal, state.signal), (true, 20));
    assert_eq!(state.network, at_home().operator);
    assert_eq!(state.number, at_home().number.reveal());

    modem.arrives(1, &message("one"));
    let [Body::CellularReceived(received)] = &told()[..] else {
        panic!("not one message");
    };
    assert_eq!(received.pdu, message("one").bytes());
    let answer = |has_it| {
        Body::CellularAcknowledge(control::CellularAcknowledge {
            id: received.id,
            has_it,
        })
    };
    assert!(subsystem.cellular.heard(&answer(false)));
    modem.arrives(2, &message("two"));
    assert_eq!(told(), []);
    assert!(subsystem
        .cellular
        .heard(&Body::CellularRoom(control::CellularRoom {})));
    assert_eq!(told().len(), 1);

    let send = |id, pdu: &[u8]| {
        Body::CellularSend(control::CellularSend {
            id,
            pdu: pdu.to_vec(),
        })
    };
    let ends = || match &told()[..] {
        [Body::CellularSent(sent)] => (sent.id, sent.outcome(), sent.reference, sent.has_cause),
        other => panic!("{other:?}"),
    };
    modem.next_ends(Ok(42));
    assert!(subsystem.cellular.heard(&send(3, submit("x").bytes())));
    assert_eq!(ends(), (3, control::CellularOutcome::Sent, 42, false));
    modem.next_ends(Err(SendFailure::Failed(Some(38))));
    assert!(subsystem.cellular.heard(&send(4, submit("x").bytes())));
    assert_eq!(ends(), (4, control::CellularOutcome::Failed, 0, true));
    assert!(subsystem.cellular.heard(&send(5, &[])));
    assert_eq!(ends(), (5, control::CellularOutcome::Malformed, 0, false));

    assert!(subsystem.cellular.heard(&listening(false)));
    modem.set_state(without_sim());
    assert_eq!(told(), []);
    // What is not the radio HAL's is left alone.
    assert!(!subsystem
        .cellular
        .heard(&Body::ScreenState(control::ScreenState::default())));
}

/// A message to send that asks for a report, to the number that ends in `last`. `part` is the text
/// it is a part of.
fn asks_for_report(last: u8, part: Option<u8>) -> Pdu {
    let first = 0x21 | if part.is_some() { 0x40 } else { 0 };
    let mut bytes = vec![
        0x00, first, 0x00, 0x08, 0x91, 0x51, 0x55, 0x10, last, 0x00, 0x04,
    ];
    match part {
        Some(text) => bytes.extend([7, 5, 0, 3, text, 2, 1, b'x']),
        None => bytes.extend([1, b'x']),
    }
    Pdu::new(bytes).unwrap()
}

/// When the messages of these tests are sent: 22 December 2026, 12:00 in the network's zone, which
/// is nine hours east.
const NOON: i64 = 1_797_908_400;

/// A report on a message to the number that ends in `last`, which the network took so many seconds
/// after [`NOON`].
fn report(reference: u8, last: u8, after: u8, status: u8) -> Pdu {
    let second = ((after % 10) << 4) | (after / 10);
    let mut bytes = vec![0x00, 0x06, reference, 0x08, 0x91, 0x51, 0x55, 0x10, last];
    for _ in 0..2 {
        bytes.extend([0x62, 0x21, 0x22, 0x21, 0x00, second, 0x63]);
    }
    bytes.push(status);
    Pdu::new(bytes).unwrap()
}

/// A guest that runs, at [`NOON`] by the host's clock.
fn at_noon() -> Rules {
    let mut rules = Rules::new(true, Kept::default());
    rules.clock = Clock(|| NOON);
    rules.set_adapter(true);
    rules.set_allowed(true);
    rules.modem_said(ModemEvent::State(at_home()));
    rules.guest_started(true);
    rules.guest_listens();
    rules
}

/// Sends `pdu`. The modem gives it the reference `modems`, which the host says or not. Returns the
/// one the guest is told.
fn sends(rules: &mut Rules, guest: u32, pdu: Pdu, modems: Option<u8>) -> u8 {
    let steps = rules.send(guest, pdu);
    let Some(Step::Send { id, .. }) = steps.first() else {
        panic!("not sent: {steps:?}");
    };
    let result = Ok(modems);
    match rules
        .modem_said(ModemEvent::Sent { id: *id, result })
        .first()
    {
        Some(Step::Tell(ToGuest::Sent { result, .. })) => result.unwrap(),
        other => panic!("no end: {other:?}"),
    }
}

/// What the guest is handed of `pdu`, which it takes.
fn arrives(rules: &mut Rules, pdu: Pdu) -> Option<Pdu> {
    let steps = rules.modem_said(ModemEvent::Arrived(Received { index: None, pdu }));
    let handed = steps.into_iter().find_map(|it| match it {
        Step::Tell(ToGuest::Received { id, pdu }) => Some((id, pdu)),
        _ => None,
    });
    let (id, pdu) = handed?;
    rules.acknowledge(id, true);
    Some(pdu)
}

#[test]
fn fr62_a_report_of_a_modem_that_does_not_say_its_references_reaches_its_own_message() {
    let mut rules = at_noon();
    let one = sends(&mut rules, 1, asks_for_report(0x32, None), None);
    let other = sends(&mut rules, 2, asks_for_report(0x54, None), None);
    assert_ne!(one, other);
    // The modem counts on its own, and gave the second message what the guest knows the first by.
    let handed = arrives(&mut rules, report(one, 0x54, 5, 0));
    assert_eq!(handed, Some(report(other, 0x54, 5, 0)));
    let handed = arrives(&mut rules, report(200, 0x32, 5, 0));
    assert_eq!(handed, Some(report(one, 0x32, 5, 0)));
    // Each has had its report.
    assert_eq!(arrives(&mut rules, report(200, 0x32, 5, 0)), None);
}

#[test]
fn fr62_a_report_that_may_be_another_messages_goes_nowhere() {
    let mut rules = at_noon();
    let one = sends(&mut rules, 1, asks_for_report(0x32, None), None);
    // To a phone nothing was sent to, and at another time.
    assert_eq!(arrives(&mut rules, report(one, 0x54, 5, 0)), None);
    rules.clock = Clock(|| NOON + 3_600);
    let later = sends(&mut rules, 2, asks_for_report(0x32, None), None);
    let handed = arrives(&mut rules, report(later, 0x32, 5, 0));
    assert_eq!(handed, Some(report(one, 0x32, 5, 0)));

    // Two to one phone at one time cannot be told apart, not even by the guest's own reference.
    let mut rules = at_noon();
    let one = sends(&mut rules, 1, asks_for_report(0x32, None), None);
    sends(&mut rules, 2, asks_for_report(0x32, None), None);
    assert_eq!(arrives(&mut rules, report(one, 0x32, 5, 0)), None);
    // What comes after it is handed over.
    assert!(arrives(&mut rules, message("next")).is_some());

    // One of the run before is none of this one's.
    let mut rules = at_noon();
    let one = sends(&mut rules, 1, asks_for_report(0x32, None), None);
    rules.guest_ended();
    rules.guest_started(true);
    rules.guest_listens();
    assert_eq!(arrives(&mut rules, report(one, 0x32, 5, 0)), None);
}

#[test]
fn fr62_each_part_of_a_long_text_gets_one_report() {
    let mut rules = at_noon();
    let one = sends(&mut rules, 1, asks_for_report(0x32, Some(9)), None);
    let two = sends(&mut rules, 2, asks_for_report(0x32, Some(9)), None);
    // The first is only on its way, and is delivered after the second.
    let handed = arrives(&mut rules, report(70, 0x32, 5, 0x20));
    assert_eq!(handed, Some(report(one, 0x32, 5, 0x20)));
    let handed = arrives(&mut rules, report(71, 0x32, 6, 0));
    assert_eq!(handed, Some(report(two, 0x32, 6, 0)));
    let handed = arrives(&mut rules, report(70, 0x32, 5, 0));
    assert_eq!(handed, Some(report(one, 0x32, 5, 0)));
}

#[test]
fn fr62_a_reference_the_host_says_is_what_a_report_goes_by() {
    let mut rules = at_noon();
    assert_eq!(
        sends(&mut rules, 1, asks_for_report(0x32, None), Some(70)),
        70
    );
    assert_eq!(
        sends(&mut rules, 2, asks_for_report(0x32, None), Some(71)),
        71
    );
    assert_eq!(arrives(&mut rules, report(72, 0x32, 5, 0)), None);
    let second = report(71, 0x32, 5, 0);
    assert_eq!(arrives(&mut rules, second.clone()), Some(second));
    // The network writes the number of the phone with its country.
    let mut national = asks_for_report(0x32, None).bytes().to_vec();
    national.splice(3..9, [0x09, 0x81, 0x50, 0x15, 0x05, 0x21, 0xF3]);
    let mut rules = at_noon();
    sends(&mut rules, 1, Pdu::new(national).unwrap(), Some(70));
    let mut abroad = report(70, 0x32, 5, 0).bytes().to_vec();
    abroad.splice(3..9, [0x0A, 0x91, 0x28, 0x55, 0x51, 0x10, 0x32]);
    let abroad = Pdu::new(abroad).unwrap();
    assert_eq!(arrives(&mut rules, abroad.clone()), Some(abroad));
}

#[test]
fn fr62_a_report_that_comes_before_its_message_ended_waits_for_that() {
    let mut rules = at_noon();
    let steps = rules.send(1, asks_for_report(0x32, None));
    let Some(Step::Send { id, .. }) = steps.first() else {
        panic!("not sent: {steps:?}");
    };
    assert_eq!(arrives(&mut rules, report(70, 0x32, 5, 0)), None);
    let steps = rules.modem_said(ModemEvent::Sent {
        id: *id,
        result: Ok(None),
    });
    let [Step::Tell(ToGuest::Sent {
        result: Ok(told), ..
    }), Step::Tell(ToGuest::Received { pdu, .. })] = &steps[..]
    else {
        panic!("not in this order: {steps:?}");
    };
    assert_eq!(*pdu, report(*told, 0x32, 5, 0));
}
