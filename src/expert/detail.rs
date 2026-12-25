//! A Direct Drive session's steps in the detail its person sees them in (docs/specs/expert-chat.md "Live steps"): each
//! command with what it's for and what it answered, each change's lines, the model's thinking, and the engine's own
//! subagents' steps. The other transcripts keep `engines::summarize`'s short lines. Pure.
//!
//! The detail rides on the plain step as optional fields, which the page reads and an older one leaves out:
//! `call` (a tool step's id) with `note` (what it's for) and `input` (a long command whole); `of` (the step this is the
//! output of) with `failed`; `thinking`; `id`, `parent` and `ended` (a subagent); `diff`; `todos`. Output and thinking are of
//! the kind `result`, which an older page doesn't draw.
use serde_json::{Map, Value, json};

use crate::engines::engine::{EngineId, EventKind, SessionEvent};
use crate::engines::summarize::tool_text;
use crate::telemetry::events::hide_secrets;
use crate::text::{clip, collapse_and_clip};

/// The most of a reply, of a thought or a subagent's summary, and of a command.
const TEXT_MAX: usize = 8000;
const THOUGHT_MAX: usize = 4000;
const INPUT_MAX: usize = 2000;
/// A step's own line, as `summarize` cuts it.
const LINE_MAX: usize = 160;
/// Of a long output, its first and last lines: what it began with, and how it ended.
const OUTPUT_HEAD: usize = 10;
const OUTPUT_TAIL: usize = 30;
const OUTPUT_LINE_MAX: usize = 300;
/// A change's lines, as the page takes them (Retaskable.com's `sessionEvent`).
const DIFF_LINES: usize = 200;
const DIFF_LINE_MAX: usize = 300;

/// What a running turn is doing between two steps, for the line under it.
#[derive(Debug, Clone, PartialEq)]
pub struct Now {
    pub doing: &'static str,
    pub tokens: u64,
}

impl Now {
    pub fn to_json(&self) -> Value {
        json!({ "doing": self.doing, "tokens": self.tokens })
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn step(at: i64, kind: EventKind, text: String, extra: Value) -> SessionEvent {
    let extra = match extra {
        Value::Object(o) => o.into_iter().filter(|(_, v)| !v.is_null()).collect(),
        _ => Map::new(),
    };
    let text = hide_secrets(&text);
    SessionEvent { at, kind, text, extra }
}

/// Whether a step is one of these alone, so not the turn's end or its words.
pub fn is_detail(e: &SessionEvent) -> bool {
    e.kind == EventKind::Result && !e.extra.is_empty()
}

fn thought(at: i64, text: &str, parent: &Value) -> Option<SessionEvent> {
    let text = text.trim();
    (!text.is_empty()).then(|| {
        step(
            at,
            EventKind::Result,
            clip(text, THOUGHT_MAX),
            json!({ "thinking": true, "parent": parent }),
        )
    })
}

/// A tool's output: its first and last lines when it's long, each cut to a readable length.
fn output(at: i64, of: &str, text: &str, failed: bool, parent: &Value) -> SessionEvent {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let cut = |l: &&str| clip(l, OUTPUT_LINE_MAX);
    let shown: Vec<String> = if lines.len() > OUTPUT_HEAD + OUTPUT_TAIL + 1 {
        let left = lines.len() - OUTPUT_HEAD - OUTPUT_TAIL;
        (lines[..OUTPUT_HEAD].iter().map(cut))
            .chain([format!("… {left} more lines …")])
            .chain(lines[lines.len() - OUTPUT_TAIL..].iter().map(cut))
            .collect()
    } else {
        lines.iter().map(cut).collect()
    };
    let failed = if failed { json!(true) } else { Value::Null };
    step(
        at,
        EventKind::Result,
        shown.join("\n"),
        json!({ "of": of, "failed": failed, "parent": parent }),
    )
}

/// The lines `old` lost and `new` got, with what both begin and end with left out.
fn changed<'a>(old: &'a str, new: &'a str) -> (Vec<&'a str>, Vec<&'a str>) {
    let (mut a, mut b): (Vec<_>, Vec<_>) = (old.lines().collect(), new.lines().collect());
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    a.drain(..same);
    b.drain(..same);
    while !a.is_empty() && a.last() == b.last() {
        a.pop();
        b.pop();
    }
    (a, b)
}

/// A change as the page draws it, from each place's text before and after.
fn diff(path: &str, edits: &[(&str, &str)]) -> Value {
    let (mut added, mut removed, mut lines) = (0, 0, Vec::new());
    for (old, new) in edits {
        let (gone, came) = changed(old, new);
        removed += gone.len();
        added += came.len();
        lines.extend(gone.iter().map(|l| format!("-{l}")));
        lines.extend(came.iter().map(|l| format!("+{l}")));
    }
    let more = lines.len().saturating_sub(DIFF_LINES);
    let lines: Vec<String> = (lines.iter().take(DIFF_LINES))
        .map(|l| clip(&hide_secrets(l), DIFF_LINE_MAX))
        .collect();
    let mut d = json!({ "path": clip(path, 1000), "added": added, "removed": removed, "lines": lines });
    if more > 0 {
        d["more"] = json!(more);
    }
    d
}

/// The first of `keys` that `input` has as text: the engines name the same argument in their own ways.
fn any<'a>(input: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .map(|k| str_of(input, k))
        .find(|s| !s.is_empty())
        .unwrap_or("")
}

/// The change a tool call makes, when it is one that edits a file.
fn diff_of(name: &str, input: &Value) -> Option<Value> {
    let path = any(input, &["file_path", "filePath", "path"]);
    let one = |v: &'_ Value| -> Option<(String, String)> {
        let has = ["old_string", "oldString", "oldText"]
            .iter()
            .any(|k| v.get(k).is_some());
        has.then(|| {
            (
                any(v, &["old_string", "oldString", "oldText"]).to_string(),
                any(v, &["new_string", "newString", "newText"]).to_string(),
            )
        })
    };
    let edits: Vec<(String, String)> = match name.to_lowercase().as_str() {
        "write" => vec![(String::new(), str_of(input, "content").to_string())],
        "edit" | "multiedit" => match input.get("edits").and_then(Value::as_array) {
            Some(edits) => edits.iter().filter_map(one).collect(),
            None => one(input).into_iter().collect(),
        },
        _ => return None,
    };
    if edits.is_empty() || path.is_empty() {
        return None;
    }
    let edits: Vec<(&str, &str)> = edits.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    Some(diff(path, &edits))
}

/// Claude's to-do list as the page has it.
fn todos_of(name: &str, input: &Value) -> Option<Value> {
    let todos = input.get("todos").filter(|_| name == "TodoWrite")?.as_array()?;
    let row = |t: &Value| {
        let state = match str_of(t, "status") {
            "completed" => "done",
            "in_progress" => "active",
            _ => "pending",
        };
        json!({ "text": clip(&hide_secrets(str_of(t, "content")), 300), "state": state })
    };
    Some(json!(todos.iter().take(100).map(row).collect::<Vec<_>>()))
}

/// A tool call: its line, what it's for, and the whole of a command too long for the line.
fn call(at: i64, id: &str, name: &str, input: &Value, parent: &Value) -> SessionEvent {
    let subagent = matches!(name, "Agent" | "Task");
    let command = str_of(input, "command");
    let some = |s: String| if s.is_empty() { Value::Null } else { json!(s) };
    let whole = command.chars().count() > LINE_MAX || command.trim().contains('\n');
    let text = match any(input, &["filePath", "path"]) {
        path if !path.is_empty() && command.is_empty() => format!("{name}: {}", collapse_and_clip(path, LINE_MAX)),
        _ if subagent => format!("{name}: {}", collapse_and_clip(str_of(input, "description"), LINE_MAX)),
        _ => tool_text(name, Some(input)),
    };
    step(
        at,
        EventKind::Tool,
        text,
        json!({
            "call": id,
            "id": if subagent { json!(id) } else { Value::Null },
            "note": if command.is_empty() { Value::Null } else { some(collapse_and_clip(&hide_secrets(str_of(input, "description")), 200)) },
            "input": if whole { json!(clip(hide_secrets(command).trim(), INPUT_MAX)) } else { Value::Null },
            "diff": diff_of(name, input),
            "todos": todos_of(name, input),
            "parent": parent,
        }),
    )
}

/// A tool result's words: its string, or its text blocks joined.
fn result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => (blocks.iter())
            .map(|b| match str_of(b, "type") {
                "text" => str_of(b, "text"),
                "image" => "(a picture)",
                _ => "",
            })
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// One line of a Claude Code run, all but its end (`result`), which `history::steps` reads.
pub fn claude(ev: &Value, at: i64) -> Vec<SessionEvent> {
    let parent = ev.get("parent_tool_use_id").cloned().unwrap_or(Value::Null);
    if str_of(ev, "type") == "system" {
        // A subagent's end. Its summary is what it told the session.
        if str_of(ev, "subtype") != "task_notification" || str_of(ev, "tool_use_id").is_empty() {
            return Vec::new();
        }
        let more = json!({ "id": str_of(ev, "tool_use_id"), "ended": clip(str_of(ev, "status"), 40) });
        return vec![step(
            at,
            EventKind::Text,
            clip(str_of(ev, "summary").trim(), THOUGHT_MAX),
            more,
        )];
    }
    let Some(blocks) = ev.pointer("/message/content").and_then(Value::as_array) else {
        return Vec::new();
    };
    let one = |b: &Value| match (str_of(ev, "type"), str_of(b, "type")) {
        ("assistant", "thinking") => thought(at, str_of(b, "thinking"), &parent),
        ("assistant", "text") => {
            let text = str_of(b, "text").trim();
            (!text.is_empty()).then(|| {
                step(
                    at,
                    EventKind::Text,
                    clip(text, TEXT_MAX),
                    json!({ "parent": parent.clone() }),
                )
            })
        }
        // The turn's own answer: `history::steps` shows it as words.
        ("assistant", "tool_use") if str_of(b, "name") == "StructuredOutput" => None,
        ("assistant", "tool_use") => Some(call(
            at,
            str_of(b, "id"),
            str_of(b, "name"),
            b.get("input").unwrap_or(&Value::Null),
            &parent,
        )),
        ("user", "tool_result") => Some(output(
            at,
            str_of(b, "tool_use_id"),
            &result_text(b.get("content")),
            b.get("is_error").and_then(Value::as_bool) == Some(true),
            &parent,
        )),
        _ => None,
    };
    blocks.iter().filter_map(one).collect()
}

/// The tool's name as Claude Code writes it (`bash` is `Bash`), so the page reads every engine's the same.
fn named(tool: &str) -> String {
    let mut chars = tool.chars();
    let first = chars.next().map(|c| c.to_uppercase().collect::<String>());
    first.unwrap_or_default() + chars.as_str()
}

/// One line of another engine's run in detail; `None` for a line, or an engine, that has none of its own here.
pub fn other(engine: EngineId, ev: &Value, at: i64) -> Option<Vec<SessionEvent>> {
    let none = Value::Null;
    match (engine, str_of(ev, "type")) {
        (EngineId::Pi, "tool_execution_start") => {
            let input = ev.get("args").unwrap_or(&none);
            Some(vec![call(
                at,
                str_of(ev, "toolCallId"),
                &named(str_of(ev, "toolName")),
                input,
                &none,
            )])
        }
        (EngineId::Pi, "tool_execution_end") => {
            let failed = ev.get("isError").and_then(Value::as_bool) == Some(true);
            let text = result_text(ev.pointer("/result/content"));
            Some(vec![output(at, str_of(ev, "toolCallId"), &text, failed, &none)])
        }
        (EngineId::Pi, "message_end") if ev.pointer("/message/role").and_then(Value::as_str) == Some("assistant") => {
            let blocks = ev.pointer("/message/content")?.as_array()?;
            let of = |kind: &str, key: &str| -> String {
                let texts = blocks.iter().filter(|b| str_of(b, "type") == kind);
                texts.map(|b| str_of(b, key)).collect::<Vec<_>>().join("\n")
            };
            let words = of("text", "text");
            let said = (!crate::text::is_blank(&words))
                .then(|| step(at, EventKind::Text, clip(words.trim(), TEXT_MAX), json!({})));
            Some(
                thought(at, &of("thinking", "thinking"), &none)
                    .into_iter()
                    .chain(said)
                    .collect(),
            )
        }
        (EngineId::OpenCode, "tool_use") => {
            let part = ev.get("part")?;
            let (id, state) = (str_of(part, "callID"), part.get("state")?);
            let input = state.get("input").unwrap_or(&none);
            let failed = str_of(state, "status") == "error"
                || state
                    .pointer("/metadata/exit")
                    .and_then(Value::as_i64)
                    .is_some_and(|c| c != 0);
            let said = any(state, &["output", "error"]);
            Some(vec![
                call(at, id, &named(str_of(part, "tool")), input, &none),
                output(at, id, said, failed, &none),
            ])
        }
        // A tool call's own words, which its ToolCall says; any other reply is read as before.
        (EngineId::SmartCoder, "ModelTurn")
            if serde_json::from_str::<Value>(str_of(ev, "raw").trim()).is_ok_and(|v| v.get("tool").is_some()) =>
        {
            Some(Vec::new())
        }
        // Its results name no call: an empty `of` is the step before.
        (EngineId::SmartCoder, "ToolCall") => {
            let text = format!(
                "{}: {}",
                str_of(ev, "tool"),
                collapse_and_clip(str_of(ev, "arg"), LINE_MAX)
            );
            Some(vec![step(at, EventKind::Tool, text, json!({ "call": "" }))])
        }
        (EngineId::SmartCoder, "ToolResult") => {
            let failed = ev.get("is_error").and_then(Value::as_bool) == Some(true);
            Some(vec![output(at, "", any(ev, &["full", "summary"]), failed, &none)])
        }
        _ => None,
    }
}

/// What the line says the turn is doing between steps. `before` is what the last such line said, which an engine that counts
/// nothing itself adds to. `None`: the line says nothing of it.
pub fn now(ev: &Value, before: Option<&Now>) -> Option<Now> {
    if str_of(ev, "subtype") == "thinking_tokens" {
        let tokens = ev.get("estimated_tokens").and_then(Value::as_u64).unwrap_or(0);
        return Some(Now {
            doing: "thinking",
            tokens,
        });
    }
    let doing = match (
        str_of(ev, "type"),
        ev.pointer("/assistantMessageEvent/type").and_then(Value::as_str),
    ) {
        ("message_update", Some("thinking_delta")) => "thinking",
        ("message_update", Some("text_delta" | "toolcall_delta")) | ("ContentDelta", _) => "writing",
        _ => return None,
    };
    let tokens = before.filter(|b| b.doing == doing).map_or(0, |b| b.tokens) + 1;
    Some(Now { doing, tokens })
}

/// A whole transcript kept under `max` bytes: the oldest steps lose their output and their changes' lines first.
pub fn fit(events: &mut [Value], max: usize) {
    let mut size: usize = events.iter().map(|e| e.to_string().len()).sum();
    for e in events.iter_mut() {
        if size <= max {
            return;
        }
        let before = e.to_string().len();
        if e.get("of").is_some() || e.get("thinking").is_some() {
            e["text"] = json!(clip(str_of(e, "text"), 200));
        }
        if let Some(o) = e.as_object_mut() {
            o.remove("input");
        }
        let lines = e.pointer("/diff/lines").and_then(Value::as_array).map_or(0, Vec::len);
        if lines > 0 {
            let more = e.pointer("/diff/more").and_then(Value::as_u64).unwrap_or(0);
            e["diff"]["lines"] = json!([]);
            e["diff"]["more"] = json!(more + lines as u64);
        }
        size -= before.saturating_sub(e.to_string().len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(role: &str, block: Value) -> Value {
        json!({ "type": role, "message": { "content": [block] } })
    }
    fn json_of(e: &SessionEvent) -> Value {
        crate::expert::history::Turn::event_json(e)
    }

    #[test]
    fn a_command_carries_its_reason_and_its_output_names_it() {
        let ev = said(
            "assistant",
            json!({ "type": "tool_use", "id": "c1", "name": "Bash", "input": { "command": "npm test", "description": "Run the tests" } }),
        );
        assert_eq!(
            json_of(&claude(&ev, 1)[0]),
            json!({ "at": 1, "kind": "tool", "text": "Bash: npm test", "call": "c1", "note": "Run the tests" })
        );
        let ev = said(
            "user",
            json!({ "type": "tool_result", "tool_use_id": "c1", "content": [{ "type": "text", "text": "1 failed\n" }], "is_error": true }),
        );
        let e = &claude(&ev, 2)[0];
        assert_eq!(
            json_of(e),
            json!({ "at": 2, "kind": "result", "text": "1 failed", "of": "c1", "failed": true })
        );
        assert!(is_detail(e));
    }

    #[test]
    fn a_long_command_and_a_long_output_are_cut_with_the_end_kept() {
        let command = format!("cat <<'E'\n{}\nE", "x".repeat(3000));
        let ev = said(
            "assistant",
            json!({ "type": "tool_use", "id": "c", "name": "Bash", "input": { "command": command } }),
        );
        let input = claude(&ev, 1)[0].extra["input"].as_str().unwrap().to_string();
        assert!(input.contains('\n') && input.chars().count() <= INPUT_MAX);
        let text: Vec<String> = (1..=100).map(|n| format!("line {n}")).collect();
        let e = output(1, "c", &text.join("\n"), false, &Value::Null);
        let lines: Vec<&str> = e.text.lines().collect();
        assert_eq!(
            (lines[0], lines[10], *lines.last().unwrap()),
            ("line 1", "… 60 more lines …", "line 100")
        );
    }

    #[test]
    fn an_edit_shows_only_the_lines_that_changed_on_every_engine() {
        let want = json!({ "path": "a.rs", "added": 1, "removed": 1, "lines": ["-two", "+2"] });
        let (old, new) = ("one\ntwo\nthree", "one\n2\nthree");
        for (name, input) in [
            (
                "Edit",
                json!({ "file_path": "a.rs", "old_string": old, "new_string": new }),
            ),
            (
                "Edit",
                json!({ "filePath": "a.rs", "oldString": old, "newString": new }),
            ),
            (
                "Edit",
                json!({ "path": "a.rs", "edits": [{ "oldText": old, "newText": new }] }),
            ),
        ] {
            assert_eq!(diff_of(name, &input).unwrap(), want);
        }
        let write = json!({ "path": "b", "content": "x\n".repeat(300) });
        let d = diff_of("Write", &write).unwrap();
        assert_eq!((d["added"].clone(), d["more"].clone()), (json!(300), json!(100)));
        assert_eq!(diff_of("Read", &json!({ "path": "b" })), None);
    }

    #[test]
    fn a_subagents_steps_name_it_and_its_end_carries_its_summary() {
        let call = said(
            "assistant",
            json!({ "type": "tool_use", "id": "s", "name": "Agent", "input": { "description": "Plan it", "prompt": "long" } }),
        );
        let e = json_of(&claude(&call, 1)[0]);
        assert_eq!(
            (e["id"].clone(), e["text"].clone()),
            (json!("s"), json!("Agent: Plan it"))
        );
        let mut inner = said("assistant", json!({ "type": "thinking", "thinking": "Hm." }));
        inner["parent_tool_use_id"] = json!("s");
        let e = json_of(&claude(&inner, 2)[0]);
        assert_eq!((e["parent"].clone(), e["thinking"].clone()), (json!("s"), json!(true)));
        let end = json!({ "type": "system", "subtype": "task_notification", "tool_use_id": "s", "status": "completed", "summary": "The plan" });
        assert_eq!(
            json_of(&claude(&end, 3)[0]),
            json!({ "at": 3, "kind": "text", "text": "The plan", "id": "s", "ended": "completed" })
        );
    }

    #[test]
    fn the_other_engines_give_the_same_steps() {
        let pi = |ev: Value| other(EngineId::Pi, &ev, 1).unwrap();
        let start = pi(
            json!({ "type": "tool_execution_start", "toolCallId": "p", "toolName": "bash", "args": { "command": "ls" } }),
        );
        assert_eq!(
            (start[0].text.as_str(), start[0].extra["call"].clone()),
            ("Bash: ls", json!("p"))
        );
        let end = pi(
            json!({ "type": "tool_execution_end", "toolCallId": "p", "result": { "content": [{ "type": "text", "text": "a" }] }, "isError": false }),
        );
        assert_eq!((end[0].text.as_str(), end[0].extra["of"].clone()), ("a", json!("p")));
        let reply = json!({ "type": "message_end", "message": { "role": "assistant", "content": [{ "type": "thinking", "thinking": "Hm" }, { "type": "text", "text": "Hi" }] } });
        let texts: Vec<String> = pi(reply).into_iter().map(|e| e.text).collect();
        assert_eq!(texts, ["Hm", "Hi"]);
        let oc = json!({ "type": "tool_use", "part": { "tool": "bash", "callID": "o", "state": { "status": "completed", "input": { "command": "false" }, "output": "no", "metadata": { "exit": 1 } } } });
        let steps = other(EngineId::OpenCode, &oc, 1).unwrap();
        assert_eq!(
            steps[1].extra,
            *json!({ "of": "o", "failed": true }).as_object().unwrap()
        );
        let sc = json!({ "type": "ToolResult", "summary": "ok", "full": "ok\nall", "is_error": false });
        assert_eq!(other(EngineId::SmartCoder, &sc, 1).unwrap()[0].text, "ok\nall");
        let asks = json!({ "type": "ModelTurn", "raw": "{\"tool\":\"list_dir\",\"path\":\".\"}" });
        assert_eq!(other(EngineId::SmartCoder, &asks, 1), Some(vec![]));
    }

    #[test]
    fn secrets_are_taken_out_and_code_is_left_alone() {
        let token = format!("ghp_{}", "a".repeat(30));
        let e = output(
            1,
            "c",
            &format!("{token}\nOPENAI_API_KEY=abcdefgh123\nconst token: string = next;"),
            false,
            &Value::Null,
        );
        assert_eq!(
            e.text,
            "[redacted]\nOPENAI_API_KEY=[redacted]\nconst token: string = next;"
        );
    }

    #[test]
    fn a_transcript_too_big_loses_its_oldest_output_first() {
        let mut events: Vec<Value> = (0..4)
            .map(|i| json!({ "at": i, "kind": "result", "of": "c", "text": "x".repeat(1000) }))
            .collect();
        fit(&mut events, 3000);
        let lens: Vec<usize> = events.iter().map(|e| e["text"].as_str().unwrap().len()).collect();
        assert!(lens[0] < 300 && lens[1] < 300 && lens[3] == 1000, "{lens:?}");
    }
}
