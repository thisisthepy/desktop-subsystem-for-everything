/// What the user reads before a file of Apple's is received or opened.
pub const NOTICE: &str = "\
These parts of iOS, iPadOS or macOS are Apple's. DSG does not come with them and does not pass them \
on: they come from Apple, or from a copy that you have.

Apple's licences allow its systems on devices that carry Apple's brand, and on no others. Whether \
you may use them on this computer is between you and Apple, and the responsibility is yours. Read \
the licence that comes with the system before you go on.";

/// Says that the user read `NOTICE` and agreed. Whatever touches a file of Apple's asks for it, so
/// that none is touched without.
#[derive(Clone, Copy, Debug)]
pub struct Agreed(());

impl Agreed {
    /// `shown` is what stood on the screen, and `yes` the user's own answer to it.
    pub fn from_answer(shown: &str, yes: bool) -> Option<Agreed> {
        (yes && shown == NOTICE).then_some(Agreed(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g_fr9_nothing_is_agreed_without_the_notice_and_a_yes() {
        assert!(Agreed::from_answer(NOTICE, false).is_none());
        assert!(Agreed::from_answer("Continue?", true).is_none());
        assert!(Agreed::from_answer(NOTICE, true).is_some());
    }
}
