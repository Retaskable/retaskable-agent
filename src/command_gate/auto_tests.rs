//! The trust level's effect on a waiting version (`auto.rs`), with a fake Claude.
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::FutureExt;

use super::*;
use crate::trust::Trust;

fn settings(version: u64, command: &str) -> StoreSettings {
    serde_json::from_value(json!({
        "version": version,
        "commandsVersion": version,
        "values": { "checks": [{ "name": "t", "command": command }] },
    }))
    .unwrap()
}

/// A gate for "p" with version 1 (`npm test`) waiting at `level`, and a judge that answers `answer` and counts its calls.
fn waiting_at(level: Trust, answer: Result<Value, String>) -> (CommandGates, tempfile::TempDir, Arc<AtomicUsize>) {
    let dir = tempfile::tempdir().unwrap();
    let gates = CommandGates::default();
    gates.trust().set(level);
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    gates.set_auto(
        Arc::new(move |_prompt| {
            seen.fetch_add(1, Ordering::SeqCst);
            futures_util::future::ready(answer.clone()).boxed()
        }),
        |_| {},
    );
    gates.open(dir.path(), "p");
    gates
        .consider("p", Some(&settings(1, "npm test")), &ProjectConfig::default())
        .unwrap();
    (gates, dir, calls)
}

#[tokio::test]
async fn full_auto_approves_a_waiting_version_at_once_without_asking_claude() {
    let (gates, _dir, calls) = waiting_at(Trust::Full, Err("not asked".into()));
    assert!(gates.waiting("p").is_some());
    gates.auto("p");
    assert!(gates.waiting("p").is_none());
    assert_eq!(gates.allowed("p").unwrap().commands_version, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ask_each_time_leaves_it_waiting() {
    let (gates, _dir, calls) = waiting_at(Trust::Ask, Ok(json!({ "safe": true, "why": "fine" })));
    gates.auto("p");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "Ask each time never calls Claude on its own"
    );
    assert!(gates.waiting("p").is_some());
}

#[tokio::test]
async fn guarded_auto_approves_when_claude_says_safe() {
    let (gates, _dir, calls) = waiting_at(Trust::Guarded, Ok(json!({ "safe": true, "why": "It runs the tests." })));
    gates.judge_waiting("p", 1).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(gates.waiting("p").is_none());
    assert_eq!(gates.allowed("p").unwrap().commands_version, 1);
}

#[tokio::test]
async fn guarded_auto_leaves_it_waiting_with_the_why_when_claude_says_unsafe() {
    let (gates, _dir, _) = waiting_at(
        Trust::Guarded,
        Ok(json!({ "safe": false, "why": "It pushes to the remote." })),
    );
    gates.judge_waiting("p", 1).await;
    let w = gates.waiting("p").expect("still waiting");
    assert_eq!(w.why.as_deref(), Some("It pushes to the remote."));
    assert!(gates.allowed("p").is_none());
}

#[tokio::test]
async fn guarded_auto_leaves_it_waiting_with_the_reason_when_the_call_fails_or_answers_oddly() {
    for answer in [Err("Claude is signed out.".to_string()), Ok(json!({ "safe": "maybe" }))] {
        let (gates, _dir, _) = waiting_at(Trust::Guarded, answer);
        gates.judge_waiting("p", 1).await;
        let why = gates.waiting("p").expect("still waiting").why.expect("with a reason");
        assert!(why.contains("could not check"), "{why}");
        assert!(gates.allowed("p").is_none());
    }
}

#[tokio::test]
async fn a_new_version_does_not_carry_the_old_versions_why() {
    let (gates, _dir, _) = waiting_at(Trust::Guarded, Ok(json!({ "safe": false, "why": "It pushes." })));
    gates.judge_waiting("p", 1).await;
    gates
        .consider("p", Some(&settings(2, "npm run e2e")), &ProjectConfig::default())
        .unwrap();
    let w = gates.waiting("p").unwrap();
    assert_eq!((w.version, w.why), (2, None));
}

#[tokio::test]
async fn raising_the_level_applies_it_to_what_already_waits() {
    let (gates, _dir, _) = waiting_at(Trust::Ask, Err("unused".into()));
    gates.trust().set(Trust::Full);
    gates.sweep();
    assert!(gates.waiting("p").is_none());
}

#[tokio::test]
async fn guarded_auto_judges_a_version_once_per_pass_until_the_level_is_set_again() {
    let (gates, _dir, calls) = waiting_at(Trust::Guarded, Ok(json!({ "safe": false, "why": "No." })));
    gates.auto("p");
    tokio::task::yield_now().await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    gates.auto("p");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(gates.waiting("p").unwrap().why.as_deref(), Some("No."));
    gates.sweep();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2, "a sweep judges again");
}
