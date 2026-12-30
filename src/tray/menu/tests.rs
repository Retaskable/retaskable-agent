use super::*;
use crate::tray::state::tests::input;
use crate::tray::state::{BacklogWait, Exit};

fn cloud(name: &str, link: LinkState) -> CloudInput {
    let host = match name {
        "Local" => "localhost:8787".to_string(),
        n => format!("{}.retaskable.com", n.to_lowercase()),
    };
    CloudInput {
        name: name.into(),
        url: format!("https://{host}"),
        link_page: matches!(link, LinkState::Waiting { .. }).then(|| format!("https://{host}/link?code=WXYZ-2345")),
        host,
        link,
    }
}

fn waiting() -> LinkState {
    LinkState::Waiting {
        code: Some("WXYZ-2345".into()),
    }
}

fn three() -> Vec<CloudInput> {
    vec![
        cloud("Production", LinkState::NotLinked),
        cloud("Staging", LinkState::NotLinked),
        cloud("Local", LinkState::NotLinked),
    ]
}

fn get<'a>(m: &'a Menu, id: &str) -> &'a Item {
    m.flatten()
        .into_iter()
        .find(|i| i.id == id)
        .unwrap_or_else(|| panic!("no {id}"))
}

fn ids(m: &Menu) -> Vec<String> {
    m.flatten().iter().map(|i| i.id.clone()).collect()
}

#[test]
fn same_ids_in_every_state() {
    let base = ids(&tray_menu(&input(three())));
    let mut busy = input(vec![cloud("Production", LinkState::Connected)]);
    busy.sessions = 2;
    busy.backlog = Some(BacklogWait {
        host: "s".into(),
        link_page: None,
        unlinked: true,
    });
    let mut release = input(vec![cloud("Staging", waiting())]);
    release.is_release = true;
    let mut four = three();
    four.push(cloud("Custom", LinkState::Offline));
    for i in [busy, release, input(four), input(vec![])] {
        assert_eq!(ids(&tray_menu(&i)), base);
    }
    let mut sorted = base.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), base.len(), "ids are unique");
}

#[test]
fn open_on_with_none_one_and_several() {
    let m = tray_menu(&input(three()));
    let open = get(&m, "open");
    assert!(!open.enabled && !open.hidden && open.text.contains("link first"));
    assert!(get(&m, "open.many").hidden);

    let mut c = three();
    c[1].link = LinkState::Connected;
    let m = tray_menu(&input(c.clone()));
    assert_eq!(get(&m, "open").text, "Open on staging.retaskable.com");
    assert_eq!(
        get(&m, "open").action,
        Some(Action::OpenUrl("https://staging.retaskable.com/".into()))
    );
    assert!(get(&m, "open.many").hidden);

    c[0].link = LinkState::Connected;
    let m = tray_menu(&input(c));
    assert!(get(&m, "open").hidden);
    let many = get(&m, "open.many");
    assert!(!many.hidden && many.inline);
    assert_eq!(get(&m, "open.0").text, "Production (production.retaskable.com)");
    assert_eq!(get(&m, "open.1").text, "Staging (staging.retaskable.com)");
    assert!(get(&m, "open.2").hidden);
}

#[test]
fn release_build_shows_its_environment_and_its_own_items() {
    let m = tray_menu(&input(three()));
    assert!(get(&m, "open_app").hidden);
    let mut i = input(vec![cloud("Staging", LinkState::NotLinked)]);
    i.is_release = true;
    let m = tray_menu(&i);
    assert!(get(&m, "open").hidden);
    assert_eq!(
        get(&m, "open_app").action,
        Some(Action::Link("https://staging.retaskable.com".into()))
    );
    i.clouds[0].link = LinkState::Connected;
    assert_eq!(
        get(&tray_menu(&i), "open_app").action,
        Some(Action::OpenApp("https://staging.retaskable.com/".into()))
    );
    i.has_project = false;
    assert_eq!(
        get(&tray_menu(&i), "open_app").action,
        Some(Action::OpenApp("https://staging.retaskable.com/start".into()))
    );
    i.clouds[0].link = waiting();
    i.clouds[0].link_page = Some("https://x/link?code=A".into());
    assert_eq!(
        get(&tray_menu(&i), "open_app").action,
        Some(Action::OpenUrl("https://x/link?code=A".into()))
    );
}

#[test]
fn backlog_approval_is_inline_and_hidden_when_nothing_waits() {
    let m = tray_menu(&input(three()));
    assert!(get(&m, "requests").hidden && get(&m, "request.backlog").hidden);
    let mut i = input(three());
    i.backlog = Some(BacklogWait {
        host: "store.example".into(),
        link_page: Some("https://store.example/link?code=A".into()),
        unlinked: false,
    });
    let m = tray_menu(&i);
    assert!(!get(&m, "requests").hidden);
    let b = get(&m, "request.backlog");
    assert!(b.inline && !b.hidden);
    assert_eq!(b.text, "Approve the shared backlog");
    assert_eq!(get(&m, "request.backlog.do").text, "Open the link page");
    assert_eq!(
        get(&m, "request.backlog.do").action,
        Some(Action::OpenUrl("https://store.example/link?code=A".into()))
    );
    i.backlog = Some(BacklogWait {
        host: "store.example".into(),
        link_page: None,
        unlinked: true,
    });
    let m = tray_menu(&i);
    assert_eq!(
        get(&m, "request.backlog").text,
        "Unlinked on store.example: link again?"
    );
    assert_eq!(get(&m, "request.backlog.do").text, "Link again");
    assert_eq!(get(&m, "request.backlog.do").action, Some(Action::LinkBacklog));
}

#[test]
fn quit_items() {
    let m = tray_menu(&input(three()));
    assert_eq!(get(&m, "quit").text, "Quit");
    assert!(get(&m, "quit_when_idle").hidden);
    let mut i = input(three());
    i.sessions = 2;
    let m = tray_menu(&i);
    assert_eq!(get(&m, "quit").text, "Quit now");
    assert_eq!(get(&m, "quit").action, Some(Action::QuitNow));
    let w = get(&m, "quit_when_idle");
    assert!(!w.hidden && w.enabled);
    assert_eq!(w.action, Some(Action::QuitWhenIdle));
    i.exit = Exit::QuittingWhenIdle;
    assert!(!get(&tray_menu(&i), "quit_when_idle").enabled);
}

#[test]
fn pause_offers_a_choice_and_resume_replaces_it_while_paused() {
    let m = tray_menu(&input(three()));
    assert_eq!(get(&m, "pause").text, "Pause work");
    assert_eq!(get(&m, "pause").action, None);
    assert_eq!(get(&m, "pause.until").action, Some(Action::Pause));
    assert_eq!(get(&m, "pause.hour").action, Some(Action::PauseHour));
    assert!(!get(&m, "pause.until").hidden && !get(&m, "pause.hour").hidden);
    assert!(get(&m, "pause.resume").hidden);
    let mut i = input(three());
    i.all_paused = true;
    let m = tray_menu(&i);
    assert_eq!(get(&m, "pause").text, "Paused");
    assert!(get(&m, "pause.until").hidden && get(&m, "pause.hour").hidden);
    assert!(!get(&m, "pause.resume").hidden);
    assert_eq!(get(&m, "pause.resume").action, Some(Action::Resume));
    i.has_project = false;
    assert!(!get(&tray_menu(&i), "pause").enabled);
    assert_eq!(get(&m, "settings").action, Some(Action::Settings));
}

#[test]
fn the_top_is_one_grey_line_and_the_setup_items_are_on_the_settings_page() {
    let mut i = input(vec![cloud("Production", LinkState::Connected)]);
    i.is_release = true;
    i.has_window = true;
    i.sessions = 2;
    i.spend = Some(crate::tray::state::Spend {
        today_cents: 370,
        daily_cents: 1000,
    });
    let m = tray_menu(&i);
    // Start at login, Keep awake, the log and the computer's name left the tray for the settings page's This computer card.
    let all: Vec<String> = m.flatten().iter().map(|x| x.id.clone()).collect();
    for gone in [
        "more",
        "machine",
        "start_at_login",
        "keep_awake",
        "open_log",
        "spend",
        "account",
    ] {
        assert!(!all.iter().any(|x| x == gone), "{gone} should not be in the tray");
    }
    // Link to (with Forget) moved to the settings page too, and Add an idea… is not in the tray.
    for gone in ["link", "link.0.state", "link.0.do", "add_idea"] {
        assert!(!all.iter().any(|x| x == gone), "{gone} should not be in the tray");
    }
    assert_eq!(get(&m, "status").text, "Working on 2 things · $3.70 of $10 today");
    assert!(!get(&m, "status").enabled, "the line is grey");
    // Three groups, the 1Password way: the line (with Waiting for you), then Open and Pause, then Settings and Quit.
    let top: Vec<&str> = m.items.iter().map(|x| x.id.as_str()).collect();
    let at = |id: &str| top.iter().position(|x| *x == id).unwrap();
    assert!(at("status") < at("sep.requests") && at("sep.requests") < at("open_app"));
    assert!(at("open_app") < at("pause") && at("pause") < at("sep.actions"));
    assert!(at("sep.actions") < at("settings") && at("settings") < at("quit"));
    assert!(!top.contains(&"sep.quit"), "Settings and Quit are one group");
}

#[test]
fn signed_out_and_expired_put_sign_in_first_in_words_that_fit() {
    let mut i = input(vec![cloud("Production", LinkState::NotLinked)]);
    i.is_release = true;
    i.has_window = true;
    let m = tray_menu(&i);
    assert_eq!(get(&m, "status").text, "Not signed in");
    assert_eq!(get(&m, "sign_in").text, "Sign in…");
    assert!(!get(&m, "sign_in").hidden);
    i.clouds[0].link = LinkState::UnlinkedOnTheWebsite;
    let m = tray_menu(&i);
    assert_eq!(get(&m, "status").text, "Sign-in expired");
    assert_eq!(get(&m, "sign_in").text, "Sign in again…");
}

#[test]
fn no_hideable_item_has_a_submenu() {
    let mut linked = three();
    linked[0].link = LinkState::Connected;
    linked[1].link = LinkState::Connected;
    let mut busy = input(linked);
    busy.sessions = 1;
    busy.is_release = true;
    for i in [input(three()), busy] {
        let m = tray_menu(&i);
        let mut all = m.flatten();
        // Hidden in at least one state: every item that is hidden here, plus the ones always hideable.
        all.retain(|x| !x.children.is_empty());
        for x in all {
            if ["link", "pause"].contains(&x.id.as_str()) {
                continue; // never hidden
            }
            assert!(x.inline, "{} has children but isn't inline", x.id);
        }
    }
    for id in [
        "requests",
        "open",
        "open_app",
        "quit_when_idle",
        "request.backlog",
        "open.many",
    ] {
        let m = tray_menu(&input(three()));
        let it = get(&m, id);
        if id == "request.backlog" || id == "open.many" {
            assert!(it.inline);
        } else {
            assert!(it.children.is_empty(), "{id}");
        }
    }
}

#[test]
fn open_retaskable_opens_the_installs_window_even_when_nobody_is_signed_in() {
    let mut i = input(vec![]);
    i.is_release = true;
    i.has_window = true;
    let m = tray_menu(&i);
    let open = get(&m, "open_app");
    assert!(open.enabled && !open.hidden);
    assert_eq!(open.action, Some(Action::OpenWindow));
    i.has_window = false;
    assert!(
        get(&tray_menu(&i), "open_app").hidden,
        "no window and no cloud: nothing to open"
    );
}

#[test]
fn signed_out_with_a_window_the_menu_offers_sign_in() {
    let mut i = input(vec![cloud("Staging", LinkState::NotLinked)]);
    i.is_release = true;
    i.has_window = true;
    let m = tray_menu(&i);
    assert!(!get(&m, "sign_in").hidden);
    assert_eq!(get(&m, "sign_in").action, Some(Action::OpenWindow));
    i.clouds[0].link = LinkState::Connected;
    assert!(get(&tray_menu(&i), "sign_in").hidden);
    i.clouds[0].link = LinkState::NotLinked;
    i.has_window = false;
    assert!(get(&tray_menu(&i), "sign_in").hidden);
}

#[test]
fn there_is_no_companion_item() {
    let mut i = input(vec![cloud("Production", LinkState::Connected)]);
    i.has_window = true;
    assert!(tray_menu(&i).flatten().into_iter().all(|it| it.id != "companion"));
}

#[test]
fn what_the_computer_is_working_on_is_listed_with_the_ones_that_need_you_first() {
    use crate::tray::state::work_rows;
    let mut c = three();
    c[1].link = LinkState::Connected;
    let mut i = input(c);
    // Nothing held: the section is there but hidden, every slot empty.
    let m = tray_menu(&i);
    assert!(get(&m, "work").hidden);
    assert!((0..5).all(|n| get(&m, &format!("work.{n}")).hidden));

    i.work = work_rows([
        ("Add a footer", "building"),
        ("Pick a colour", "needs_human"),
        ("Fix links", "checking"),
    ]);
    let m = tray_menu(&i);
    assert!(!get(&m, "work").hidden);
    assert_eq!(get(&m, "work").text, "Needs you (1) · 3 working");
    assert_eq!(get(&m, "work.0").text, "Pick a colour: needs you");
    assert_eq!(get(&m, "work.1").text, "Add a footer: Building");
    assert_eq!(get(&m, "work.2").text, "Fix links: Checking");
    assert!(get(&m, "work.3").hidden);
    // A click opens the app, or the website where it isn't installed.
    assert_eq!(
        get(&m, "work.0").action,
        Some(Action::OpenApp("https://staging.retaskable.com/".into()))
    );

    // Nothing needs the person: the heading just counts.
    i.work = work_rows([("Add a footer", "building")]);
    assert_eq!(get(&tray_menu(&i), "work").text, "Working on (1)");
}

#[test]
fn more_items_than_slots_show_the_first_ones_and_the_heading_counts_them_all() {
    use crate::tray::state::work_rows;
    let mut c = three();
    c[1].link = LinkState::Connected;
    let mut i = input(c);
    let titles: Vec<String> = (0..8).map(|n| format!("Item {n}")).collect();
    i.work = work_rows(titles.iter().map(|t| (t.as_str(), "building")));
    let m = tray_menu(&i);
    assert_eq!(get(&m, "work").text, "Working on (8)");
    assert_eq!(get(&m, "work.4").text, "Item 4: Building");
    assert!(m.flatten().iter().all(|x| x.id != "work.5"));
}

#[test]
fn work_rows_do_nothing_while_no_cloud_is_linked() {
    use crate::tray::state::work_rows;
    let mut i = input(three());
    i.work = work_rows([("Add a footer", "building")]);
    let m = tray_menu(&i);
    assert!(!get(&m, "work.0").enabled);
    assert_eq!(get(&m, "work.0").action, None);
}
