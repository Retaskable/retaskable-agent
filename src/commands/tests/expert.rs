use super::*;
use crate::commands::expert::answer_sessions;
use crate::view::{ExpertAction, ExpertCommand};

const PICTURE: &str = "0a1b2c3d-0000-4000-8000-00000000000a.png";

#[test]
fn the_expert_commands_are_queued_for_the_loop_and_answer_pending() {
    let v = view();
    let noop = |_: i32| {};
    let go = |name: &str, args: Value| run_cmd(&cmd(name, args), &v, &noop);
    // Nothing runs outside claim mode.
    assert_eq!(go("expert_start", json!({ "request": "Fix it" }))["type"], "nack");
    v.item_commands.set_claim(true);
    for (name, args) in [
        ("expert_start", json!({ "request": " Fix it " })),
        (
            "expert_say",
            json!({ "itemId": "e", "text": "more", "now": true, "pictureIds": [PICTURE] }),
        ),
        ("expert_stop", json!({ "itemId": "e" })),
        ("expert_end", json!({ "itemId": "e", "outcome": "park" })),
        (
            "expert_helper",
            json!({ "itemId": "e", "task": " look ", "mode": "lane" }),
        ),
        (
            "expert_helper",
            json!({ "itemId": "e", "task": "read", "mode": "read" }),
        ),
    ] {
        assert_eq!(go(name, args)["type"], "pending", "{name}");
    }
    let q = v.item_commands.take_experts("one");
    let actions: Vec<ExpertAction> = q.iter().map(|c| c.action.clone()).collect();
    assert_eq!(
        actions,
        [
            ExpertAction::Start {
                request: "Fix it".into(),
                continue_from: None,
                engine: None,
                model: None,
            },
            ExpertAction::Say {
                item: "e".into(),
                text: "more".into(),
                pictures: vec![PICTURE.into()],
                now: true
            },
            ExpertAction::Stop { item: "e".into() },
            ExpertAction::End {
                item: "e".into(),
                outcome: "park".into()
            },
            ExpertAction::Helper {
                item: "e".into(),
                task: "look".into(),
                lane: true
            },
            ExpertAction::Helper {
                item: "e".into(),
                task: "read".into(),
                lane: false
            },
        ]
    );
    assert!(q.iter().all(|c: &ExpertCommand| c.by == "jc" && c.command_id == "c1"));
}

/// A temp dir with a stub `claude` binary on its `PATH`, and a view whose `expert_engines` sees only it installed.
fn view_with_claude_installed() -> (tempfile::TempDir, AgentView) {
    let dir = tempfile::tempdir().unwrap();
    let file = if cfg!(windows) { "claude.exe" } else { "claude" };
    std::fs::write(dir.path().join(file), "").unwrap();
    let env = crate::env::Env::from_pairs([("PATH", dir.path().to_string_lossy().into_owned())]);
    let v = AgentView {
        expert_engines: crate::expert::engines::ExpertEngines::new(
            env,
            Default::default(),
            crate::local_model::LocalModel::off(),
        ),
        ..view()
    };
    (dir, v)
}

#[test]
fn a_known_installed_engine_and_model_pick_is_honoured() {
    let (_dir, v) = view_with_claude_installed();
    v.item_commands.set_claim(true);
    let noop = |_: i32| {};
    let a = run_cmd(
        &cmd(
            "expert_start",
            json!({ "request": "Fix it", "engine": "claude", "model": "opus" }),
        ),
        &v,
        &noop,
    );
    assert_eq!(a["type"], "pending", "{a}");
    let q = v.item_commands.take_experts("one");
    assert_eq!(
        q[0].action,
        ExpertAction::Start {
            request: "Fix it".into(),
            continue_from: None,
            engine: Some(crate::engines::EngineId::Claude),
            model: Some("opus".into()),
        }
    );
}

#[test]
fn an_unknown_or_uninstalled_engine_is_refused_with_one_line() {
    let v = view();
    v.item_commands.set_claim(true);
    let noop = |_: i32| {};
    for id in ["zzz", "claude"] {
        let a = run_cmd(
            &cmd("expert_start", json!({ "request": "Fix it", "engine": id })),
            &v,
            &noop,
        );
        assert_eq!(a["type"], "nack", "{id}");
        assert!(
            a["reason"]
                .as_str()
                .is_some_and(|r| r.contains("isn't an engine this computer can start")),
            "{id}: {a}"
        );
    }
    assert!(v.item_commands.take_experts("one").is_empty());
}

#[test]
fn bad_expert_commands_are_nacked_and_queue_nothing() {
    let v = view();
    v.item_commands.set_claim(true);
    let noop = |_: i32| {};
    let bad = [
        ("expert_start", json!({ "request": "  " })),
        ("expert_start", json!({ "request": "x".repeat(4001) })),
        (
            "expert_start",
            json!({ "request": "x", "continue": { "sessionId": "s" } }),
        ),
        ("expert_start", json!({ "request": "x", "continue": "../../etc" })),
        ("expert_start", json!({ "request": "x", "continue": "" })),
        ("expert_start", json!({ "request": "x", "engine": "zzz" })),
        ("expert_start", json!({ "request": "x", "engine": "claude" })),
        ("expert_start", json!({ "request": "x", "engine": 1 })),
        ("expert_start", json!({ "request": "x", "model": "sonnet" })),
        ("expert_start", json!({ "request": "x", "model": "bad model!" })),
        ("expert_say", json!({ "text": "hi" })),
        ("expert_say", json!({ "itemId": "e" })),
        (
            "expert_say",
            json!({ "itemId": "e", "text": "hi", "pictureIds": ["../../etc/passwd"] }),
        ),
        ("expert_say", json!({ "itemId": "e", "text": "hi", "pictureIds": "x" })),
        (
            "expert_say",
            json!({ "itemId": "e", "text": "hi", "pictureIds": [PICTURE, PICTURE, PICTURE, PICTURE, PICTURE] }),
        ),
        ("expert_stop", json!({})),
        ("expert_end", json!({ "itemId": "e", "outcome": "burn" })),
        ("expert_end", json!({ "outcome": "park" })),
        ("expert_helper", json!({ "itemId": "e", "task": "x" })),
        ("expert_helper", json!({ "itemId": "e", "task": "x", "mode": "both" })),
        ("expert_helper", json!({ "itemId": "e", "task": " ", "mode": "read" })),
        ("expert_helper", json!({ "task": "x", "mode": "read" })),
    ];
    for (name, args) in bad {
        let a = run_cmd(&cmd(name, args.clone()), &v, &noop);
        assert_eq!(a["type"], "nack", "{name} {args}");
    }
    assert!(v.item_commands.take_experts("one").is_empty());
}

#[test]
fn claude_sessions_answers_the_sessions_outside_the_lanes_and_none_of_their_words() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("projects").join("p");
    std::fs::create_dir_all(&root).unwrap();
    let line = |cwd: &str| {
        json!({ "type": "user", "cwd": cwd, "gitBranch": "feature/a", "message": { "content": "secret plans" } })
            .to_string()
    };
    std::fs::write(root.join("mine.jsonl"), line("/not/a/folder")).unwrap();
    let lanes = tmp.path().join("lanes");
    std::fs::write(root.join("lane.jsonl"), line(&lanes.join("lane-1").to_string_lossy())).unwrap();
    let a = answer_sessions("c1", &tmp.path().join("projects"), &[lanes]);
    assert_eq!((a["type"].as_str(), a["id"].as_str()), (Some("ack"), Some("c1")));
    let sessions = a["result"]["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{a}");
    assert_eq!(sessions[0]["id"], "mine");
    assert_eq!(sessions[0]["branch"], "feature/a");
    // The title is the person's first words; the list holds no message of the conversation as such.
    assert!(
        sessions[0]
            .as_object()
            .unwrap()
            .keys()
            .all(|k| ["id", "title", "folder", "branch", "at"].contains(&k.as_str()))
    );
}

#[tokio::test]
async fn a_queued_expert_command_wakes_the_project_loop() {
    let v = view();
    v.item_commands.set_claim(true);
    let signal = v.work.signal("one");
    let noop = |_: i32| {};
    run_cmd(&cmd("expert_stop", json!({ "itemId": "e" })), &v, &noop);
    // The wake is kept for the loop's next wait, so it is there however soon it listens.
    tokio::time::timeout(std::time::Duration::from_millis(200), signal.notified())
        .await
        .expect("the loop was woken");
}

/// `session_history` for `item` asked by `by`, with no loop running, and what it answers.
async fn history(v: &AgentView, dir: &std::path::Path, by: &str, item: &str) -> Value {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    v.item_commands.set_out("one", Some(tx));
    let mut c = cmd("session_history", json!({ "itemId": item }));
    c.issued_by = by.into();
    let first = run(&c, "one", &mut Seen::default(), v, &|_: i32| {}, dir);
    if first["type"] != "pending" {
        return first;
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("answered without the loop")
        .unwrap()
}

#[tokio::test]
async fn session_history_is_answered_without_the_loop() {
    let dir = tempfile::tempdir().unwrap();
    let v = view();
    assert_eq!(
        history(&v, dir.path(), "jc", "expert-a").await["type"],
        "nack",
        "outside claim mode"
    );
    v.item_commands.set_claim(true);
    let runs = crate::paths::run_dir(dir.path(), "one", "expert-a");
    std::fs::create_dir_all(&runs).unwrap();
    let said = json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "hello" }] } });
    let meta = |at: i64| json!({ "type": "retaskable_meta", "at": at });
    std::fs::write(
        runs.join("s.jsonl"),
        format!("{}\n{said}\n{}\n{said}\n", meta(100), meta(200)),
    )
    .unwrap();
    let ats = |a: &Value| -> Vec<i64> {
        (a["answer"]["turns"].as_array().unwrap().iter())
            .map(|t| t["at"].as_i64().unwrap())
            .collect()
    };
    // Dropped by a restart: the files are enough.
    let a = history(&v, dir.path(), "jc", "expert-a").await;
    assert_eq!((a["type"].as_str(), a["id"].as_str()), (Some("ack"), Some("c1")), "{a}");
    assert_eq!(ats(&a), [100, 200]);
    // Held with a turn running: that turn is `watch`'s.
    let held = crate::expert::history::Held {
        started_by: "jc".into(),
        running: true,
        continues: None,
    };
    let item = crate::orchestrator::live::HeldItem {
        id: "expert-a".into(),
        held: Some(held),
        ..Default::default()
    };
    v.live.set_items("one", vec![item]);
    assert_eq!(ats(&history(&v, dir.path(), "jc", "expert-a").await), [100]);
    assert!(
        v.item_commands.take_experts("one").is_empty(),
        "nothing is left for the loop"
    );
}

#[tokio::test]
async fn session_history_of_what_is_not_a_session_is_a_nack() {
    let dir = tempfile::tempdir().unwrap();
    let v = view();
    v.item_commands.set_claim(true);
    for item in ["nope", "expert-../other", "expert-never-ran"] {
        let a = history(&v, dir.path(), "jc", item).await;
        assert_eq!(
            (a["type"].as_str(), a["reason"].as_str()),
            (Some("nack"), Some("That's not an expert session.")),
            "{item}"
        );
    }
    assert_eq!(history(&v, dir.path(), "jc", " ").await["type"], "nack");
}
