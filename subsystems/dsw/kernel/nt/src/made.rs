//! Settings of our own (hives of the registry), for a guest that is started from files without any.
//!
//! They have what the kernel's start asks for and nothing else: which set of settings holds, the tables of
//! letters, and the lists of drivers, which are empty. They say nothing of any computer or user.

use crate::release::Release;
use crate::settings::{wide, Settings, TEXTS};

/// The hive `SYSTEM`.
pub fn system() -> Vec<u8> {
    let mut all = Settings::default();
    for empty in [
        "Enum",
        "Services",
        r"Control\Session Manager\Memory Management",
    ] {
        all.key(&format!(r"ControlSet001\{empty}"));
    }
    add_to_system(&mut all);
    all.file("SYSTEM")
}

/// Adds what a new system has from whoever installs it, and not from its parts. The letters are those of a
/// system in English until the guest has its user's.
pub fn add_to_system(all: &mut Settings) {
    let pages = all.key(r"ControlSet001\Control\Nls\CodePage");
    for (name, text) in [
        ("1252", "c_1252.nls"),
        ("437", "c_437.nls"),
        ("ACP", "1252"),
        ("OEMCP", "437"),
        ("MACCP", "10000"),
    ] {
        pages.text(name, text);
    }
    let language = all.key(r"ControlSet001\Control\Nls\Language");
    language.text("Default", "0409");
    language.text("InstallLanguage", "0409");
    let kind = all.key(r"ControlSet001\Control\ProductOptions");
    kind.text("ProductType", "WinNT");
    // It has sessions, as every system since has.
    kind.set(
        "ProductSuite",
        TEXTS,
        [wide("Terminal Server"), vec![0; 2]].concat(),
    );
    let locale = all.key(r"ControlSet001\Control\Nls\Locale");
    for name in ["", "(Default)"] {
        locale.text(name, "00000409");
    }
    // The firmware's clock has the time of Greenwich.
    let clock = all.key(r"ControlSet001\Control\TimeZoneInformation");
    clock.number("RealTimeIsUniversal", 1);
    let select = all.key("Select");
    for (name, number) in [
        ("Current", 1),
        ("Default", 1),
        ("Failed", 0),
        ("LastKnownGood", 1),
    ] {
        select.number(name, number);
    }
}

/// The hive `SOFTWARE` of a system that is `release`.
pub fn software(release: &Release) -> Vec<u8> {
    let mut all = Settings::default();
    add_to_software(&mut all, release);
    all.file("SOFTWARE")
}

/// Adds what a user of a system in English begins with and an installer writes down, not a part: the keys of the keyboard,
/// and how numbers and times are written. So it is for whoever logs on, and for the screen where somebody does.
pub fn add_to_user(all: &mut Settings) {
    let keyboard = all.key("Keyboard Layout");
    keyboard.key("Substitutes");
    keyboard.key("Preload").text("1", "00000409");
    let place = all.key(r"Control Panel\International\Geo");
    place.text("Nation", "244");
    place.text("Name", "US");
    let written = all.key(r"Control Panel\International");
    for (name, text) in [
        ("Locale", "00000409"),
        ("LocaleName", "en-US"),
        ("sLanguage", "ENU"),
        ("s1159", "AM"),
        ("s2359", "PM"),
        ("sCurrency", "$"),
        ("sDate", "/"),
        ("sTime", ":"),
        ("sDecimal", "."),
        ("sThousand", ","),
        ("sGrouping", "3;0"),
        ("sList", ","),
        ("sMonDecimalSep", "."),
        ("sMonThousandSep", ","),
        ("sMonGrouping", "3;0"),
        ("sNativeDigits", "0123456789"),
        ("sNegativeSign", "-"),
        ("sPositiveSign", ""),
        ("sLongDate", "dddd, MMMM d, yyyy"),
        ("sShortDate", "M/d/yyyy"),
        ("sYearMonth", "MMMM yyyy"),
        ("sTimeFormat", "h:mm:ss tt"),
        ("sShortTime", "h:mm tt"),
        ("iCalendarType", "1"),
        ("iCountry", "1"),
        ("iCurrDigits", "2"),
        ("iCurrency", "0"),
        ("iDate", "0"),
        ("iDigits", "2"),
        ("NumShape", "1"),
        ("iFirstDayOfWeek", "6"),
        ("iFirstWeekOfYear", "0"),
        ("iLZero", "1"),
        ("iMeasure", "1"),
        ("iNegCurr", "0"),
        ("iNegNumber", "1"),
        ("iPaperSize", "1"),
        ("iTime", "0"),
        ("iTimePrefix", "0"),
        ("iTLZero", "0"),
    ] {
        written.text(name, text);
    }
}

/// Adds which edition the system says it is. Editions share one part for this, which names the one with the most rights,
/// and an installer writes the edition's own name over it. The system looks for its licence by that name.
pub fn add_edition(all: &mut Settings, edition: &str) {
    let about = all.key(r"Microsoft\Windows NT\CurrentVersion");
    about.text("EditionID", edition);
}

/// Adds which release the system says it is.
pub fn add_to_software(all: &mut Settings, release: &Release) {
    let about = all.key(r"Microsoft\Windows NT\CurrentVersion");
    about.text("CurrentBuildNumber", &release.build.to_string());
    about.text("DisplayVersion", release.name);
    // The first program looks here for where it is.
    about.text("SystemRoot", r"C:\Windows");
    about.text("PathName", r"C:\Windows");
    add_fonts(about);
    // A part says that an installer is at work, and there is none.
    let state = all.key(r"Microsoft\Windows\CurrentVersion\Setup\State");
    state.text("ImageState", "IMAGE_STATE_COMPLETE");
}

/// Adds the fonts of a system in English that no part tells of: those that the graphics part of the kernel begins with, and
/// the ones of old programs, by the letters and the size of the screen. An installer writes these down.
fn add_fonts(about: &mut Settings) {
    about.key("FontDPI").number("LogPixels", 96);
    let first = about.key("GRE_Initialize");
    for (size, begins) in [("SmallFont", "vga"), ("LargeFont", "8514")] {
        let size = first.key(size);
        for (name, ends) in [
            ("FIXEDFON.FON", "fix"),
            ("FONTS.FON", "sys"),
            ("OEMFONT.FON", "oem"),
        ] {
            size.text(name, &format!("{begins}{ends}.fon"));
        }
    }
    let fonts = about.key("Fonts");
    for (name, file) in [
        ("Courier 10,12,15", "COURE.FON"),
        ("Courier 10,12,15 (120)", "COURF.FON"),
        ("MS Sans Serif 8,10,12,14,18,24", "SSERIFE.FON"),
        ("MS Sans Serif 8,10,12,14,18,24 (120)", "SSERIFF.FON"),
        ("MS Serif 8,10,12,14,18,24", "SERIFE.FON"),
        ("MS Serif 8,10,12,14,18,24 (120)", "SERIFF.FON"),
        ("Small Fonts", "SMALLE.FON"),
        ("Small Fonts (120)", "SMALLF.FON"),
    ] {
        fonts.text(name, file);
    }
    let of_consoles = about.key(r"Console\RasterFonts");
    of_consoles.text("WOAFont", "dosapp.fon");
    for name in [
        "CGA40WOA.FON",
        "CGA80WOA.FON",
        "EGA40WOA.FON",
        "EGA80WOA.FON",
    ] {
        of_consoles.text(name, name);
    }
    let instead = about.key("FontSubstitutes");
    instead.text("MS Shell Dlg", "Microsoft Sans Serif");
    about.key("FontMapper").number("DEFAULT", 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hive::Hive;
    use crate::release;

    #[test]
    fn w_fr6_a_user_begins_with_a_keyboard() {
        let mut all = Settings::default();
        add_to_user(&mut all);
        let file = all.file("DEFAULT");
        let hive = Hive::read(&file).unwrap();
        let keyboard = hive.key(r"Keyboard Layout\Preload").unwrap();
        assert_eq!(keyboard.text("1").as_deref(), Some("00000409"));
        let written = hive.key(r"Control Panel\International").unwrap();
        assert_eq!(written.text("Locale").as_deref(), Some("00000409"));
    }

    #[test]
    fn w_fr4_the_settings_of_our_own_say_what_the_start_asks_for() {
        let system = system();
        let hive = Hive::read(&system).unwrap();
        let select = hive.key("Select").unwrap();
        assert_eq!(select.number("Current"), Some(1));
        let pages = hive.key(r"ControlSet001\Control\Nls\CodePage").unwrap();
        let number = pages.text("ACP").unwrap();
        assert_eq!(pages.text(&number).as_deref(), Some("c_1252.nls"));
        assert!(hive
            .key(r"ControlSet001\Services")
            .unwrap()
            .keys()
            .unwrap()
            .is_empty());
        for one in release::SUPPORTED {
            let software = software(one);
            let hive = Hive::read(&software).unwrap();
            assert_eq!(release::of(&hive), Ok(*one));
            let first = r"Microsoft\Windows NT\CurrentVersion\GRE_Initialize\SmallFont";
            let first = hive.key(first).unwrap();
            assert_eq!(first.text("FONTS.FON").as_deref(), Some("vgasys.fon"));
        }
    }
}
