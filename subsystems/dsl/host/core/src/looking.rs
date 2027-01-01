//! Whether somebody looks at a distribution: a shell is open in it, or a window of one of its apps.
//! Those of one kernel ([`kernel_of`]) count together, as the kernel is what lets go.
//!
//! When the last of them ends, that kernel is told once to let go of what nothing uses. Nothing in
//! it is stopped: its services, containers and jobs go on. An open shell counts although nothing
//! is typed in it. All of this follows what the shells and the compositors do; nothing here waits
//! or asks. The guest keeps the files that were used just before, for a script's next command, and
//! lets go of them by itself some time after it was last told.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use dsx_guest_windows::types::envelope::Body;

use crate::systems::kernel_of;
use crate::windows::guests::{GuestEvent, Hears};

/// What is open of one kernel's distributions.
#[derive(Default)]
struct Open {
    /// The shells, and the other programs that show windows.
    shells: usize,
    /// Each window, by its compositor's connection and its number there.
    windows: BTreeSet<(u32, i32)>,
}

impl Open {
    fn is_looked_at(&self) -> bool {
        self.shells != 0 || !self.windows.is_empty()
    }
}

#[derive(Default)]
struct Now {
    /// By the kernel. One that nobody looks at is not in it.
    open: BTreeMap<String, Open>,
    /// The kernel of each compositor that is connected.
    compositors: BTreeMap<u32, String>,
}

/// Told of a kernel, and whether somebody looks at it now.
type Changed = Box<dyn Fn(&str, bool) + Send + Sync>;

/// Who looks at the distributions.
pub struct Looking {
    now: Mutex<Now>,
    changed: Changed,
    nobody: Box<dyn Fn(&str) + Send + Sync>,
}

impl Looking {
    /// `nobody` is called with a kernel each time the last one that looked at it is gone.
    pub fn new(nobody: impl Fn(&str) + Send + Sync + 'static) -> Looking {
        Looking {
            now: Mutex::default(),
            changed: Box::new(|_, _| {}),
            nobody: Box::new(nobody),
        }
    }

    /// For a program that shows windows beside the service, which has to hear of it from there
    /// ([`Looking::windows`]). `changed` is called with a kernel and whether somebody looks at it each time
    /// that changes, in that order. It must not wait: whoever comes to look waits for it.
    pub fn telling(changed: impl Fn(&str, bool) + Send + Sync + 'static) -> Looking {
        Looking {
            now: Mutex::default(),
            changed: Box::new(changed),
            nobody: Box::new(|_| {}),
        }
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, kernel: &str, change: impl FnOnce(&mut Open)) {
        let is_over = {
            let mut now = self.now();
            let mut open = now.open.remove(kernel).unwrap_or_default();
            let before = open.is_looked_at();
            change(&mut open);
            let after = open.is_looked_at();
            if after {
                now.open.insert(kernel.to_owned(), open);
            }
            if after != before {
                (self.changed)(kernel, after);
            }
            before && !after
        };
        // Whoever comes to look meanwhile does not wait for this.
        if is_over {
            (self.nobody)(kernel);
        }
    }

    /// Somebody asks for a shell of the distribution `id`, which counts until what this gives is dropped,
    /// however it ends.
    pub fn shell(self: &Arc<Self>, id: &str) -> Looks {
        let kernel = kernel_of(id).to_owned();
        self.change(&kernel, |open| open.shells += 1);
        Looks(Arc::clone(self), kernel)
    }

    /// Another program has windows of `kernel`'s distributions open, until what this gives is dropped.
    pub fn windows(self: &Arc<Self>, kernel: &str) -> Looks {
        self.shell(kernel)
    }

    /// Changes what is open of the kernel whose compositor `guest` is.
    fn of(&self, guest: u32, change: impl FnOnce(&mut Open)) {
        let kernel = self.now().compositors.get(&guest).cloned();
        if let Some(kernel) = kernel {
            self.change(&kernel, change);
        }
    }

    fn hear(&self, event: &GuestEvent) {
        match event {
            GuestEvent::Up(guest) => {
                let kernel = kernel_of(&guest.distribution).to_owned();
                self.now().compositors.insert(guest.id, kernel);
            }
            GuestEvent::Said(guest, Body::WindowUpdated(told)) => {
                if let Some(window) = &told.window {
                    self.of(*guest, |open| {
                        open.windows.insert((*guest, window.task_id));
                    });
                }
            }
            GuestEvent::Said(guest, Body::WindowRemoved(gone)) => {
                self.of(*guest, |open| {
                    open.windows.remove(&(*guest, gone.task_id));
                });
            }
            // Its windows went with it.
            GuestEvent::Gone(guest) => {
                self.of(*guest, |open| open.windows.retain(|(of, _)| of != guest));
                self.now().compositors.remove(guest);
            }
            _ => {}
        }
    }
}

/// A shell that is asked for or open, or another program's windows.
pub struct Looks(Arc<Looking>, String);

impl Drop for Looks {
    fn drop(&mut self) {
        self.0.change(&self.1, |open| open.shells -= 1);
    }
}

/// Counts the windows the compositors tell of on their way to who shows them.
pub struct Counted<H> {
    pub looking: Arc<Looking>,
    pub shows: H,
}

impl<H: Hears> Hears for Counted<H> {
    fn hear(&self, event: GuestEvent) {
        self.looking.hear(&event);
        self.shows.hear(event);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::windows::guests::Guest;
    use dsx_guest_windows::types::WindowUpdated;
    use dsx_protocol::control::{TaskRemoved, TaskUpdated};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Counts how often the guest was asked.
    pub fn counting() -> (Arc<Looking>, Arc<AtomicUsize>) {
        let asked = Arc::new(AtomicUsize::new(0));
        let counts = Arc::clone(&asked);
        let looking = Looking::new(move |_| {
            counts.fetch_add(1, Ordering::SeqCst);
        });
        (Arc::new(looking), asked)
    }

    pub struct Shows(pub Mutex<Vec<String>>);

    impl Hears for Shows {
        fn hear(&self, event: GuestEvent) {
            self.0.lock().unwrap().push(format!("{event:?}"));
        }
    }

    fn shown(looking: &Arc<Looking>) -> Counted<Shows> {
        Counted {
            looking: Arc::clone(looking),
            shows: Shows(Mutex::default()),
        }
    }

    /// The compositor `guest` of `distribution` connected.
    pub fn up(guest: u32, distribution: &str) -> GuestEvent {
        GuestEvent::Up(Guest::named(guest, distribution))
    }

    pub fn updated(guest: u32, task_id: i32) -> GuestEvent {
        let window = Some(TaskUpdated {
            task_id,
            ..TaskUpdated::default()
        });
        GuestEvent::Said(
            guest,
            Body::WindowUpdated(WindowUpdated {
                window,
                ..WindowUpdated::default()
            }),
        )
    }

    pub fn removed(guest: u32, task_id: i32) -> GuestEvent {
        GuestEvent::Said(guest, Body::WindowRemoved(TaskRemoved { task_id }))
    }

    #[test]
    fn l_nfr1_the_last_shells_end_asks_once_when_no_window_is_open() {
        let (looking, asked) = counting();
        let (first, second) = (looking.shell("a"), looking.shell("a+zorin"));
        drop(first);
        assert_eq!(asked.load(Ordering::SeqCst), 0, "another shell is open");
        drop(second);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        // Each time somebody looked, and never without.
        shown(&looking).hear(GuestEvent::Gone(1));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        drop(looking.shell("a"));
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn l_nfr1_a_window_keeps_the_guest_looked_at_and_the_last_ones_end_asks_once() {
        let (looking, asked) = counting();
        let windows = shown(&looking);
        windows.hear(up(1, "a"));
        windows.hear(up(2, "a+zorin"));
        let shell = looking.shell("a");
        // Two distributions number their windows alike.
        windows.hear(updated(1, 1));
        windows.hear(updated(2, 1));
        // It moved, or has another title.
        windows.hear(updated(1, 1));
        drop(shell);
        windows.hear(removed(1, 1));
        assert_eq!(asked.load(Ordering::SeqCst), 0, "a window is open");
        windows.hear(removed(2, 1));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        windows.hear(removed(2, 1));
        assert_eq!(asked.load(Ordering::SeqCst), 1);

        // Whoever shows the windows hears all of it.
        assert_eq!(windows.shows.0.lock().unwrap().len(), 8);
    }

    #[test]
    fn l_nfr1_the_windows_of_a_compositor_that_ended_are_gone() {
        let (looking, asked) = counting();
        let windows = shown(&looking);
        for guest in 1..=3 {
            windows.hear(up(guest, "a"));
        }
        for event in [updated(1, 1), updated(1, 2), updated(2, 1)] {
            windows.hear(event);
        }
        windows.hear(GuestEvent::Gone(1));
        assert_eq!(asked.load(Ordering::SeqCst), 0);
        windows.hear(GuestEvent::Gone(2));
        assert_eq!(asked.load(Ordering::SeqCst), 1);

        // A shell that is open when they go keeps it from being asked.
        windows.hear(updated(3, 1));
        let shell = looking.shell("a");
        windows.hear(GuestEvent::Gone(3));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        drop(shell);
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn x_fr39_what_is_open_of_one_distribution_keeps_no_other_from_letting_go() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let tells = Arc::clone(&told);
        let nobody = move |kernel: &str| tells.lock().unwrap().push(kernel.to_owned());
        let looking = Arc::new(Looking::new(nobody));
        let windows = shown(&looking);
        windows.hear(up(1, "a"));
        windows.hear(updated(1, 1));
        drop(looking.shell("b"));
        assert_eq!(*told.lock().unwrap(), ["b"]);
        windows.hear(removed(1, 1));
        assert_eq!(*told.lock().unwrap(), ["b", "a"]);
    }
}
