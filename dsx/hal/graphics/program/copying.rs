// Copyright 2026 The DSX Authors
// SPDX-License-Identifier: Apache-2.0

//! Whether the renderers' driver copies frames into the windows' textures, as the window manager
//! sees it. A renderer decides by itself while it runs. One whose driver loses the GPU by its first
//! copy may end with it, and the next would lose the GPU again, with every app that draws: so what
//! the last one met is kept here, and the next is told how to present.

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Copying {
    /// No renderer asked for a texture yet.
    #[default]
    Unknown,
    /// One asked for a texture, and no frame came of it so far.
    Tried,
    /// A frame came in a texture.
    Works,
    /// It does not: frames are read back.
    Refused,
}

impl Copying {
    /// Whether the next renderer copies frames into textures.
    pub fn may_copy(self) -> bool {
        self != Copying::Refused
    }

    /// A renderer asked where a frame goes: into a texture, or, `texture` being false, into memory
    /// because its driver refused the textures.
    pub fn asked(&mut self, texture: bool) {
        match (texture, *self) {
            (true, Copying::Unknown) => *self = Copying::Tried,
            (false, _) => *self = Copying::Refused,
            _ => {}
        }
    }

    /// A frame came.
    pub fn shown(&mut self) {
        if *self == Copying::Tried {
            *self = Copying::Works;
        }
    }

    /// A renderer lost its GPU device. True when that is taken for the copy's doing.
    pub fn lost(&mut self) -> bool {
        let first = *self == Copying::Tried;
        if first {
            *self = Copying::Refused;
        }
        first
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr8_a_driver_that_loses_the_gpu_by_its_first_copy_is_not_asked_for_another() {
        let mut copying = Copying::default();
        assert!(!copying.lost(), "nothing was copied");
        assert!(copying.may_copy());
        copying.asked(true);
        assert!(copying.lost());
        assert!(!copying.may_copy());
        // The frames that are read back since do not show that it can.
        copying.asked(false);
        copying.shown();
        assert!(!copying.may_copy());
        assert!(!copying.lost(), "it is said once");
    }

    #[test]
    fn x_fr8_a_gpu_that_is_reset_later_goes_on_copying() {
        let mut copying = Copying::default();
        copying.asked(true);
        copying.shown();
        copying.asked(true);
        assert!(!copying.lost());
        assert!(copying.may_copy());
    }

    #[test]
    fn pr3_a_driver_that_refused_the_textures_is_not_tried_by_the_next_renderer() {
        let mut copying = Copying::default();
        copying.asked(true);
        copying.asked(false);
        assert!(!copying.may_copy());
    }
}
