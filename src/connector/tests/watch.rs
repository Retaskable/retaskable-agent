//! The hub's `watch` of an expert session: its live steps go up until `unwatch`.
use super::*;

#[tokio::test]
async fn a_watched_expert_sessions_steps_are_sent_as_its_run_writes_them_until_unwatch() {
    let (c, mut a, dir) = connected_project(noop_exit()).await;
    let runs = crate::paths::run_dir(dir.path(), "one", "expert-a");
    std::fs::create_dir_all(&runs).unwrap();
    let mut lines = format!("{}\n", json!({ "type": "retaskable_meta", "at": 1000, "by": "ada" }));
    let mut say = |text: &str| {
        let line = json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": text }] } });
        lines.push_str(&format!("{line}\n"));
        std::fs::write(runs.join("s.jsonl"), &lines).unwrap();
    };
    say("Looking.");
    said(&mut a, json!({ "type": "watch", "sessionId": "../one" })).await; // not a session: nothing
    said(&mut a, json!({ "type": "watch", "sessionId": "expert-a" })).await;
    let step = |at: i64, text: &str| json!([{ "at": at, "kind": "text", "text": text }]);
    assert_eq!(
        read_not_alive(&mut a).await,
        json!({ "type": "session_events", "sessionId": "expert-a", "events": step(1000, "Looking."), "full": true })
    );
    say("Found it.");
    assert_eq!(
        read_not_alive(&mut a).await,
        json!({ "type": "session_events", "sessionId": "expert-a", "events": step(1001, "Found it.") })
    );
    said(&mut a, json!({ "type": "unwatch", "sessionId": "expert-a" })).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    say("Unseen.");
    assert!(
        tokio::time::timeout(Duration::from_millis(1500), read_not_alive(&mut a))
            .await
            .is_err(),
        "nothing after unwatch"
    );
    c.stop(Duration::from_secs(1)).await;
}
