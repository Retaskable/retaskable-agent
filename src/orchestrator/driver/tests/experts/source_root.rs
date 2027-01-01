//! Direct Drive in the project's source root ("No session", `place: "source-root"`): no lane, nothing after a turn, one
//! turn there at a time.
use super::*;
use crate::engines::EngineId;
use crate::expert::Mode;

const TICKET: &str = "drive-tidy-up";

async fn rooted() -> Ex {
    let mut x = ex().await;
    x.rig.machine.projects[0].experts.beat_every = Duration::ZERO;
    x
}

fn begin(x: &Ex, id: &str, request: &str, engine: EngineId, source_root: bool) {
    let action = ExpertAction::Drive {
        request: request.into(),
        engine,
        model: None,
        source_root,
        viewer_age: None,
    };
    x.send(id, "ada", action);
}

fn outcomes(x: &Ex) -> Vec<String> {
    (x.st.args("run_done").iter())
        .map(|a| a["outcome"].as_str().unwrap_or("").to_string())
        .collect()
}

/// Nothing of the agent's own reached the folder, the branch or the host.
fn untouched(x: &Ex) {
    assert!(
        x.host.since.lock().unwrap().is_empty(),
        "nothing is committed or checked"
    );
    assert!(x.host.shipped.lock().unwrap().is_empty(), "no change is opened");
    assert!(x.host.parks.lock().unwrap().is_empty(), "nothing is pushed");
    assert!(x.host.discards.lock().unwrap().is_empty(), "nothing is cut or deleted");
    assert!(x.host.reads.lock().unwrap().is_empty(), "its work isn't read");
}

#[tokio::test]
async fn a_turn_takes_no_lane_and_rests_with_nothing_opened_and_the_next_message_goes_on() {
    let mut x = rooted().await;
    x.host.send_on.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Tidy up", EngineId::Claude, true);
    assert_eq!(x.answer("s1").await["answer"]["itemId"], TICKET);
    x.until("its run's end", |x| outcomes(x).len() == 1).await;
    assert_eq!(x.st.args("drive_start")[0]["place"], "source-root");
    x.say("m1", TICKET, "and the docs", false);
    x.until("the second end", |x| outcomes(x).len() == 2).await;
    x.quiet().await;
    assert_eq!(outcomes(&x), ["rested", "rested"]);
    let jobs = x.jobs();
    assert_eq!(jobs.len(), 2);
    for j in &jobs {
        assert_eq!((j.lane, j.prepare, j.mode), (None, false, Mode::SourceRoot));
    }
    assert_eq!(jobs[1].session_id.as_deref(), Some("sess-1"));
    assert_eq!(
        (x.lane_of(TICKET), x.detail(TICKET).as_deref()),
        (None, Some("expert_idle"))
    );
    untouched(&x);
}

#[tokio::test]
async fn stop_idling_and_drop_leave_the_folder_alone() {
    let mut x = rooted().await;
    x.rig.machine.projects[0].experts.idle = Duration::ZERO;
    x.host.hold.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Tidy up", EngineId::Claude, true);
    x.until("the turn", |x| x.jobs().len() == 1).await;
    x.send("t1", "ada", ExpertAction::Stop { item: TICKET.into() });
    x.until("the cut", |x| outcomes(x) == ["interrupted"]).await;
    x.quiet().await;
    untouched(&x);
    x.end("d1", TICKET, "discard");
    assert_eq!(x.answer("d1").await["type"], "ack");
    assert_eq!((x.st.count("skip"), x.expert(TICKET).is_none()), (1, true));
    untouched(&x);
}

#[tokio::test]
async fn two_sessions_take_turns_there_and_one_in_a_lane_runs_beside_them() {
    let mut x = rooted().await;
    x.host.hold.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Tidy up", EngineId::Claude, true);
    x.answer("s1").await;
    x.until("the first turn", |x| x.jobs().len() == 1).await;
    begin(&x, "s2", "Another", EngineId::Claude, true);
    x.answer("s2").await;
    x.quiet().await;
    assert_eq!(x.jobs().len(), 1, "it waits");
    let told = |x: &Ex| {
        let notes = x.st.args("piece_note");
        (notes.iter())
            .filter(|n| n["note"].as_str().is_some_and(|n| n.starts_with("Waiting for another")))
            .count()
    };
    assert_eq!(told(&x), 1, "said once");
    begin(&x, "s3", "In a lane", EngineId::Claude, false);
    x.until("the lane's turn", |x| x.jobs().len() == 2).await;
    assert!(x.jobs()[1].lane.is_some());
    // The first one's person wrote after the second started: the second has waited longer, so it goes first.
    x.host.hold.store(false, Ordering::SeqCst);
    x.send("t1", "ada", ExpertAction::Stop { item: TICKET.into() });
    x.answer("t1").await;
    x.say("m1", TICKET, "go on", false);
    x.until("both there", |x| {
        x.jobs().iter().filter(|j| j.lane.is_none()).count() == 3
    })
    .await;
    let said: Vec<String> = (x.jobs().iter().filter(|j| j.lane.is_none()))
        .filter_map(|j| Some(j.said.clone()?.text))
        .collect();
    assert_eq!(said, ["Tidy up", "Another", "go on"]);
}

#[tokio::test]
async fn a_session_stopped_while_it_waits_ends_its_run() {
    let mut x = rooted().await;
    x.host.hold.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Tidy up", EngineId::Claude, true);
    x.until("the first turn", |x| x.jobs().len() == 1).await;
    begin(&x, "s2", "Another", EngineId::Claude, true);
    x.answer("s2").await;
    let item = "drive-another".to_string();
    x.send("t2", "ada", ExpertAction::Stop { item });
    x.until("its run's end", |x| outcomes(x) == ["interrupted"]).await;
    assert_eq!(x.jobs().len(), 1);
}

#[tokio::test]
async fn a_restart_has_it_again_in_the_source_root_and_carries_its_turn_on() {
    let mut x = rooted().await;
    let dir = tempfile::tempdir().unwrap();
    x.rig.machine.projects[0].data_dir = Some(dir.path().to_path_buf());
    x.host.hold.store(true, Ordering::SeqCst);
    begin(&x, "s1", "Tidy up", EngineId::Claude, true);
    x.until("the first turn", |x| x.jobs().len() == 1).await;
    let machine = x.rig.machine.links.machine.clone();
    *x.st.saved.lock().unwrap() = vec![
        json!({ "id": TICKET, "title": "Tidy up", "status": "building", "rank": 1, "directDrive": { "startedBy": "ada", "agentId": "a", "machine": machine, "place": "source-root" } }),
    ];
    x.st.rows.lock().unwrap().clear();
    x.rig.machine.projects[0].experts = Default::default();
    x.rig.machine.projects[0].experts.beat_every = Duration::ZERO;
    x.host.hold.store(false, Ordering::SeqCst);
    x.until("its run's end", |x| !outcomes(x).is_empty()).await;
    let again = &x.jobs()[1];
    assert_eq!(
        (again.lane, again.from_branch, again.mode),
        (None, false, Mode::SourceRoot)
    );
    assert!(again.message.contains("Tidy up") && again.message.contains("in this folder"));
    assert!(!again.message.contains("on this branch"), "{}", again.message);
    assert_eq!((outcomes(&x), x.lane_of(TICKET)), (vec!["rested".to_string()], None));
    // A fix is never due on it.
    *x.st.due.lock().unwrap() = Some("CI: boom".into());
    x.quiet().await;
    assert_eq!(x.jobs().len(), 2);
    untouched(&x);
}

#[tokio::test]
async fn a_ticket_handed_over_is_let_go_with_nothing_pushed() {
    let mut x = rooted().await;
    begin(&x, "s1", "Tidy up", EngineId::Claude, true);
    x.until("its run's end", |x| outcomes(x).len() == 1).await;
    *x.st.take_refused.lock().unwrap() = Some("drive-tidy-up isn't a Direct Drive ticket");
    x.say("m1", TICKET, "more", false);
    x.until("the session's end", |x| x.expert(TICKET).is_none()).await;
    untouched(&x);
}

#[tokio::test]
async fn cursor_and_helpers_are_refused_there() {
    let mut x = rooted().await;
    begin(&x, "s1", "Tidy up", EngineId::Cursor, true);
    let a = x.answer("s1").await;
    assert!(a["reason"].as_str().is_some_and(|r| r.contains("Cursor")), "{a}");
    assert_eq!(x.st.count("drive_start"), 0);
    begin(&x, "s2", "Tidy up", EngineId::Claude, true);
    x.until("its run's end", |x| outcomes(x).len() == 1).await;
    for lane in [true, false] {
        let id = format!("h{lane}");
        let (item, task) = (TICKET.to_string(), "look".to_string());
        x.send(&id, "ada", ExpertAction::Helper { item, task, lane });
        let a = x.answer(&id).await;
        assert!(a["reason"].as_str().is_some_and(|r| r.contains("source folder")), "{a}");
    }
    assert!(x.host.helper_runs.lock().unwrap().is_empty());
}
