use super::*;

fn run(dir: &Path, env: &Env, projects: &[&str]) -> Vec<String> {
    let projects: Vec<String> = projects.iter().map(|p| p.to_string()).collect();
    apply(dir, env, &projects, |_, _| {})
}

#[test]
fn nothing_is_paused_or_written_unless_the_variable_is_1() {
    let dir = tempfile::tempdir().unwrap();
    for env in [
        Env::empty(),
        Env::from_pairs([(VAR, "0")]),
        Env::from_pairs([(VAR, "true")]),
    ] {
        assert!(run(dir.path(), &env, &["a"]).is_empty());
    }
    assert!(!dir.path().join(FILE).exists());
}

#[test]
fn each_project_starts_paused_once_and_a_later_one_still_does() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([(VAR, "1")]);
    assert_eq!(run(dir.path(), &env, &["a", "b"]), ["a", "b"]);
    // Resumed since, then restarted: the record keeps it from pausing again.
    assert!(run(dir.path(), &env, &["a", "b"]).is_empty());
    // A project linked afterwards is new, so it starts paused; the others stay as they are.
    assert_eq!(run(dir.path(), &env, &["a", "b", "c"]), ["c"]);
}

#[test]
fn a_computer_with_no_project_yet_records_nothing_so_its_first_still_starts_paused() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([(VAR, "1")]);
    assert!(run(dir.path(), &env, &[]).is_empty());
    assert!(!dir.path().join(FILE).exists());
    assert_eq!(run(dir.path(), &env, &["a"]), ["a"]);
}

#[test]
fn the_pause_it_sets_is_the_computers_own_and_reads_as_paused() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::view::PauseState::default();
    let env = Env::from_pairs([(VAR, "1")]);
    apply(dir.path(), &env, &["a".to_string()], |p, why| {
        state.set(p, Some(why.to_string()))
    });
    assert!(state.reason("a").is_some());
    assert!(state.reason("b").is_none());
}

#[test]
fn a_held_project_starts_paused_once_with_the_variable_unset_and_is_not_paused_again_after_a_resume() {
    let dir = tempfile::tempdir().unwrap();
    hold(dir.path(), "new").unwrap();
    assert_eq!(run(dir.path(), &Env::empty(), &["old", "new"]), ["new"]);
    // Resumed since, then restarted: the hold is gone, with the variable set or not.
    assert!(run(dir.path(), &Env::empty(), &["old", "new"]).is_empty());
    assert_eq!(
        run(dir.path(), &Env::from_pairs([(VAR, "1")]), &["old", "new"]),
        ["old"]
    );
}

#[test]
fn a_pause_lasts_across_restarts_until_resumed_and_start_paused_adds_a_project_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("paused.json");
    let env = Env::from_pairs([(VAR, "1")]);
    let ids = vec!["a".to_string()];
    let boot = |ids: &[String]| {
        let state = crate::view::PauseState::persisted(&file);
        apply(dir.path(), &env, ids, |p, why| state.set(p, Some(why.to_string())));
        state
    };
    assert!(boot(&ids).reason("a").is_some(), "first seen: paused");
    // Restarted: still paused, though start_paused no longer pauses it.
    assert!(apply(dir.path(), &env, &ids, |_, _| panic!("paused again")).is_empty());
    let state = boot(&ids);
    assert!(state.reason("a").is_some(), "still paused after a restart");
    state.set("a", None);
    let state = boot(&ids);
    assert!(state.reason("a").is_none(), "resumed stays resumed after a restart");
    // A person's own pause lasts too.
    state.set("a", Some("Paused from the site".into()));
    assert_eq!(
        crate::view::PauseState::persisted(&file).reason("a").as_deref(),
        Some("Paused from the site")
    );
}

#[test]
fn a_held_project_with_the_variable_set_is_paused_once_not_twice() {
    let dir = tempfile::tempdir().unwrap();
    hold(dir.path(), "new").unwrap();
    assert_eq!(run(dir.path(), &Env::from_pairs([(VAR, "1")]), &["new"]), ["new"]);
}

#[test]
fn a_hold_on_a_project_that_is_gone_is_dropped_and_release_takes_one_back() {
    let dir = tempfile::tempdir().unwrap();
    hold(dir.path(), "gone").unwrap();
    hold(dir.path(), "kept").unwrap();
    release(dir.path(), "kept");
    assert!(run(dir.path(), &Env::empty(), &["a"]).is_empty());
    let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
    assert!(!text.contains("gone") && !text.contains("hold"), "{text}");
}

#[test]
fn a_pause_file_that_is_missing_or_garbage_starts_nothing_paused() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("paused.json");
    assert!(crate::view::PauseState::persisted(&file).reason("a").is_none());
    std::fs::write(&file, "not json").unwrap();
    assert!(crate::view::PauseState::persisted(&file).reason("a").is_none());
}

#[test]
fn an_unlinked_project_is_forgotten_by_both_lists_and_the_others_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([(VAR, "1")]);
    run(dir.path(), &env, &["a", "b"]);
    hold(dir.path(), "a").unwrap();
    hold(dir.path(), "c").unwrap();
    forget(dir.path(), "a").unwrap();
    assert_eq!(recorded(dir.path()), ["b"]);
    assert_eq!(held(dir.path()), ["c"]);
    // A project linked again afterwards under the same id starts paused again.
    assert_eq!(run(dir.path(), &env, &["a", "b"]), ["a"]);
    // No file: nothing to forget, nothing written.
    let empty = tempfile::tempdir().unwrap();
    forget(empty.path(), "a").unwrap();
    assert!(!empty.path().join(FILE).exists());
}

#[test]
fn a_project_set_to_the_old_local_engine_is_held_until_an_engine_is_picked() {
    let paused = PauseState::default();
    paused.set("b", Some("lunch".into()));
    let start = |a: bool, b: bool| hold_old_local(&[("a".into(), a), ("b".into(), b), ("c".into(), false)], &paused);
    start(true, true);
    assert_eq!(paused.reason("a").as_deref(), Some(OLD_LOCAL_REASON));
    assert_eq!(paused.reason("b").as_deref(), Some("lunch"), "its own pause stays");
    assert_eq!(paused.reason("c"), None);
    // Resumed with no engine picked: held again at the next start.
    paused.set("a", None);
    start(true, true);
    assert_eq!(paused.reason("a").as_deref(), Some(OLD_LOCAL_REASON));
    start(false, false);
    assert_eq!(
        (paused.reason("a"), paused.reason("b").as_deref()),
        (None, Some("lunch"))
    );
}
