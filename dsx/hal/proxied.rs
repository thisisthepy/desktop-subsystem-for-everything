//! Whether the host's user goes through a proxy, for a guest whose programs are told of the one in the guest
//! ([`dsx_proxy`]) by variables and not by a system that knows of networks.
//!
//! [`crate::connection`] says it too, with all else that there is to say of the connection. Here only the settings and
//! the networks are followed, which a network may name a proxy for, and no thread waits of this one's own.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use dsx_kernel::networks::Networks;
use dsx_proxy::host::Proxied;

type Told = Box<dyn FnMut(bool) + Send>;

struct Shared<W> {
    watches: OnceLock<W>,
    now: fn(&W) -> bool,
    /// What was told last, and whom.
    told: Mutex<(Option<bool>, Told)>,
    /// A look is about to begin, which finds whatever changed until then.
    is_asked: AtomicBool,
}

impl<W: Send + Sync + 'static> Shared<W> {
    /// Looks on a thread that ends with that: looking for a proxy that the network names takes a while, and the host
    /// says other things by the thread it called from.
    fn look(self: Arc<Self>) {
        if self.is_asked.swap(true, Ordering::AcqRel) {
            return;
        }
        let own = Arc::clone(&self);
        let run = move || {
            // One at a time, so that what was told last is what the host has.
            let mut told = own.told.lock().unwrap_or_else(PoisonError::into_inner);
            own.is_asked.store(false, Ordering::Release);
            let Some(watches) = own.watches.get() else {
                return;
            };
            let found = (own.now)(watches);
            let (last, tell) = &mut *told;
            if *last != Some(found) {
                *last = Some(found);
                tell(found);
            }
        };
        let thread = std::thread::Builder::new().name("proxied".into());
        if let Err(why) = thread.spawn(run) {
            self.is_asked.store(false, Ordering::Release);
            eprintln!("whether the host has a proxy is not known: {why}");
        }
    }
}

/// Follows it until this is dropped.
pub struct Follow(#[allow(dead_code)] Arc<dyn Send + Sync>);

impl Follow {
    /// Calls `told` with whether connections go through a proxy, by the settings of `user` (the user's identifier on
    /// the host): once soon after this returns, and each time it is otherwise than before.
    pub fn new(user: &str, told: impl FnMut(bool) + Send + 'static) -> Self {
        Self::of(
            |changed| {
                let networks = {
                    let changed = Arc::clone(&changed);
                    Networks::new(move || changed())
                };
                (networks, Proxied::new(user, move || changed()))
            },
            |(networks, proxied)| {
                let networks = networks.now();
                let addresses: Vec<_> = networks.iter().map(|(one, _)| one.address).collect();
                proxied.now(&addresses)
            },
            told,
        )
    }

    fn of<W: Send + Sync + 'static>(
        watch: impl FnOnce(Arc<dyn Fn() + Send + Sync>) -> W,
        now: fn(&W) -> bool,
        told: impl FnMut(bool) + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            watches: OnceLock::new(),
            now,
            told: Mutex::new((None, Box::new(told))),
            is_asked: AtomicBool::new(false),
        });
        let again = Arc::downgrade(&shared);
        // Before the first look, so that no change is missed.
        let watches = watch(Arc::new(move || {
            if let Some(shared) = again.upgrade() {
                shared.look();
            }
        }));
        let _ = shared.watches.set(watches);
        Arc::clone(&shared).look();
        Self(shared)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(10);

    struct Host {
        has_one: AtomicBool,
        changed: Arc<dyn Fn() + Send + Sync>,
    }

    #[test]
    fn l_fr27_a_proxy_is_told_when_the_host_gets_one_and_when_it_goes() {
        let (tells, told) = mpsc::channel();
        let host = Arc::new(OnceLock::new());
        let made = Arc::clone(&host);
        let follow = Follow::of(
            move |changed| {
                let has_one = AtomicBool::new(false);
                let _ = made.set(Host { has_one, changed });
                made
            },
            |host| host.get().unwrap().has_one.load(Ordering::SeqCst),
            move |has_one| tells.send(has_one).unwrap(),
        );
        let host = host.get().unwrap();
        assert_eq!(told.recv_timeout(WAIT), Ok(false));
        // Something else of the settings changed: nobody hears of that.
        (host.changed)();
        host.has_one.store(true, Ordering::SeqCst);
        (host.changed)();
        assert_eq!(told.recv_timeout(WAIT), Ok(true));
        host.has_one.store(false, Ordering::SeqCst);
        (host.changed)();
        assert_eq!(told.recv_timeout(WAIT), Ok(false));
        drop(follow);
        (host.changed)();
        assert!(told.try_recv().is_err());
    }
}
