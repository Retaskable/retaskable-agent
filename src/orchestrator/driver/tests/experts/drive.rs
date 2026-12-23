//! Direct Drive tickets (`driver/experts/drive.rs`): each turn a run of the ticket's piece, moved on by itself.
use super::*;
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
    assert_eq!(modes(&x), [Mode::Drive, Mode::Review]);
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
async fn a_message_to_a_change_being_merged_waits_and_one_to_a_finished_ticket_is_given_back() {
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
    *x.st.take_refused.lock().unwrap() = Some("drive-fix-it isn't a Direct Drive ticket");
    x.until("the session's end", |x| x.expert(TICKET).is_none()).await;
    assert_eq!((x.host.parks.lock().unwrap().len(), x.lane_of(TICKET)), (1, None));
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
