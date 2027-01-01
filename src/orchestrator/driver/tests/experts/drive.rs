//! Direct Drive tickets (`driver/experts/drive.rs`): each turn a run of the ticket's piece, moved on by itself.
use super::*;
use crate::backlog::runs::RunKind;
use crate::expert::{Mode, Verdict};

const TICKET: &str = "drive-fix-it";

async fn drive() -> Ex {
    let mut x = ex().await;
    x.rig.machine.projects[0].experts.beat_every = Duration::ZERO;
    x
}

fn begin(x: &Ex, id: &str, request: &str, engine: crate::engines::EngineId) {
    let action = ExpertAction::Drive {
        request: request.into(),
        engine,
        model: None,
        source_root: false,
        viewer_age: None,
    };
    x.send(id, "ada", action);
}

/// Each run's end as the store heard it.
fn ends(x: &Ex) -> Vec<(String, Value)> {
    (x.st.args("run_done").into_iter())
        .map(|a| (a["outcome"].as_str().unwrap_or("").to_string(), a["result"].clone()))
        .collect()
}

fn outcomes(x: &Ex) -> Vec<String> {
    ends(x).into_iter().map(|(o, _)| o).collect()
}

fn modes(x: &Ex) -> Vec<Mode> {
    x.jobs().iter().map(|j| j.mode).collect()
}

fn unchanged() -> Ready {
    Ready::default()
}

/// "Fix it" started on Claude and its run ended.
async fn sent(x: &mut Ex) {
    begin(x, "s1", "Fix it", crate::engines::EngineId::Claude);
    let a = x.answer("s1").await;
    assert_eq!(
        (a["type"].as_str(), a["answer"]["itemId"].as_str()),
        (Some("ack"), Some(TICKET)),
        "{a}"
    );
    x.until("its run's end", |x| !ends(x).is_empty()).await;
}

#[tokio::test]
async fn a_turn_with_changes_is_reviewed_by_its_own_session_and_opened_with_nobody_pressing_anything() {
    let mut x = drive().await;
    sent(&mut x).await;
    let start = &x.st.args("drive_start")[0];
    assert_eq!(
        (&start["startedBy"], &start["engine"], &start["item"]["id"]),
        (&json!("ada"), &json!("claude"), &json!(TICKET))
    );
    assert!(
        start.get("viewerAge").is_none(),
        "an adult's start says nothing of an age"
    );
    assert_eq!(modes(&x), [Mode::Drive, Mode::Review]);
    assert!(x.jobs().iter().all(|j| j.viewer_age.is_none()));
    let review = &x.jobs()[1];
    assert_eq!(review.session_id.as_deref(), Some("sess-1"), "the same session reviews");
    assert!(
        review.message.contains("...HEAD`") && review.message.contains("tests: passed"),
        "{}",
        review.message
    );
    let (outcome, result) = &ends(&x)[0];
    assert_eq!(outcome, "pr_opened");
    assert_eq!(
        (&result["prNumber"], &result["head"], &result["approved"]),
        (&json!(9), &json!("a".repeat(40)), &json!("a".repeat(40)))
    );
    assert_eq!(result["branch"], "retaskable/drive-fix-it-fix-it");
    // No lease anywhere: neither beaten nor given back.
    assert_eq!(
        (x.st.count("add"), x.st.count("report"), x.st.count("release")),
        (0, 0, 0)
    );
}

#[tokio::test]
async fn what_the_review_or_the_checks_find_goes_back_to_the_session_first() {
    let mut x = drive().await;
    x.host
        .verdicts
        .lock()
        .unwrap()
        .push_back(Verdict::Fix("- `a.rs:3`: off by one".into()));
    let failing = Ready {
        failures: Some("`tests` failed: boom".into()),
        changed: true,
        ..Default::default()
    };
    x.host.ready.lock().unwrap().push_back(failing);
    sent(&mut x).await;
    assert_eq!(
        modes(&x),
        [Mode::Drive, Mode::Drive, Mode::Review, Mode::Drive, Mode::Review]
    );
    let jobs = x.jobs();
    assert!(jobs[1].message.contains("boom"));
    assert!(jobs[3].message.contains("off by one"));
    assert_eq!(outcomes(&x), ["pr_opened"]);
}

#[tokio::test]
async fn after_three_rounds_it_is_stuck_and_nothing_is_opened() {
    let mut x = drive().await;
    for _ in 0..4 {
        x.host
            .verdicts
            .lock()
            .unwrap()
            .push_back(Verdict::Fix("still wrong".into()));
    }
    sent(&mut x).await;
    assert_eq!(outcomes(&x), ["stuck"]);
    assert!(x.host.shipped.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_question_and_being_stuck_stop_it_and_a_message_sets_it_going() {
    let mut x = drive().await;
    *x.host.question.lock().unwrap() = Some(Question {
        question: "Which page?".into(),
        options: vec![],
    });
    sent(&mut x).await;
    assert_eq!(ends(&x), [("questions".to_string(), json!({ "what": "Which page?" }))]);
    assert_eq!(x.detail(TICKET).as_deref(), Some("expert_asking"));
    *x.host.stuck.lock().unwrap() = Some("No database here".into());
    x.say("m1", TICKET, "The home page", false);
    x.until("the second end", |x| ends(x).len() == 2).await;
    assert_eq!(
        ends(&x)[1],
        ("stuck".to_string(), json!({ "what": "No database here" }))
    );
    x.say("m2", TICKET, "Use the mock", false);
    x.until("the third end", |x| ends(x).len() == 3).await;
    assert_eq!(outcomes(&x)[2], "pr_opened");
    assert!(x.st.args("drive_take").iter().filter(|a| a["said"] == true).count() == 2);
}

#[tokio::test]
async fn a_turn_that_changed_nothing_rests() {
    let mut x = drive().await;
    x.host.ready.lock().unwrap().push_back(unchanged());
    sent(&mut x).await;
    assert_eq!(
        (outcomes(&x), modes(&x)),
        (vec!["rested".to_string()], vec![Mode::Drive])
    );
}

#[tokio::test]
async fn failed_checks_on_the_open_change_come_back_to_the_same_session() {
    let mut x = drive().await;
    sent(&mut x).await;
    *x.st.due.lock().unwrap() = Some("CI: test_home failed".into());
    x.until("the fix", |x| ends(x).len() == 2).await;
    let fix = &x.jobs()[2];
    assert!(fix.message.contains("test_home failed"));
    assert_eq!((fix.session_id.as_deref(), fix.said.is_none()), (Some("sess-1"), true));
    assert_eq!(
        x.host.since.lock().unwrap()[1],
        Some("a".repeat(40)),
        "only a new head is a change"
    );
    // A fix that changes nothing would go round for ever.
    x.host.ready.lock().unwrap().push_back(unchanged());
    *x.st.due.lock().unwrap() = Some("CI: test_home failed".into());
    x.until("the second fix", |x| ends(x).len() == 3).await;
    assert_eq!(outcomes(&x)[2], "stuck");
}

#[tokio::test]
async fn a_message_sent_while_it_works_is_read_before_anything_is_opened() {
    let mut x = drive().await;
    x.host.hold.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Fix it", crate::engines::EngineId::Pi);
    x.answer("s1").await;
    x.until("the first turn", |x| x.jobs().len() == 1).await;
    x.say("m1", TICKET, "and the footer", false);
    x.answer("m1").await;
    x.host.hold.store(false, Ordering::SeqCst);
    x.host.go.notify_one();
    x.until("its run's end", |x| !ends(x).is_empty()).await;
    assert_eq!(modes(&x), [Mode::Drive, Mode::Drive, Mode::Review]);
    let jobs = x.jobs();
    assert!(jobs[1].message.contains("and the footer"));
    // Pi keeps no session, so its review is told the conversation.
    assert!(
        jobs[2].session_id.is_none()
            && jobs[2].message.contains("Fix it")
            && jobs[2].message.contains("What to do now")
    );
    assert_eq!(
        x.st.args("drive_take").iter().filter(|a| a["said"] == true).count(),
        0,
        "one run throughout"
    );
}

#[tokio::test]
async fn a_message_cancelled_before_it_was_read_doesnt_leave_the_ticket_hanging() {
    let mut x = drive().await;
    x.host.hold.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Fix it", crate::engines::EngineId::Claude);
    x.answer("s1").await;
    x.until("the first turn", |x| x.jobs().len() == 1).await;
    x.say("m1", TICKET, "and the footer", false);
    x.answer("m1").await;
    let id =
        x.st.rows
            .lock()
            .unwrap()
            .iter()
            .find(|r| r["text"] == "and the footer")
            .unwrap()["id"]
            .clone();
    x.st.cancel(id.as_str().unwrap());
    x.host.hold.store(false, Ordering::SeqCst);
    x.host.go.notify_one();
    x.until("its run's end", |x| !ends(x).is_empty()).await;
    assert_eq!(
        (outcomes(&x), modes(&x)),
        (vec!["pr_opened".to_string()], vec![Mode::Drive, Mode::Review])
    );
}

#[tokio::test]
async fn an_end_the_store_did_not_hear_is_told_again() {
    let mut x = drive().await;
    x.st.done_down.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Fix it", crate::engines::EngineId::Claude);
    x.until("the first try", |x| x.st.count("run_done") == 1).await;
    x.quiet().await;
    x.st.done_down.store(false, Ordering::SeqCst);
    assert_eq!(x.host.shipped.lock().unwrap().len(), 1);
    tokio::time::sleep(Duration::from_secs(5)).await;
    x.until("the second try", |x| x.st.count("run_done") == 2).await;
    x.quiet().await;
    assert_eq!((x.st.count("run_done"), x.host.shipped.lock().unwrap().len()), (2, 1));
}

fn told(x: &Ex, words: &str) -> usize {
    let notes = x.st.args("piece_note");
    notes
        .iter()
        .filter(|a| a["note"].as_str().is_some_and(|n| n.contains(words)))
        .count()
}

#[tokio::test]
async fn each_message_to_a_change_being_merged_waits_once_and_one_to_a_finished_ticket_is_given_back() {
    let mut x = drive().await;
    sent(&mut x).await;
    *x.st.take_refused.lock().unwrap() = Some("drive-fix-it is being merged");
    x.say("m1", TICKET, "wait", false);
    x.until("the note", |x| told(x, "waits") == 1).await;
    x.quiet().await;
    assert_eq!(
        (told(&x, "waits"), x.jobs().len(), x.st.rows.lock().unwrap().len()),
        (1, 2, 1)
    );
    // Another message meanwhile is told too, once.
    x.say("m2", TICKET, "and this", false);
    x.until("the second note", |x| told(x, "waits") == 2).await;
    x.quiet().await;
    assert_eq!(told(&x, "waits"), 2);
    // It merged: the session lets its lane go, and nothing is deleted on the host.
    *x.st.take_refused.lock().unwrap() = Some("drive-fix-it is finished. Start another session from it.");
    x.until("the session's end", |x| x.expert(TICKET).is_none()).await;
    assert_eq!((told(&x, "wasn't sent"), x.lane_of(TICKET)), (1, None));
    assert!(x.host.discards.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_ticket_handed_over_pushes_its_work_and_goes() {
    let mut x = drive().await;
    sent(&mut x).await;
    // The store's row no longer says whose session it is.
    *x.st.saved.lock().unwrap() =
        vec![json!({ "id": TICKET, "title": "Fix it", "status": "building", "rank": 1, "pieces": [{ "n": 1 }] })];
    x.until("the session's end", |x| x.expert(TICKET).is_none()).await;
    assert_eq!((x.host.parks.lock().unwrap().len(), x.lane_of(TICKET)), (1, None));
}

#[tokio::test]
async fn a_ticket_moved_away_pushes_its_work_and_goes_leaving_its_queue_rows() {
    let mut x = drive().await;
    sent(&mut x).await;
    x.say("m1", TICKET, "and the tests", false);
    x.until("its turn", |x| x.jobs().len() >= 2).await;
    x.until("its run's end", |x| ends(x).len() >= 2).await;
    // The store's row names another computer.
    *x.st.saved.lock().unwrap() = vec![
        json!({ "id": TICKET, "title": "Fix it", "status": "building", "rank": 1, "pieces": [{ "n": 1 }], "directDrive": { "startedBy": "ada", "machine": "laptop", "engine": "claude" } }),
    ];
    x.until("the session's end", |x| x.expert(TICKET).is_none()).await;
    assert_eq!((x.host.parks.lock().unwrap().len(), x.lane_of(TICKET)), (1, None));
    assert!(
        x.st.args("expert_queue_clear").is_empty(),
        "the queue rows are the other computer's now"
    );
    assert_eq!(x.st.args("drive_let_go"), [json!({ "id": TICKET })]);
}

#[tokio::test]
async fn a_ticket_moved_here_is_taken_in_on_the_engine_the_store_names_without_a_message() {
    let mut x = drive().await;
    x.quiet().await;
    assert!(x.expert(TICKET).is_none());
    let machine = x.rig.machine.links.machine.clone();
    *x.st.saved.lock().unwrap() = vec![
        json!({ "id": TICKET, "title": "Fix it", "status": "building", "rank": 1, "pieces": [{ "n": 1, "prUrl": "u", "headSha": "c0ffee" }], "directDrive": { "startedBy": "ada", "machine": machine, "engine": "pi", "model": "big" } }),
    ];
    x.until("it is had again", |x| x.expert(TICKET).is_some()).await;
    x.say("m1", TICKET, "go on", false);
    x.until("its run's end", |x| !ends(x).is_empty()).await;
    let job = &x.jobs()[0];
    assert_eq!(
        (job.engine, job.model.as_deref(), job.from_branch),
        (crate::engines::EngineId::Pi, Some("big"), true)
    );
    assert!(job.message.contains("go on"));
    assert_eq!(x.host.since.lock().unwrap()[0].as_deref(), Some("c0ffee"));
}

#[tokio::test]
async fn stop_ends_the_run_and_a_message_sets_it_going_again() {
    let mut x = drive().await;
    x.host.hold.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Fix it", crate::engines::EngineId::Claude);
    x.answer("s1").await;
    x.until("the first turn", |x| x.jobs().len() == 1).await;
    x.send("t1", "ada", ExpertAction::Stop { item: TICKET.into() });
    x.until("the cut", |x| !ends(x).is_empty()).await;
    *x.st.due.lock().unwrap() = Some("CI: boom".into());
    x.quiet().await;
    assert_eq!((outcomes(&x), x.jobs().len()), (vec!["interrupted".to_string()], 1));
    x.host.hold.store(false, Ordering::SeqCst);
    x.say("m1", TICKET, "go on", false);
    x.until("its run's end", |x| ends(x).len() == 2).await;
    assert_eq!(outcomes(&x)[1], "pr_opened");
    assert!(
        x.jobs()[1].message.contains("CI: boom"),
        "what the change still needs isn't lost"
    );
}

#[tokio::test]
async fn a_turn_cut_by_the_usage_limit_goes_on_by_itself() {
    let mut x = drive().await;
    x.rig.machine.projects[0].experts.limit_floor = Some(Duration::ZERO);
    x.host.limited.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Fix it", crate::engines::EngineId::Claude);
    x.until("the limit", |x| outcomes(x).first().is_some_and(|o| o == "interrupted"))
        .await;
    x.host.limited.store(false, Ordering::SeqCst);
    x.until("the change", |x| outcomes(x).last().is_some_and(|o| o == "pr_opened"))
        .await;
}

#[tokio::test]
async fn a_run_the_store_ended_is_cut_and_its_end_is_not_told() {
    let mut x = drive().await;
    x.host.hold.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Fix it", crate::engines::EngineId::Claude);
    x.answer("s1").await;
    x.st.stops.store(true, Ordering::SeqCst);
    x.until("the cut", |x| x.detail(TICKET).as_deref() == Some("expert_idle"))
        .await;
    assert!(ends(&x).is_empty());
}

#[tokio::test]
async fn drop_skips_it_and_only_its_person_may() {
    let mut x = drive().await;
    sent(&mut x).await;
    x.send(
        "d0",
        "bob",
        ExpertAction::End {
            item: TICKET.into(),
            outcome: "discard".into(),
        },
    );
    assert_eq!(x.answer("d0").await["type"], "nack");
    x.end("d1", TICKET, "park");
    assert_eq!(x.answer("d1").await["type"], "nack");
    x.end("d2", TICKET, "discard");
    assert_eq!(x.answer("d2").await["type"], "ack");
    assert_eq!(
        (x.st.count("skip"), x.st.count("release"), x.lane_of(TICKET)),
        (1, 0, None)
    );
    assert_eq!(x.host.discards.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_turn_a_restart_cut_off_goes_on_with_what_it_was_about() {
    let mut x = drive().await;
    let dir = tempfile::tempdir().unwrap();
    x.rig.machine.projects[0].data_dir = Some(dir.path().to_path_buf());
    x.host.hold.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Fix it, all of it", crate::engines::EngineId::Claude);
    x.answer("s1").await;
    x.until("the first turn", |x| x.jobs().len() == 1).await;
    let id = x.st.args("drive_start")[0]["item"]["id"].as_str().unwrap().to_string();
    let machine = x.rig.machine.links.machine.clone();
    *x.st.saved.lock().unwrap() = vec![
        json!({ "id": id, "title": "Fix it", "status": "building", "rank": 1, "directDrive": { "startedBy": "ada", "agentId": "a", "machine": machine } }),
    ];
    x.st.rows.lock().unwrap().clear();
    // The restart: the sessions held in memory are gone.
    x.rig.machine.projects[0].experts = Default::default();
    x.rig.machine.projects[0].experts.beat_every = Duration::ZERO;
    x.host.hold.store(false, Ordering::SeqCst);
    x.until("its run's end", |x| !ends(x).is_empty()).await;
    assert!(x.jobs()[1].message.contains("Fix it, all of it") && x.jobs()[1].from_branch);
    assert_eq!(outcomes(&x), ["pr_opened"]);
    // Nothing was going on when it restarted again: nothing goes on.
    let kept = std::fs::read_to_string(
        crate::paths::project_dir(dir.path(), "p0")
            .join("drives")
            .join(format!("{id}.json")),
    )
    .unwrap();
    assert!(!kept.contains("doing"), "{kept}");
}

#[tokio::test]
async fn a_restart_has_its_own_tickets_again_and_takes_a_fix_that_is_due() {
    let mut x = drive().await;
    let machine = x.rig.machine.links.machine.clone();
    let saved = |id: &str, on: &str, status: &str| json!({ "id": id, "title": "Fix it", "status": status, "rank": 1, "pieces": [{ "n": 1, "prUrl": "u", "headSha": "c0ffee" }], "directDrive": { "startedBy": "ada", "agentId": "a", "machine": on } });
    *x.st.saved.lock().unwrap() = vec![
        saved(TICKET, &machine, "building"),
        saved("drive-elsewhere", "another-pc", "building"),
        saved("drive-merged", &machine, "on_main"),
    ];
    *x.st.due.lock().unwrap() = Some("CI: boom".into());
    x.until("the fix", |x| !ends(x).is_empty()).await;
    assert!(x.jobs()[0].from_branch && x.jobs()[0].message.contains("CI: boom"));
    assert_eq!(
        x.host.since.lock().unwrap()[0].as_deref(),
        Some("c0ffee"),
        "the open commit is known again"
    );
    assert!(x.expert("drive-elsewhere").is_none() && x.expert("drive-merged").is_none());
}

/// A computer that takes only sessions, whose change is open; what was started by a run starter is kept.
async fn held_and_sent() -> (Ex, Arc<Mutex<Vec<(RunKind, String)>>>) {
    struct Kept(Arc<Mutex<Vec<(RunKind, String)>>>);
    impl RunStarter for Kept {
        fn kinds(&self) -> Vec<RunKind> {
            vec![RunKind::Watch, RunKind::Merge]
        }
        fn start(&self, r: RunRequest) -> Result<(), String> {
            self.0.lock().unwrap().push((r.kind, r.token));
            Ok(())
        }
    }
    let mut x = drive().await;
    x.rig.go_runs();
    let started: Arc<Mutex<Vec<_>>> = Arc::default();
    x.rig.machine.run_starters =
        crate::orchestrator::driver::run_starters::RunStarters(vec![Arc::new(Kept(started.clone()))]);
    x.rig.machine.links.expert_only = crate::expert_only::LiveExpertOnly::from(true);
    begin(&x, "s1", "Fix it", crate::engines::EngineId::Claude);
    until_runs(&mut x, "its run's end", |x| !ends(x).is_empty()).await;
    (x, started)
}

async fn until_runs(x: &mut Ex, what: &str, ok: impl Fn(&Ex) -> bool) {
    for _ in 0..300 {
        x.rig.runs_pass().await;
        x.drain();
        if ok(x) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

fn turn_for(item: &str) -> Value {
    json!({ "turn": { "token": "turn-1", "leaseMs": 90_000, "entry": { "item": item, "piece": "1" },
        "taken": { "token": "turn-1", "kind": "merge", "item": { "id": item, "title": "Fix it" }, "piece": { "id": format!("{item}#1"), "n": 1, "title": "Fix it", "prNumber": 9 } } } })
}

#[tokio::test]
async fn a_computer_that_takes_only_sessions_watches_and_merges_its_own_tickets_and_nothing_else() {
    let (mut x, started) = held_and_sent().await;
    x.rig.runs_quiet().await;
    assert_eq!(
        (x.st.count("run_take"), x.st.count("merge_next")),
        (0, 0),
        "nothing is asked for until something is due"
    );
    *x.st.piece.lock().unwrap() = Some(json!({ "state": "in_ci" }));
    until_runs(&mut x, "its watch", |_| !started.lock().unwrap().is_empty()).await;
    x.rig.runs_quiet().await;
    let asked = x.st.args("run_take");
    assert_eq!(asked.len(), 1, "a watch taken isn't asked for again");
    assert!(asked[0]["piece"] == "drive-fix-it#1" && asked[0].get("kinds").is_none());
    *x.st.turn.lock().unwrap() = Some(turn_for(TICKET));
    *x.st.piece.lock().unwrap() = Some(json!({ "state": "ready", "next": { "kind": "merge" } }));
    until_runs(&mut x, "its merge", |_| started.lock().unwrap().len() == 2).await;
    assert_eq!(
        *started.lock().unwrap(),
        [
            (RunKind::Watch, "watch-1".to_string()),
            (RunKind::Merge, "turn-1".to_string())
        ]
    );
}

#[tokio::test]
async fn a_turn_for_someone_elses_change_is_given_back() {
    let (mut x, started) = held_and_sent().await;
    *x.st.turn.lock().unwrap() = Some(turn_for("other"));
    *x.st.piece.lock().unwrap() = Some(json!({ "state": "ready", "next": { "kind": "merge" } }));
    until_runs(&mut x, "the turn back", |x| x.st.count("merge_result") == 1).await;
    x.rig.runs_quiet().await;
    assert_eq!(x.st.args("merge_result")[0]["outcome"], "released");
    assert_eq!(
        (x.st.count("merge_next"), started.lock().unwrap().len()),
        (1, 0),
        "not asked again at once"
    );
}

#[tokio::test]
async fn a_merged_ticket_lets_its_session_go_with_nobody_writing_to_it() {
    let mut x = drive().await;
    sent(&mut x).await;
    x.quiet().await;
    assert!(
        x.expert(TICKET).is_some(),
        "an answer that doesn't name it ends nothing"
    );
    *x.st.saved.lock().unwrap() = vec![
        json!({ "id": TICKET, "title": "Fix it", "status": "on_main", "rank": 1, "pieces": [{ "n": 1, "state": "merged" }], "directDrive": { "startedBy": "ada" } }),
    ];
    x.until("the session's end", |x| x.expert(TICKET).is_none()).await;
    assert_eq!(x.lane_of(TICKET), None);
    assert!(x.host.discards.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_turn_that_breaks_off_is_tried_once_more_and_told_why() {
    let mut x = drive().await;
    x.host.breaks.store(1, Ordering::SeqCst);
    sent(&mut x).await;
    assert_eq!(
        (outcomes(&x), modes(&x)),
        (
            vec!["pr_opened".to_string()],
            vec![Mode::Drive, Mode::Drive, Mode::Review]
        )
    );
    let again = &x.jobs()[1].message;
    assert!(again.contains("no result") && again.contains("Fix it"), "{again}");
    // Twice in a row is for its person.
    x.host.breaks.store(2, Ordering::SeqCst);
    x.say("m1", TICKET, "and the footer", false);
    x.until("the second end", |x| ends(x).len() == 2).await;
    assert_eq!((outcomes(&x)[1].as_str(), x.jobs().len()), ("stuck", 5));
}

#[tokio::test]
async fn a_review_that_breaks_off_is_a_review_again() {
    let mut x = drive().await;
    x.host.hold.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Fix it", crate::engines::EngineId::Claude);
    x.answer("s1").await;
    x.until("the first turn", |x| x.jobs().len() == 1).await;
    x.host.hold.store(false, Ordering::SeqCst);
    x.host.go.notify_one();
    x.until("the first turn's end", |x| {
        x.detail(TICKET).as_deref() != Some("expert_running")
    })
    .await;
    x.host.breaks.store(1, Ordering::SeqCst);
    x.until("its run's end", |x| !ends(x).is_empty()).await;
    assert_eq!(modes(&x), [Mode::Drive, Mode::Review, Mode::Review]);
    assert_eq!(outcomes(&x), ["pr_opened"]);
}

#[tokio::test]
async fn stop_takes_an_open_change_back_and_a_go_on_sends_it_as_it_is() {
    let mut x = drive().await;
    sent(&mut x).await;
    x.send("t1", "ada", ExpertAction::Stop { item: TICKET.into() });
    assert_eq!(x.answer("t1").await["type"], "ack");
    assert_eq!(outcomes(&x), ["pr_opened", "interrupted"]);
    assert_eq!(told(&x, "Stopped"), 1);
    x.quiet().await;
    assert_eq!(x.jobs().len(), 2, "nothing goes on by itself");
    // A question about it changes nothing, and it goes on waiting.
    x.host.ready.lock().unwrap().push_back(unchanged());
    x.say("m1", TICKET, "What did you change?", false);
    x.until("the answer", |x| ends(x).len() == 3).await;
    x.host.ready.lock().unwrap().push_back(unchanged());
    x.host.send_on.store(true, Ordering::SeqCst);
    x.say("m2", TICKET, "OK, merge it", false);
    x.until("it goes on", |x| ends(x).len() == 4).await;
    assert_eq!(outcomes(&x)[2..], ["rested", "pr_opened"]);
    assert!(!modes(&x)[2..].contains(&Mode::Review), "reviewed already");
}

#[tokio::test]
async fn stop_says_so_when_the_merge_has_begun() {
    let mut x = drive().await;
    sent(&mut x).await;
    *x.st.take_refused.lock().unwrap() = Some("drive-fix-it is being merged");
    x.send("t1", "ada", ExpertAction::Stop { item: TICKET.into() });
    let a = x.answer("t1").await;
    assert!(
        a["type"] == "nack" && a["reason"].as_str().unwrap().contains("being merged"),
        "{a}"
    );
}

/// A child in the owner's care (direct-drive.md section 8): the hub's age goes to the store's ticket and to every turn,
/// the review too, and the store's copy gives it back after a restart.
#[tokio::test]
async fn a_childs_session_carries_their_age_to_the_store_and_every_turn_and_has_it_again_after_a_restart() {
    let mut x = drive().await;
    let dir = tempfile::tempdir().unwrap();
    x.rig.machine.projects[0].data_dir = Some(dir.path().to_path_buf());
    x.send(
        "s1",
        "emma",
        ExpertAction::Drive {
            request: "Make the lobby pink".into(),
            engine: crate::engines::EngineId::Claude,
            model: None,
            source_root: false,
            viewer_age: Some(10),
        },
    );
    let a = x.answer("s1").await;
    assert_eq!(a["type"], "ack", "{a}");
    x.until("its run's end", |x| !ends(x).is_empty()).await;
    let start = &x.st.args("drive_start")[0];
    assert_eq!((&start["startedBy"], &start["viewerAge"]), (&json!("emma"), &json!(10)));
    let id = start["item"]["id"].as_str().unwrap().to_string();
    assert_eq!(modes(&x), [Mode::Drive, Mode::Review]);
    assert!(x.jobs().iter().all(|j| j.viewer_age == Some(10)), "the review turn too");
    // The restart: the sessions held in memory are gone, and the store's copy says whose the ticket is and how old they are.
    let machine = x.rig.machine.links.machine.clone();
    *x.st.saved.lock().unwrap() = vec![
        json!({ "id": id, "title": "Make the lobby pink", "status": "building", "rank": 1, "directDrive": { "startedBy": "emma", "agentId": "a", "machine": machine, "viewerAge": 10 } }),
    ];
    x.st.rows.lock().unwrap().clear();
    x.rig.machine.projects[0].experts = Default::default();
    x.rig.machine.projects[0].experts.beat_every = Duration::ZERO;
    x.until("it is had again", |x| x.expert(&id).is_some()).await;
    x.quiet().await;
    let before = x.jobs().len();
    x.send(
        "m1",
        "emma",
        ExpertAction::Say {
            item: id.clone(),
            text: "Pinker".into(),
            pictures: vec![],
            now: false,
        },
    );
    assert_eq!(x.answer("m1").await["type"], "ack");
    x.until("the next turn", |x| x.jobs().len() > before).await;
    assert_eq!(x.jobs()[before].viewer_age, Some(10));
}

#[tokio::test]
async fn a_stopped_ticket_stays_stopped_after_a_restart() {
    let mut x = drive().await;
    let dir = tempfile::tempdir().unwrap();
    x.rig.machine.projects[0].data_dir = Some(dir.path().to_path_buf());
    sent(&mut x).await;
    x.send("t1", "ada", ExpertAction::Stop { item: TICKET.into() });
    assert_eq!(x.answer("t1").await["type"], "ack");
    let machine = x.rig.machine.links.machine.clone();
    *x.st.saved.lock().unwrap() = vec![
        json!({ "id": TICKET, "title": "Fix it", "status": "building", "rank": 1, "pieces": [{ "n": 1, "prUrl": "u", "headSha": "c0ffee" }], "directDrive": { "startedBy": "ada", "agentId": "a", "machine": machine } }),
    ];
    *x.st.due.lock().unwrap() = Some("CI: boom".into());
    x.rig.machine.projects[0].experts = Default::default();
    x.rig.machine.projects[0].experts.beat_every = Duration::ZERO;
    x.until("it is had again", |x| x.expert(TICKET).is_some()).await;
    x.quiet().await;
    assert_eq!(x.jobs().len(), 2, "the fix that is due waits for the person");
    x.say("m1", TICKET, "go on", false);
    x.until("its run's end", |x| ends(x).len() == 3).await;
    assert!(x.jobs()[2].message.contains("CI: boom"));
}

#[tokio::test]
async fn a_change_that_cant_be_opened_for_a_moment_is_tried_again_before_it_is_stuck() {
    let mut x = drive().await;
    *x.host.ship_refused.lock().unwrap() = Some("gh pr list failed: error connecting to api.github.com".into());
    begin(&x, "s1", "Fix it", crate::engines::EngineId::Claude);
    x.until("a second try", |x| x.host.shipped.lock().unwrap().len() >= 2)
        .await;
    *x.host.ship_refused.lock().unwrap() = None;
    x.until("its run's end", |x| !ends(x).is_empty()).await;
    assert_eq!(
        (outcomes(&x), told(&x, "trying again")),
        (vec!["pr_opened".to_string()], 1)
    );
    // One that never opens is for its person.
    *x.host.ship_refused.lock().unwrap() = Some("no such repo".into());
    let before = x.host.shipped.lock().unwrap().len();
    x.say("m1", TICKET, "and the footer", false);
    x.until("the second end", |x| ends(x).len() == 2).await;
    assert_eq!(outcomes(&x)[1], "stuck");
    assert_eq!(x.host.shipped.lock().unwrap().len() - before, 5);
}

#[tokio::test]
async fn a_question_keeps_its_answers_when_the_lane_is_freed_and_after_a_restart() {
    let mut x = drive().await;
    let dir = tempfile::tempdir().unwrap();
    x.rig.machine.projects[0].data_dir = Some(dir.path().to_path_buf());
    *x.host.question.lock().unwrap() = Some(Question {
        question: "Which page?".into(),
        options: vec![("Home".into(), None), ("Help".into(), Some("the new one".into()))],
    });
    sent(&mut x).await;
    let asked = |x: &Ex| {
        let e = x.expert(TICKET).unwrap();
        (e["detail"].clone(), e["ask"].clone())
    };
    let before = asked(&x);
    assert_eq!(
        (&before.0, &before.1["options"][1]["label"]),
        (&json!("expert_asking"), &json!("Help"))
    );
    x.rig.machine.projects[0].experts.idle = Duration::ZERO;
    x.until("its lane is freed", |x| x.lane_of(TICKET).is_none()).await;
    assert_eq!(asked(&x), before);

    let machine = x.rig.machine.links.machine.clone();
    *x.st.saved.lock().unwrap() = vec![
        json!({ "id": TICKET, "title": "Fix it", "status": "building", "rank": 1, "directDrive": { "startedBy": "ada", "agentId": "a", "machine": machine } }),
    ];
    x.rig.machine.projects[0].experts = Default::default();
    x.rig.machine.projects[0].experts.beat_every = Duration::ZERO;
    x.until("it is had again", |x| x.expert(TICKET).is_some()).await;
    assert_eq!(asked(&x), before);

    // Answered: it goes on, and asks nothing.
    *x.host.question.lock().unwrap() = None;
    x.say("m1", TICKET, "Help", false);
    x.until("its change is sent", |x| ends(x).len() == 2).await;
    assert_eq!(outcomes(&x), ["questions", "pr_opened"]);
    assert_eq!(asked(&x).1, Value::Null);
}
