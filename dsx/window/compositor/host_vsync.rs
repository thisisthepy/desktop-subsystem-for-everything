//! Where the host's screen is in its refresh, for the guest's vsync.
//!
//! The guest's display has no hardware behind it: a clock in its composer stands in for the
//! vertical blank, and its phase has nothing to do with the host monitor's. A frame the guest
//! finishes just after the host's compositor took its last one waits a whole refresh more.
//! The window system says when a window's frame reached the screen, and from that when the
//! display last refreshed under the window. [`PhaseWatch`] keeps a window from reporting the
//! same phase again; [`HostVsync`] picks the window whose display leads and says when the
//! guest is to be told.
//!
//! A phase is kept as the [`Instant`] of a vertical blank and the period between two, so it
//! can be compared at any later time: two phases are the same when one's blank falls on the
//! other's grid.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How far a blank may fall from the grid of the phase told before and still count as the
/// same phase: the delivery of a report alone moves it by a fraction of this.
pub const PHASE_TOLERANCE: Duration = Duration::from_micros(500);

/// How far, as a share of it, a period may move and still count as the same.
const PERIOD_TOLERANCE_PER_MILLE: u128 = 1;

/// The shortest period taken for a display's refresh: a gap shorter than this between two
/// blanks is a reading taken twice, not a refresh.
const SHORTEST_PERIOD: Duration = Duration::from_millis(2);

/// The longest gap between two blanks that may stand for the period, where the window system says none.
/// Between two frames that a window showed there may be minutes, in which it was covered or its app drew
/// nothing, and a guest that ticks once in so long draws nothing for as long.
const LONGEST_GAP: Duration = Duration::from_millis(50);

/// A display's refresh: one of its vertical blanks, and the time between two (`None` when
/// the window system did not say).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Phase {
    pub vblank: Instant,
    pub period: Option<Duration>,
}

impl Phase {
    /// The refresh a window system reported at `now`: its display last refreshed `since`
    /// ago.
    pub fn reported(now: Instant, since: Duration, period: Option<Duration>) -> Phase {
        Phase {
            vblank: now.checked_sub(since).unwrap_or(now),
            period: period.filter(|p| *p >= SHORTEST_PERIOD),
        }
    }

    /// How long before `now` the display last refreshed, on this phase's grid.
    pub fn since_vblank(&self, now: Instant) -> Duration {
        let since = now.saturating_duration_since(self.vblank);
        match self.period {
            Some(period) => Duration::from_nanos((since.as_nanos() % period.as_nanos()) as u64),
            None => since,
        }
    }

    /// Whether `other` is this phase: its period within a thousandth of this one's, and its
    /// blank on this one's grid.
    pub fn same_as(&self, other: &Phase) -> bool {
        match (self.period, other.period) {
            (Some(a), Some(b)) => {
                let (a, b) = (a.as_nanos(), b.as_nanos());
                if a.abs_diff(b) * 1000 > a * PERIOD_TOLERANCE_PER_MILLE {
                    return false;
                }
            }
            (None, None) => {}
            _ => return false,
        }
        let Some(period) = self.period.or(other.period) else {
            // Without a period, only the same blank is the same phase.
            return distance(self.vblank, other.vblank) <= PHASE_TOLERANCE;
        };
        let apart = distance(self.vblank, other.vblank).as_nanos() % period.as_nanos();
        let off = apart.min(period.as_nanos() - apart);
        off <= PHASE_TOLERANCE.as_nanos()
    }
}

fn distance(a: Instant, b: Instant) -> Duration {
    if a > b {
        a - b
    } else {
        b - a
    }
}

/// The period between two readings of a display's blanks that carry the blank count: the
/// time between them over the blanks between them.
pub fn period_between(earlier: (Instant, u32), later: (Instant, u32)) -> Option<Duration> {
    let blanks = later.1.wrapping_sub(earlier.1);
    if blanks == 0 || blanks > 1000 || later.0 <= earlier.0 {
        return None;
    }
    Some((later.0 - earlier.0) / blanks).filter(|p| *p >= SHORTEST_PERIOD)
}

/// The refresh one window reports, and when to report it again.
#[derive(Debug, Default)]
pub struct PhaseWatch {
    told: Option<Phase>,
    /// The last blank read, and the shortest gap seen between two, which stands for the period
    /// when the window system gives neither the period nor the blank count.
    last_blank: Option<Instant>,
    shortest_gap: Option<Duration>,
}

impl PhaseWatch {
    pub fn new() -> PhaseWatch {
        PhaseWatch::default()
    }

    /// A frame reached the screen at the blank `phase` says. The phase to report, when it is
    /// not the one reported last.
    pub fn shown(&mut self, mut phase: Phase) -> Option<Phase> {
        if phase.period.is_none() {
            if let Some(last) = self.last_blank {
                let gap = distance(last, phase.vblank);
                let is_one = (SHORTEST_PERIOD..=LONGEST_GAP).contains(&gap);
                if is_one && self.shortest_gap.is_none_or(|s| gap < s) {
                    self.shortest_gap = Some(gap);
                }
            }
            self.last_blank = Some(phase.vblank);
            phase.period = self.shortest_gap;
        }
        if self.told.is_some_and(|told| told.same_as(&phase)) {
            return None;
        }
        self.told = Some(phase);
        Some(phase)
    }

    /// The window's display changed (it moved to another monitor, or its surface was made
    /// again): what it reported before no longer holds.
    pub fn forget(&mut self) {
        *self = PhaseWatch::default();
    }
}

/// What the guest is told: its display last refreshed `since_vblank` ago, every `period`
/// (`None`: not known).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuestVsync {
    pub since_vblank: Duration,
    pub period: Option<Duration>,
}

/// The windows' refreshes, the window that leads, and the phase the guest was told last.
///
/// The window that leads is the focused one once it has reported; otherwise the one that led
/// before, while its window is open; otherwise the one that reported last.
#[derive(Debug, Default)]
pub struct HostVsync {
    windows: BTreeMap<i32, (Phase, u64)>,
    order: u64,
    focused: Option<i32>,
    leader: Option<i32>,
    told: Option<Phase>,
}

impl HostVsync {
    pub fn new() -> HostVsync {
        HostVsync::default()
    }

    /// Task `task_id`'s window reported `phase`. What to tell the guest at `now`, if anything.
    pub fn reported(&mut self, task_id: i32, phase: Phase, now: Instant) -> Option<GuestVsync> {
        self.order += 1;
        self.windows.insert(task_id, (phase, self.order));
        self.lead(now)
    }

    /// The window with the keyboard focus is now `task_id`'s (`None`: none of the tasks').
    pub fn focused(&mut self, task_id: Option<i32>, now: Instant) -> Option<GuestVsync> {
        self.focused = task_id;
        self.lead(now)
    }

    /// Task `task_id`'s window closed.
    pub fn closed(&mut self, task_id: i32, now: Instant) -> Option<GuestVsync> {
        self.windows.remove(&task_id);
        if self.leader == Some(task_id) {
            self.leader = None;
        }
        self.lead(now)
    }

    /// The guest started again: it has its own clock's phase, so the next phase is told.
    pub fn guest_restarted(&mut self, now: Instant) -> Option<GuestVsync> {
        self.told = None;
        self.lead(now)
    }

    /// The window that leads now.
    pub fn leader(&self) -> Option<i32> {
        self.leader
    }

    fn lead(&mut self, now: Instant) -> Option<GuestVsync> {
        let focused = self.focused.filter(|id| self.windows.contains_key(id));
        let kept = self.leader.filter(|id| self.windows.contains_key(id));
        let newest = self
            .windows
            .iter()
            .max_by_key(|(_, (_, order))| *order)
            .map(|(id, _)| *id);
        self.leader = focused.or(kept).or(newest);
        let (phase, _) = *self.windows.get(&self.leader?)?;
        if self.told.is_some_and(|told| told.same_as(&phase)) {
            return None;
        }
        self.told = Some(phase);
        Some(GuestVsync {
            since_vblank: phase.since_vblank(now),
            period: phase.period,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIXTY: Duration = Duration::from_nanos(16_666_667);

    fn phase(at: Instant, offset_us: u64) -> Phase {
        Phase {
            vblank: at + Duration::from_micros(offset_us),
            period: Some(SIXTY),
        }
    }

    #[test]
    fn fr60_a_window_reports_a_phase_only_when_it_changed() {
        let start = Instant::now();
        let mut watch = PhaseWatch::new();
        assert!(watch.shown(phase(start, 0)).is_some());
        // The next refreshes, on the same grid, and one read a little late.
        assert_eq!(watch.shown(phase(start, 16_667)), None);
        assert_eq!(watch.shown(phase(start, 50_000 + 200)), None);
        // Another monitor: the blank falls 4 ms off the grid.
        assert!(watch.shown(phase(start, 70_667)).is_some());
        // Another rate.
        let faster = Phase {
            vblank: start + Duration::from_millis(100),
            period: Some(Duration::from_nanos(8_333_333)),
        };
        assert!(watch.shown(faster).is_some());
    }

    #[test]
    fn fr60_without_a_period_the_shortest_gap_between_blanks_stands_for_it() {
        let start = Instant::now();
        let mut watch = PhaseWatch::new();
        let at = |us| Phase {
            vblank: start + Duration::from_micros(us),
            period: None,
        };
        assert_eq!(watch.shown(at(0)).map(|p| p.period), Some(None));
        // Every other refresh, then every one.
        assert_eq!(
            watch.shown(at(33_333)).and_then(|p| p.period),
            Some(Duration::from_micros(33_333))
        );
        assert_eq!(
            watch.shown(at(50_000)).and_then(|p| p.period),
            Some(Duration::from_micros(16_667))
        );
        assert_eq!(watch.shown(at(66_667)), None);
    }

    #[test]
    fn fr60_the_time_a_window_showed_nothing_new_is_no_period() {
        let start = Instant::now();
        let mut watch = PhaseWatch::new();
        let at = |ms| Phase {
            vblank: start + Duration::from_millis(ms),
            period: None,
        };
        watch.shown(at(0));
        // It was covered for more than six minutes.
        assert_eq!(watch.shown(at(398_725)).map(|p| p.period), Some(None));
        // Its next two frames are a refresh apart.
        let told = watch.shown(at(398_742)).map(|p| p.period);
        assert_eq!(told, Some(Some(Duration::from_millis(17))));
    }

    #[test]
    fn fr60_the_period_comes_from_two_readings_of_the_blank_count() {
        let start = Instant::now();
        assert_eq!(
            period_between((start, 10), (start + SIXTY * 3, 13)),
            Some(SIXTY)
        );
        assert_eq!(period_between((start, 10), (start + SIXTY, 10)), None);
    }

    #[test]
    fn fr60_the_focused_window_leads_then_the_one_that_led_then_the_newest() {
        let start = Instant::now();
        let now = start + Duration::from_millis(1);
        let mut vsync = HostVsync::new();
        assert!(vsync.reported(1, phase(start, 0), now).is_some());
        assert_eq!(vsync.leader(), Some(1));
        // Another window on another monitor does not take over from one that still leads.
        assert_eq!(vsync.reported(2, phase(start, 5_000), now), None);
        assert_eq!(vsync.leader(), Some(1));
        // Focus moves to it: it leads, and the guest hears its phase.
        let told = vsync
            .focused(Some(2), now)
            .expect("the focused window's phase");
        assert_eq!(vsync.leader(), Some(2));
        assert_eq!(told.period, Some(SIXTY));
        // The focused window closes: the newest left leads.
        assert!(vsync.closed(2, now).is_some());
        assert_eq!(vsync.leader(), Some(1));
        // A focused window that has not reported yet leaves the leader as it is.
        assert_eq!(vsync.focused(Some(3), now), None);
        assert_eq!(vsync.leader(), Some(1));
    }

    #[test]
    fn fr60_the_guest_hears_a_phase_only_when_it_changed() {
        let start = Instant::now();
        let mut vsync = HostVsync::new();
        let told = vsync
            .reported(1, phase(start, 0), start + Duration::from_millis(20))
            .expect("the first phase");
        // 20 ms after a blank on a 60 Hz grid: 3.33 ms after the next one.
        assert_eq!(
            told.since_vblank,
            Duration::from_nanos(20_000_000 - 16_666_667)
        );
        assert_eq!(
            vsync.reported(1, phase(start, 33_333), start + Duration::from_millis(40)),
            None
        );
        assert!(vsync
            .reported(1, phase(start, 40_000), start + Duration::from_millis(41))
            .is_some());
        // A guest that started again hears it once more.
        assert!(vsync
            .guest_restarted(start + Duration::from_millis(50))
            .is_some());
    }
}
