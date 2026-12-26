//! The window manager's connection to its renderer process carries frames, and with some
//! frames a descriptor (a dmabuf, a memfd), which arrives with its frame.

#![cfg(unix)]

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use dsx_transport::fd_frames::{FdConnection, MAX_FDS};
use dsx_transport::{Connection, TransportError};

const WAIT: Duration = Duration::from_secs(5);

#[test]
fn nfr5_a_frame_and_its_descriptor_arrive_together_and_in_order() {
    let (a, b) = UnixStream::pair().unwrap();
    let mut window_manager = FdConnection::taking(a, 1).unwrap();
    let renderer = FdConnection::new(b).unwrap();
    let sender = renderer.sender();

    // A frame without, one with a socket's descriptor, and one without again.
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    sender.send_with_fds(b"first", &[]).unwrap();
    sender.send_with_fds(b"image", &[theirs.as_fd()]).unwrap();
    drop(theirs);
    sender.send_with_fds(b"last", &[]).unwrap();

    assert_eq!(window_manager.recv(Some(WAIT)).unwrap(), b"first");
    assert_eq!(window_manager.recv(Some(WAIT)).unwrap(), b"image");
    let fd = window_manager
        .fds()
        .lock()
        .unwrap()
        .pop_front()
        .expect("the descriptor came with its frame");
    assert_eq!(window_manager.recv(Some(WAIT)).unwrap(), b"last");
    assert!(window_manager.fds().lock().unwrap().is_empty());

    // The descriptor is the same socket: what goes in at one end comes out at the other.
    let mut received = UnixStream::from(fd);
    received.write_all(b"pixels").unwrap();
    let mut read = [0u8; 6];
    ours.read_exact(&mut read).unwrap();
    assert_eq!(&read, b"pixels");
}

#[test]
fn nfr5_a_quiet_connection_times_out_and_a_closed_one_says_so() {
    let (a, b) = UnixStream::pair().unwrap();
    let mut window_manager = FdConnection::new(a).unwrap();
    let mut renderer = FdConnection::new(b).unwrap();
    assert_eq!(
        window_manager.recv(Some(Duration::from_millis(30))),
        Err(TransportError::Timeout)
    );
    // Sends from two places share the connection.
    let mut other = renderer.try_clone_sender().unwrap();
    other.send(b"one").unwrap();
    renderer.send(b"two").unwrap();
    assert_eq!(window_manager.recv(Some(WAIT)).unwrap(), b"one");
    assert_eq!(window_manager.recv(Some(WAIT)).unwrap(), b"two");
    // The renderer dies: its end closes.
    renderer.close();
    drop(other);
    drop(renderer);
    assert_eq!(window_manager.recv(Some(WAIT)), Err(TransportError::Closed));
}

/// A connection whose read reported the peer's end still lets its socket go when it is
/// closed, so the peer sees the end before the connection is dropped. One `shutdown` for both
/// directions after the peer's end left the write direction open on macOS.
#[test]
fn fr3_a_connection_closed_after_its_end_was_read_ends_it_for_the_peer() {
    let (a, mut peer) = UnixStream::pair().unwrap();
    let mut window_manager = FdConnection::new(a).unwrap();
    // The timeout goes on before either end is shut: macOS refuses socket options
    // (`EINVAL`) on a socket shut in both directions, which `peer` is once the end arrives.
    peer.set_read_timeout(Some(WAIT)).unwrap();
    peer.shutdown(std::net::Shutdown::Write)
        .expect("half close");
    assert_eq!(window_manager.recv(Some(WAIT)), Err(TransportError::Closed));
    window_manager.close();
    let mut byte = [0u8; 1];
    assert_eq!(
        peer.read(&mut byte).expect("the end, not a timeout"),
        0,
        "the closed connection still held its socket"
    );
    drop(window_manager);
}

/// `count` sockets to send, and the ends that say whether the sent ones are still open anywhere.
fn sockets(count: usize) -> (Vec<UnixStream>, Vec<UnixStream>) {
    let pair = |_| {
        let (sent, end) = UnixStream::pair().unwrap();
        // For `all_close`. macOS refuses it once the other end is closed.
        end.set_read_timeout(Some(WAIT)).unwrap();
        (sent, end)
    };
    (0..count).map(pair).unzip()
}

/// How many of the sockets whose other ends are `ends` some descriptor still holds open.
fn open(ends: &[UnixStream]) -> usize {
    ends.iter()
        .filter(|end| {
            end.set_nonblocking(true).unwrap();
            let mut end: &UnixStream = end;
            !matches!(end.read(&mut [0]), Ok(0))
        })
        .count()
}

/// Waits until no descriptor holds any of those sockets open. A host closes what was in a message that
/// nobody read some time after the connection ended (macOS), and tells the other end as it does.
fn all_close(ends: &[UnixStream]) -> bool {
    ends.iter().all(|end| {
        end.set_nonblocking(false).unwrap();
        let mut end: &UnixStream = end;
        matches!(end.read(&mut [0]), Ok(0))
    })
}

fn refused(result: Result<Vec<u8>, TransportError>) -> bool {
    matches!(
        result,
        Err(TransportError::Io {
            kind: std::io::ErrorKind::InvalidData,
            ..
        })
    )
}

#[test]
fn nfr5_descriptors_nobody_expects_are_closed_and_end_the_connection() {
    let (a, b) = UnixStream::pair().unwrap();
    let mut service = FdConnection::new(a).unwrap();
    let mut client = FdConnection::new(b).unwrap();
    let (sent, ends) = sockets(3 * MAX_FDS);
    client.send(b"request").unwrap();
    for frame in sent.chunks(MAX_FDS) {
        let fds: Vec<_> = frame.iter().map(|it| it.as_fd()).collect();
        client.sender().send_with_fds(b"request", &fds).unwrap();
    }
    drop(sent);
    assert_eq!(open(&ends), ends.len(), "on their way");
    // The first may have come alone or with the next, which brings what it may not.
    let first = service.recv(Some(WAIT));
    if first.is_ok() {
        assert!(refused(service.recv(Some(WAIT))));
    } else {
        assert!(refused(first));
    }
    assert!(service.fds().lock().unwrap().is_empty());
    assert_eq!(client.recv(Some(WAIT)), Err(TransportError::Closed));
    drop(service);
    assert!(all_close(&ends), "the receiver kept descriptors");
}

#[test]
fn nfr5_a_descriptor_no_message_took_ends_the_connection() {
    let (a, b) = UnixStream::pair().unwrap();
    let mut window_manager = FdConnection::taking(a, 1).unwrap();
    let renderer = FdConnection::new(b).unwrap();
    let (sent, ends) = sockets(2);
    for (frame, fd) in [b"first", b"again"].into_iter().zip(&sent) {
        renderer
            .sender()
            .send_with_fds(frame, &[fd.as_fd()])
            .unwrap();
    }
    drop(sent);
    assert_eq!(window_manager.recv(Some(WAIT)).unwrap(), b"first");
    // The message was read and its descriptor left: the next one is not received over it.
    assert!(refused(window_manager.recv(Some(WAIT))));
    drop(window_manager);
    assert!(all_close(&ends), "the receiver kept descriptors");
}
