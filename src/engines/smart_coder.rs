//! The smart-coder engine: `smart-coder agent --json` with one prompt line on stdin, behind the `Engine` interface
//! the runner calls through (docs/specs/engines/16-the-smart-coder-engine.md). smart-coder has no config file, so
//! its model server comes from the binary itself: `RETASKABLE_SMART_CODER` names the person's own wrapper that adds
//! it. Like pi it never resumes.
use crate::env::Env;
use std::path::{Component, Path, PathBuf};

use anyhow::Result;
use serde_json::{Value, json};

use super::engine::{
    Engine, EngineId, EngineReader, EventKind, SessionEvent, SessionResult, SessionSpec, exited_without_result,
};
use super::json_result::{event_type, final_text_result, has_fenced_json};
use super::resolve::resolve_smart_coder;
use crate::text::{clip, collapse_and_clip, is_blank};

/// Where smart-coder's own session log goes: nowhere. By default it writes `.smart-coder/sessions/` into the lane's
/// folder, where a commit would take it, and the runner already keeps the same event stream as its transcript.
fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

/// The headless agent, its log sent nowhere, the tier's model when one is set (else the wrapper's), and
/// `--dry-run` for a role that only reads. Never `--yolo`.
fn smart_coder_args(spec: &SessionSpec) -> Vec<String> {
    let mut args: Vec<String> = ["agent", "--json", "--log", null_device()].map(String::from).into();
    if let Some(model) = crate::tier_models::session_model(EngineId::SmartCoder, &spec.model).filter(|m| !m.is_empty())
    {
        args.push("--model".to_string());
        args.push(model);
    }
    if spec.readonly {
        args.push("--dry-run".to_string());
    }
    args
}

/// The file the model reports its result in. smart-coder's headless agent has no channel for an answer: its
/// `finish` takes no text, its closing message is only the change summary, and a reply that isn't a tool call is
/// refused. So the model writes the result as a file, and the reader takes it from that call's `content` in
/// `ModelTurn.raw`, which is there before the call runs and so also under `--dry-run`.
pub const RESULT_FILE: &str = ".retaskable-result.json";

/// The result instructions: write [`RESULT_FILE`] holding only the result, then finish. A read-only session is told
/// its changes are only previewed, so it doesn't retry them.
fn result_file_instructions(schema: &Value, readonly: bool) -> String {
    let readonly_note = if readonly {
        " This session is read-only: changes and commands are only previewed and never applied, so don't retry \
         them. Still create the result file: it is read from your call."
    } else {
        ""
    };
    format!(
        "When you've finished, report your result by creating the file {RESULT_FILE} in the project root \
         (create_file, or write_file if it already exists) holding only a JSON object that matches this schema, \
         then call finish.{readonly_note}\n\n{schema}"
    )
}

/// One `prompt` line: the task and the result instructions. The runner closes stdin after it, so smart-coder
/// exits once that turn is done.
fn smart_coder_prompt(spec: &SessionSpec) -> String {
    let message = format!(
        "{}\n\n{}",
        spec.prompt,
        result_file_instructions(&spec.schema, spec.readonly)
    );
    format!("{}\n", json!({ "type": "prompt", "message": message }))
}

/// Whether a tool call's `path` names [`RESULT_FILE`] in the project root (`./` allowed).
fn is_result_path(path: &str) -> bool {
    let mut parts = Path::new(path.trim())
        .components()
        .filter(|c| !matches!(c, Component::CurDir));
    matches!((parts.next(), parts.next()), (Some(Component::Normal(name)), None) if name == RESULT_FILE)
}

/// The `content` of the last tool call in a model turn that writes [`RESULT_FILE`]. A turn's `raw` is the call's
/// own JSON (`{"tool":"create_file","path":…,"content":…}`), or several, one per line or as an array.
fn result_call_content(raw: &str) -> Option<String> {
    let calls: Vec<Value> = match serde_json::from_str::<Value>(raw.trim()) {
        Ok(Value::Array(calls)) => calls,
        Ok(call) => vec![call],
        Err(_) => raw
            .lines()
            .filter_map(|l| serde_json::from_str(l.trim()).ok())
            .collect(),
    };
    calls
        .iter()
        .filter(|c| is_result_path(str_of(c, "path")))
        .filter_map(|c| c.get("content").and_then(Value::as_str))
        .next_back()
        .map(str::to_string)
}

fn str_of<'a>(event: &'a Value, key: &str) -> &'a str {
    event.get(key).and_then(Value::as_str).unwrap_or("")
}

/// A `Stopped` reason in words, `None` for `Finished`. smart-coder writes a unit reason as a string and one with
/// a detail as `{"Stalled": "…"}`.
fn stop_text(reason: &Value) -> Option<String> {
    let (name, detail) = match reason {
        Value::String(s) => (s.as_str(), ""),
        Value::Object(o) => o
            .iter()
            .next()
            .map(|(k, v)| (k.as_str(), v.as_str().unwrap_or("")))
            .unwrap_or(("", "")),
        _ => ("", ""),
    };
    let words = match name {
        "Finished" => return None,
        "BudgetExhausted" => "ran out of steps".to_string(),
        "Cancelled" => "was cancelled".to_string(),
        "" => "stopped".to_string(),
        other => other.to_lowercase(),
    };
    Some(if detail.is_empty() {
        words
    } else {
        format!("{words}: {}", collapse_and_clip(detail, 300))
    })
}

fn smart_coder_summarize(event: &Value, at: i64) -> Vec<SessionEvent> {
    let one = |kind, text: String| {
        vec![SessionEvent {
            at,
            kind,
            text,
            extra: Default::default(),
        }]
    };
    match event_type(event) {
        "ModelTurn" if !is_blank(str_of(event, "raw")) => one(EventKind::Text, clip(str_of(event, "raw").trim(), 800)),
        "ToolCall" => {
            let arg = str_of(event, "arg");
            let tool = str_of(event, "tool");
            one(
                EventKind::Tool,
                if is_blank(arg) {
                    tool.to_string()
                } else {
                    collapse_and_clip(arg, 160)
                },
            )
        }
        "Stalled" => one(EventKind::Result, format!("Stalled: {}", str_of(event, "trigger"))),
        "Advice" => one(
            EventKind::Text,
            clip(&format!("Advice: {}", str_of(event, "advice")), 800),
        ),
        "Stopped" => one(
            EventKind::Result,
            stop_text(event.get("reason").unwrap_or(&Value::Null))
                .map(|t| format!("smart-coder {t}"))
                .unwrap_or_else(|| "Finished".to_string()),
        ),
        _ => Vec::new(),
    }
}

/// Keeps the last result-file write (and, failing that, the last reply holding a fenced block) and why the run
/// stopped, and reads the result at the turn's closing `ChatMessage` from the agent. A writing session's result
/// file really lands in the lane's folder: it is read as a last resort (the model may have written it with a
/// command) and removed there, so a commit never takes it.
pub struct SmartCoderReader {
    schema: Value,
    result_file: Option<PathBuf>,
    reported: Option<String>,
    last_text: String,
    stopped: Option<String>,
    /// How often `finish` has been refused with an answer already reported, and at which one the answer is taken.
    refused: u32,
    take_at: Option<u32>,
    cut_short: bool,
}

/// At which refused `finish` a session's answer is taken as it is. smart-coder's own judge asks whether the task was
/// built, which a review never does; a Direct Drive turn is checked and reviewed after it. Any other session goes on until
/// smart-coder lets it finish.
fn take_at(schema: &Value) -> Option<u32> {
    let has = |name: &str| schema["properties"].get(name).is_some();
    match (has("verdict"), has("stuck")) {
        (true, _) => Some(1),
        (_, true) => Some(2),
        _ => None,
    }
}

impl SmartCoderReader {
    pub fn new(schema: Value, cwd: &Path, readonly: bool) -> Self {
        Self {
            take_at: take_at(&schema),
            refused: 0,
            cut_short: false,
            schema,
            result_file: (!readonly).then(|| cwd.join(RESULT_FILE)),
            reported: None,
            last_text: String::new(),
            stopped: None,
        }
    }

    /// Reads and removes the result file a writing session left in its folder.
    fn take_result_file(&self) -> Option<String> {
        let path = self.result_file.as_ref()?;
        let text = std::fs::read_to_string(path).ok();
        let _ = std::fs::remove_file(path);
        text
    }
}

impl EngineReader for SmartCoderReader {
    fn line(&mut self, line: &str, known_session_id: &str) -> Option<SessionResult> {
        let event: Value = serde_json::from_str(line).ok()?;
        match event_type(&event) {
            "ModelTurn" => {
                let raw = str_of(&event, "raw");
                if let Some(content) = result_call_content(raw) {
                    self.reported = Some(content);
                } else if has_fenced_json(raw) {
                    self.last_text = raw.to_string();
                }
                None
            }
            "ToolResult" if str_of(&event, "summary").starts_with("finish refused") => {
                let text = self.reported.clone()?;
                self.refused += 1;
                if self.take_at.is_none_or(|n| self.refused < n) {
                    return None;
                }
                let result = final_text_result(&self.schema, &text, None, known_session_id);
                if !result.ok {
                    return None;
                }
                self.cut_short = true;
                Some(result)
            }
            "Stopped" => {
                self.stopped = stop_text(event.get("reason").unwrap_or(&Value::Null));
                None
            }
            "ChatMessage" if str_of(&event, "role") == "agent" => {
                let on_disk = self.take_result_file();
                let said = str_of(&event, "text").trim();
                let failure = if said.starts_with("error:") {
                    Some(format!("smart-coder {said}"))
                } else {
                    Some(match &self.stopped {
                        Some(t) => format!("smart-coder {t}"),
                        None => format!("smart-coder finished without writing {RESULT_FILE}"),
                    })
                };
                let text = self
                    .reported
                    .clone()
                    .or(on_disk)
                    .unwrap_or_else(|| self.last_text.clone());
                Some(final_text_result(&self.schema, &text, failure, known_session_id))
            }
            _ => None,
        }
    }

    fn cut_short(&self) -> bool {
        self.cut_short
    }

    fn no_result(&self, exit_code: Option<i32>, stderr: &str, known_session_id: &str) -> SessionResult {
        self.take_result_file();
        exited_without_result("smart-coder", exit_code, stderr, known_session_id)
    }
}

pub struct SmartCoderEngine;

impl Engine for SmartCoderEngine {
    fn id(&self) -> EngineId {
        EngineId::SmartCoder
    }

    fn binary(&self, env: &Env, windows: bool, path_dirs: &[PathBuf]) -> Result<PathBuf> {
        Ok(resolve_smart_coder(env, windows, path_dirs))
    }

    fn args(&self, spec: &SessionSpec) -> Vec<String> {
        smart_coder_args(spec)
    }

    fn env(&self, _spec: &SessionSpec) -> Vec<(String, String)> {
        Vec::new()
    }

    fn prompt(&self, spec: &SessionSpec) -> String {
        smart_coder_prompt(spec)
    }

    fn reader(&self, spec: &SessionSpec) -> Box<dyn EngineReader> {
        Box::new(SmartCoderReader::new(spec.schema.clone(), &spec.cwd, spec.readonly))
    }

    fn summarize(&self, event: &Value, at: i64) -> Vec<SessionEvent> {
        smart_coder_summarize(event, at)
    }

    /// A model turn's reply, or, when the turn writes the result file, that file's content.
    fn reply_text(&self, event: &Value) -> Option<String> {
        (event_type(event) == "ModelTurn").then(|| {
            let raw = str_of(event, "raw");
            result_call_content(raw).unwrap_or_else(|| raw.to_string())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Value {
        json!({"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]})
    }

    fn turn(raw: &str) -> String {
        json!({"type": "ModelTurn", "step": 1, "prompt_tokens": 10, "raw": raw}).to_string()
    }

    /// A model turn calling `tool` to write `content` to `path`, as smart-coder logs it in `raw`.
    fn writes(tool: &str, path: &str, content: &str) -> String {
        turn(&json!({"tool": tool, "path": path, "content": content}).to_string())
    }

    fn stopped(reason: Value) -> String {
        json!({"type": "Stopped", "reason": reason}).to_string()
    }

    fn agent_said(text: &str) -> String {
        json!({"type": "ChatMessage", "role": "agent", "text": text}).to_string()
    }

    /// A reader for a read-only session, which never touches the folder.
    fn reader() -> SmartCoderReader {
        SmartCoderReader::new(schema(), Path::new("unused"), true)
    }

    #[test]
    fn a_model_that_is_no_tiers_goes_to_model_as_is() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = super::super::engine::test_spec(dir.path(), "look");
        spec.model = "v100/qwen4".to_string();
        assert_eq!(
            smart_coder_args(&spec),
            ["agent", "--json", "--log", null_device(), "--model", "v100/qwen4"]
        );
    }

    #[test]
    fn args_send_the_log_nowhere_and_dry_run_only_a_reader_and_never_yolo() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = super::super::engine::test_spec(dir.path(), "look");
        spec.readonly = true;
        assert_eq!(
            smart_coder_args(&spec),
            ["agent", "--json", "--log", null_device(), "--dry-run"]
        );
        spec.readonly = false;
        let writing = smart_coder_args(&spec);
        assert_eq!(
            writing,
            ["agent", "--json", "--log", null_device()],
            "a Claude tier name is never sent as --model"
        );
        assert!(!writing.iter().any(|a| a == "--yolo"));
    }

    #[test]
    fn the_prompt_is_one_prompt_line_asking_for_the_result_file_and_ending_with_the_schema() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = super::super::engine::test_spec(dir.path(), "fix it\nplease");
        let line = smart_coder_prompt(&spec);
        assert!(line.ends_with('\n') && line.trim_end().lines().count() == 1);
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["type"], "prompt");
        let message = v["message"].as_str().unwrap();
        assert!(message.starts_with("fix it\nplease") && message.ends_with(&spec.schema.to_string()));
        assert!(message.contains(RESULT_FILE) && !message.contains("read-only"));
        spec.readonly = true;
        let readonly: Value = serde_json::from_str(&smart_coder_prompt(&spec)).unwrap();
        assert!(readonly["message"].as_str().unwrap().contains("read-only"));
    }

    #[test]
    fn the_result_is_the_last_result_file_write_read_when_the_agent_closes_its_turn() {
        let mut r = reader();
        assert!(
            r.line(&writes("create_file", "hello.txt", "{\"ok\":false}"), "k")
                .is_none(),
            "another file isn't the result"
        );
        assert!(
            r.line(&writes("create_file", RESULT_FILE, "{\"ok\": false}"), "k")
                .is_none()
        );
        assert!(
            r.line(
                &writes("write_file", &format!("./{RESULT_FILE}"), "{\"ok\": true}"),
                "k"
            )
            .is_none()
        );
        assert!(
            r.line(&turn("{\"tool\":\"finish\"}"), "k").is_none(),
            "a tool call's JSON isn't the result"
        );
        assert!(r.line(r#"{"type":"ToolCall","tool":"finish","arg":""}"#, "k").is_none());
        assert!(r.line(&stopped(json!("Finished")), "k").is_none());
        assert!(
            r.line(r#"{"type":"ChatMessage","role":"you","text":"go"}"#, "k")
                .is_none()
        );
        let result = r.line(&agent_said("Edited 2 files."), "k").unwrap();
        assert!(result.ok, "{:?}", result.error);
        assert_eq!(result.structured, Some(json!({"ok": true})));
        assert_eq!(result.session_id, "k");
        assert!(!result.limit_hit && result.cost_usd.is_none());
    }

    #[test]
    fn only_the_root_result_file_counts() {
        assert!(is_result_path(RESULT_FILE) && is_result_path(&format!("./{RESULT_FILE}")));
        assert!(!is_result_path(&format!("sub/{RESULT_FILE}")) && !is_result_path("a.json") && !is_result_path(""));
        assert_eq!(
            result_call_content(&format!(
                "{{\"tool\":\"finish\"}}\n{}",
                json!({"tool": "create_file", "path": RESULT_FILE, "content": "{}"})
            ))
            .as_deref(),
            Some("{}")
        );
        assert_eq!(result_call_content("not json"), None);
    }

    #[test]
    fn a_fenced_reply_is_kept_when_no_result_file_is_written() {
        let mut r = reader();
        r.line(&turn("Done.\n```json\n{\"ok\":true}\n```"), "k");
        assert_eq!(
            r.line(&agent_said("done"), "k").unwrap().structured,
            Some(json!({"ok": true}))
        );
    }

    #[test]
    fn a_writing_session_s_result_file_is_read_as_a_last_resort_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(RESULT_FILE);
        std::fs::write(&file, "{\"ok\": true}").unwrap();
        let mut r = SmartCoderReader::new(schema(), dir.path(), false);
        r.line(
            &turn("{\"command\":\"printf ... > .retaskable-result.json\",\"tool\":\"run_command\"}"),
            "k",
        );
        let result = r.line(&agent_said("1 change(s)"), "k").unwrap();
        assert_eq!(result.structured, Some(json!({"ok": true})));
        assert!(!file.exists(), "the result file is never left for a commit");

        std::fs::write(&file, "{}").unwrap();
        SmartCoderReader::new(schema(), dir.path(), false).no_result(Some(1), "", "k");
        assert!(!file.exists(), "nor when smart-coder exits early");

        std::fs::write(&file, "{\"ok\": true}").unwrap();
        let mut readonly = SmartCoderReader::new(schema(), dir.path(), true);
        assert!(
            !readonly.line(&agent_said("no files changed"), "k").unwrap().ok,
            "a read-only session never reads the folder"
        );
        assert!(file.exists(), "and never removes anything from it");
    }

    #[test]
    fn a_run_that_never_wrote_a_result_names_why() {
        let mut r = reader();
        r.line(&stopped(json!({"Stalled": "same read three times"})), "k");
        let result = r.line(&agent_said("nothing changed"), "k").unwrap();
        assert_eq!((result.ok, result.subtype.as_str()), (false, "invalid_result"));
        assert_eq!(
            result.error.as_deref(),
            Some("smart-coder stalled: same read three times")
        );

        let mut out = reader();
        out.line(&stopped(json!("BudgetExhausted")), "k");
        assert_eq!(
            out.line(&agent_said(""), "k").unwrap().error.as_deref(),
            Some("smart-coder ran out of steps")
        );

        let mut finished = reader();
        finished.line(&stopped(json!("Finished")), "k");
        assert_eq!(
            finished.line(&agent_said("1 change(s)"), "k").unwrap().error,
            Some(format!("smart-coder finished without writing {RESULT_FILE}"))
        );
    }

    #[test]
    fn an_unreachable_server_is_the_agent_s_own_error() {
        let mut r = reader();
        let result = r.line(&agent_said("error: model backend unreachable"), "k").unwrap();
        assert_eq!(
            result.error.as_deref(),
            Some("smart-coder error: model backend unreachable")
        );
    }

    #[test]
    fn a_schema_miss_is_invalid_result_even_after_a_finish() {
        let mut r = reader();
        r.line(&writes("create_file", RESULT_FILE, "{\"ok\":1}"), "k");
        r.line(&stopped(json!("Finished")), "k");
        let result = r.line(&agent_said("ok"), "k").unwrap();
        assert_eq!(result.subtype, "invalid_result");
        assert!(result.error.unwrap().contains("ok: must be a boolean"));
    }

    #[test]
    fn no_result_names_the_exit() {
        let result = reader().no_result(Some(1), "boom", "k");
        assert_eq!(result.subtype, "exited");
        assert!(
            result
                .error
                .unwrap()
                .starts_with("smart-coder exited with code 1 and no result.")
        );
        assert!(!result.limit_hit);
    }

    #[test]
    fn stop_text_reads_every_reason_shape() {
        assert_eq!(stop_text(&json!("Finished")), None);
        assert_eq!(stop_text(&json!("Cancelled")).as_deref(), Some("was cancelled"));
        assert_eq!(
            stop_text(&json!({"Escalated": "no advisor"})).as_deref(),
            Some("escalated: no advisor")
        );
        assert_eq!(stop_text(&Value::Null).as_deref(), Some("stopped"));
    }

    #[test]
    fn the_transcript_shows_replies_tools_stalls_advice_and_the_end() {
        let summarize = |l: &str| smart_coder_summarize(&serde_json::from_str(l).unwrap(), 1);
        assert_eq!(
            summarize(&turn(" thinking ")),
            vec![SessionEvent {
                at: 1,
                kind: EventKind::Text,
                text: "thinking".into(),
                extra: Default::default()
            }]
        );
        assert!(summarize(&turn("")).is_empty());
        assert_eq!(
            summarize(r#"{"type":"ToolCall","tool":"read_file","arg":"src/a.rs"}"#)[0].text,
            "src/a.rs"
        );
        assert_eq!(
            summarize(r#"{"type":"ToolCall","tool":"finish","arg":""}"#)[0].text,
            "finish"
        );
        assert_eq!(
            summarize(r#"{"type":"Stalled","trigger":"loop"}"#)[0].text,
            "Stalled: loop"
        );
        assert_eq!(
            summarize(r#"{"type":"Advice","trigger":"t","advice":"read b.rs"}"#)[0].text,
            "Advice: read b.rs"
        );
        assert_eq!(summarize(&stopped(json!("Finished")))[0].text, "Finished");
        assert_eq!(
            summarize(&stopped(json!("BudgetExhausted")))[0].text,
            "smart-coder ran out of steps"
        );
        assert!(summarize(&agent_said("x")).is_empty());
    }

    #[test]
    fn engine_dispatches_through_the_trait() {
        let dir = tempfile::tempdir().unwrap();
        let spec = super::super::engine::test_spec(dir.path(), "go");
        let engine = SmartCoderEngine;
        assert_eq!(engine.id(), EngineId::SmartCoder);
        assert_eq!(engine.args(&spec), smart_coder_args(&spec));
        assert_eq!(engine.prompt(&spec), smart_coder_prompt(&spec));
        assert!(engine.env(&spec).is_empty() && engine.prepare(&spec).is_ok());
        let named = Env::from_pairs([("RETASKABLE_SMART_CODER", "/x/sc")]);
        assert_eq!(engine.binary(&named, false, &[]).unwrap(), PathBuf::from("/x/sc"));
        let mut reader = engine.reader(&spec);
        reader.line(&writes("create_file", RESULT_FILE, "{}"), "k");
        assert!(reader.line(&agent_said("done"), "k").unwrap().ok);
    }

    #[test]
    fn an_answer_its_judge_refuses_is_taken_from_a_review_at_once_and_from_a_drive_turn_the_second_time() {
        let refused = json!({"type": "ToolResult", "summary": "finish refused \u{2014} the judge said it is not done"})
            .to_string();
        for (field, after) in [("verdict", Some(1)), ("stuck", Some(2)), ("other", None)] {
            let schema = json!({"type": "object", "properties": {"ok": {"type": "boolean"}, field: {"type": "string"}}, "required": ["ok"]});
            let mut r = SmartCoderReader::new(schema, Path::new("unused"), true);
            assert!(r.line(&refused, "s").is_none(), "nothing reported yet");
            r.line(&writes("create_file", RESULT_FILE, r#"{"ok": true}"#), "s");
            let taken = (1..=4).find(|_| r.line(&refused, "s").is_some_and(|got| got.ok));
            assert_eq!(taken, after, "{field}");
            assert_eq!(r.cut_short(), after.is_some(), "{field}");
        }
    }
}
