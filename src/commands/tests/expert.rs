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
                engine: crate::engines::EngineId::Claude,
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

#[test]
fn a_start_picks_a_listed_engine_and_model_and_refuses_the_rest() {
    use crate::commands::expert::engine_pick;
    use crate::engines::EngineId::{Claude, OpenCode};
    use crate::expert::engines::ExpertEngine;
    let listed = [
        ExpertEngine {
            engine: OpenCode,
            models: vec!["v100/qwen4".into()],
        },
        ExpertEngine {
            engine: Claude,
            models: vec!["sonnet".into(), "opus".into()],
        },
    ];
    let pick = |engine, model, continuing| engine_pick(Some(&listed), engine, model, continuing);
    assert_eq!(
        pick(None, None, false),
        Ok((OpenCode, None)),
        "the computer's own first"
    );
    assert_eq!(
        pick(Some("opencode"), Some("v100/qwen4"), false),
        Ok((OpenCode, Some("v100/qwen4".into())))
    );
    assert_eq!(
        pick(Some("claude"), Some("opus"), false),
        Ok((Claude, Some("opus".into())))
    );
    assert_eq!(
        pick(Some("pi"), None, false),
        Err("This computer can't run pi now.".into())
    );
    assert_eq!(
        pick(Some("opencode"), Some("gpt-9"), false),
        Err("opencode here has no model gpt-9.".into())
    );
    // Carrying on a Claude Code session: Claude Code only, whatever the computer's own engine.
    assert_eq!(pick(None, None, true), Ok((Claude, None)));
    assert!(pick(Some("opencode"), None, true).is_err());
    // Before the setup checks have run, only the default is taken.
    assert_eq!(engine_pick(None, None, None, false), Ok((Claude, None)));
    assert_eq!(engine_pick(None, Some("claude"), None, true), Ok((Claude, None)));
    assert!(engine_pick(None, Some("opencode"), None, false).is_err());
    assert!(engine_pick(None, None, Some("opus"), false).is_err());
}

#[test]
fn expert_start_carries_the_pick_and_nacks_one_this_computer_doesnt_list() {
    use crate::setup_check::{SetupCheck, SetupChecks};
    let v = view();
    v.item_commands.set_claim(true);
    let mut checks = SetupChecks::all_unknown();
    checks.claude = SetupCheck::pass("2.0");
    checks.claude_signed_in = SetupCheck::pass("signed in");
    checks.opencode = Some(SetupCheck::pass("1.19"));
    *v.checks.shared().lock().unwrap() = Some(checks);
    let noop = |_: i32| {};
    let go = |args: Value| run_cmd(&cmd("expert_start", args), &v, &noop);
    for bad in [
        json!({ "request": "x", "engine": "pi" }),
        json!({ "request": "x", "engine": "claude", "model": "gpt-9" }),
        json!({ "request": "x", "engine": 7 }),
        json!({ "request": "x", "engine": "opencode", "continue": "7f3a-session" }),
    ] {
        assert_eq!(go(bad.clone())["type"], "nack", "{bad}");
    }
    assert!(v.item_commands.take_experts("one").is_empty());
    assert_eq!(go(json!({ "request": "x", "engine": "opencode" }))["type"], "pending");
    assert_eq!(
        go(json!({ "request": "y", "engine": "claude", "model": "opus" }))["type"],
        "pending"
    );
    let picks: Vec<_> = (v.item_commands.take_experts("one").into_iter())
        .map(|c| match c.action {
            ExpertAction::Start { engine, model, .. } => (engine, model),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        picks,
        [
            (crate::engines::EngineId::OpenCode, None),
            (crate::engines::EngineId::Claude, Some("opus".into()))
        ]
    );
}

#[tokio::test]
async fn an_expert_start_kept_while_its_project_was_cloned_is_started_once_the_agent_is_back() {
    use crate::setup_check::{SetupCheck, SetupChecks};
    let mut v = view();
    v.item_commands.set_claim(true);
    let probe: crate::setup_check::runner::Probe = Box::new(|| {
        Box::pin(async {
            let c = || SetupCheck::pass("x");
            SetupChecks {
                git: c(),
                gh_installed: c(),
                gh: c(),
                claude: c(),
                claude_signed_in: c(),
                cursor: SetupCheck::unknown("x", None),
                pi: None,
                codex: None,
                opencode: None,
                smart_coder: None,
                docker: None,
                rokit: None,
                models: Default::default(),
            }
        })
    });
    v.checks = std::sync::Arc::new(crate::setup_check::SetupCheckRunner::with_probe(probe));
    v.checks.run_now().await;
    let dir = tempfile::tempdir().unwrap();
    let waiting = dir.path().join("expert-after-clone");
    std::fs::create_dir_all(&waiting).unwrap();
    let kept = json!({ "id": "c9", "args": { "request": "look at the build" }, "by": "ann" });
    std::fs::write(waiting.join("one.json"), kept.to_string()).unwrap();
    // One for a project this agent doesn't have is dropped.
    std::fs::write(waiting.join("other.json"), kept.to_string()).unwrap();
    crate::add_project::promote::start_waiting(v.clone(), dir.path().to_path_buf()).await;
    let q = v.item_commands.take_experts("one");
    assert_eq!(q.len(), 1);
    assert_eq!((q[0].command_id.as_str(), q[0].by.as_str()), ("c9", "ann"));
    assert!(matches!(&q[0].action, ExpertAction::Start { request, .. } if request == "look at the build"));
    assert_eq!(std::fs::read_dir(&waiting).unwrap().count(), 0, "each is started once");
    crate::add_project::promote::start_waiting(v.clone(), dir.path().to_path_buf()).await;
    assert!(v.item_commands.take_experts("one").is_empty());
    // A Direct Drive start kept while it was cloned is started as one.
    let drive = json!({ "id": "c10", "name": "drive_start", "args": { "request": "tidy the docs" }, "by": "ann" });
    std::fs::write(waiting.join("one.json"), drive.to_string()).unwrap();
    crate::add_project::promote::start_waiting(v.clone(), dir.path().to_path_buf()).await;
    let q = v.item_commands.take_experts("one");
    assert_eq!(q.len(), 1);
    assert!(matches!(&q[0].action, ExpertAction::Drive { request, .. } if request == "tidy the docs"));
}

#[test]
fn the_direct_drive_commands_are_carried_out_by_the_loop() {
    let v = view();
    v.item_commands.set_claim(true);
    let noop = |_: i32| {};
    for (name, args) in [
        ("drive_start", json!({ "request": " Fix it " })),
        ("drive_say", json!({ "itemId": "drive-x", "text": "more" })),
        ("drive_stop", json!({ "itemId": "drive-x" })),
        ("drive_drop", json!({ "itemId": "drive-x" })),
    ] {
        assert_eq!(run_cmd(&cmd(name, args), &v, &noop)["type"], "pending", "{name}");
    }
    let actions: Vec<ExpertAction> = (v.item_commands.take_experts("one").iter())
        .map(|c| c.action.clone())
        .collect();
    assert!(matches!(&actions[0], ExpertAction::Drive { request, .. } if request == "Fix it"));
    assert!(matches!(&actions[1], ExpertAction::Say { item, .. } if item == "drive-x"));
    assert!(matches!(&actions[2], ExpertAction::Stop { .. }));
    assert!(matches!(&actions[3], ExpertAction::End { outcome, .. } if outcome == "discard"));
    let start = |place: Value| {
        run_cmd(
            &cmd("drive_start", json!({ "request": "Fix it", "place": place })),
            &v,
            &noop,
        )
    };
    assert_eq!(start(json!("source-root"))["type"], "pending");
    assert_eq!(start(Value::Null)["type"], "pending");
    let roots: Vec<bool> = (v.item_commands.take_experts("one").iter())
        .filter_map(|c| match &c.action {
            ExpertAction::Drive { source_root, .. } => Some(*source_root),
            _ => None,
        })
        .collect();
    assert_eq!(roots, [true, false]);
    for place in [json!("home"), json!(1), json!("")] {
        let nack = start(place);
        assert_eq!(nack["reason"], "drive_start's place can only be source-root.", "{nack}");
    }
    assert!(v.item_commands.take_experts("one").is_empty());
    // A child's age comes only as the hub sends it: whole years 0 to 17 (direct-drive.md section 8).
    let start_age = |age: Value| {
        run_cmd(
            &cmd("drive_start", json!({ "request": "Fix it", "viewerAge": age })),
            &v,
            &noop,
        )
    };
    for age in [json!(10), json!(0), Value::Null] {
        assert_eq!(start_age(age.clone())["type"], "pending", "{age}");
    }
    let ages: Vec<Option<u8>> = (v.item_commands.take_experts("one").iter())
        .filter_map(|c| match &c.action {
            ExpertAction::Drive { viewer_age, .. } => Some(*viewer_age),
            _ => None,
        })
        .collect();
    assert_eq!(ages, [Some(10), Some(0), None]);
    for age in [json!(18), json!(-1), json!(9.5), json!("10")] {
        let nack = start_age(age);
        assert_eq!(nack["reason"], "viewerAge must be 0 to 17", "{nack}");
    }
    assert!(v.item_commands.take_experts("one").is_empty());
    let nack = run_cmd(&cmd("drive_say", json!({ "itemId": "drive-x" })), &v, &noop);
    assert!(
        nack["reason"].as_str().unwrap().starts_with("drive_say needs text"),
        "{nack}"
    );
}
