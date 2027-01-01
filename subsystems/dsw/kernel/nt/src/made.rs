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

/// The names that an edition has as a product, as the maker's own image of each has them written down: what the edition
/// calls itself, its package and its content. No part says them for an edition that shares its parts with another.
const PRODUCTS: [(&str, &str, &str); 11] = [
    (
        "Core",
        "Microsoft.Windows.101.X19-98868_8wekyb3d8bbwe",
        "ad9169ca-526d-6e3f-44df-c5ce7fa59a5c",
    ),
    (
        "CoreN",
        "Microsoft.Windows.98.X19-98877_8wekyb3d8bbwe",
        "6abbe9f9-4919-88b6-b60a-1cc394a4d4ad",
    ),
    (
        "CoreSingleLanguage",
        "Microsoft.Windows.100.X19-99661_8wekyb3d8bbwe",
        "6fba12a6-3077-5301-cfde-f22f59f1e2a6",
    ),
    (
        "Education",
        "Microsoft.Windows.121.X19-98886_8wekyb3d8bbwe",
        "1a1aa123-c15c-5111-d443-bc9613e219dd",
    ),
    (
        "EducationN",
        "Microsoft.Windows.122.X19-98892_8wekyb3d8bbwe",
        "47222f8c-02c6-c54a-7d3a-32b87b0ca2d9",
    ),
    (
        "Professional",
        "Microsoft.Windows.48.X19-98841_8wekyb3d8bbwe",
        "2907b935-0ea5-dca1-85a7-75597491a18b",
    ),
    (
        "ProfessionalN",
        "Microsoft.Windows.49.X19-98859_8wekyb3d8bbwe",
        "b06f3b0a-4496-5399-9e6a-fb51a037767d",
    ),
    (
        "ProfessionalEducation",
        "Microsoft.Windows.164.X21-04955_8wekyb3d8bbwe",
        "3c88328a-7c1e-aa8a-72e7-edca5665b405",
    ),
    (
        "ProfessionalEducationN",
        "Microsoft.Windows.165.X21-04956_8wekyb3d8bbwe",
        "3dc4d427-0e39-c53a-6b2c-a801a01f902b",
    ),
    (
        "ProfessionalWorkstation",
        "Microsoft.Windows.161.X21-43626_8wekyb3d8bbwe",
        "665f6f21-1692-5d08-17e4-934e0c638268",
    ),
    (
        "ProfessionalWorkstationN",
        "Microsoft.Windows.162.X21-43644_8wekyb3d8bbwe",
        "0ec42cc5-2b09-a734-1bb9-ff00e4a52d46",
    ),
];

/// Adds which edition the system says it is. Editions share the parts for this, which name the one with the most rights,
/// and an installer writes the edition's own names over them. The system finds by the package which edition it asks its
/// licence for, so with a wrong one it becomes another edition, one that nobody has here.
///
/// This is only which product it is. It has no key and no licence by it, and says itself that it is not activated. Gives
/// back whether the edition is known. What the parts say stays where it is not.
pub fn add_edition(system: &mut Settings, software: &mut Settings, edition: &str) -> bool {
    let same = |one: &&(&str, &str, &str)| one.0.eq_ignore_ascii_case(edition);
    let Some((name, package, content)) = PRODUCTS.iter().find(same) else {
        return false;
    };
    let about = software.key(r"Microsoft\Windows NT\CurrentVersion");
    about.text("EditionID", name);
    let product = system.key(r"ControlSet001\Control\ProductOptions");
    product.text("OSProductPfn", package);
    product.text("OSProductContentId", content);
    true
}

/// Adds which release the system says it is.
pub fn add_to_software(all: &mut Settings, release: &Release) {
    let about = all.key(r"Microsoft\Windows NT\CurrentVersion");
    for name in ["CurrentBuild", "CurrentBuildNumber"] {
        about.text(name, &release.build.to_string());
    }
    about.text("DisplayVersion", release.name);
    // A part that editions share has a product key in it, which is the one of the edition with the most rights: a system
    // without a key of its own takes it, and becomes that edition. No key comes from here, and whoever has one gives it
    // to the guest.
    about.take_key("DefaultProductKey");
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
    fn w_fr4_a_system_is_the_same_edition_wherever_it_says_one() {
        const ABOUT: &str = r"Microsoft\Windows NT\CurrentVersion";
        const PRODUCT: &str = r"ControlSet001\Control\ProductOptions";
        let (mut system, mut software) = (Settings::default(), Settings::default());
        // As the part says that several editions share.
        software.key(ABOUT).text("EditionID", "Enterprise");
        let shared = "Microsoft.Windows.4.X19-99683_8wekyb3d8bbwe";
        system.key(PRODUCT).text("OSProductPfn", shared);
        assert!(!add_edition(&mut system, &mut software, "Enterprise"));
        assert!(!add_edition(&mut system, &mut software, "Another"));
        let said =
            |all: &Settings, key: &str, name: &str| Some(all.at(key)?.value(name)?.1.clone());
        let text = |text: &str| Some(wide(text));
        assert_eq!(said(&software, ABOUT, "EditionID"), text("Enterprise"));
        assert_eq!(said(&system, PRODUCT, "OSProductPfn"), text(shared));
        assert!(add_edition(&mut system, &mut software, "professional"));
        assert_eq!(said(&software, ABOUT, "EditionID"), text("Professional"));
        let own = "Microsoft.Windows.48.X19-98841_8wekyb3d8bbwe";
        assert_eq!(said(&system, PRODUCT, "OSProductPfn"), text(own));
        assert!(said(&system, PRODUCT, "OSProductContentId").is_some());
        // Which edition it is, and nothing that is a key or a licence.
        assert_eq!(system.at(PRODUCT).unwrap().values.len(), 2);
        assert_eq!(software.at(ABOUT).unwrap().values.len(), 1);
    }

    #[test]
    fn w_fr4_a_new_system_has_no_product_key() {
        let mut software = Settings::default();
        let about = r"Microsoft\Windows NT\CurrentVersion";
        let shared = software.key(&format!(r"{about}\DefaultProductKey"));
        shared.text("ProductId", "of another edition");
        add_to_software(&mut software, &release::SUPPORTED[0]);
        let about = software.at(about).unwrap();
        assert!(about.at("DefaultProductKey").is_none());
        for name in ["ProductId", "DigitalProductId", "DigitalProductId4"] {
            assert_eq!(about.value(name), None, "{name}");
        }
    }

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
