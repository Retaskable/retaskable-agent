//! A session this agent forgot (a restart) is had again from the store by the person's next message.
use super::*;

/// A session this agent doesn't have: the store's item, free again, and who started it.
async fn forgotten() -> Ex {
    let x = ex().await;
    x.st.saved.lock().unwrap().push(json!({
        "id": ID, "title": "Fix it", "status": "todo", "rank": 1, "expert": "ada", "remaining": "Fix it, all of it"
    }));
    x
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
