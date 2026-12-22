//! A session on the engine and model the person picked (expert-chat.md, "Choosing the engine and model"): Claude Code
//! resumes and steers as before; any other engine runs every turn fresh with the conversation carried, and a message
//! sent mid-turn waits for the next turn.
use super::*;
use crate::engines::EngineId;

fn start_on(x: &Ex, id: &str, request: &str, engine: EngineId, model: Option<&str>) {
    x.send(
        id,
        "ada",
        ExpertAction::Start {
            request: request.into(),
            continue_from: None,
            engine,
            model: model.map(String::from),
        },
    );
}

fn queued(x: &Ex) -> usize {
    x.expert(ID)
        .and_then(|e| e["queue"].as_array().map(Vec::len))
        .unwrap_or(0)
}

async fn idle(x: &mut Ex, turns: usize) {
    x.until("the turn taken in", |x| {
        x.jobs().len() == turns && x.detail(ID).as_deref() == Some("expert_idle")
    })
    .await;
}

#[tokio::test]
async fn an_opencode_session_runs_every_turn_fresh_with_the_conversation_carried() {
    let mut x = ex().await;
    start_on(&x, "s1", "Fix it", EngineId::OpenCode, Some("v100/qwen4"));
    assert_eq!(x.answer("s1").await["type"], "ack");
    idle(&mut x, 1).await;
    x.say("m1", ID, "commit it", false);
    idle(&mut x, 2).await;
    let jobs = x.jobs();
    for j in &jobs {
        assert_eq!(
            (j.engine, j.model.as_deref(), &j.session_id),
            (EngineId::OpenCode, Some("v100/qwen4"), &None),
            "every turn is a fresh session on the pick"
        );
        assert!(!j.steerable, "only Claude Code is steered");
    }
    assert_eq!(jobs[0].message, "Fix it", "nothing earlier to carry");
    let second = &jobs[1].message;
    let (asked, answered) = (
        second.find("The person: Fix it").unwrap(),
        second.find("You: Did: Fix it").unwrap(),
    );
    assert!(asked < answered && second.ends_with("commit it"), "{second}");
    assert_eq!(
        jobs[1].said.as_ref().unwrap().text,
        "commit it",
        "the history keeps the person's words alone"
    );
}

#[tokio::test]
async fn a_message_sent_while_another_engines_turn_runs_waits_for_the_next_turn() {
    let mut x = ex().await;
    x.host.steering.store(true, Ordering::SeqCst);
    x.host.hold.store(true, Ordering::SeqCst);
    start_on(&x, "s1", "Fix it", EngineId::Pi, None);
    x.until("the turn running", |x| x.jobs().len() == 1).await;
    x.say("m1", ID, "and this", false);
    assert_eq!(x.answer("m1").await["type"], "ack");
    x.quiet().await;
    assert!(
        x.host.steered.lock().unwrap().is_empty(),
        "nothing is written to a pi turn"
    );
    assert_eq!(queued(&x), 1, "it waits in the queue");
    x.host.hold.store(false, Ordering::SeqCst);
    x.host.steering.store(false, Ordering::SeqCst);
    x.host.go.notify_one();
    idle(&mut x, 2).await;
    let next = &x.jobs()[1];
    assert_eq!((next.engine, next.model.as_deref()), (EngineId::Pi, None));
    assert!(next.message.ends_with("and this") && next.message.contains("You: Did: Fix it"));
}

#[tokio::test]
async fn a_claude_session_resumes_and_steers_as_before() {
    let mut x = ex().await;
    started(&mut x).await;
    x.say("m1", ID, "thanks", false);
    idle(&mut x, 2).await;
    let jobs = x.jobs();
    assert!(
        jobs.iter()
            .all(|j| j.engine == EngineId::Claude && j.model.is_none() && j.steerable)
    );
    assert_eq!(
        (jobs[1].message.as_str(), jobs[1].session_id.as_deref()),
        ("thanks", Some("sess-1")),
        "the bare message, resuming"
    );
}

#[tokio::test]
async fn helpers_run_on_the_sessions_engine() {
    let mut x = ex().await;
    start_on(&x, "s1", "Fix it", EngineId::SmartCoder, None);
    x.answer("s1").await;
    idle(&mut x, 1).await;
    x.send(
        "h1",
        "ada",
        ExpertAction::Helper {
            item: ID.into(),
            task: "look".into(),
            lane: false,
        },
    );
    assert_eq!(x.answer("h1").await["type"], "ack");
    x.until("the helper ran", |x| !x.host.helper_engines.lock().unwrap().is_empty())
        .await;
    assert_eq!(x.host.helper_engines.lock().unwrap()[0], EngineId::SmartCoder);
}

#[tokio::test]
async fn a_forgotten_session_goes_on_on_the_engine_it_started_on() {
    let mut x = ex().await;
    x.st.saved.lock().unwrap().push(json!({
        "id": ID, "title": "Fix it", "status": "todo", "rank": 1, "expert": "ada", "remaining": "Fix it"
    }));
    *x.host.started.lock().unwrap() = Some((EngineId::Codex, Some("gpt-5-codex".into())));
    x.say("m1", ID, "go on", false);
    assert_eq!(x.answer("m1").await["type"], "ack");
    idle(&mut x, 1).await;
    let j = &x.jobs()[0];
    assert_eq!(
        (j.engine, j.model.as_deref(), &j.session_id, j.steerable),
        (EngineId::Codex, Some("gpt-5-codex"), &None, false)
    );
    assert!(j.message.ends_with("go on"), "{}", j.message);
}

#[tokio::test]
async fn carrying_on_a_claude_code_session_on_another_engine_is_refused() {
    let mut x = ex().await;
    x.send(
        "s1",
        "ada",
        ExpertAction::Start {
            request: "carry on".into(),
            continue_from: Some("7f3a-session".into()),
            engine: EngineId::OpenCode,
            model: None,
        },
    );
    let a = x.answer("s1").await;
    assert_eq!(a["type"], "nack", "{a}");
    assert!(x.st.args("add").is_empty(), "nothing is added");
}
