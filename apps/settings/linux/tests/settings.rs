//! What the app shows of a subsystem's report, and what it asks of the subsystem.

use dsx_settings::report::{Instance, Report};
use dsx_settings::texts::{languages, markup, resolve, table, Texts};
use dsx_settings::update::Update;

/// Two distributions, as `dsl settings --json` says them.
const TWO: &str = r#"{"version":"0.1.0","unreachable":false,"instances":[
 {"id":"ubuntu-24.04","name":"Ubuntu 24.04","sandbox":false,"default":true,"state":"running","problem":"",
  "options":[{"name":"default-user","switch":false,"value":"ana","chosen":true},
             {"name":"boot-command","switch":false,"value":"date","chosen":true},
             {"name":"hosts-file","switch":true,"value":"on","chosen":false}],
  "shares":[{"name":"drives","on":false},{"name":"Documents","on":true}],"folders":["/srv/work"],
  "disks":[{"disk":"/dev/sdb","name":"sda","places":["/media/sdbp1"]},{"disk":"/srv/a disk.img","name":"sdb","places":[]}],
  "ports":[{"port":3000,"program":"node","listening":true,"open":true,"host_port":3000,"taken":false,"changeable":true},
           {"port":8000,"udp":true,"program":"","listening":false,"open":false,"host_port":9000,"taken":true,"changeable":true}],
  "desktops":[{"id":"zorin-18-core","name":"Zorin OS 18 Core","recommended":true,"added":true,"keeps_programs":false,"state":"stopped","problem":""},
   {"id":"gnome","name":"GNOME","recommended":false,"added":false,"keeps_programs":true,"state":"","problem":""}],
  "features":{"always":2097152,"shared":4096,"options":[{"name":"unused-features","switch":true,"value":"on"},{"name":"days-once","switch":false,"value":"7"}],
   "features":[{"name":"bash","state":"always","chosen":false,"size":0,"frees":0,"comes":0,"last_used":null},
   {"name":"less","state":"as used","chosen":false,"size":65536,"frees":65536,"comes":131072,"last_used":"2026-12-27"},
   {"name":"python3","state":"none","chosen":true,"size":0,"frees":0,"comes":4194304,"last_used":null}],
   "offline":{"on":false,"here":3145728,"whole":8388608}}},
 {"id":"zorin-18-core","name":"Zorin OS 18 Core","sandbox":true,"default":false,"state":"stopped","problem":"","options":[],
  "shares":[],"folders":[],"ports":[]}]}"#;

fn two() -> (Instance, Instance, Texts) {
    let mut report = Report::parse(TWO).unwrap();
    let zorin = report.instances.pop().unwrap();
    (report.instances.pop().unwrap(), zorin, Texts::new("en"))
}

#[test]
fn l_fr16_a_disk_is_shown_where_it_is_and_taken_away_by_its_name() {
    let (ubuntu, zorin, _) = two();
    let places: Vec<String> = ubuntu.disks.iter().map(|disk| disk.place()).collect();
    assert_eq!(places, ["/media/sdbp1", "/dev/sdb"]);
    assert_eq!(ubuntu.disks[1].detach(), ["unmount", "/srv/a disk.img"]);
    assert!(zorin.disks.is_empty());
}

#[test]
fn x_fr20_two_distributions_are_two_entries_with_values_of_their_own() {
    let (ubuntu, zorin, texts) = two();
    assert_eq!(ubuntu.state_text(&texts), "Running");
    assert_eq!(zorin.state_text(&texts), "Sandbox, Stopped");
    assert_eq!(ubuntu.ports.len(), 2);
    assert!(zorin.ports.is_empty());
    assert!(Report::parse("no report").is_none());
}

#[test]
fn x_fr39_a_desktop_is_under_its_distribution_and_says_whose_programs_it_has() {
    let (ubuntu, zorin, texts) = two();
    assert!(zorin.desktops.is_empty());
    let [apart, same] = &ubuntu.desktops[..] else {
        panic!("{:?}", ubuntu.desktops);
    };
    assert!(apart
        .text(&texts)
        .starts_with("Stopped\nIt has its own files."));
    assert!(apart.deletes_files() && !same.deletes_files());
    let stay = "The programs you installed in this distribution stay available.";
    assert_eq!(same.text(&texts), stay);
    let mut other = apart.clone();
    (other.added, other.state) = (false, String::new());
    assert!(other.text(&texts).starts_with("Recommended\n"));
    let id = "ubuntu-24.04";
    assert_eq!(
        ubuntu.desktop("gnome", true),
        ["desktop", id, "add", "gnome"]
    );
    let removed = ubuntu.desktop("zorin-18-core", false);
    assert_eq!(removed, ["desktop", id, "remove", "zorin-18-core"]);
}

#[test]
fn x_fr38_features_are_shown_found_added_and_removed() {
    let (ubuntu, zorin, texts) = two();
    // One that was installed whole has none.
    assert!(zorin.features.is_none());
    let features = ubuntu.features.as_ref().unwrap();
    let names = |search: &str| -> Vec<_> {
        let found = features.found(search).into_iter();
        found.map(|one| one.name.as_str()).collect()
    };
    assert_eq!(names(""), ["less"], "what is on this computer");
    assert_eq!(names(" S"), ["bash", "less"], "every one that is found");
    assert!(names("nothing").is_empty());
    assert!(features.has_unchosen());
    let [bash, less, python] = &features.all[..] else {
        panic!("{:?}", features.all);
    };
    let text = |one: &dsx_settings::report::Feature| one.text(&texts, |day| format!("<{day}>"));
    assert_eq!(text(bash), "Always on this computer");
    assert_eq!(
        text(less),
        "On this computer as far as it was used, Last used on <2026-12-27>"
    );
    assert_eq!(text(python), "Not on this computer, Chosen by you");
    assert!(!bash.offers_add() && !bash.offers_remove());
    assert!(less.offers_add() && less.offers_remove());
    assert!(python.offers_add() && !python.offers_remove());
    let id = "ubuntu-24.04";
    let added = ubuntu.feature("python3", true);
    assert_eq!(added, ["features", id, "add", "python3"]);
    let removed = ubuntu.feature("less", false);
    assert_eq!(removed, ["features", id, "remove", "less"]);
    let all = ubuntu.remove_unchosen();
    assert_eq!(all, ["features", id, "remove", "--unchosen"]);
    let days = &features.options[1];
    assert_eq!(days.title(&texts), "Days after one day of use");
    let set = ubuntu.set(days, "3").unwrap();
    assert_eq!(set, ["option", id, "days-once", "3"]);
}

#[test]
fn x_fr37_how_much_is_to_come_is_shown_before_all_is_used_offline() {
    let (ubuntu, _, texts) = two();
    let mut features = ubuntu.features.clone().unwrap();
    let text = |one: &dsx_settings::report::Offline| {
        one.text(&texts, |bytes| format!("{} MB", bytes >> 20))
    };
    assert!(text(&features.offline).starts_with("Downloads another 5 MB."));
    features.offline.on = true;
    assert!(text(&features.offline).starts_with("3 MB of 8 MB are on this computer."));
    assert!(!features.has_unchosen(), "nothing goes before that ends");
    features.offline.here = features.offline.whole;
    assert!(text(&features.offline).contains("(8 MB)"));
    let id = "ubuntu-24.04";
    assert_eq!(
        ubuntu.turn("offline", true),
        ["option", id, "offline", "on"]
    );
}

#[test]
fn x_fr20_sharing_a_folder_is_asked_of_that_distribution_alone() {
    let (ubuntu, zorin, _) = two();
    assert_eq!(
        ubuntu.share("Documents", false),
        ["share", "ubuntu-24.04", "Documents", "off"]
    );
    assert_eq!(
        zorin.share("/srv/my files", true),
        ["share", "zorin-18-core", "/srv/my files", "on"]
    );
}

#[test]
fn l_fr10_l_fr19_a_setting_is_asked_of_its_distribution_alone() {
    let (ubuntu, zorin, texts) = two();
    assert_eq!((ubuntu.default, zorin.default), (true, false));
    assert_eq!(zorin.make_default(), ["set-default", "zorin-18-core"]);
    let [user, command, hosts] = &ubuntu.options[..] else {
        panic!("{:?}", ubuntu.options);
    };
    assert_eq!(user.title(&texts), "Default user");
    let set = |setting, typed| ubuntu.set(setting, typed);
    let asked = |name: &str, value: &str| {
        let words = ["option", "ubuntu-24.04", name, value];
        Some(words.map(str::to_owned).to_vec())
    };
    assert_eq!(set(user, " bo "), asked("default-user", "bo"));
    assert_eq!(set(user, "ana"), None);
    assert_eq!(set(user, ""), asked("default-user", "--reset"));
    // No command is a choice too.
    assert_eq!(set(command, ""), asked("boot-command", ""));
    let turned = ubuntu.turn(&hosts.name, false);
    assert_eq!(turned, ["option", "ubuntu-24.04", "hosts-file", "off"]);
}

#[test]
fn l_fr11_a_distribution_without_a_default_user_offers_to_set_one_up() {
    let (ubuntu, zorin, _) = two();
    assert!(!ubuntu.options[0].needs_user());
    let mut user = ubuntu.options[0].clone();
    user.value.clear();
    assert!(user.needs_user());
    // An empty command is a choice, and no user.
    let mut command = ubuntu.options[1].clone();
    command.value.clear();
    assert!(!command.needs_user());
    assert_eq!(zorin.set_up_user(), ["set-up-user", "zorin-18-core"]);
}

#[test]
fn l_fr20_a_ports_switch_and_number_are_asked_of_its_distribution() {
    let (ubuntu, _, texts) = two();
    let (node, idle) = (&ubuntu.ports[0], &ubuntu.ports[1]);
    assert_eq!(
        ubuntu.open(node, false),
        ["port", "ubuntu-24.04", "3000", "off"]
    );
    let moved = ubuntu.move_port(node, " 3001 ", &texts).unwrap().unwrap();
    assert_eq!(moved, ["port", "ubuntu-24.04", "3000", "on", "3001"]);
    // A closed port stays closed when its number changes.
    let moved = ubuntu.move_port(idle, "9001", &texts).unwrap().unwrap();
    assert_eq!(moved, ["port", "ubuntu-24.04", "8000/udp", "off", "9001"]);
    assert_eq!(ubuntu.move_port(idle, "9000", &texts), Ok(None));
    for typed in ["", "0", "65536", "80a", "+80", "-1"] {
        assert_eq!(
            ubuntu.move_port(node, typed, &texts),
            Err("A port is a number from 1 to 65535.".to_owned()),
            "{typed}"
        );
    }
}

#[test]
fn l_fr20_a_row_says_who_listens_and_that_the_hosts_port_is_taken() {
    let (ubuntu, _, texts) = two();
    assert_eq!(ubuntu.ports[0].title(&texts), "Port 3000 (TCP)");
    assert_eq!(ubuntu.ports[1].title(&texts), "Port 8000 (UDP)");
    assert_eq!(ubuntu.ports[0].text(&texts), "Used by node");
    let idle = ubuntu.ports[1].text(&texts);
    assert!(idle.starts_with("No server is using it now\n"), "{idle}");
    assert!(idle.contains("port 9000"), "{idle}");
}

#[test]
fn l_fr17_the_app_checks_and_updates_only_when_it_is_asked() {
    let texts = Texts::new("en");
    let mut report = Report::parse(TWO).unwrap();
    let mut update = Update::default();
    update.told(&report);
    assert_eq!(update.title("dsl"), "DSL 0.1.0");
    assert_eq!(update.text(&texts), "");
    assert_eq!(update.button(&texts), "Check for updates");
    assert_eq!(update.press().unwrap(), ["update", "--check", "--json"]);
    // One press is one check.
    assert!(update.is_busy());
    assert_eq!(update.press(), None);
    update.done(Ok(r#"{"version":"0.1.0","newer":"0.2.0"}"#.to_owned()));
    assert!(update
        .text(&texts)
        .starts_with("Version 0.2.0 is available."));

    // Ubuntu runs, so the button says that it is shut down.
    assert!(update.text(&texts).contains("shuts down"));
    assert_eq!(update.button(&texts), "Shut down and update");
    for instance in &mut report.instances {
        instance.state = "stopped".to_owned();
    }
    let mut stopped = update.clone();
    stopped.told(&report);
    assert_eq!(stopped.button(&texts), "Update");
    assert_eq!(stopped.press().unwrap(), ["update"]);
    // Another user's distributions run, which only the program knows.
    let mut others = Update::default();
    others.told(&report);
    others.press();
    others.done(Ok(
        r#"{"version":"0.1.0","newer":"0.2.0","stops":true}"#.to_owned()
    ));
    others.told(&report);
    assert!(others.text(&texts).contains("shuts down"));
    assert_eq!(others.button(&texts), "Shut down and update");
    assert_eq!(others.press().unwrap(), ["update", "--stop"]);
    assert_eq!(update.press().unwrap(), ["update", "--stop"]);
    update.done(Err("no approval".to_owned()));
    assert_eq!(
        update.text(&texts),
        "The update was not installed: no approval"
    );

    report.version = "0.2.0".to_owned();
    update.told(&report);
    assert_eq!(update.title("dsl"), "DSL 0.2.0");
    assert_eq!(update.text(&texts), "");
    update.press();
    update.done(Ok(r#"{"version":"0.2.0","newer":null}"#.to_owned()));
    assert_eq!(update.text(&texts), "This is the newest version.");
}

#[test]
fn x_fr20_every_language_has_every_text_with_its_places() {
    let places = |text: &str| ["{0}", "{1}"].map(|place| text.matches(place).count());
    let english = table("en");
    assert!(!english.is_empty());
    assert_eq!(languages().count(), 14);
    for tag in languages() {
        let own = table(tag);
        assert!(own.keys().eq(english.keys()), "{tag}");
        for (key, text) in &own {
            assert!(!text.trim().is_empty(), "{tag} {key}");
            assert_eq!(places(text), places(&english[key]), "{tag} {key}");
        }
    }
}

#[test]
fn x_fr20_the_users_locale_picks_the_language() {
    for (locale, tag) in [
        ("ko_KR.UTF-8", "ko"),
        ("zh_HK.UTF-8", "zh-TW"),
        ("zh_CN", "zh-CN"),
        ("pt_PT@euro", "pt-BR"),
        ("nl_NL.UTF-8", "en"),
        ("C", "en"),
    ] {
        assert_eq!(resolve([locale]), tag, "{locale}");
    }
    assert_eq!(resolve(["nl", "fr_CA", "de"]), "fr");
}

#[test]
fn x_fr20_korean_words_are_kept_whole_and_markup_is_text() {
    assert_eq!(
        markup("포트 3000 <b>"),
        "<span allow_breaks=\"false\">포트</span> 3000 &lt;b&gt;"
    );
}

/// The program ends with its input, and what it printed until then is told.
#[cfg(unix)]
#[test]
fn x_fr20_a_program_is_followed_until_the_app_lets_go_of_it() {
    use dsx_settings::subsystem::{Program, KINDS};
    use std::os::unix::fs::PermissionsExt;
    let folder = std::env::temp_dir().join(format!("dsx-settings-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(KINDS[0].program);
    std::fs::write(&path, "#!/bin/sh\necho \"$@\"\ncat >/dev/null\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let program = Program::new(&folder, &KINDS[0], Some("/a state".into()));
    let (tell, told) = std::sync::mpsc::channel();
    let following = program
        .follow(move |line| tell.send(line).unwrap())
        .unwrap();
    assert_eq!(
        told.recv().unwrap().as_deref(),
        Some("--state /a state settings --json --watch")
    );
    drop(following);
    assert_eq!(told.recv().unwrap(), None);
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(program.run(&[]).is_err());
}
