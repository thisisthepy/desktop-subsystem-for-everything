//! What the host reads of the apps' own memory: which buffer is lent next, and which frames it
//! still reads.
//!
//! The kernel hands lent pages to the host in no order, so one buffer is lent at a time and the
//! next follows the host's answer. A frame of a buffer whose turn has not come waits here with it: the
//! host shows no frame of a buffer it has not heard of. A buffer that is in no frame the host still reads is the app's
//! to draw in again.

use std::collections::{HashMap, VecDeque};

/// The part of a buffer's memory that is lent: whole pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pages {
    pub address: u64,
    pub length: u64,
    /// Where the buffer's first pixel is in them.
    pub offset: u64,
}

/// The pages of a buffer whose first pixel is at `address`, with rows `stride` bytes apart.
/// `room` is how much of the app's memory follows that pixel. `None` when a row would be outside
/// of it, or the numbers make no picture.
pub fn pages(
    address: u64,
    room: u64,
    stride: u32,
    size: (u32, u32),
    pixel: u32,
    page: u64,
) -> Option<Pages> {
    let row = u64::from(size.0) * u64::from(pixel);
    if row == 0 || size.1 == 0 || u64::from(stride) < row {
        return None;
    }
    let bytes = u64::from(stride) * u64::from(size.1 - 1) + row;
    if bytes > room {
        return None;
    }
    let first = address & !(page - 1);
    let end = address.checked_add(bytes)?.checked_next_multiple_of(page)?;
    Some(Pages {
        address: first,
        length: end - first,
        offset: address - first,
    })
}

/// A frame that waits for the buffers it is made of to be lent.
#[derive(Debug)]
struct Held<F> {
    display: u32,
    images: Vec<u32>,
    frame: F,
}

/// When the host hears that a buffer is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gone {
    /// It never heard of the buffer.
    Never,
    Now,
    /// After the frames of it that wait here ([`Loans::ready`] says so).
    Later,
}

/// What the host is told next.
#[derive(Debug, PartialEq, Eq)]
pub enum Next<F> {
    Frame(F),
    /// The buffer is gone, and no frame of it follows.
    Gone(u32),
}

/// The buffers that wait to be lent, and the frames the host has or is to have.
#[derive(Debug)]
pub struct Loans<B, F> {
    last: u32,
    waiting: VecDeque<(u32, B)>,
    /// The one the host has not answered yet.
    out: Option<u32>,
    last_frame: u64,
    /// The frames of each display that the host has not read, each with its buffers.
    frames: HashMap<u32, VecDeque<(u64, Vec<u32>)>>,
    /// The frames that are not sent yet, in their order.
    held: VecDeque<Held<F>>,
    /// The buffers that are gone, once no held frame has them.
    leaving: Vec<u32>,
}

impl<B, F> Default for Loans<B, F> {
    fn default() -> Self {
        Loans {
            last: 0,
            waiting: VecDeque::new(),
            out: None,
            last_frame: 0,
            frames: HashMap::new(),
            held: VecDeque::new(),
            leaving: Vec::new(),
        }
    }
}

impl<B, F> Loans<B, F> {
    /// A name for an image. The upper half names the apps' GPU buffers.
    pub fn name(&mut self) -> u32 {
        self.last = (self.last + 1) & 0x7fff_ffff;
        self.last = self.last.max(1);
        self.last
    }

    /// `buffer` is lent, as `image`, once its turn comes.
    pub fn lend(&mut self, image: u32, buffer: B) {
        self.waiting.push_back((image, buffer));
    }

    /// The buffer to lend now, when the host answered for the one before.
    pub fn take_next(&mut self) -> Option<(u32, B)> {
        if self.out.is_some() {
            return None;
        }
        let next = self.waiting.pop_front()?;
        self.out = Some(next.0);
        Some(next)
    }

    /// The host has the pages of `image`, or they were not lent.
    pub fn answered(&mut self, image: u32) {
        if self.out == Some(image) {
            self.out = None;
        }
    }

    /// The app's buffer is gone.
    pub fn gone(&mut self, image: u32) -> Gone {
        let before = self.waiting.len();
        self.waiting.retain(|(waits, _)| *waits != image);
        if before != self.waiting.len() {
            // No frame can show it any more, and none waits for it.
            return Gone::Never;
        }
        if self.held.iter().any(|held| held.images.contains(&image)) {
            self.leaving.push(image);
            return Gone::Later;
        }
        Gone::Now
    }

    /// The window's next frame, which is made of `images`; `frame` makes it of its number. It goes to
    /// the host when [`Loans::ready`] says so.
    pub fn send(&mut self, display: u32, images: Vec<u32>, frame: impl FnOnce(u64) -> F) {
        self.last_frame += 1;
        let sent = self.frames.entry(display).or_default();
        sent.push_back((self.last_frame, images.clone()));
        self.held.push_back(Held {
            display,
            images,
            frame: frame(self.last_frame),
        });
    }

    /// What the host may be told now: each window's frames in their order, up to the first that has a
    /// buffer whose turn has not come. A frame of one window waits for no other window's.
    pub fn ready(&mut self) -> Vec<Next<F>> {
        let mut next = Vec::new();
        let mut waits = Vec::new();
        for held in std::mem::take(&mut self.held) {
            let is_told = |image: &u32| !self.waiting.iter().any(|(waits, _)| waits == image);
            if waits.contains(&held.display) || !held.images.iter().all(is_told) {
                waits.push(held.display);
                self.held.push_back(held);
            } else {
                next.push(Next::Frame(held.frame));
            }
        }
        let held = &self.held;
        let (stay, leave) = std::mem::take(&mut self.leaving)
            .into_iter()
            .partition(|image| held.iter().any(|held| held.images.contains(image)));
        self.leaving = stay;
        next.extend(Vec::into_iter(leave).map(Next::Gone));
        next
    }

    /// The host read this frame and those before it.
    pub fn read(&mut self, display: u32, frame: u64) {
        if let Some(sent) = self.frames.get_mut(&display) {
            while sent.front().is_some_and(|(sent, _)| *sent <= frame) {
                sent.pop_front();
            }
        }
    }

    /// The window is gone, and the host shows nothing of it any more.
    pub fn ended(&mut self, display: u32) {
        self.frames.remove(&display);
        self.held.retain(|held| held.display != display);
    }

    /// Whether the host may still read `image`.
    pub fn busy(&self, image: u32) -> bool {
        (self.frames.values())
            .flatten()
            .any(|(_, images)| images.contains(&image))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr4_a_buffer_is_lent_as_the_whole_pages_it_is_in() {
        let all = pages(0x7000_0000 + 5000, 9000, 40, (10, 80), 4, 4096).unwrap();
        assert_eq!(
            all,
            Pages {
                address: 0x7000_1000,
                length: 8192,
                offset: 904
            }
        );
        assert_eq!(
            pages(0x1000, 4096, 4, (1, 1), 4, 4096).unwrap().length,
            4096
        );
        // It ends with its last pixel, not with its last row's stride.
        assert!(pages(0x1000, 4 * 100 + 16, 100, (4, 5), 4, 4096).is_some());
    }

    #[test]
    fn l_fr4_a_buffer_that_does_not_lie_in_its_memory_is_not_lent() {
        assert_eq!(pages(0x1000, 4 * 100 + 15, 100, (4, 5), 4, 4096), None);
        assert_eq!(pages(0x1000, u64::MAX, 15, (4, 5), 4, 4096), None);
        assert_eq!(pages(0x1000, 4096, 0, (0, 5), 4, 4096), None);
        assert_eq!(pages(0x1000, 4096, 16, (4, 0), 4, 4096), None);
        assert_eq!(
            pages(u64::MAX - 100, u64::MAX, 400, (100, 100), 4, 4096),
            None
        );
    }

    #[test]
    fn l_fr4_one_buffer_is_lent_at_a_time() {
        let mut loans = Loans::<_, u64>::default();
        let (first, second) = (loans.name(), loans.name());
        loans.lend(first, "first");
        loans.lend(second, "second");
        assert_eq!(loans.take_next(), Some((first, "first")));
        assert_eq!(loans.take_next(), None);
        // An answer to something else changes nothing.
        loans.answered(second);
        assert_eq!(loans.take_next(), None);
        loans.answered(first);
        assert_eq!(loans.take_next(), Some((second, "second")));
    }

    #[test]
    fn l_fr4_the_host_hears_the_end_of_the_buffers_it_heard_of() {
        let mut loans = Loans::<_, u64>::default();
        let (told, not) = (loans.name(), loans.name());
        loans.lend(told, ());
        loans.lend(not, ());
        loans.take_next();
        assert_eq!(loans.gone(told), Gone::Now);
        assert_eq!(loans.gone(not), Gone::Never);
        loans.answered(told);
        assert_eq!(loans.take_next(), None);
    }

    #[test]
    fn l_fr4_a_buffer_is_the_apps_again_once_no_frame_the_host_reads_has_it() {
        let mut loans = Loans::<(), u64>::default();
        loans.send(7, vec![1, 2], |number| number);
        loans.send(7, vec![2, 3], |number| number);
        loans.send(8, vec![4], |number| number);
        let sent = loans.ready();
        let [Next::Frame(one), Next::Frame(two), Next::Frame(_)] = sent[..] else {
            panic!("{sent:?}");
        };
        assert!(loans.busy(1) && loans.busy(2) && loans.busy(3));
        loans.read(7, one);
        assert!(!loans.busy(1) && loans.busy(2));
        loans.read(7, two);
        assert!(!loans.busy(2) && !loans.busy(3) && loans.busy(4));
        loans.ended(8);
        assert!(!loans.busy(4));
    }
    /// A frame, with the buffers it is made of.
    type Frame = (u32, Vec<u32>);

    /// What the host has heard, which refuses a frame as the window manager does.
    #[derive(Default)]
    struct Host {
        knows: Vec<u32>,
        /// The numbers of the frames it has, by display.
        shown: Vec<(u32, u64)>,
        asked: Option<u32>,
    }

    impl Host {
        fn hears(&mut self, loans: &mut Loans<(), (u64, Frame)>) {
            if let Some((image, ())) = loans.take_next() {
                self.knows.push(image);
                self.asked = Some(image);
            }
            for next in loans.ready() {
                match next {
                    Next::Frame((number, (display, images))) => {
                        let known = images.iter().all(|image| self.knows.contains(image));
                        assert!(known, "frame {number} has {images:?}, not {:?}", self.knows);
                        let before = self.shown.iter().rfind(|(of, _)| *of == display);
                        assert!(before.is_none_or(|(_, before)| *before < number));
                        self.shown.push((display, number));
                    }
                    Next::Gone(image) => self.knows.retain(|knows| *knows != image),
                }
            }
        }
    }

    fn draw(loans: &mut Loans<(), (u64, Frame)>, display: u32, images: &[u32]) {
        let frame = (display, images.to_vec());
        loans.send(display, images.to_vec(), |number| (number, frame));
    }

    #[test]
    fn l_fr4_no_frame_is_lost_while_a_window_with_buffers_in_turn_changes_its_size() {
        let mut loans = Loans::default();
        let mut host = Host::default();
        let mut frames = 0;
        for size in 0..5 {
            // Each size has buffers of its own, and the host answers for none of them meanwhile.
            let own: Vec<u32> = (0..3).map(|_| loans.name()).collect();
            for image in &own {
                loans.lend(*image, ());
                draw(&mut loans, 1, &[*image]);
                // Another window goes on with a buffer the host has, whatever this one waits for.
                draw(&mut loans, 2, &[]);
                frames += 2;
                host.hears(&mut loans);
                assert_eq!(host.shown.last().map(|(display, _)| *display), Some(2));
            }
            // The one the host was told of is let go before every frame of it went out.
            if size > 0 {
                let told = host.asked.unwrap();
                if loans.gone(told) == Gone::Now {
                    host.knows.retain(|knows| *knows != told);
                }
            }
            let answered = host.asked.take().unwrap();
            loans.answered(answered);
            host.hears(&mut loans);
        }
        while let Some(asked) = host.asked.take() {
            loans.answered(asked);
            host.hears(&mut loans);
        }
        assert_eq!(host.shown.len(), frames);
        assert!(loans.ready().is_empty());
        // The host read them all, so every buffer is the app's again.
        loans.read(1, u64::MAX);
        assert!((1..=15).all(|image| !loans.busy(image)));
    }

    #[test]
    fn l_fr4_the_host_hears_that_a_buffer_is_gone_after_the_frames_of_it() {
        let mut loans = Loans::default();
        let (told, waits) = (loans.name(), loans.name());
        loans.lend(told, ());
        loans.lend(waits, ());
        loans.take_next();
        loans.send(1, vec![told, waits], |number| number);
        assert_eq!(loans.ready(), []);
        assert_eq!(loans.gone(told), Gone::Later);
        assert_eq!(loans.ready(), []);
        loans.answered(told);
        loans.take_next();
        assert_eq!(loans.ready(), [Next::Frame(1), Next::Gone(told)]);
        // A window that is gone holds nothing up.
        let last = loans.name();
        loans.lend(last, ());
        loans.send(2, vec![waits, last], |number| number);
        assert_eq!(loans.gone(waits), Gone::Later);
        loans.ended(2);
        assert_eq!(loans.ready(), [Next::Gone(waits)]);
    }
}
