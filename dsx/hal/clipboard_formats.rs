//! What a desktop's programs copy and drag, for a guest whose apps are desktop apps: text, text
//! with its looks (HTML and RTF), pictures and files. A guest names them by MIME types and has
//! them as Linux programs do; a Windows program has its own form of each, and this turns the one
//! into the other.
//!
//! A guest that shows its apps as tasks takes text and pictures alone ([`crate::clipboard`]).

use std::path::PathBuf;

/// The most of one format that is copied from a guest or to it. A clip is read into memory at
/// once on a Windows host, so there has to be an end.
pub const MOST_BYTES: usize = 256 * 1024 * 1024;

/// A form of what was copied that both sides know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HostFormat {
    Files,
    Html,
    Rtf,
    Text,
    Picture,
}

impl HostFormat {
    /// All of them, what says the most first.
    pub const ALL: [HostFormat; 5] = [
        HostFormat::Files,
        HostFormat::Html,
        HostFormat::Rtf,
        HostFormat::Text,
        HostFormat::Picture,
    ];

    /// What guests call it, the best name first.
    pub fn names(self) -> &'static [&'static str] {
        match self {
            HostFormat::Files => &["text/uri-list"],
            HostFormat::Html => &["text/html"],
            HostFormat::Rtf => &["text/rtf", "application/rtf"],
            HostFormat::Text => &["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"],
            HostFormat::Picture => &["image/png"],
        }
    }

    pub fn of(name: &str) -> Option<HostFormat> {
        let mut all = HostFormat::ALL.into_iter();
        all.find(|format| format.names().contains(&name))
    }

    /// The best name a guest gave this among those it `offered`.
    pub fn offered(self, offered: &[String]) -> Option<&'static str> {
        let mut names = self.names().iter();
        names
            .find(|name| offered.iter().any(|offered| offered == *name))
            .copied()
    }
}

/// UTF-8 text of a guest's as Windows has it: UTF-16 with its own ends of lines and a zero.
pub fn text_to_windows(text: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(text).ok()?;
    // Some apps end a copied text with a zero.
    let text = text.trim_end_matches('\0').replace("\r\n", "\n");
    let units = text.replace('\n', "\r\n");
    Some(
        (units.encode_utf16().chain([0]))
            .flat_map(u16::to_le_bytes)
            .collect(),
    )
}

/// The text of a Windows program, which ends at the first zero, as a guest has it.
pub fn text_from_windows(bytes: &[u8]) -> Vec<u8> {
    let units: Vec<u16> = (bytes.chunks_exact(2))
        .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
        .take_while(|unit| *unit != 0)
        .collect();
    (String::from_utf16_lossy(&units).replace("\r\n", "\n")).into_bytes()
}

const FRAGMENT: &str = "<!--StartFragment-->";
const FRAGMENT_ENDS: &str = "<!--EndFragment-->";

/// HTML of a guest's as Windows has it ("HTML Format"): UTF-8 after a header that says where the
/// copied part is.
pub fn html_to_windows(html: &[u8]) -> Option<Vec<u8>> {
    let html = match html {
        // Some browsers give it in UTF-16.
        [0xff, 0xfe, rest @ ..] => String::from_utf16_lossy(
            &(rest.chunks_exact(2))
                .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
                .collect::<Vec<_>>(),
        ),
        _ => String::from_utf8(html.to_vec()).ok()?,
    };
    let html = html.trim_end_matches('\0');
    // What is copied is in the body, when there is one.
    let small = html.to_ascii_lowercase();
    let from = (small.find("<body"))
        .and_then(|at| Some(at + small[at..].find('>')? + 1))
        .unwrap_or(0);
    let to = small.rfind("</body").filter(|to| *to >= from);
    let (before, copied) = html.split_at(from);
    let (copied, after) = copied.split_at(to.map_or(copied.len(), |to| to - from));
    let (before, after) = if from == 0 && to.is_none() {
        ("<html><body>", "</body></html>")
    } else {
        (before, after)
    };
    let header = |places: [usize; 4]| {
        format!(
            "Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{:010}\r\n\
             EndFragment:{:010}\r\n",
            places[0], places[1], places[2], places[3]
        )
    };
    let starts = header([0; 4]).len();
    let fragment = starts + before.len() + FRAGMENT.len();
    let fragment_ends = fragment + copied.len();
    let ends = fragment_ends + FRAGMENT_ENDS.len() + after.len();
    let mut out = header([starts, ends, fragment, fragment_ends]);
    for part in [before, FRAGMENT, copied, FRAGMENT_ENDS, after, "\0"] {
        out.push_str(part);
    }
    Some(out.into_bytes())
}

/// The copied part of a Windows program's "HTML Format", as Linux programs give theirs: with the
/// words that say it is UTF-8.
pub fn html_from_windows(bytes: &[u8]) -> Option<Vec<u8>> {
    let header = &bytes[..bytes.len().min(1024)];
    let header = String::from_utf8_lossy(header);
    let place = |name: &str| -> Option<usize> {
        let line = header.lines().find_map(|line| line.strip_prefix(name))?;
        line.trim().parse().ok()
    };
    let part = |from: &str, to: &str| bytes.get(place(from)?..place(to)?);
    let copied = part("StartFragment:", "EndFragment:")
        .or_else(|| part("StartHTML:", "EndHTML:"))
        .filter(|copied| !copied.is_empty())?;
    let said: &[u8] = b"<meta http-equiv=\"content-type\" content=\"text/html; charset=utf-8\">";
    Some([said, copied].concat())
}

/// Files as Windows programs copy and drag them (`CF_HDROP`): `DROPFILES` and the paths, each
/// with a zero, and one more.
pub fn files_to_windows(files: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    // Where the paths begin, a place nobody asks for, and that they are UTF-16.
    for part in [20u32, 0, 0, 0, 1] {
        out.extend_from_slice(&part.to_le_bytes());
    }
    for file in files {
        out.extend(file.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
    }
    out.extend_from_slice(&[0, 0]);
    out
}

/// The files of a `CF_HDROP`.
pub fn files_from_windows(bytes: &[u8]) -> Vec<PathBuf> {
    let word = |at: usize| {
        let word = bytes.get(at..at + 4)?;
        Some(u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
    };
    let (Some(from), Some(wide)) = (word(0), word(16)) else {
        return Vec::new();
    };
    let Some(list) = bytes.get(from as usize..) else {
        return Vec::new();
    };
    let units: Vec<u16> = if wide != 0 {
        (list.chunks_exact(2))
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
            .collect()
    } else if list.is_ascii() {
        list.iter().map(|byte| u16::from(*byte)).collect()
    } else {
        // Of a program from before Unicode, in a code page that nobody says.
        return Vec::new();
    };
    (units.split(|unit| *unit == 0))
        .take_while(|path| !path.is_empty())
        .map(|path| PathBuf::from(String::from_utf16_lossy(path)))
        .collect()
}

/// `content` of a guest's in the form of `format` that Windows has, but for a picture, which has
/// two. `None` when it is not what it is said to be.
pub fn to_windows(format: HostFormat, content: &[u8]) -> Option<Vec<u8>> {
    match format {
        HostFormat::Text => text_to_windows(content),
        HostFormat::Html => html_to_windows(content),
        HostFormat::Rtf => content.starts_with(b"{\\rtf").then(|| content.to_vec()),
        HostFormat::Picture => crate::clipboard::png_to_dib(content).ok(),
        // Their paths are the host's own ([`files_to_windows`]).
        HostFormat::Files => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr5_text_has_each_sides_ends_of_lines() {
        let windows = text_to_windows("하나\n둘\r\n셋\0".as_bytes()).unwrap();
        let units: Vec<u16> = "하나\r\n둘\r\n셋\0".encode_utf16().collect();
        let wanted: Vec<u8> = units.into_iter().flat_map(u16::to_le_bytes).collect();
        assert_eq!(windows, wanted);
        assert_eq!(text_from_windows(&windows), "하나\n둘\n셋".as_bytes());
        assert_eq!(text_to_windows(&[0xff, 0xfe]), None);
    }

    #[test]
    fn l_fr5_html_keeps_its_copied_part_both_ways() {
        for html in [
            "<b>굵게</b>",
            "<html><head><meta charset=utf-8></head><BODY class=x><b>굵게</b></BODY></html>",
        ] {
            let windows = html_to_windows(html.as_bytes()).unwrap();
            let text = String::from_utf8(windows.clone()).unwrap();
            let place = |name: &str| -> usize {
                let line = text.lines().find_map(|line| line.strip_prefix(name));
                line.unwrap().parse().unwrap()
            };
            let part = |from: &str, to: &str| &text[place(from)..place(to)];
            assert_eq!(part("StartFragment:", "EndFragment:"), "<b>굵게</b>");
            let whole = part("StartHTML:", "EndHTML:").to_ascii_lowercase();
            assert!(whole.starts_with("<html>") && whole.ends_with("</html>"));
            let back = String::from_utf8(html_from_windows(&windows).unwrap()).unwrap();
            assert!(back.starts_with("<meta ") && back.ends_with("><b>굵게</b>"));
        }
        let wide: Vec<u8> = (std::iter::once(0xfeff).chain("<i>a</i>".encode_utf16()))
            .flat_map(u16::to_le_bytes)
            .collect();
        let windows = String::from_utf8(html_to_windows(&wide).unwrap()).unwrap();
        assert!(windows.contains("<!--StartFragment--><i>a</i><!--EndFragment-->"));
    }

    #[test]
    fn l_fr5_html_that_says_places_it_does_not_have_is_none() {
        for wrong in [
            "",
            "Version:0.9\r\nStartFragment:0000000050\r\nEndFragment:0000009999\r\n",
            "Version:0.9\r\nStartFragment:0000000020\r\nEndFragment:0000000010\r\n",
            "<b>no header</b>",
        ] {
            assert_eq!(html_from_windows(wrong.as_bytes()), None, "{wrong}");
        }
    }

    #[test]
    fn l_fr5_files_are_named_by_their_whole_paths() {
        let files = [r"C:\Users\me\한글.txt", r"\\dsx\ubuntu\home\me\a b"].map(str::to_owned);
        let windows = files_to_windows(&files);
        let paths = files.map(PathBuf::from).to_vec();
        assert_eq!(files_from_windows(&windows), paths);
        assert!(files_from_windows(&windows[..12]).is_empty());
        assert!(files_from_windows(&files_to_windows(&[])).is_empty());
        let far = [&[255u8; 20][..], &windows[20..]].concat();
        assert!(files_from_windows(&far).is_empty());
    }

    #[test]
    fn l_fr5_a_format_is_known_by_each_of_its_names() {
        for format in HostFormat::ALL {
            for name in format.names() {
                assert_eq!(HostFormat::of(name), Some(format));
            }
        }
        assert_eq!(HostFormat::of("x-special/gnome-copied-files"), None);
        let offered = ["application/rtf", "text/plain"].map(str::to_owned);
        assert_eq!(HostFormat::Rtf.offered(&offered), Some("application/rtf"));
        assert_eq!(HostFormat::Text.offered(&offered), Some("text/plain"));
        assert_eq!(HostFormat::Html.offered(&offered), None);
        assert_eq!(to_windows(HostFormat::Rtf, b"no rtf"), None);
    }
}
