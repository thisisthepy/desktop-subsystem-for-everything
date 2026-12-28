//! The system's resolver answering the guest's DNS queries, in the words of DNS.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use dsx_names::host::SystemResolver;
use dsx_names::wire::{self, Name, Rcode, Rdata, TYPE_A, TYPE_AAAA};
use dsx_names::{answer, response_of, HostResolver};

fn ask(name: &str, qtype: u16) -> wire::Message {
    let query = wire::encode(&wire::query(
        0x2828,
        &Name::from_dotted(name).unwrap(),
        qtype,
    ));
    let answer = answer(&query, false, |question| {
        response_of(question, SystemResolver.resolve(question, &query))
    });
    wire::parse(&answer.expect("an answer")).unwrap()
}

#[test]
fn fr28_the_system_resolver_answers_a_name_from_the_hosts_file() {
    // localhost is in every hosts file, which DNS servers never answer from.
    let answer = ask("localhost", TYPE_A);
    assert_eq!(answer.id, 0x2828);
    assert_eq!(answer.rcode, Rcode::NoError, "{answer:?}");
    assert!(
        answer
            .answers
            .iter()
            .any(|r| r.rtype == TYPE_A && r.data == Rdata::Raw(vec![127, 0, 0, 1])),
        "{answer:?}"
    );
}

#[test]
fn fr28_a_name_that_exists_without_the_family_asked_is_not_nxdomain() {
    let v4 = ask("localhost", TYPE_A);
    let v6 = ask("localhost", TYPE_AAAA);
    assert_eq!(v4.rcode, Rcode::NoError);
    // ::1 may or may not be in the hosts file; either way the name exists.
    assert_ne!(v6.rcode, Rcode::NxDomain, "{v6:?}");
}

/// A program asks for both families of a name at once, and each question is asked on a thread of its
/// own. A guest's process asks from a program that is linked statically on Linux, where this showed
/// what linking it with the host's libraries did not (`-C target-feature=+crt-static`).
#[test]
fn x_fr7_questions_asked_at_once_each_get_their_own_answer() {
    use std::time::{Duration, Instant};
    let one = |name: String, qtype| {
        let begin = Instant::now();
        let answer = ask(&name, qtype);
        assert_ne!(answer.rcode, Rcode::ServFail, "{name} {qtype}: {answer:?}");
        begin.elapsed()
    };
    let mut slowest = Duration::ZERO;
    for round in 0..20 {
        // Nobody has kept an answer for it, so the servers are asked.
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let name = format!("dsx-{now:x}-{round}.ubuntu.com");
        let other = name.clone();
        let six = std::thread::spawn(move || one(other, TYPE_AAAA));
        slowest = slowest.max(one(name, TYPE_A)).max(six.join().unwrap());
    }
    // One that is lost is asked for again after five seconds.
    println!("the slowest of them took {slowest:?}");
    assert!(
        slowest < Duration::from_secs(5),
        "an answer took {slowest:?}"
    );
}
