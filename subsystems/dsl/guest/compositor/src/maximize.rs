//! Where the maximize button is in the title bars that apps draw themselves. The host's desktop
//! offers its layouts over it, as over its own windows', and no protocol says where it is.
//!
//! An app tells it by what it does: a click on the button is followed by the request to maximize.
//! The place is kept by app, from the side of the window that it is nearer to, so it is known from
//! then on in every window of the app, of any size, also after the app started again.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

/// How far the button reaches from where it was clicked, in units. The buttons of GTK and of Qt are
/// 24 units and more across.
const REACH: f64 = 12.0;

/// How far below a window's top the button of a title bar is at the most, in units.
const LOWEST: f64 = 64.0;

/// How many apps are kept.
const MOST: usize = 256;

/// The middle of a button, in the units of its window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Button {
    /// Whether `across` is from the right side of the window.
    right: bool,
    across: f64,
    down: f64,
}

impl Button {
    /// The button that was clicked at (`x`, `y`) of a window `width` wide. `None` for a place that is in
    /// no title bar.
    pub fn clicked(width: f64, (x, y): (f64, f64)) -> Option<Button> {
        if !(0.0..width).contains(&x) || !(0.0..LOWEST).contains(&y) {
            return None;
        }
        let right = x > width / 2.0;
        Some(Button {
            right,
            across: if right { width - x } else { x },
            down: y,
        })
    }

    /// Left, top, right and bottom of it in a window `width` wide.
    pub fn area(&self, width: f64) -> [f64; 4] {
        let x = if self.right {
            width - self.across
        } else {
            self.across
        };
        [
            (x - REACH).max(0.0),
            (self.down - REACH).max(0.0),
            (x + REACH).min(width),
            self.down + REACH,
        ]
    }

    fn is_at(&self, other: &Button) -> bool {
        self.right == other.right
            && (self.across - other.across).abs() < REACH
            && (self.down - other.down).abs() < REACH
    }
}

/// The buttons of the apps, by app ID.
#[derive(Debug, Default)]
pub struct Buttons {
    known: BTreeMap<String, Button>,
    file: Option<PathBuf>,
}

impl Buttons {
    /// Those that were kept in the user's state.
    pub fn kept() -> Buttons {
        let state = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state"))
            });
        let file = state.map(|state| state.join("dsl/maximize-buttons"));
        let text = file
            .as_ref()
            .and_then(|file| std::fs::read_to_string(file).ok());
        Buttons {
            known: text.as_deref().map(parsed).unwrap_or_default(),
            file,
        }
    }

    pub fn of(&self, app: &str) -> Option<Button> {
        self.known.get(app).copied()
    }

    /// The button of `app` is here. True when that is news.
    pub fn learn(&mut self, app: &str, button: Button) -> bool {
        let known = self
            .known
            .get(app)
            .is_some_and(|known| known.is_at(&button));
        if known || app.is_empty() || app.contains('\n') {
            return false;
        }
        if self.known.len() >= MOST && !self.known.contains_key(app) {
            self.known.pop_first();
        }
        self.known.insert(app.to_owned(), button);
        if let Err(why) = self.keep() {
            eprintln!("dsl-compositor: where an app's maximize button is, is not kept: {why}");
        }
        true
    }

    fn keep(&self) -> std::io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        // Whole or not at all.
        let new = file.with_extension("new");
        std::fs::write(&new, text(&self.known))?;
        std::fs::rename(new, file)
    }
}

fn text(known: &BTreeMap<String, Button>) -> String {
    known.iter().fold(String::new(), |mut text, (app, at)| {
        let side = if at.right { "right" } else { "left" };
        let _ = writeln!(text, "{side} {:.1} {:.1} {app}", at.across, at.down);
        text
    })
}

/// What `text` says. A line that is none of [`text`]'s is left out.
fn parsed(text: &str) -> BTreeMap<String, Button> {
    let line = |line: &str| {
        let mut words = line.splitn(4, ' ');
        let right = match words.next()? {
            "right" => true,
            "left" => false,
            _ => return None,
        };
        let mut number = || -> Option<f64> {
            let number: f64 = words.next()?.parse().ok()?;
            (0.0..10_000.0).contains(&number).then_some(number)
        };
        let (across, down) = (number()?, number()?);
        let button = Button {
            right,
            across,
            down,
        };
        Some((words.next()?.to_owned(), button))
    };
    text.lines().filter_map(line).take(MOST).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr9_the_maximize_button_stays_at_its_side_when_the_window_gets_another_size() {
        // The close button is right of it, 40 units from the side.
        let button = Button::clicked(800.0, (740.0, 23.0)).unwrap();
        assert_eq!(button.area(800.0), [728.0, 11.0, 752.0, 35.0]);
        assert_eq!(button.area(1600.0), [1528.0, 11.0, 1552.0, 35.0]);
        let left = Button::clicked(800.0, (60.0, 5.0)).unwrap();
        assert_eq!(left.area(1600.0), [48.0, 0.0, 72.0, 17.0]);
        // The entry of a menu further down is no title bar's button.
        assert_eq!(Button::clicked(800.0, (400.0, 200.0)), None);
        assert_eq!(Button::clicked(800.0, (-3.0, 10.0)), None);
    }

    #[test]
    fn x_fr9_an_apps_maximize_button_is_known_after_the_app_started_again() {
        let folder = std::env::temp_dir().join(format!("dsl-maximize-{}", std::process::id()));
        let mut buttons = Buttons {
            file: Some(folder.join("dsl/maximize-buttons")),
            ..Buttons::default()
        };
        let button = Button::clicked(800.0, (740.0, 23.0)).unwrap();
        assert!(buttons.learn("org.gnome.TextEditor", button));
        // Another click on the same button is no news.
        let again = Button::clicked(900.0, (838.0, 20.0)).unwrap();
        assert!(!buttons.learn("org.gnome.TextEditor", again));
        assert!(!buttons.learn("", button));
        let kept = std::fs::read_to_string(buttons.file.unwrap()).unwrap();
        std::fs::remove_dir_all(folder).unwrap();
        assert_eq!(kept, "right 60.0 23.0 org.gnome.TextEditor\n");
        let known = parsed(&format!("{kept}up 1 2 x\nleft nan 3 y\nright 5\n"));
        assert_eq!(known.len(), 1);
        assert_eq!(known["org.gnome.TextEditor"], button);
    }
}
