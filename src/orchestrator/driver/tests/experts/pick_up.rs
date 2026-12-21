//! A session this agent forgot (a restart) is had again from the store by the person's next message.
use super::*;
use crate::engines::EngineId;
use crate::env::Env;

/// A session this agent doesn't have: the store's item, free again, and who started it.
async fn forgotten() -> Ex {
    let x = ex().await;
    x.st.saved.lock().unwrap().push(json!({
        "id": ID, "title": "Fix it", "status": "todo", "rank": 1, "expert": "ada", "remaining": "Fix it, all of it"
    }));
    x
}

/// A temp dir holding a stub `name[.exe]`, and an `Env` whose `PATH` is only that dir — enough for
/// `expert::engines::installed` to find it (mirrors `engines::place::tests::stubbed`).
fn stub_engine(name: &str) -> (tempfile::TempDir, Env) {
    let dir = tempfile::tempdir().unwrap();
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    std::fs::write(dir.path().join(file), "").unwrap();
    let path = dir.path().to_string_lossy().into_owned();
    (dir, Env::from_pairs([("PATH", path)]))
}

/// Writes one transcript's meta line (`startedOn`) under a run folder, enough for
/// `transcripts::latest_started_on` to read back.
fn write_transcript(data_dir: &std::path::Path, project: &str, item_id: &str, session: &str, meta: Value) {
    let dir = crate::paths::run_dir(data_dir, project, item_id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{session}.jsonl")), meta.to_string()).unwrap();
}

#[tokio::test]
async fn a_picked_up_session_keeps_the_engine_and_model_its_transcript_started_on() {
    let mut x = forgotten().await;
    let data_dir = tempfile::tempdir().unwrap();
    x.rig.lp(0).data_dir = Some(data_dir.path().to_path_buf());
    let (_stub, env) = stub_engine("cursor-agent");
    x.rig.machine.links.env = env;
    write_transcript(
        data_dir.path(),
        "p0",
        ID,
        "sess-1",
        json!({ "engine": "cursor", "model": "composer-1", "at": 1 }),
    );
    x.say("m1", ID, "commit it", false);
    assert_eq!(x.answer("m1").await["type"], "ack");
    x.until("the turn", |x| !x.jobs().is_empty()).await;
    let j = &x.jobs()[0];
    assert_eq!(j.engine, Some(EngineId::Cursor));
    assert_eq!(j.model.as_deref(), Some("composer-1"));
}

#[tokio::test]
async fn a_picked_up_session_that_never_had_a_pick_carries_its_recorded_default_forward() {
    let mut x = forgotten().await;
    let data_dir = tempfile::tempdir().unwrap();
    x.rig.lp(0).data_dir = Some(data_dir.path().to_path_buf());
    let (_stub, env) = stub_engine("claude");
    x.rig.machine.links.env = env;
    write_transcript(
        data_dir.path(),
        "p0",
        ID,
        "sess-1",
        json!({ "engine": "claude", "model": "sonnet", "at": 1 }),
    );
    x.say("m1", ID, "commit it", false);
    assert_eq!(x.answer("m1").await["type"], "ack");
    x.until("the turn", |x| !x.jobs().is_empty()).await;
    let j = &x.jobs()[0];
    // `an_engine_only_pick_of_claude_runs_the_same_default_an_unpicked_session_runs` (`engine_pick.rs`) is why
    // carrying this forward is "unchanged": it resolves the same way a pick of `None, None` always has.
    assert_eq!(j.engine, Some(EngineId::Claude));
    assert_eq!(j.model.as_deref(), Some("sonnet"));
}

#[tokio::test]
async fn a_picked_up_session_with_no_data_dir_has_nothing_to_read_back_and_stays_unpicked() {
    let mut x = forgotten().await;
    // No `data_dir` at all: the one case every project starts in, before this fix and after it alike.
    x.say("m1", ID, "commit it", false);
    assert_eq!(x.answer("m1").await["type"], "ack");
    x.until("the turn", |x| !x.jobs().is_empty()).await;
    let j = &x.jobs()[0];
    assert_eq!((j.engine, j.model.as_deref()), (None, None));
}

#[tokio::test]
async fn a_pick_whose_engine_this_computer_no_longer_has_falls_back_with_a_line_saying_why() {
    let mut x = forgotten().await;
    let data_dir = tempfile::tempdir().unwrap();
    x.rig.lp(0).data_dir = Some(data_dir.path().to_path_buf());
    // Nothing on `PATH`: Cursor, what the transcript says the session ran on, can't place here any more.
    x.rig.machine.links.env = Env::empty();
    write_transcript(
        data_dir.path(),
        "p0",
        ID,
        "sess-1",
        json!({ "engine": "cursor", "model": "composer-1", "at": 1 }),
    );
    x.say("m1", ID, "commit it", false);
    assert_eq!(x.answer("m1").await["type"], "ack");
    x.until("the turn", |x| !x.jobs().is_empty()).await;
    let j = &x.jobs()[0];
    assert_eq!(
        (j.engine, j.model.as_deref()),
        (None, None),
        "falls back to the default"
    );
    let note = (x.st.args("report").into_iter())
        .find_map(|a| a["note"].as_str().map(str::to_string))
        .expect("a history line explaining the fallback");
    assert!(note.contains("Cursor") && note.contains("default"), "{note}");
}

#[tokio::test]
async fn a_message_to_a_forgotten_session_is_answered_on_its_branch() {
    let mut x = forgotten().await;
    x.say("m1", ID, "commit it", false);
    let a = x.answer("m1").await;
    assert_eq!(a["type"], "ack", "{a}");
    x.until("the turn", |x| x.detail(ID).as_deref() == Some("expert_idle"))
        .await;
    let j = &x.jobs()[0];
    assert_eq!((j.prepare, j.from_branch, &j.session_id), (true, true, &None));
    assert!(
        j.message.contains("Fix it, all of it") && j.message.ends_with("commit it"),
        "{}",
        j.message
    );
    assert_eq!(
        j.said.as_ref().unwrap().text,
        "commit it",
        "the history keeps the person's words alone"
    );
    assert!(x.lane_of(ID).is_some());
    assert_eq!(x.st.args("report")[0]["token"], "lease-again");
    // From there it is a session as any other.
    x.say("m2", ID, "thanks", false);
    x.until("the next turn", |x| x.jobs().len() == 2).await;
    assert_eq!(x.jobs()[1].message, "thanks");
    assert_eq!(x.jobs()[1].session_id.as_deref(), Some("sess-1"));
    assert_eq!(x.st.count("claim"), 1);
}

#[tokio::test]
async fn someone_elses_message_takes_nothing() {
    let mut x = forgotten().await;
    x.send(
        "m1",
        "bob",
        ExpertAction::Say {
            item: ID.into(),
            text: "mine now".into(),
            pictures: vec![],
            now: false,
        },
    );
    assert_eq!(x.answer("m1").await["type"], "nack");
    assert_eq!(x.st.count("claim"), 0);
    assert!(x.expert(ID).is_none());
}

#[tokio::test]
async fn a_session_another_computer_holds_or_the_store_no_longer_has_is_refused() {
    let mut x = forgotten().await;
    x.st.held_elsewhere.store(true, Ordering::SeqCst);
    x.say("m1", ID, "hi", false);
    let a = x.answer("m1").await;
    assert!(
        a["reason"].as_str().unwrap().contains("couldn't be picked up again"),
        "{a}"
    );
    x.st.held_elsewhere.store(false, Ordering::SeqCst);
    // No one's session any more, or its change is open: no session here.
    for (key, value) in [
        ("expert", Value::Null),
        ("prUrl", json!("https://github.com/o/r/pull/9")),
    ] {
        let was = std::mem::replace(&mut x.st.saved.lock().unwrap()[0][key], value);
        x.say(key, ID, "hi", false);
        let a = x.answer(key).await;
        assert!(a["reason"].as_str().unwrap().contains("no expert session"), "{a}");
        x.st.saved.lock().unwrap()[0][key] = was;
    }
    assert_eq!(x.st.count("claim"), 1, "only the one refused");
    assert!(x.jobs().is_empty());
}

#[tokio::test]
async fn a_forgotten_session_can_be_discarded() {
    let mut x = forgotten().await;
    x.end("e1", ID, "discard");
    assert_eq!(x.answer("e1").await["type"], "ack");
    assert_eq!(x.st.args("release")[0], json!({ "id": ID, "token": "lease-again" }));
    assert_eq!(x.host.discards.lock().unwrap()[0].1, "retaskable/expert-fix-it-fix-it");
}

#[tokio::test]
async fn a_second_discard_of_a_session_already_skipped_is_done() {
    let mut x = forgotten().await;
    x.st.saved.lock().unwrap()[0]["status"] = json!("skipped");
    x.end("e1", ID, "discard");
    assert_eq!(x.answer("e1").await["type"], "ack");
    assert_eq!((x.st.count("claim"), x.st.count("release")), (0, 0));
    assert!(x.host.discards.lock().unwrap().is_empty());
    assert!(x.expert(ID).is_none());
}

#[tokio::test]
async fn a_skipped_session_answers_only_its_own_persons_discard() {
    let mut x = forgotten().await;
    x.st.saved.lock().unwrap()[0]["status"] = json!("skipped");
    x.st.held_elsewhere.store(true, Ordering::SeqCst);
    let end = |outcome: &str| ExpertAction::End {
        item: ID.into(),
        outcome: outcome.into(),
    };
    x.send("bobs", "bob", end("discard"));
    assert_eq!(x.answer("bobs").await["type"], "nack");
    // Anything else asks for work that is gone.
    x.send("ship", "ada", end("ship"));
    assert_eq!(x.answer("ship").await["type"], "nack");
}
