//! When the host's screen refreshes, for the guest's frame callbacks.
//!
//! The host says where its screen is in its refresh only when that changed; between two of
//! those messages the refreshes are counted from here. Nothing is counted while no window has
//! drawn: the next refresh is asked for only once a frame waits for it.

use std::time::{Duration, Instant};

/// Before the host says anything, a refresh at 60 Hz.
const PERIOD: Duration = Duration::from_nanos(16_666_667);
/// Faster than any screen; a shorter period is not believed.
const SHORTEST: Duration = Duration::from_millis(1);
/// Slower than any screen; no app is to wait for longer than this.
const LONGEST: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy)]
pub struct Clock {
    blank: Instant,
    period: Duration,
}

/// The period of a monitor with so many refreshes in a thousand seconds.
pub fn period_of(refresh_mhz: u32) -> Duration {
    Duration::from_nanos(1_000_000_000_000 / u64::from(refresh_mhz.max(1)))
}

impl Clock {
    pub fn new(now: Instant) -> Clock {
        Clock {
            blank: now,
            period: PERIOD,
        }
    }

    /// The host said at `now` that its screen refreshed `since_ns` ago, every `period_ns`
    /// (0: it does not know). `screens` are the periods of its monitors.
    ///
    /// The host may know the period only from how far apart the frames it showed were. They are never
    /// closer than the clock here lets the apps draw, so a period that is some refreshes of a monitor
    /// is that monitor's: taken as it is, it would keep the apps that slow for good.
    pub fn told(&mut self, now: Instant, since_ns: i64, period_ns: i64, screens: &[Duration]) {
        let since = Duration::from_nanos(since_ns.max(0) as u64);
        self.blank = now.checked_sub(since).unwrap_or(now);
        let period = Duration::from_nanos(period_ns.max(0) as u64);
        if (SHORTEST..=LONGEST).contains(&period) {
            let refreshes = |screen: &&Duration| {
                let count = period.as_secs_f64() / screen.as_secs_f64();
                count > 0.5 && (count - count.round()).abs() < 0.02 * count
            };
            let screen = screens.iter().filter(refreshes).max();
            self.period = screen.copied().unwrap_or(period);
        }
    }

    pub fn period(&self) -> Duration {
        self.period
    }

    /// The first refresh after `now`.
    pub fn next(&self, now: Instant) -> Instant {
        let since = now.saturating_duration_since(self.blank).as_nanos();
        let period = self.period.as_nanos();
        let left = period - since % period;
        now + Duration::from_nanos(left as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr4_frames_follow_the_hosts_screen() {
        let start = Instant::now();
        let mut clock = Clock::new(start);
        let ms = Duration::from_millis;
        // A 100 Hz screen that refreshed 4 ms before the message came.
        clock.told(start + ms(100), 4_000_000, 10_000_000, &[]);
        assert_eq!(clock.next(start + ms(100)), start + ms(106));
        assert_eq!(clock.next(start + ms(106)), start + ms(116));
        assert_eq!(clock.next(start + ms(1000)), start + ms(1006));
        // A host that does not know the period leaves the one before.
        clock.told(start + ms(200), 0, 0, &[]);
        assert_eq!(clock.period(), ms(10));
    }

    #[test]
    fn l_fr4_no_app_waits_longer_for_its_next_frame_than_a_screen_takes() {
        let start = Instant::now();
        let mut clock = Clock::new(start);
        // The host saw one window's frames more than six minutes apart.
        clock.told(start, 0, 398_725_000_000, &[]);
        assert!(clock.next(start) - start <= PERIOD);
        clock.told(start, i64::MAX, i64::MAX, &[]);
        assert!(clock.next(start) - start <= PERIOD);
    }

    #[test]
    fn l_fr4_an_app_that_drew_seldom_does_not_make_the_screen_slow() {
        let start = Instant::now();
        let screens = [165_000u32, 60_000].map(period_of);
        let mut clock = Clock::new(start);
        let mut told = |ns| {
            clock.told(start, 0, ns, &screens);
            clock.period()
        };
        // Its own, whichever monitor it is.
        assert_eq!(told(6_060_606), screens[0]);
        assert_eq!(told(16_666_667), screens[1]);
        // Three refreshes of the slower one, and five of the faster.
        assert_eq!(told(50_000_000), screens[1]);
        assert_eq!(told(30_303_030), screens[0]);
        // A monitor nobody told of.
        assert_eq!(told(10_000_000), Duration::from_millis(10));
    }
}
