use super::*;
use serde_json::json;

fn meta(at: i64) -> String {
    json!({ "type": "retaskable_meta", "role": "implementer", "engine": "claude", "at": at }).to_string()
}
fn said(text: &str) -> String {
    json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": text }] } }).to_string()
}
fn tool(name: &str, input: Value) -> String {
    json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "id": "x", "name": name, "input": input }] } })
        .to_string()
}

fn turn(at: i64, n: usize) -> Turn {
    Turn {
        at,
        events: (0..n)
            .map(|i| SessionEvent {
                at,
                kind: EventKind::Text,
                text: format!("{at}-{i}"),
                extra: Default::default(),
            })
            .collect(),
        said: None,
        by: None,
        joined: false,
    }
}

fn texts(t: &Turn) -> Vec<&str> {
    t.events.iter().map(|e| e.text.as_str()).collect()
}

#[test]
fn the_runs_file_is_read_back_as_turns_each_meta_line_starting_one() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let lines = [
        meta(100),
        said("Looking."),
        tool("Read", json!({ "file_path": "a.ts" })),
        "not json".into(),
        meta(200),
        tool("Edit", json!({ "file_path": "a.ts" })),
        String::new(),
    ];
    std::fs::write(&file, lines.join("\n")).unwrap();
    let turns = read_turns(&file);
    let shown: Vec<(i64, Vec<&str>)> = turns.iter().map(|t| (t.at, texts(t))).collect();
    assert_eq!(
        shown,
        [(100, vec!["Looking.", "Read: a.ts"]), (200, vec!["Edit: a.ts"])]
    );
    assert!(read_turns(&dir.path().join("missing.jsonl")).is_empty());
}

#[test]
fn a_turns_answer_is_a_step_before_its_result_with_what_it_asks() {
    let result = |output: Value| json!({ "type": "result", "subtype": "success", "structured_output": output });
    let shown = |output: Value| -> Vec<(EventKind, String)> {
        steps(&result(output), 5)
            .into_iter()
            .map(|e| (e.kind, e.text))
            .collect()
    };
    let done = (EventKind::Result, "Finished: done".to_string());
    assert_eq!(
        shown(json!({ "summary": "Did it.", "question": { "question": "Push it?" } })),
        [(EventKind::Text, "Did it.\nAsks: Push it?".to_string()), done.clone()]
    );
    assert_eq!(shown(json!({ "result": "a helper's" })), std::slice::from_ref(&done));
    assert_eq!(shown(Value::Null), [done]);
}

#[test]
fn newest_turns_first_up_to_the_limit_the_running_one_left_to_watch() {
    let turns = [turn(100, 3), turn(200, 2), turn(300, 4), turn(400, 1)];
    let (all, more) = pick_turns(
        &turns,
        Pick {
            running: true,
            ..Pick::default()
        },
    );
    assert_eq!(
        all.iter().map(|t| t.at).collect::<Vec<_>>(),
        [100, 200, 300],
        "the running turn is watch's"
    );
    assert!(!more);

    let limit = |l, before| Pick {
        limit: Some(l),
        before,
        running: false,
    };
    let (some, more) = pick_turns(&turns, limit(5, None));
    assert_eq!(
        some.iter().map(|t| (t.at, t.events.len())).collect::<Vec<_>>(),
        [(300, 4), (400, 1)]
    );
    assert!(more);

    let (cut, more) = pick_turns(&turns, limit(5, Some(400)));
    assert_eq!(
        cut.iter().map(|t| (t.at, texts(t))).collect::<Vec<_>>(),
        [(200, vec!["200-1"]), (300, vec!["300-0", "300-1", "300-2", "300-3"])],
        "the oldest kept turn is cut to fit"
    );
    assert!(more);

    let (none, more) = pick_turns(
        &turns,
        Pick {
            before: Some(100),
            ..Pick::default()
        },
    );
    assert!(none.is_empty() && !more);
}

#[test]
fn a_continued_session_starts_with_its_claude_code_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s1.jsonl");
    let at = |s: u32| format!("2026-10-30T00:00:{s:02}.000Z");
    let person = |text: &str, s: u32, more: Value| {
        let mut v = json!({ "type": "user", "timestamp": at(s), "message": { "content": text } });
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v.to_string()
    };
    let reply = |content: Value, s: u32, more: Value| {
        let mut v = json!({ "type": "assistant", "timestamp": at(s), "message": { "content": content } });
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v.to_string()
    };
    let lines = [
        reply(json!([{ "type": "text", "text": "Before anyone spoke." }]), 0, json!({})),
        person("<system-reminder>noise</system-reminder>Fix the login", 1, json!({})),
        reply(
            json!([{ "type": "text", "text": "Looking." }, { "type": "tool_use", "id": "t", "name": "Read", "input": { "file_path": "a.ts" } }]),
            2,
            json!({}),
        ),
        json!({ "type": "user", "timestamp": at(3), "message": { "content": [{ "type": "tool_result", "tool_use_id": "t", "content": "x" }] } }).to_string(),
        reply(json!([{ "type": "text", "text": "A subagent's." }]), 4, json!({ "isSidechain": true })),
        reply(json!([{ "type": "text", "text": "Fixed." }]), 5, json!({})),
        person(
            "<task-notification>\n<task-id>b1</task-id>\n<summary>Monitor \"PR #7\" ended</summary>\n<event>MERGED</event>\n</task-notification>",
            5,
            json!({ "origin": { "kind": "task-notification" } }),
        ),
        person("Thanks", 6, json!({})),
    ];
    std::fs::write(&file, lines.join("\n")).unwrap();
    let turns = claude_turns(&file);
    let shown: Vec<(Option<&str>, Vec<&str>)> = turns.iter().map(|t| (t.said.as_deref(), texts(t))).collect();
    assert_eq!(
        shown,
        [
            (
                Some("Fix the login"),
                vec!["Looking.", "Read: a.ts", "Fixed.", "Monitor \"PR #7\" ended · MERGED"]
            ),
            (Some("Thanks"), vec![]),
        ]
    );
    assert_eq!(turns[1].at - turns[0].at, 5000);
    let (picked, _) = pick_turns(&turns, Pick::default());
    assert_eq!(picked.len(), 2, "a message with no reply yet is kept");
}

#[test]
fn the_answer_is_turns_and_more() {
    let a = answer(&[turn(100, 1)], Pick::default());
    assert_eq!(
        a,
        json!({ "turns": [{ "at": 100, "events": [{ "at": 100, "kind": "text", "text": "100-0" }] }], "more": false })
    );
}

#[test]
fn a_parked_sessions_earlier_files_are_read_too_oldest_first() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.jsonl"), [meta(100), said("First.")].join("\n")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(dir.path().join("b.jsonl"), [meta(200), said("Second.")].join("\n")).unwrap();
    std::fs::write(dir.path().join("notes.txt"), "ignored").unwrap();
    let turns = read_dir_turns(dir.path());
    let shown: Vec<(i64, Vec<&str>)> = turns.iter().map(|t| (t.at, texts(t))).collect();
    assert_eq!(shown, [(100, vec!["First."]), (200, vec!["Second."])]);
    assert!(read_dir_turns(&dir.path().join("none")).is_empty());
}

fn asked(at: i64, text: &str) -> String {
    json!({ "type": "retaskable_meta", "engine": "claude", "at": at, "said": text, "by": "ada" }).to_string()
}
fn taken(text: &str) -> String {
    json!({ "type": "user", "isReplay": true, "message": { "role": "user", "content": text } }).to_string()
}

#[test]
fn what_the_person_said_is_in_the_turns_for_them_alone() {
    let dir = tempfile::tempdir().unwrap();
    let none = dir.path().join("none");
    let notice = json!({ "type": "user", "isReplay": true, "isSynthetic": true, "message": { "content": "A notice" } });
    let lines = [
        asked(10, "Fix the login"),
        taken("The whole prompt. Fix the login"),
        said("Looking."),
        notice.to_string(),
        taken("And the logout"),
        said("Both."),
    ];
    std::fs::write(dir.path().join("s.jsonl"), lines.join("\n")).unwrap();
    let read = |by: &str, before: Option<i64>| {
        let a = session(dir.path(), &none, None, by, before, None).unwrap();
        (a["turns"].as_array().unwrap().iter())
            .map(|t| {
                (
                    t["said"].as_str().map(str::to_string),
                    t["events"][0]["text"].as_str().unwrap().to_string(),
                )
            })
            .collect::<Vec<_>>()
    };
    let (first, second) = (Some("Fix the login".to_string()), Some("And the logout".to_string()));
    assert_eq!(
        read("ada", None),
        [(first.clone(), "Looking.".to_string()), (second, "Both.".to_string())]
    );
    assert_eq!(
        read("ada", Some(11)),
        [(first, "Looking.".to_string())],
        "the page before the later message"
    );
    assert_eq!(
        read("grace", None),
        [(None, "Looking.".to_string()), (None, "Both.".to_string())]
    );
    // Still running: all of it is `watch`'s, the part before the later message too.
    let held = Held {
        started_by: "ada".into(),
        running: true,
        continues: None,
    };
    let a = session(dir.path(), &none, Some(&held), "ada", None, None).unwrap();
    assert_eq!(a["turns"], json!([]));
}

#[test]
fn a_continued_conversation_is_its_starters_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (runs, claude) = (dir.path().join("runs"), dir.path().join("projects"));
    std::fs::create_dir_all(&runs).unwrap();
    std::fs::create_dir_all(claude.join("p")).unwrap();
    std::fs::write(
        runs.join("s.jsonl"),
        [meta(4_000_000_000_000), said("Mine.")].join("\n"),
    )
    .unwrap();
    let asked = json!({ "type": "user", "timestamp": "2026-10-01T10:00:00.000Z", "message": { "role": "user", "content": "Fix the login" } });
    std::fs::write(claude.join("p").join("7f3a.jsonl"), asked.to_string()).unwrap();
    let held = Held {
        started_by: "ada".into(),
        running: false,
        continues: Some("7f3a".into()),
    };
    let turns = |held: Option<&Held>, by: &str| {
        let a = session(&runs, &claude, held, by, None, None).unwrap();
        a["turns"].as_array().unwrap().len()
    };
    assert_eq!(turns(Some(&held), "ada"), 2);
    assert_eq!(turns(Some(&held), "grace"), 1);
    assert_eq!(turns(None, "ada"), 1, "after a restart who started it isn't known");
    // A running turn with no file yet takes nothing from the earlier conversation.
    let held = Held { running: true, ..held };
    let empty = dir.path().join("none");
    let a = session(&empty, &claude, Some(&held), "ada", None, None).unwrap();
    assert_eq!(a["turns"].as_array().unwrap().len(), 1);
}

#[test]
fn a_turn_with_its_result_is_kept_though_the_snapshot_still_says_running() {
    let dir = tempfile::tempdir().unwrap();
    let held = Held {
        started_by: "ada".into(),
        running: true,
        continues: None,
    };
    let turns = |lines: &[String]| {
        std::fs::write(dir.path().join("s.jsonl"), lines.join("\n")).unwrap();
        let a = session(dir.path(), dir.path(), Some(&held), "ada", None, None).unwrap();
        a["turns"].as_array().unwrap().len()
    };
    let result = json!({ "type": "result", "subtype": "success", "result": "Done." }).to_string();
    let mut lines = vec![meta(100), said("First."), result.clone(), meta(200), said("Second.")];
    assert_eq!(turns(&lines), 1, "the running turn is watch's");
    lines.push(result);
    assert_eq!(turns(&lines), 2);
}

#[test]
fn a_run_on_another_engine_is_read_in_that_engines_shape() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let lines = [
        json!({ "type": "retaskable_meta", "role": "implementer", "engine": "pi", "at": 5, "said": "go" }).to_string(),
        json!({ "type": "message_update", "message": { "role": "assistant", "content": "h" } }).to_string(),
        json!({ "type": "tool_execution_start", "toolName": "Read", "args": { "path": "src/mod.rs" } }).to_string(),
        json!({ "type": "message_end", "message": { "role": "assistant", "content": "All done" } }).to_string(),
    ];
    std::fs::write(&file, lines.join("\n") + "\n").unwrap();
    let turns = read_turns(&file);
    assert_eq!(turns.len(), 1);
    let texts: Vec<&str> = turns[0].events.iter().map(|e| e.text.as_str()).collect();
    assert!(texts.iter().any(|t| t.contains("src/mod.rs")), "{texts:?}");
    assert!(texts.contains(&"All done"), "{texts:?}");
    // Claude's reader made nothing of these lines.
    assert!(
        steps(
            &json!({ "type": "message_end", "message": { "role": "assistant", "content": "All done" } }),
            0
        )
        .is_empty()
    );
}

#[test]
fn a_reply_ending_with_the_result_block_shows_its_prose_then_the_answer_not_the_json() {
    let summary = "Created `notes.txt` with apple. ".repeat(40);
    let reply = format!(
        "Done, here it is.\n```json\n{}\n```",
        json!({ "summary": summary.trim() })
    );
    let pi = json!({ "type": "message_end", "message": { "role": "assistant", "content": [{ "type": "text", "text": reply }] } });
    let steps = steps_on(EngineId::Pi, &pi, 7);
    let texts: Vec<&str> = steps.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(
        texts,
        ["Done, here it is.", summary.trim()],
        "the whole answer, past the 800 a step is cut to"
    );
    assert!(steps.iter().all(|e| e.kind == EventKind::Text && e.at == 7));
    // A question is said after the summary, as the item's history has it.
    let asks = json!({ "type": "text", "part": { "type": "text", "text": json!({
        "summary": "Looked", "question": { "question": "Which one?", "options": [] } }).to_string() } });
    let texts: Vec<String> = steps_on(EngineId::OpenCode, &asks, 0)
        .into_iter()
        .map(|e| e.text)
        .collect();
    assert_eq!(texts, ["Looked\nAsks: Which one?"]);
    // smart-coder's result file write reads the same way.
    let sc = json!({ "type": "ModelTurn", "raw": json!({ "path": ".retaskable-result.json", "content": "{\"summary\":\"Did it\"}" }).to_string() });
    let texts: Vec<String> = steps_on(EngineId::SmartCoder, &sc, 0)
        .into_iter()
        .map(|e| e.text)
        .collect();
    assert_eq!(texts, ["Did it"]);
    // Text with no result in it, or JSON that isn't one, shows as it was.
    let plain = json!({ "type": "message_end", "message": { "role": "assistant", "content": "Reading {\"a\": 1}" } });
    let texts: Vec<String> = steps_on(EngineId::Pi, &plain, 0).into_iter().map(|e| e.text).collect();
    assert_eq!(texts, ["Reading {\"a\": 1}"]);
}
