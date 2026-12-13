use super::*;

fn cloud(name: &str, link: LinkState) -> CloudInput {
    CloudInput {
        name: name.into(),
        url: format!("https://{}.example", name.to_lowercase()),
        link_page: None,
        host: format!("{}.example", name.to_lowercase()),
        link,
    }
}

pub(crate) fn input(clouds: Vec<CloudInput>) -> TrayInput {
    TrayInput {
        clouds,
        all_paused: false,
        sessions: 0,
        has_project: true,
        exit: Exit::None,
        backlog: None,
        is_release: false,
        has_window: false,
        start_at_login: false,
        keep_awake: None,
        windows: false,
        machine: "jcnash-pc4".into(),
        tags: vec![],
        signing_in: None,
        attention: None,
        spend: None,
        org: None,
        resumes_in: None,
    }
}

fn waiting() -> LinkState {
    LinkState::Waiting {
        code: Some("WXYZ-2345".into()),
    }
}

#[test]
fn icon_state_for_one_to_four_clouds() {
    use LinkState::*;
    let names = ["Production", "Staging", "Local", "Custom"];
    for n in 1..=4 {
        let all = |l: LinkState| input(names[..n].iter().map(|x| cloud(x, l.clone())).collect());
        assert_eq!(icon_state(&all(NotLinked)), IconState::NotLinked);
        assert_eq!(icon_state(&all(waiting())), IconState::Waiting);
        assert_eq!(icon_state(&all(Offline)), IconState::Offline);
        assert_eq!(icon_state(&all(Connected)), IconState::Connected);
    }
}

#[test]
fn icon_state_worst_first() {
    use LinkState::*;
    let s = |ls: Vec<LinkState>| {
        icon_state(&input(
            ls.into_iter()
                .enumerate()
                .map(|(i, l)| cloud(&format!("C{i}"), l))
                .collect(),
        ))
    };
    assert_eq!(s(vec![Connected, NotLinked]), IconState::Connected);
    assert_eq!(s(vec![Connected, Offline, NotLinked]), IconState::Offline);
    assert_eq!(s(vec![Connected, Offline, waiting(), NotLinked]), IconState::Offline);
    assert_eq!(s(vec![Connected, waiting(), NotLinked]), IconState::Waiting);
    assert_eq!(s(vec![NotLinked, waiting()]), IconState::Waiting);
    assert_eq!(s(vec![]), IconState::NotLinked);
}

#[test]
fn invalid_grant_reads_offline() {
    let i = input(vec![
        cloud("Production", LinkState::UnlinkedOnTheWebsite),
        cloud("Local", LinkState::Connected),
    ]);
    assert_eq!(icon_state(&i), IconState::Offline);
    assert_eq!(
        tooltip(&i),
        "Retaskable · Production: unlinked on the website · Local: connected"
    );
}

#[test]
fn tooltip_forms() {
    let mut i = input(vec![
        cloud("Production", LinkState::Connected),
        cloud("Staging", LinkState::NotLinked),
        cloud("Local", LinkState::Offline),
    ]);
    assert_eq!(tooltip(&i), "Retaskable · Production: connected · Local: offline");
    i.clouds[2].link = waiting();
    assert_eq!(
        tooltip(&i),
        "Retaskable · Production: connected · Local: waiting: WXYZ-2345"
    );
    i.all_paused = true;
    assert_eq!(
        tooltip(&i),
        "Retaskable · Production: connected · Local: waiting: WXYZ-2345 · Paused"
    );
    i.backlog = Some(BacklogWait {
        host: "store.example".into(),
        link_page: None,
        unlinked: false,
    });
    assert_eq!(
        tooltip(&i),
        "Retaskable · Production: connected · Local: waiting: WXYZ-2345 · Paused · 1 waiting for you"
    );
}

#[test]
fn tooltip_with_nothing_linked_names_the_first() {
    let i = input(vec![
        cloud("Staging", LinkState::NotLinked),
        cloud("Production", LinkState::NotLinked),
    ]);
    assert_eq!(tooltip(&i), "Retaskable · Staging: not linked");
    let mut i = input(vec![]);
    i.backlog = Some(BacklogWait {
        host: "store.example".into(),
        link_page: None,
        unlinked: false,
    });
    assert_eq!(tooltip(&i), "Retaskable · 1 waiting for you");
}

#[test]
fn status_line_variants() {
    let mut i = input(vec![]);
    assert_eq!(status_line(&i), "Retaskable · idle");
    i.sessions = 1;
    assert_eq!(status_line(&i), "Retaskable · working on 1 thing");
    i.sessions = 2;
    assert_eq!(status_line(&i), "Retaskable · working on 2 things");
    i.sessions = 0;
    i.all_paused = true;
    assert_eq!(status_line(&i), "Retaskable · paused");
    i.has_project = false;
    assert_eq!(status_line(&i), "Retaskable · no project set up yet");
    i.sessions = 2;
    assert_eq!(status_line(&i), "Retaskable · no project set up yet");
}

#[test]
fn quitting_and_restarting_come_first() {
    let mut i = input(vec![]);
    i.exit = Exit::QuittingWhenIdle;
    assert_eq!(status_line(&i), "Retaskable · quitting when idle");
    i.sessions = 2;
    assert_eq!(status_line(&i), "Retaskable · quitting when idle (2 things)");
    i.exit = Exit::RestartingForNewCode;
    assert_eq!(status_line(&i), "Retaskable · restarting for new code");
    i.has_project = false;
    i.exit = Exit::QuittingWhenIdle;
    assert_eq!(status_line(&i), "Retaskable · quitting when idle (2 things)");
}

#[test]
fn restarted_ends_the_line_for_ten_minutes() {
    let mut i = input(vec![]);
    let at = |secs| Exit::Restarted {
        at: "14:05".into(),
        ago: Duration::from_secs(secs),
    };
    i.exit = at(599);
    assert_eq!(status_line(&i), "Retaskable · idle · restarted at 14:05");
    i.sessions = 2;
    assert_eq!(status_line(&i), "Retaskable · working on 2 things · restarted at 14:05");
    i.sessions = 0;
    i.all_paused = true;
    assert_eq!(status_line(&i), "Retaskable · paused · restarted at 14:05");
    i.exit = at(600);
    assert_eq!(status_line(&i), "Retaskable · paused");
}

#[test]
fn computer_line_with_and_without_tags() {
    let mut i = input(vec![]);
    assert_eq!(computer_line(&i), "jcnash-pc4 · tags: none");
    i.tags = vec!["windows".into(), "gpu".into(), "display".into()];
    assert_eq!(computer_line(&i), "jcnash-pc4 · tags: windows, gpu, display");
}

#[test]
fn computer_line_is_cut_to_a_menu_title() {
    let mut i = input(vec![]);
    i.tags = vec!["x".repeat(100)];
    let line = computer_line(&i);
    assert_eq!(line.chars().count(), 70);
    assert!(line.ends_with('…'));
}

#[test]
fn a_sign_in_says_so_after_quitting_and_restarting_and_before_the_rest() {
    let mut i = input(vec![]);
    i.signing_in = Some("GitHub".into());
    i.sessions = 2;
    assert_eq!(status_line(&i), "Retaskable · signing in to GitHub");
    i.has_project = false;
    assert_eq!(status_line(&i), "Retaskable · signing in to GitHub");
    i.exit = Exit::RestartingForNewCode;
    assert_eq!(status_line(&i), "Retaskable · restarting for new code");
    i.exit = Exit::QuittingWhenIdle;
    assert_eq!(status_line(&i), "Retaskable · quitting when idle (2 things)");
}

#[test]
fn a_store_that_has_failed_for_five_minutes_needs_attention_and_a_blip_does_not() {
    let cutoff = "2026-12-12T10:00:00Z";
    assert_eq!(attention([("2026-12-12T10:00:01Z", "late")], cutoff), None);
    assert_eq!(attention([], cutoff), None);
    // The oldest streak is the one named, and a long message is cut to a menu line.
    let long = "x".repeat(200);
    let said = attention(
        [
            ("2026-12-12T09:30:00Z", "older"),
            ("2026-12-12T09:00:00Z", long.as_str()),
        ],
        cutoff,
    )
    .unwrap();
    assert!(said.chars().count() <= 60 && said.starts_with("xxx"));
    assert_eq!(
        attention([("2026-12-12T09:30:00Z", "older")], cutoff).as_deref(),
        Some("older")
    );
}

#[test]
fn attention_turns_the_icon_offline_and_shows_in_the_tooltip_and_status_line() {
    let mut i = input(vec![cloud("Production", LinkState::Connected)]);
    assert_eq!(icon_state(&i), IconState::Connected);
    i.attention = Some("Can't reach the shared backlog right now".into());
    assert_eq!(icon_state(&i), IconState::Offline);
    assert!(tooltip(&i).ends_with("Needs attention"));
    assert_eq!(
        status_line(&i),
        "Retaskable · needs attention: Can't reach the shared backlog right now"
    );
}

#[test]
fn a_timed_pause_says_when_work_comes_back() {
    let mut i = input(vec![]);
    i.all_paused = true;
    i.resumes_in = Some(Duration::from_secs(42 * 60 - 10));
    assert_eq!(status_line(&i), "Retaskable · paused · back in 42 min");
    i.resumes_in = Some(Duration::from_secs(3600));
    assert_eq!(status_line(&i), "Retaskable · paused · back in 1 h");
    assert_eq!(duration_words(Duration::from_secs(3900)), "1 h 5 min");
    assert_eq!(duration_words(Duration::ZERO), "1 min");
}

#[test]
fn the_spend_line_shows_today_and_the_limit_when_there_is_one() {
    let mut i = input(vec![]);
    assert_eq!(spend_line(&i), None);
    i.spend = Some(Spend {
        today_cents: 0,
        daily_cents: 0,
    });
    assert_eq!(spend_line(&i), None);
    i.spend = Some(Spend {
        today_cents: 370,
        daily_cents: 1000,
    });
    assert_eq!(spend_line(&i).as_deref(), Some("Today: $3.70 of $10"));
    i.spend = Some(Spend {
        today_cents: 5,
        daily_cents: 750,
    });
    assert_eq!(spend_line(&i).as_deref(), Some("Today: $0.05 of $7.5"));
    i.spend = Some(Spend {
        today_cents: 1234,
        daily_cents: 0,
    });
    assert_eq!(spend_line(&i).as_deref(), Some("Today: $12.34"));
}

#[test]
fn the_account_line_says_who_and_where_or_why_not() {
    let mut i = input(vec![cloud("Production", LinkState::Connected)]);
    assert_eq!(account_line(&i), None, "a checkout has no account line");
    i.is_release = true;
    assert_eq!(account_line(&i).as_deref(), Some("Signed in · jcnash-pc4"));
    i.org = Some("Retaskable".into());
    assert_eq!(account_line(&i).as_deref(), Some("Signed in · Retaskable · jcnash-pc4"));
    i.clouds[0].link = LinkState::Offline;
    assert!(account_line(&i).unwrap().starts_with("Signed in"));
    i.clouds[0].link = LinkState::NotLinked;
    assert_eq!(account_line(&i).as_deref(), Some("Not signed in"));
    i.clouds[0].link = LinkState::UnlinkedOnTheWebsite;
    assert_eq!(account_line(&i).as_deref(), Some("Sign-in expired"));
    i.clouds[0].link = waiting();
    assert_eq!(
        account_line(&i).as_deref(),
        Some("Waiting for you to approve the sign-in")
    );
}
