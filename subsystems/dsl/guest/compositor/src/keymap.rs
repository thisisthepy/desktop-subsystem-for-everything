//! The guest's keyboard, made from the host's layout.
//!
//! The host sends keys by their place on the keyboard and says once, and again when the user
//! changes the layout, what each place types. The keymap built here gives a place those very
//! characters, so a key types in a guest app what it types on the host, whatever layouts the
//! distribution has. It stands alone: it names no file of the distribution.
//!
//! A few places no keyboard has are left to type any character, for an app that takes only keys
//! (an X11 app, a game's chat): text the host's input method commits reaches it through them.

use std::fmt::Write as _;

use dsx_guest_windows::types::{KeyboardLayout, LayoutKey};

/// From a key's number in Linux's input events to its number in a keymap.
pub const XKB_OFFSET: u32 = 8;

/// Places that no keyboard sends, which type the characters of a committed text.
pub const SPARE: [u32; 12] = [195, 196, 197, 198, 199, 241, 242, 243, 244, 245, 246, 247];

pub const KEY_BACKSPACE: u32 = 14;
pub const KEY_TAB: u32 = 15;
pub const KEY_ENTER: u32 = 28;
pub const KEY_DELETE: u32 = 111;

/// The keys that type no character, by their number in Linux's input events.
const NAMED: [(u32, &str); 77] = [
    (1, "Escape"),
    (KEY_BACKSPACE, "BackSpace"),
    (KEY_ENTER, "Return"),
    (29, "Control_L"),
    (42, "Shift_L"),
    (54, "Shift_R"),
    (56, "Alt_L"),
    (58, "Caps_Lock"),
    (59, "F1"),
    (60, "F2"),
    (61, "F3"),
    (62, "F4"),
    (63, "F5"),
    (64, "F6"),
    (65, "F7"),
    (66, "F8"),
    (67, "F9"),
    (68, "F10"),
    (69, "Num_Lock"),
    (70, "Scroll_Lock"),
    (87, "F11"),
    (88, "F12"),
    (92, "Henkan_Mode"),
    (93, "Hiragana_Katakana"),
    (94, "Muhenkan"),
    (96, "KP_Enter"),
    (97, "Control_R"),
    (98, "KP_Divide"),
    (99, "Print"),
    (100, "Alt_R"),
    (102, "Home"),
    (103, "Up"),
    (104, "Prior"),
    (105, "Left"),
    (106, "Right"),
    (107, "End"),
    (108, "Down"),
    (109, "Next"),
    (110, "Insert"),
    (KEY_DELETE, "Delete"),
    (113, "XF86AudioMute"),
    (114, "XF86AudioLowerVolume"),
    (115, "XF86AudioRaiseVolume"),
    (117, "KP_Equal"),
    (119, "Pause"),
    (122, "Hangul"),
    (123, "Hangul_Hanja"),
    (125, "Super_L"),
    (126, "Super_R"),
    (127, "Menu"),
    (128, "Cancel"),
    (133, "XF86Copy"),
    (135, "XF86Paste"),
    (136, "Find"),
    (137, "XF86Cut"),
    (138, "Help"),
    (140, "XF86Calculator"),
    (142, "XF86Sleep"),
    (150, "XF86WWW"),
    (155, "XF86Mail"),
    (158, "XF86Back"),
    (159, "XF86Forward"),
    (163, "XF86AudioNext"),
    (164, "XF86AudioPlay"),
    (165, "XF86AudioPrev"),
    (166, "XF86AudioStop"),
    (172, "XF86HomePage"),
    (173, "XF86Reload"),
    (183, "F13"),
    (184, "F14"),
    (185, "F15"),
    (186, "F16"),
    (187, "F17"),
    (188, "F18"),
    (189, "F19"),
    (190, "F20"),
    (217, "XF86Search"),
];

/// The keypad: what a key is, and what it is with Num Lock on.
const KEYPAD: [(u32, &str, &str); 14] = [
    (55, "KP_Multiply", "KP_Multiply"),
    (71, "KP_Home", "KP_7"),
    (72, "KP_Up", "KP_8"),
    (73, "KP_Prior", "KP_9"),
    (74, "KP_Subtract", "KP_Subtract"),
    (75, "KP_Left", "KP_4"),
    (76, "KP_Begin", "KP_5"),
    (77, "KP_Right", "KP_6"),
    (78, "KP_Add", "KP_Add"),
    (79, "KP_End", "KP_1"),
    (80, "KP_Down", "KP_2"),
    (81, "KP_Next", "KP_3"),
    (82, "KP_Insert", "KP_0"),
    (83, "KP_Delete", "KP_Decimal"),
];

/// The dead key that a host layout shows as this character.
fn dead_key(character: char) -> Option<&'static str> {
    Some(match character {
        '`' | '\u{300}' => "dead_grave",
        '\'' | '´' | '\u{301}' => "dead_acute",
        '^' | '\u{302}' => "dead_circumflex",
        '~' | '˜' | '\u{303}' => "dead_tilde",
        '¯' | '\u{304}' => "dead_macron",
        '˘' | '\u{306}' => "dead_breve",
        '˙' | '\u{307}' => "dead_abovedot",
        '"' | '¨' | '\u{308}' => "dead_diaeresis",
        '°' | '˚' | '\u{30a}' => "dead_abovering",
        '˝' | '\u{30b}' => "dead_doubleacute",
        'ˇ' | '\u{30c}' => "dead_caron",
        '¸' | '\u{327}' => "dead_cedilla",
        '˛' | '\u{328}' => "dead_ogonek",
        'ͺ' | '\u{345}' => "dead_iota",
        '\u{309}' => "dead_hook",
        '\u{31b}' => "dead_horn",
        '\u{323}' => "dead_belowdot",
        '/' | '\u{338}' => "dead_stroke",
        _ => return None,
    })
}

fn symbol(level: u32, dead: bool) -> String {
    let Some(character) = char::from_u32(level).filter(|c| *c != '\0' && !c.is_control()) else {
        return "NoSymbol".to_owned();
    };
    if dead {
        if let Some(name) = dead_key(character) {
            return name.to_owned();
        }
    }
    format!("U{:04X}", u32::from(character))
}

/// The layout of a keyboard before the host says its own: the letters and figures of a US one.
pub fn plain_layout() -> KeyboardLayout {
    let rows: [(u32, &str, &str); 5] = [
        (2, "1234567890-=", "!@#$%^&*()_+"),
        (16, "qwertyuiop[]", "QWERTYUIOP{}"),
        (30, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
        (43, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
        (57, " ", " "),
    ];
    let mut keys = Vec::new();
    for (first, alone, shifted) in rows {
        for (at, (alone, shifted)) in alone.chars().zip(shifted.chars()).enumerate() {
            keys.push(LayoutKey {
                code: first + at as u32,
                levels: vec![u32::from(alone), u32::from(shifted)],
                dead: 0,
                caps: alone.is_alphabetic(),
            });
        }
    }
    KeyboardLayout {
        keys,
        repeat_delay_ms: 500,
        repeat_rate: 30,
        name: "us".to_owned(),
    }
}

/// The keymap of `layout`, whose [`SPARE`] places type `spare`, as text libxkbcommon and
/// XWayland read.
pub fn keymap(layout: &KeyboardLayout, spare: &[char]) -> String {
    let typing: Vec<&LayoutKey> = layout
        .keys
        .iter()
        .filter(|key| {
            (1..=247).contains(&key.code)
                && !SPARE.contains(&key.code)
                && !NAMED.iter().any(|(code, _)| *code == key.code)
                && !KEYPAD.iter().any(|(code, ..)| *code == key.code)
        })
        .collect();
    let mut codes: Vec<u32> = NAMED
        .iter()
        .map(|(code, _)| *code)
        .chain(KEYPAD.iter().map(|(code, ..)| *code))
        .chain(typing.iter().map(|key| key.code))
        .chain([KEY_TAB])
        .chain(SPARE)
        .collect();
    codes.sort_unstable();
    codes.dedup();
    // AltGr is the right Alt only where the layout has something under it.
    let has_third = typing
        .iter()
        .any(|key| key.levels.iter().skip(2).any(|level| *level != 0));

    let mut out = String::with_capacity(16 * 1024);
    out.push_str("xkb_keymap {\nxkb_keycodes \"dsl\" {\nminimum = 8;\nmaximum = 255;\n");
    for code in &codes {
        let _ = writeln!(out, "<K{code}> = {};", code + XKB_OFFSET);
    }
    out.push_str(
        "indicator 1 = \"Caps Lock\";\nindicator 2 = \"Num Lock\";\n};\n\
         xkb_types \"dsl\" {\nvirtual_modifiers NumLock,Alt,Super,LevelThree;\n\
         type \"ONE_LEVEL\" { modifiers = none; map[none] = Level1; level_name[Level1] = \"Any\"; };\n\
         type \"TWO_LEVEL\" { modifiers = Shift; map[none] = Level1; map[Shift] = Level2; \
         level_name[Level1] = \"Base\"; level_name[Level2] = \"Shift\"; };\n\
         type \"ALPHABETIC\" { modifiers = Shift+Lock; map[none] = Level1; map[Shift] = Level2; \
         map[Lock] = Level2; level_name[Level1] = \"Base\"; level_name[Level2] = \"Caps\"; };\n\
         type \"KEYPAD\" { modifiers = Shift+NumLock; map[none] = Level1; map[Shift] = Level2; \
         map[NumLock] = Level2; level_name[Level1] = \"Base\"; level_name[Level2] = \"Number\"; };\n\
         type \"FOUR_LEVEL\" { modifiers = Shift+LevelThree; map[none] = Level1; \
         map[Shift] = Level2; map[LevelThree] = Level3; map[Shift+LevelThree] = Level4; \
         level_name[Level1] = \"Base\"; level_name[Level2] = \"Shift\"; \
         level_name[Level3] = \"AltGr\"; level_name[Level4] = \"Shift AltGr\"; };\n\
         type \"FOUR_LEVEL_SEMIALPHABETIC\" { modifiers = Shift+Lock+LevelThree; \
         map[none] = Level1; map[Shift] = Level2; map[Lock] = Level2; \
         map[LevelThree] = Level3; map[Shift+LevelThree] = Level4; \
         map[Lock+LevelThree] = Level3; map[Shift+Lock+LevelThree] = Level4; \
         level_name[Level1] = \"Base\"; level_name[Level2] = \"Shift\"; \
         level_name[Level3] = \"AltGr\"; level_name[Level4] = \"Shift AltGr\"; };\n\
         };\n\
         xkb_compatibility \"dsl\" {\nvirtual_modifiers NumLock,Alt,Super,LevelThree;\n\
         interpret.useModMapMods = AnyLevel;\ninterpret.repeat = False;\n\
         interpret ISO_Level3_Shift+AnyOf(all) { virtualModifier = LevelThree; \
         action = SetMods(modifiers=LevelThree,clearLocks); };\n\
         interpret Alt_L+AnyOf(all) { virtualModifier = Alt; \
         action = SetMods(modifiers=modMapMods,clearLocks); };\n\
         interpret Alt_R+AnyOf(all) { virtualModifier = Alt; \
         action = SetMods(modifiers=modMapMods,clearLocks); };\n\
         interpret Super_L+AnyOf(all) { virtualModifier = Super; \
         action = SetMods(modifiers=modMapMods,clearLocks); };\n\
         interpret Super_R+AnyOf(all) { virtualModifier = Super; \
         action = SetMods(modifiers=modMapMods,clearLocks); };\n\
         interpret Num_Lock+AnyOf(all) { virtualModifier = NumLock; \
         action = LockMods(modifiers=NumLock); };\n\
         interpret Caps_Lock+AnyOf(all) { action = LockMods(modifiers=Lock); };\n\
         interpret Any+Exactly(Lock) { action = LockMods(modifiers=Lock); };\n\
         interpret Any+AnyOf(all) { action = SetMods(modifiers=modMapMods,clearLocks); };\n\
         indicator \"Caps Lock\" { whichModState = locked; modifiers = Lock; };\n\
         indicator \"Num Lock\" { whichModState = locked; modifiers = NumLock; };\n\
         };\n\
         xkb_symbols \"dsl\" {\n",
    );
    let _ = writeln!(
        out,
        "name[Group1] = \"{}\";",
        layout
            .name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || " -()".contains(*c))
            .collect::<String>()
    );
    for (code, name) in NAMED {
        let name = if code == 100 && has_third {
            "ISO_Level3_Shift"
        } else {
            name
        };
        let _ = writeln!(out, "key <K{code}> {{ type = \"ONE_LEVEL\", [ {name} ] }};");
    }
    let _ = writeln!(
        out,
        "key <K{KEY_TAB}> {{ type = \"TWO_LEVEL\", [ Tab, ISO_Left_Tab ] }};"
    );
    for (code, name, number) in KEYPAD {
        let _ = writeln!(
            out,
            "key <K{code}> {{ type = \"KEYPAD\", [ {name}, {number} ] }};"
        );
    }
    for key in typing {
        if key.code == KEY_TAB {
            continue;
        }
        let level = |at: usize| {
            symbol(
                key.levels.get(at).copied().unwrap_or(0),
                key.dead & (1 << at) != 0,
            )
        };
        let four = key.levels.iter().skip(2).any(|level| *level != 0);
        let (kind, count) = match (four, key.caps) {
            (false, false) => ("TWO_LEVEL", 2),
            (false, true) => ("ALPHABETIC", 2),
            (true, false) => ("FOUR_LEVEL", 4),
            (true, true) => ("FOUR_LEVEL_SEMIALPHABETIC", 4),
        };
        let levels: Vec<String> = (0..count).map(level).collect();
        let _ = writeln!(
            out,
            "key <K{}> {{ type = \"{kind}\", [ {} ] }};",
            key.code,
            levels.join(", ")
        );
    }
    for (code, character) in SPARE.iter().zip(spare) {
        let _ = writeln!(
            out,
            "key <K{code}> {{ type = \"ONE_LEVEL\", [ {} ] }};",
            symbol(u32::from(*character), false)
        );
    }
    out.push_str(
        "modifier_map Shift { <K42>, <K54> };\nmodifier_map Lock { <K58> };\n\
         modifier_map Control { <K29>, <K97> };\nmodifier_map Mod2 { <K69> };\n\
         modifier_map Mod4 { <K125>, <K126> };\n",
    );
    out.push_str(if has_third {
        "modifier_map Mod1 { <K56> };\nmodifier_map Mod5 { <K100> };\n"
    } else {
        "modifier_map Mod1 { <K56>, <K100> };\n"
    });
    out.push_str("};\n};\n");
    out
}

/// One keymap's worth of a text typed through [`SPARE`]: the characters those places type, and
/// the keys to press in order.
#[derive(Debug, PartialEq, Eq)]
pub struct Typed {
    pub spare: Vec<char>,
    pub keys: Vec<u32>,
}

/// The keys that type `text`, in runs that each need one keymap.
pub fn typed(text: &str) -> Vec<Typed> {
    let mut runs = Vec::new();
    let mut run = Typed {
        spare: Vec::new(),
        keys: Vec::new(),
    };
    let mut before = '\0';
    for character in text.chars() {
        let after = std::mem::replace(&mut before, character);
        let key = match character {
            '\n' if after == '\r' => continue,
            '\n' | '\r' => KEY_ENTER,
            '\t' => KEY_TAB,
            '\u{8}' => KEY_BACKSPACE,
            c if c.is_control() => continue,
            c => {
                let at = match run.spare.iter().position(|spare| *spare == c) {
                    Some(at) => at,
                    None => {
                        if run.spare.len() == SPARE.len() {
                            runs.push(std::mem::replace(
                                &mut run,
                                Typed {
                                    spare: Vec::new(),
                                    keys: Vec::new(),
                                },
                            ));
                        }
                        run.spare.push(c);
                        run.spare.len() - 1
                    }
                };
                SPARE[at]
            }
        };
        run.keys.push(key);
    }
    if !run.keys.is_empty() {
        runs.push(run);
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: u32, levels: &str, dead: u32, caps: bool) -> LayoutKey {
        LayoutKey {
            code,
            levels: levels.chars().map(u32::from).collect(),
            dead,
            caps,
        }
    }

    #[test]
    fn lfr5_a_key_types_what_the_host_layout_says() {
        let layout = KeyboardLayout {
            keys: vec![
                // A German keyboard's Z, Q with an at sign under AltGr, and a dead accent.
                key(21, "zZ", 0, true),
                key(16, "qQ@", 0, true),
                key(13, "´`", 0b11, false),
            ],
            ..KeyboardLayout::default()
        };
        let map = keymap(&layout, &[]);
        assert!(map.contains("key <K21> { type = \"ALPHABETIC\", [ U007A, U005A ] };"));
        assert!(map.contains(
            "key <K16> { type = \"FOUR_LEVEL_SEMIALPHABETIC\", [ U0071, U0051, U0040, NoSymbol ] };"
        ));
        assert!(map.contains("[ dead_acute, dead_grave ]"));
        assert!(map.contains("key <K100> { type = \"ONE_LEVEL\", [ ISO_Level3_Shift ] };"));
        assert!(map.contains("modifier_map Mod5 { <K100> };"));
    }

    #[test]
    fn lfr5_without_anything_under_altgr_the_right_alt_is_alt() {
        let map = keymap(&plain_layout(), &[]);
        assert!(map.contains("key <K100> { type = \"ONE_LEVEL\", [ Alt_R ] };"));
        assert!(!map.contains("Mod5"));
    }

    #[test]
    fn lfr5_every_place_is_named_once() {
        let map = keymap(&plain_layout(), &['가']);
        let names: Vec<&str> = map.lines().filter(|line| line.starts_with("<K")).collect();
        let mut once = names.clone();
        once.sort_unstable();
        once.dedup();
        assert_eq!(names.len(), once.len());
        for line in map.lines().filter(|line| line.starts_with("key <K")) {
            let place = &line[4..line.find('>').unwrap() + 1];
            assert!(names.iter().any(|name| name.starts_with(place)), "{line}");
        }
        assert!(map.contains("key <K195> { type = \"ONE_LEVEL\", [ UAC00 ] };"));
    }

    #[test]
    fn lfr5_committed_text_is_typed_by_an_app_that_takes_only_keys() {
        assert_eq!(
            typed("가나가\n"),
            [Typed {
                spare: vec!['가', '나'],
                keys: vec![195, 196, 195, KEY_ENTER],
            }]
        );
        // More characters than places need another keymap.
        let runs = typed("abcdefghijklmnop");
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[1].spare, ['m', 'n', 'o', 'p']);
        assert!(typed("").is_empty());
    }
}
