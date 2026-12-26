//! Whether the host plays any sound of the guest's. In a program of its own: every stream of a
//! process counts.

use dsx_hal::audio::{plays, JitterBuffer};

#[test]
fn nfr1_the_host_says_whether_it_plays_anything_of_the_guests() {
    assert!(!plays());
    let (mut one, mut other) = (JitterBuffer::default(), JitterBuffer::default());
    assert!(!plays(), "a stream that was not started plays nothing");
    one.start();
    one.start();
    other.start();
    other.pause();
    other.standby();
    assert!(plays());
    one.pause();
    assert!(!plays());
    one.start();
    assert!(plays());
    // One that is closed as it plays.
    drop(one);
    assert!(!plays());
}
