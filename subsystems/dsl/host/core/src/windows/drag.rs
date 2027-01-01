//! A drag over the windows of every guest: one that an app of a guest began, or, on a desktop that
//! says where its own drags are, another program's of the host. The host's side of it: which guest
//! is told what, as the pointer moves and the button goes up.

use dsx_guest_windows::types::{drag_step::Step, DragAction, DragOver};

/// What a guest is told: the guest, its number of the offer, and the step.
pub type Told = (u32, u32, Step);

/// Where the pointer is over a window: its guest, the guest's number of it, and the place in the
/// app's pixels.
pub type Place = (u32, i32, (f32, f32));

#[derive(Debug)]
pub struct Drag {
    /// The guest whose app began it, and its number of the offer; no guest ([`Drag::HOSTS`]) for
    /// one of another program.
    holder: (u32, u32),
    /// What whoever began it allows, bit n for `DragAction` n.
    allows: u32,
    /// The guest it is over, and the number it knows the offer by.
    over: Option<(u32, u32)>,
    dropped: bool,
    ended: bool,
}

impl Drag {
    /// The holder of a drag that another program of the host began.
    pub const HOSTS: (u32, u32) = (0, 0);

    pub fn begun(holder: (u32, u32)) -> Drag {
        Drag {
            holder,
            allows: 1 << DragAction::Copy as u32 | 1 << DragAction::Move as u32,
            over: None,
            dropped: false,
            ended: false,
        }
    }

    /// The same drag, of which a drop is a copy: a program of the host's that let go of what is
    /// dragged does not hear that an app took it for good.
    #[cfg(windows)]
    pub fn that_copies(self) -> Drag {
        Drag {
            allows: 1 << DragAction::Copy as u32,
            ..self
        }
    }

    /// Whether it is over a window of the guest whose app began it.
    #[cfg(windows)]
    pub fn is_at_home(&self) -> bool {
        self.over.is_some_and(|(over, _)| over == self.holder.0)
    }

    /// Another program of the host did this with it, or it was given up over one. Nothing when it
    /// was dropped on a guest before.
    #[cfg(windows)]
    pub fn ended_at_host(&mut self, action: DragAction) -> Vec<Told> {
        if self.dropped || self.ended {
            return Vec::new();
        }
        let mut told = self.left();
        told.push(self.finished(action));
        told
    }

    /// Nothing is left to do of it.
    pub fn is_over(&self) -> bool {
        self.ended
    }

    /// Whether the drag is over a window of `guest`, which knows the offer as `number`.
    pub fn is_at(&self, guest: u32, number: u32) -> bool {
        self.over == Some((guest, number))
    }

    fn left(&mut self) -> Vec<Told> {
        let left = self.over.take();
        left.map(|(guest, offer)| (guest, offer, Step::Left(true)))
            .into_iter()
            .collect()
    }

    fn finished(&mut self, action: DragAction) -> Told {
        self.ended = true;
        (self.holder.0, self.holder.1, Step::Finished(action as i32))
    }

    /// The pointer is at `place`, or over no window of a guest. `offer` tells a guest that it has
    /// not come to yet what is dragged, and gives the number it knows that by.
    pub fn moved(
        &mut self,
        place: Option<Place>,
        offer: impl FnOnce(u32) -> Option<u32>,
    ) -> Vec<Told> {
        if self.dropped || self.ended {
            return Vec::new();
        }
        let guest = place.map(|(guest, _, _)| guest);
        let mut told = if self.over.map(|(over, _)| over) == guest {
            Vec::new()
        } else {
            self.left()
        };
        let Some((guest, window_id, (x, y))) = place else {
            return told;
        };
        if self.over.is_none() {
            self.over = offer(guest).map(|number| (guest, number));
        }
        if let Some((guest, number)) = self.over {
            let over = DragOver {
                window_id,
                x,
                y,
                actions: self.allows,
            };
            told.push((guest, number, Step::Over(over)));
        }
        told
    }

    /// The user let go.
    pub fn let_go(&mut self) -> Vec<Told> {
        if self.dropped || self.ended {
            return Vec::new();
        }
        let Some((guest, number)) = self.over else {
            return vec![self.finished(DragAction::None)];
        };
        self.dropped = true;
        // Over its own guest the app and its compositor do the rest between them.
        self.ended = guest == self.holder.0;
        vec![(guest, number, Step::Dropped(true))]
    }

    /// The user gave it up, or its window did.
    pub fn cancelled(&mut self) -> Vec<Told> {
        if self.dropped || self.ended {
            return Vec::new();
        }
        let mut told = self.left();
        told.push(self.finished(DragAction::None));
        told
    }

    /// The guest it was dropped on answers.
    pub fn said(&mut self, guest: u32, number: u32, step: &Step) -> Vec<Told> {
        match step {
            Step::Finished(action) if self.dropped && self.is_at(guest, number) => {
                let action = DragAction::try_from(*action).unwrap_or_default();
                vec![self.finished(action)]
            }
            _ => Vec::new(),
        }
    }

    /// A guest ended: the drag with it, when it is the one it came from or was dropped on.
    pub fn guest_gone(&mut self, guest: u32) -> Vec<Told> {
        if self.ended {
            return Vec::new();
        }
        let over = self.over.is_some_and(|(over, _)| over == guest);
        if over {
            self.over = None;
        }
        if self.holder.0 == guest {
            self.ended = true;
            return self.left();
        }
        if over && self.dropped {
            return vec![self.finished(DragAction::None)];
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOLDER: (u32, u32) = (1, 40);

    /// What was told, in few words.
    fn words(told: Vec<Told>) -> Vec<(u32, u32, &'static str)> {
        let word = |step| match step {
            Step::Over(_) => "over",
            Step::Left(_) => "left",
            Step::Dropped(_) => "dropped",
            Step::Accepts(_) => "accepts",
            Step::Finished(_) => "finished",
        };
        told.into_iter()
            .map(|(guest, number, step)| (guest, number, word(step)))
            .collect()
    }

    #[test]
    fn l_fr5_a_drag_goes_from_one_distribution_to_another() {
        let mut drag = Drag::begun(HOLDER);
        let at = |guest| Some((guest, 5, (1.0, 2.0)));
        assert_eq!(words(drag.moved(at(1), |_| Some(40))), [(1, 40, "over")]);
        assert_eq!(
            words(drag.moved(at(2), |_| Some(7))),
            [(1, 40, "left"), (2, 7, "over")]
        );
        // The guest it is over already knows it.
        assert_eq!(words(drag.moved(at(2), |_| panic!())), [(2, 7, "over")]);
        assert_eq!(words(drag.let_go()), [(2, 7, "dropped")]);
        assert!(!drag.is_over());
        let copied = Step::Finished(DragAction::Copy as i32);
        // Only the one it was dropped on says how it ended.
        assert!(drag.said(1, 40, &copied).is_empty());
        assert_eq!(drag.said(2, 7, &copied), [(1, 40, copied)]);
        assert!(drag.is_over());
    }

    #[test]
    fn l_fr5_a_drop_at_home_or_on_nothing_ends_a_drag() {
        let mut home = Drag::begun(HOLDER);
        home.moved(Some((1, 5, (1.0, 2.0))), |_| Some(40));
        assert_eq!(words(home.let_go()), [(1, 40, "dropped")]);
        assert!(home.is_over());

        let mut nowhere = Drag::begun(HOLDER);
        nowhere.moved(Some((2, 5, (1.0, 2.0))), |_| Some(7));
        assert_eq!(words(nowhere.moved(None, |_| None)), [(2, 7, "left")]);
        let none = Step::Finished(DragAction::None as i32);
        assert_eq!(nowhere.let_go(), [(1, 40, none)]);
        assert!(nowhere.is_over());
    }

    #[cfg(windows)]
    #[test]
    fn l_fr5_a_drag_that_another_program_took_ends_with_what_it_did() {
        let copied = Step::Finished(DragAction::Copy as i32);
        let mut drag = Drag::begun(HOLDER);
        drag.moved(Some((1, 5, (1.0, 2.0))), |_| Some(40));
        assert!(drag.is_at_home());
        let told = drag.ended_at_host(DragAction::Copy);
        assert_eq!(words(told[..1].to_vec()), [(1, 40, "left")]);
        assert_eq!(told[1], (1, 40, copied));
        assert!(drag.is_over());

        // Dropped on another guest it ends when that says so, and the desktop's word changes nothing.
        let mut dropped = Drag::begun(HOLDER);
        dropped.moved(Some((2, 5, (1.0, 2.0))), |_| Some(7));
        assert!(!dropped.is_at_home());
        dropped.let_go();
        assert!(dropped.ended_at_host(DragAction::Copy).is_empty());
        assert_eq!(dropped.said(2, 7, &copied), [(1, 40, copied)]);
    }

    #[cfg(windows)]
    #[test]
    fn l_fr5_a_drag_of_another_program_is_a_copy() {
        let mut drag = Drag::begun(Drag::HOSTS).that_copies();
        let told = drag.moved(Some((2, 5, (1.0, 2.0))), |_| Some(7));
        assert!(matches!(told[..],
            [(2, 7, Step::Over(over))] if over.actions == 1 << DragAction::Copy as u32));
    }

    #[test]
    fn l_fr5_a_drag_ends_with_its_distribution() {
        let mut drag = Drag::begun(HOLDER);
        drag.moved(Some((2, 5, (1.0, 2.0))), |_| Some(7));
        assert_eq!(words(drag.guest_gone(1)), [(2, 7, "left")]);
        assert!(drag.is_over());

        let mut dropped = Drag::begun(HOLDER);
        dropped.moved(Some((2, 5, (1.0, 2.0))), |_| Some(7));
        dropped.let_go();
        assert_eq!(words(dropped.guest_gone(2)), [(1, 40, "finished")]);
    }
}
