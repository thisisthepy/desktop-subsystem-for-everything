//! What a service gives back of its own while its guest rests. It counts this whole process, so it is
//! alone in it.
#![cfg(any(windows, target_os = "linux", target_os = "macos"))]

#[test]
fn nfr1_a_service_keeps_what_is_in_its_memory_as_it_is_put_away() {
    let kept: Vec<Vec<u8>> = (0..64u8).map(|which| vec![which; 32 << 10]).collect();
    let gone = dsx_process::service_rest::rest().unwrap();
    // Other hosts have no call for it, and take what nobody touches by themselves.
    assert_eq!(gone >= 2 << 20, cfg!(windows), "{gone} bytes");
    for (which, kept) in kept.iter().enumerate() {
        assert!(kept.iter().all(|&byte| byte == which as u8));
    }
    // What came back since goes again, and no more than that.
    let again = dsx_process::service_rest::rest().unwrap();
    assert_eq!(again >= 2 << 20, cfg!(windows), "{again} bytes");
}
