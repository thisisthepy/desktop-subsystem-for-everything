//! What is installed, moved and removed from the app, and its first settings.

use dsx_settings::guide::{Guide, Job, Progress};
use dsx_settings::install::Installation;
use dsx_settings::report::{kernel_of, Instance, Offered, Page, Report, Usage};
use dsx_settings::subsystem::KERNELS;
use dsx_settings::texts::Texts;

fn system(id: &str, user: &str, sandbox: bool) -> String {
    let (name, on) = (id.to_uppercase(), !sandbox);
    format!(
        r#"{{"id":"{id}","name":"{name}","sandbox":{sandbox},"default":false,"state":"stopped","problem":"",
        "options":[{{"name":"default-user","switch":false,"value":"{user}"}},{{"name":"boot-command","switch":false,"value":""}},
                   {{"name":"host-name","switch":false,"value":"{id}"}}],
        "shares":[{{"name":"drives","on":{on}}},{{"name":"Documents","on":{on}}}],"folders":[],"ports":[],
        "desktops":[{{"id":"wildos-0.1","name":"Wild OS","recommended":false,"added":false,"keeps_programs":false,
                      "state":"","problem":"","notice":{{"en":"A beta.","ko":"b"}}}}],
        "location":"/distros/{id}","limit":53687091200,"guided":false}}"#
    )
}

fn instance(id: &str, user: &str, sandbox: bool) -> Instance {
    let line = system(id, user, sandbox);
    let line = format!(r#"{{"version":"1","unreachable":false,"instances":[{line}]}}"#);
    Report::parse(&line).unwrap().instances.remove(0)
}

/// Two that can be installed, of which the first one is the default and comes piece by piece.
fn offers() -> Vec<Offered> {
    let one = |id: &str, first: bool| {
        let system = system(id, "", false);
        format!(
            r#"{{"id":"{id}","name":"{id}","default":{first},"download":209715200,"in_pieces":{first},"first":{system}}}"#
        )
    };
    let (ubuntu, other) = (one("ubuntu", true), one("other", false));
    let line = format!(
        r#"{{"version":"1","unreachable":false,"instances":[],"offered":[{ubuntu},{other}],"guided":false,"offered_user":"ana"}}"#
    );
    let report = Report::parse(&line).unwrap();
    assert!(!report.guided && report.offered_user == "ana");
    report.offered
}

fn new(texts: &Texts, folder: Option<String>) -> Guide {
    Guide::of_new(texts, &offers(), "ana", folder, |size| {
        format!("{} MB", size >> 20)
    })
    .unwrap()
}

fn titles(guide: &Guide) -> Vec<&str> {
    let steps = guide.needed().into_iter();
    steps.map(|step| guide.step(step).title.as_str()).collect()
}

/// Goes on until the step with this title.
fn go_to(guide: &mut Guide, texts: &Texts, title: &str) {
    while guide.current().title != title {
        assert!(!guide.next(texts).unwrap(), "there is no step {title}");
    }
}

fn type_user(guide: &mut Guide, texts: &Texts, name: &str, password: &str, again: &str) {
    go_to(guide, texts, "User");
    for (at, value) in [name, password, again].into_iter().enumerate() {
        guide.typed(at, value.to_owned());
    }
}

/// The words of a task that has some.
fn words(job: &Job) -> Vec<String> {
    match job {
        Job::Words { all, .. } => all.iter().map(|words| words.join(" ")).collect(),
        _ => Vec::new(),
    }
}

#[test]
fn x_fr20_dsls_guide_does_what_was_chosen_in_the_order_it_needs() {
    let texts = Texts::new("en");
    let mut guide = new(&texts, Some("/linux".to_owned()));
    let all = [
        "Operating system",
        "User",
        "Desktops",
        "Use it with this computer",
        "Getting features",
        "Check",
    ];
    assert_eq!(titles(&guide), all);
    assert_eq!(guide.current().choices[0].text, "Downloads 200 MB");
    // One that is installed whole has nothing left to get.
    guide.choose(1, true);
    assert!(!titles(&guide).contains(&"Getting features"));
    guide.choose(0, true);

    type_user(&mut guide, &texts, " ana ", "secret word", "secret word");
    go_to(&mut guide, &texts, "Desktops");
    assert!(guide.current().choices[1].text.ends_with("\nA beta."));
    guide.choose(1, true);
    go_to(&mut guide, &texts, "Use it with this computer");
    // Everything of this computer is chosen, as the distribution begins with it.
    assert!(guide.current().choices.iter().all(|one| one.chosen));
    guide.choose(0, false);
    go_to(&mut guide, &texts, "Getting features");
    guide.choose(1, true);
    go_to(&mut guide, &texts, "Check");
    assert!(guide.is_last());
    let summary = guide.summary(&texts);
    assert!(summary.contains(&("User".to_owned(), "ana".to_owned())));
    assert!(!format!("{summary:?}").contains("secret"));
    assert_eq!(guide.next(&texts), Ok(true));

    let install = Job::Install {
        id: "ubuntu".to_owned(),
        folder: Some("/linux".to_owned()),
    };
    assert_eq!(guide.tasks[0].job, install);
    assert!(guide.tasks[1..].iter().all(|task| task.needs_first));
    let asked: Vec<_> = (guide.tasks.iter())
        .flat_map(|task| words(&task.job))
        .collect();
    let expected = [
        "share ubuntu drives off",
        "set-up-user ubuntu ana",
        "desktop ubuntu add wildos-0.1",
        "option ubuntu offline on",
        "guided ubuntu",
        "open-terminal ubuntu",
    ];
    assert_eq!(asked, expected);
    // The password is in none of the words.
    let line = guide.tasks.iter().find_map(|task| match &task.job {
        Job::Words { line, .. } => line.clone(),
        _ => None,
    });
    assert_eq!(line.as_deref(), Some("secret word"));

    guide.tasks[0].progress = Progress::Failed("no room".to_owned());
    assert_eq!(guide.tasks[0].text(&texts), "Failed: no room");
    assert!(guide.has_failed() && guide.next_text(&texts) == "Try again");
}

#[test]
fn l_fr11_the_guide_asks_for_a_user_that_the_distribution_takes_and_once() {
    let texts = Texts::new("en");
    for (name, password, again, says) in [
        ("Ana", "a", "a", "A username starts with"),
        ("ana", "", "", "Type a password."),
        ("ana", "a", "b", "The two passwords are not the same."),
    ] {
        let mut guide = Guide::of_instance(&texts, &instance("a", "", false), "ana");
        assert_eq!(guide.current().fields[0].value, "ana");
        type_user(&mut guide, &texts, name, password, again);
        assert!(guide.next(&texts).unwrap_err().starts_with(says));
        assert_eq!(guide.current().title, "User");
    }
    let guide = Guide::of_instance(&texts, &instance("b", "bo", false), "ana");
    assert!(!titles(&guide).contains(&"User"));
    assert_eq!(guide.instance(), Some("b"));
    // One that says nothing of its first settings is of before them.
    let old = r#"{"version":"1","unreachable":false,"instances":[]}"#;
    assert!(Report::parse(old).unwrap().guided);
}

#[test]
fn x_fr20_dsxs_guide_offers_what_has_an_installer_and_then_asks_which_linux() {
    let texts = Texts::new("en");
    let kinds = |processor: &str| {
        let kinds = KERNELS.iter().filter(|one| one.is_offered(processor));
        kinds.collect::<Vec<_>>()
    };
    assert!(kinds("aarch64").is_empty());
    let mut guide = Guide::of_dsx(&texts, kinds("x86_64"));
    go_to(&mut guide, &texts, "Choose systems");
    let names: Vec<_> = guide
        .current()
        .choices
        .iter()
        .map(|one| &one.title)
        .collect();
    assert_eq!(names, ["DSL", "DSG"]);
    guide.choose(1, true);
    go_to(&mut guide, &texts, "Location");
    guide.choose(1, true);
    assert_eq!(guide.next(&texts), Err("Choose a folder.".to_owned()));
    guide.take_folder(1, "/linux".to_owned());
    go_to(&mut guide, &texts, "Check");
    assert_eq!(guide.next(&texts), Ok(true));
    assert_eq!(guide.tasks.len(), 1);
    assert_eq!(guide.tasks[0].job, Job::Page);
    assert_eq!(guide.following(), Some(Some("/linux".to_owned())));

    let mut guide = Guide::of_dsx(&texts, Vec::new());
    go_to(&mut guide, &texts, "Choose systems");
    guide.choose(0, false);
    assert!(!titles(&guide).contains(&"Location"));
    assert_eq!(guide.next(&texts), Err("Choose at least one.".to_owned()));
    assert_eq!(guide.following(), None);
}

#[test]
fn x_fr21_a_sandbox_says_so_first_and_begins_with_nothing_of_the_computer() {
    let texts = Texts::new("en");
    let mut guide = Guide::of_instance(&texts, &instance("a", "bo", true), "");
    let says = "This is the same operating system";
    assert!(guide.current().note.starts_with(says));
    go_to(&mut guide, &texts, "Use it with this computer");
    assert!(!guide.current().choices.iter().any(|one| one.chosen));
    let guide = Guide::of_instance(&texts, &instance("a", "bo", false), "");
    assert_eq!(guide.current().note, "");
}

#[test]
fn x_fr20_an_install_says_how_far_it_is_fails_with_its_reason_and_is_cancelled() {
    let texts = Texts::new("en");
    let offered = || offers().remove(0);
    let mut one = Installation::new(offered(), Some("/linux".to_owned()));
    let expected = ["install", "--json", "--location", "/linux/ubuntu", "ubuntu"];
    if cfg!(unix) {
        assert_eq!(one.words(), expected);
    }
    assert_eq!(one.text(&texts), "Preparing the download");
    one.told("no line of its");
    one.told(r#"{"percent":42}"#);
    assert_eq!(one.text(&texts), "Downloading, 42% done");
    assert_eq!(one.fraction(), Some(0.42));
    one.told(r#"{"percent":100}"#);
    assert_eq!(
        (one.text(&texts).as_str(), one.fraction()),
        ("Making its files", None)
    );
    let (stays, why) = one.ended(Err("no room".to_owned()), &texts);
    assert!(stays && !one.is_installing());
    assert_eq!(why, Err("no room".to_owned()));
    assert_eq!(one.text(&texts), "It was not installed: no room");

    let mut one = Installation::new(offered(), None);
    assert_eq!(one.words(), ["install", "--json", "ubuntu"]);
    one.cancel();
    assert!(one.stop.is_asked() && !one.can_cancel());
    let (stays, why) = one.ended(Err(String::new()), &texts);
    assert_eq!(
        (stays, why),
        (false, Err("The installation was stopped.".to_owned()))
    );
}

#[test]
fn l_fr14_l_fr15_a_systems_files_are_moved_limited_and_backed_up() {
    let one = instance("a", "", false);
    assert_eq!(one.limit_text(), "50GB");
    assert_eq!(one.limit_to(" 50GB "), None);
    assert_eq!(one.limit_to("").unwrap(), ["limit", "a", "none"]);
    assert_eq!(one.limit_to("80GB").unwrap(), ["limit", "a", "80GB"]);
    if cfg!(unix) {
        assert_eq!(one.move_to("/linux"), ["move", "a", "/linux/a"]);
    }
    let gzip = one.back_up("/a.TAR.gz");
    assert_eq!(gzip, ["export", "a", "/a.TAR.gz", "--gzip", "--stop"]);
    assert_eq!(one.back_up("/a.tar.xz")[3..], ["--xz", "--stop"]);
    assert_eq!(one.back_up("/a.tar"), ["export", "a", "/a.tar", "--stop"]);
}

#[test]
fn x_fr20_every_setting_is_on_one_page() {
    let one = instance("a", "", false);
    let names = |page| -> Vec<String> {
        let settings = one.options_of(page).into_iter();
        settings.map(|setting| setting.name).collect()
    };
    assert_eq!(names(Page::General), ["boot-command"]);
    assert_eq!(names(Page::User), ["default-user"]);
    assert_eq!(names(Page::Network), ["host-name"]);
    assert!(Page::Desktops.is_shown(&one) && !Page::Features.is_shown(&one));
}

#[test]
fn l_fr8_the_cuda_runtime_is_on_the_features_page_where_the_program_tells_of_it() {
    let mut one = instance("a", "", false);
    let mut runtime = one.options[0].clone();
    runtime.name = "cuda-runtime".to_owned();
    one.options.push(runtime);
    // It is there for a system that was installed whole too.
    assert!(one.features.is_none() && Page::Features.is_shown(&one));
    assert_eq!(one.options_of(Page::Features).len(), 1);
    assert_eq!(one.options_of(Page::General).len(), 1);
}

#[test]
fn x_nfr2_what_a_system_takes_is_read() {
    let usage = Usage::parse(
        r#"{"distributions":[{"disk_bytes":3221225472,
        "memory":{"private_kb":200,"shared_kb":100,"anonymous_kb":250,"file_kb":50},
        "desktops":[{"name":"Zorin","disk_bytes":1,"memory":null}]}]}"#,
    )
    .unwrap();
    assert_eq!(usage.memory.unwrap().all_kb(), 300);
    assert!(usage.desktops[0].memory.is_none());
    assert!(Usage::parse(r#"{"distributions":[]}"#).is_err());
    assert_eq!(
        kernel_of("DSL 0.1.0\na A\nkernel 6.18.2-dsl\n"),
        "6.18.2-dsl"
    );
}

/// The line goes in as the program's input, which ends after it; and a failure says why.
#[cfg(unix)]
#[test]
fn l_fr11_a_line_is_read_by_the_program_and_is_in_none_of_its_words() {
    use dsx_settings::subsystem::{Program, Stop, KINDS};
    use std::os::unix::fs::PermissionsExt;

    let folder = std::env::temp_dir().join(format!("dsx-settings-line-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let script = folder.join(KINDS[0].program);
    let text = "#!/bin/sh\necho \"$@\"\n[ \"$1\" = work ] && { cat; echo no >&2; exit 3; }\ncat\n";
    std::fs::write(&script, text).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let program = Program::new(&folder, &KINDS[0], None);
    let words = |all: &[&str]| -> Vec<String> { all.iter().map(|word| (*word).into()).collect() };
    let printed = program.run_with(&words(&["set-up-user", "a"]), Some("a pass word"));
    assert_eq!(printed.unwrap(), "set-up-user a\na pass word\n");
    // It goes on until its input ends, which is how it is stopped.
    let stop = Stop::default();
    let asked = stop.clone();
    let done = program.work(&words(&["work"]), &stop, move |line| {
        assert_eq!(line, "work");
        asked.stop();
    });
    assert_eq!(done, Err("no".to_owned()));
    std::fs::remove_dir_all(folder).unwrap();
}
