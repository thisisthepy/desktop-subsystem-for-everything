//! Text between the host's input method and an app's.
//!
//! The host counts text in UTF-16 code units, as its input methods do; Wayland's text input
//! counts bytes of UTF-8.

/// The byte of `text` that the UTF-16 code unit `units` from its start is at; the end when it is
/// past it, and the start of a character it falls inside of.
pub fn byte_of(text: &str, units: u32) -> usize {
    let mut left = units as usize;
    for (at, character) in text.char_indices() {
        if left < character.len_utf16() {
            return at;
        }
        left -= character.len_utf16();
    }
    text.len()
}

/// How many UTF-16 code units are before the byte `at` of `text`.
pub fn units_before(text: &str, at: usize) -> u32 {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    text[..at].encode_utf16().count() as u32
}

/// What an app told about the text around its cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Surrounding {
    pub text: String,
    /// The bytes of `text` the selection goes between; equal for a cursor.
    pub cursor: usize,
    pub anchor: usize,
}

impl Surrounding {
    /// The bytes before and after the cursor to delete for `before` and `after` code units.
    /// Without the text only an app's own count of characters can be asked for, so a unit is
    /// taken as a byte, which is right for the plain letters such an app edits.
    pub fn deletion(&self, before: u32, after: u32) -> (u32, u32) {
        if self.text.is_empty() {
            return (before, after);
        }
        let start = self.cursor.min(self.anchor).min(self.text.len());
        let end = self.cursor.max(self.anchor).min(self.text.len());
        let (Some(head), Some(tail)) = (self.text.get(..start), self.text.get(end..)) else {
            return (0, 0);
        };
        let from = byte_of(head, units_before(head, head.len()).saturating_sub(before));
        ((start - from) as u32, byte_of(tail, after) as u32)
    }

    /// The selection in code units from the text's start, the lower end first.
    pub fn selection(&self) -> (u32, u32) {
        let start = units_before(&self.text, self.cursor.min(self.anchor));
        let end = units_before(&self.text, self.cursor.max(self.anchor));
        (start, end)
    }
}

/// What turns the text `shown` before the cursor into `wanted`: how many characters go first, and
/// what is typed then.
pub fn retyped<'a>(shown: &str, wanted: &'a str) -> (usize, &'a str) {
    let same: usize = (shown.chars().zip(wanted.chars()))
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    (shown[same..].chars().count(), &wanted[same..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr5_a_syllable_grows_in_an_app_that_takes_only_keys() {
        assert_eq!(retyped("", "ㅎ"), (0, "ㅎ"));
        assert_eq!(retyped("ㅎ", "하"), (1, "하"));
        assert_eq!(retyped("한", "한"), (0, ""));
        // The last sound goes over to the next syllable.
        assert_eq!(retyped("안녕핫", "안녕하"), (1, "하"));
        assert_eq!(retyped("한", ""), (1, ""));
    }

    #[test]
    fn lfr5_positions_go_between_the_hosts_count_and_the_apps() {
        // One unit and three bytes, two units and four bytes, one and one.
        let text = "가😀a";
        assert_eq!(byte_of(text, 0), 0);
        assert_eq!(byte_of(text, 1), 3);
        assert_eq!(byte_of(text, 2), 3);
        assert_eq!(byte_of(text, 3), 7);
        assert_eq!(byte_of(text, 9), 8);
        assert_eq!(units_before(text, 7), 3);
        assert_eq!(units_before(text, 4), 1);
    }

    #[test]
    fn lfr5_the_input_method_deletes_whole_characters_around_the_cursor() {
        let around = Surrounding {
            text: "한글 text".to_owned(),
            cursor: 6,
            anchor: 6,
        };
        assert_eq!(around.deletion(1, 0), (3, 0));
        assert_eq!(around.deletion(5, 2), (6, 2));
        assert_eq!(around.selection(), (2, 2));
        assert_eq!(Surrounding::default().deletion(2, 0), (2, 0));
    }
}
