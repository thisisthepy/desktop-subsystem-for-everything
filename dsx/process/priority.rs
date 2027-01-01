//! How the host treats the kernel's process and each guest process beside its other programs.
//!
//! Two things decide it. The guest's own manager says what each process is to the user
//! ([`State`]), and the subsystem says how fast the guest as a whole is to work ([`Speed`]). Each
//! process has the [`Level`] that follows from both ([`Level::of`]), and the host is asked for it
//! as the process starts and when it changes: nothing looks at it again meanwhile. A host may pass
//! the level of whoever starts a process on to it (a service or a task the host itself runs behind
//! the user's programs), so none is taken to have one of its own.
//!
//! The kernel's process works for all of them, so it goes as a process in front does.

pub use dsx_kernel::spaces::State;

#[cfg_attr(windows, path = "priority.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "priority.linux.rs")]
#[cfg_attr(target_os = "macos", path = "priority.macos.rs")]
mod host;

#[cfg(all(target_os = "linux", feature = "compartment-on-linux"))]
pub(crate) use host::values;
pub(crate) use host::{give, own};
#[cfg(target_os = "linux")]
pub(crate) use host::{give_thread, give_worker, makes_usual_threads};
#[cfg(windows)]
pub(crate) use host::{low, Ahead};

/// How fast the guest as a whole is to work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Speed {
    /// The user waits for something: the processors run at once as fast as they can.
    Full,
    /// As any program the user works with.
    #[default]
    Usual,
    /// Nobody waits for it: it uses as little power as it can.
    Frugal,
}

impl Speed {
    pub const fn name(self) -> &'static str {
        match self {
            Speed::Full => "full",
            Speed::Usual => "usual",
            Speed::Frugal => "frugal",
        }
    }

    /// The speed called `name` ([`Speed::name`]).
    pub fn parse(name: &str) -> Option<Speed> {
        [Speed::Full, Speed::Usual, Speed::Frugal]
            .into_iter()
            .find(|speed| speed.name() == name)
    }
}

/// How the host treats one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Before the user's other programs, and never slowed to save power.
    Raised,
    /// As the program the user works with, and never slowed to save power. The host cannot tell by
    /// itself: the windows of the guest are another process's, so to the host this one has none, and
    /// it would slow it as it slows work nobody looks at.
    Usual,
    /// Behind the user's other programs, on the processors and at the speed that save power.
    Low,
    /// After everything else, and where the host lets a program say so, the first whose memory it
    /// takes back.
    Lowest,
}

impl Level {
    /// What a process that is `state` to the user has while the guest works at `speed`. While they wait
    /// for something, as for an app that opens, only the process they work with and the guest's own parts
    /// go before other programs. What they notice beside it is not slowed, and does not take the
    /// processors that the first waits for.
    pub fn of(state: State, speed: Speed) -> Level {
        match (state, speed) {
            (State::Cached, _) => Level::Lowest,
            (State::Background | State::Away, _) | (_, Speed::Frugal) => Level::Low,
            (State::Front | State::Unseen, Speed::Usual) | (State::Noticed, _) => Level::Usual,
            (State::Front | State::Unseen, Speed::Full) => Level::Raised,
        }
    }

    /// Whether the host is to save power on the process: to keep it on the processors and at the
    /// speed that do. It is always told the one or the other, and never left to guess.
    pub(crate) const fn saves_power(self) -> bool {
        match self {
            Level::Raised | Level::Usual => false,
            Level::Low | Level::Lowest => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr44_a_process_has_the_priority_of_what_it_is_to_the_user() {
        // A process in front is as any program, one behind it saves power, and one that is only
        // kept comes last.
        assert_eq!(Level::of(State::Front, Speed::Usual), Level::Usual);
        assert_eq!(Level::of(State::Background, Speed::Usual), Level::Low);
        assert_eq!(Level::of(State::Cached, Speed::Usual), Level::Lowest);
        // So is one of whose windows the user sees none.
        assert_eq!(Level::of(State::Away, Speed::Usual), Level::Low);
        // What works for all of them goes as those in front do.
        for speed in [Speed::Full, Speed::Usual, Speed::Frugal] {
            assert_eq!(
                Level::of(State::Unseen, speed),
                Level::of(State::Front, speed)
            );
        }
    }

    #[test]
    fn nfr10_only_a_process_in_front_is_faster_while_the_user_waits() {
        assert_eq!(Level::of(State::Front, Speed::Full), Level::Raised);
        // One beside it, such as the player of a song, goes on as it did.
        assert_eq!(Level::of(State::Noticed, Speed::Full), Level::Usual);
        assert_eq!(Level::of(State::Noticed, Speed::Usual), Level::Usual);
        assert_eq!(Level::of(State::Noticed, Speed::Frugal), Level::Low);
        assert_eq!(Level::of(State::Background, Speed::Full), Level::Low);
        assert_eq!(Level::of(State::Cached, Speed::Full), Level::Lowest);
        // With no window and nobody waiting, none is tied to a fast processor.
        assert_eq!(Level::of(State::Front, Speed::Frugal), Level::Low);
    }

    #[test]
    fn nfr10_what_the_user_waits_for_is_never_slowed_and_the_rest_always_is() {
        for speed in [Speed::Full, Speed::Usual] {
            assert!(!Level::of(State::Front, speed).saves_power(), "{speed:?}");
        }
        // With the display off and no window, all of the guest saves power.
        assert!(Level::of(State::Front, Speed::Frugal).saves_power());
        for speed in [Speed::Full, Speed::Usual, Speed::Frugal] {
            for state in [State::Background, State::Away, State::Cached] {
                assert!(Level::of(state, speed).saves_power(), "{state:?} {speed:?}");
            }
        }
    }

    #[test]
    fn nfr10_a_speed_is_known_by_its_name() {
        for speed in [Speed::Full, Speed::Usual, Speed::Frugal] {
            assert_eq!(Speed::parse(speed.name()), Some(speed));
        }
        assert_eq!(Speed::parse("fast"), None);
    }
}
