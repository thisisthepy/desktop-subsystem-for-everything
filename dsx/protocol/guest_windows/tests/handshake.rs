//! The guest's side and the window manager check each other before anything else is said.

use std::time::Duration;

use dsx_guest_windows::types::{envelope::Body, RejectReason};
use dsx_guest_windows::*;
use dsx_transport::memory::connection_pair;
use dsx_transport::Connection;

const WAIT: Duration = Duration::from_secs(5);

fn meet(
    guest: types::Hello,
) -> (
    Result<types::Hello, HandshakeError>,
    Result<types::Hello, HandshakeError>,
) {
    let (mut host_end, mut guest_end) = connection_pair();
    let host =
        std::thread::spawn(move || host_accept(&mut host_end, &local_hello("host 1", ""), WAIT));
    let guest = guest_connect(&mut guest_end, &guest, WAIT);
    (host.join().unwrap(), guest)
}

#[test]
fn x_fr9_the_compositor_of_a_distribution_connects() {
    let (host, guest) = meet(local_hello("compositor 1", "ubuntu"));
    assert_eq!(host.unwrap().guest, "ubuntu");
    assert_eq!(guest.unwrap().build, "host 1");
}

#[test]
fn x_fr9_a_compositor_of_another_definition_is_refused() {
    let mut old = local_hello("compositor 0", "ubuntu");
    old.schema_hash = vec![1; 32];
    let (host, guest) = meet(old);
    for side in [host, guest] {
        assert!(matches!(
            side,
            Err(HandshakeError::Rejected {
                reason: RejectReason::SchemaHashMismatch,
                ..
            })
        ));
    }
}

#[test]
fn x_fr9_a_connection_that_starts_without_a_hello_is_refused() {
    let (mut host_end, mut guest_end) = connection_pair();
    guest_end.send(b"\xff\xff\xff").unwrap();
    assert!(matches!(
        host_accept(&mut host_end, &local_hello("host 1", ""), WAIT),
        Err(HandshakeError::Rejected {
            reason: RejectReason::MalformedHello,
            ..
        })
    ));
    let answer = guest_end.recv(Some(WAIT)).unwrap();
    assert!(matches!(decode(&answer), Ok(Body::HelloRejected(_))));
}
