//! Has the computer's memory run short again and again, for a disposable computer that nobody uses:
//!
//!   short <seconds short> <seconds plentiful> <seconds in all>
//!
//! Each time it fills memory until Windows itself says that it is low, keeps it so for the first of the times, and
//! gives all of it back for the second. What a kernel beside it does then is what it does on a computer that is
//! short: Windows takes pages from every process, and writes them to its paging file.

#[cfg(windows)]
#[path = "common/leaves.rs"]
mod leaves;

#[cfg(not(windows))]
fn main() {
    println!("only Windows says that its memory is low this way");
}

#[cfg(windows)]
fn main() {
    use leaves::{memory, Filler};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::System::Memory::{
        CreateMemoryResourceNotification, LowMemoryResourceNotification,
        QueryMemoryResourceNotification,
    };

    let times: Vec<u64> = (std::env::args().skip(1))
        .filter_map(|it| it.parse().ok())
        .collect();
    let [short, plentiful, all] = times[..] else {
        println!("short <seconds short> <seconds plentiful> <seconds in all>: it fills the computer's memory");
        return;
    };
    // SAFETY: a plain value.
    let low = unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) };
    assert!(!low.is_null(), "{}", std::io::Error::last_os_error());
    let is_low = || {
        let mut said = 0;
        // SAFETY: the object was made above, and the call writes one number.
        assert_ne!(
            unsafe { QueryMemoryResourceNotification(low, &mut said) },
            0
        );
        said != 0
    };
    let (began, mut waves) = (Instant::now(), 0);
    while began.elapsed() < Duration::from_secs(all) {
        let (mut filler, mut number, mut said) = (Filler::new(), 0, None);
        // A computer that cannot be made short is no reason to go on for ever.
        let since = Instant::now();
        while said.map_or(since.elapsed().as_secs() < 120, |said: Instant| {
            said.elapsed() < Duration::from_secs(short)
        }) {
            let now = is_low();
            if now && said.is_none() {
                said = Some(Instant::now());
            }
            // While it is not low there is to be more. What was filled first is what Windows put away since.
            if now || !filler.more() {
                filler.touch(number);
                number += 1;
            }
        }
        waves += 1;
        println!(
            "{:.0} s: wave {waves}, {} MiB filled, Windows said that memory is low: {}; {} MiB free",
            began.elapsed().as_secs_f32(),
            filler.mib(),
            said.is_some(),
            memory().ullAvailPhys >> 20
        );
        drop(filler);
        std::thread::sleep(Duration::from_secs(plentiful));
    }
}
