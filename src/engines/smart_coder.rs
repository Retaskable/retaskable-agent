//! The smart-coder engine: the user's own local-model coding tool (`smart-coder agent --json
//! [task]`), behind the `Engine` interface the runner calls through. Following
//! docs/specs/engines/15-the-smart-coder-engine.md. Expert sessions only — never a machine-wide
//! default (`config::Engine` has no variant for it).
//!
//! Unlike every other engine here, the "prompt" isn't the raw task text: `agent --json`'s own
//! RPC protocol (`sc-cli`'s `agent_rpc` command) reads one JSON line of stdin per turn
//! (`{"type":"prompt","message":"<text>"}`), and ends that turn with a `ChatMessage{role:"agent"}`
//! event carrying the whole reply — there's no separate `result` event to wait for. The runner's
//! own write-once-then-close-stdin behaviour (`runner::spawn_and_read`) means exactly one line
//! goes in, which is exactly one turn: the queue is then empty, stdin EOFs right behind it, and
//! the process exits on its own — the same one-shot-per-turn shape every other engine has, just
//! reached a different way.
//!
//! No `--yolo`/`--allow` is ever passed. `sc-tools`' own `PermissionPolicy` auto-allows file
//! reads/writes/edits unconditionally in headless mode and only gates shell commands
//! (`run_command`) behind those flags, so a session can still read and edit files; it just can't
//! run a shell command. There's also no flag to restrict it to read-only tools the way pi's
//! `--tools`/Cursor's allowlist do for a role that only reads — `spec.readonly` is unused here.
use crate::env::Env;
use std::path::PathBuf;

use anyhow::Result;
use serde_json::{Value, json};

use super::engine::{
    Engine, EngineId, EngineReader, EventKind, SessionEvent, SessionResult, SessionSpec, SessionStart,
    exited_without_result,
};
use super::json_result::{check_schema, extract_json, fenced_json_instructions};
use super::resolve::resolve_smart_coder;
use crate::text::{clip, collapse_and_clip};

/// `smartCoderArgs(spec)`: json RPC mode, the chosen model (smart-coder's own default when
/// empty), and the session id to resume or start fresh under — `--session-id` reopens that id's
/// log if it already has one, so both `Fresh` and `Resume` just pass it through; `Ephemeral`
/// leaves it off and lets smart-coder mint its own (it has no true no-persistence flag).
fn smart_coder_args(spec: &SessionSpec) -> Vec<String> {
    let mut args = vec!["agent".to_string(), "--json".to_string()];
    if !spec.model.is_empty() {
        args.push("--model".to_string());
        args.push(spec.model.clone());
    }
    match &spec.start {
        SessionStart::Fresh(id) | SessionStart::Resume(id) => {
            args.push("--session-id".to_string());
            args.push(id.clone());
        }
        SessionStart::Ephemeral => {}
    }
    args
}

/// `smartCoderPrompt(spec)`: the single `{"type":"prompt",...}` line the RPC protocol reads off
/// stdin, carrying the task plus the same fenced-JSON result instructions pi and Codex use
/// (smart-coder has no `--json-schema` of its own either). Ends with `\n`: the protocol reads
/// stdin a line at a time, so an unterminated line is never seen.
fn smart_coder_prompt(spec: &SessionSpec) -> String {
    let message = format!("{}\n\n{}", spec.prompt, fenced_json_instructions(&spec.schema));
    format!("{}\n", json!({"type": "prompt", "message": message}))
}

/// The tool's first matching argument alone, or the tool's own name when it has none — the same
/// shape as pi's own `piToolText`, since smart-coder's `ToolCall { tool, arg }` is the same
/// "name plus one tight argument" shape.
fn smart_coder_tool_text(event: &Value) -> String {
    let tool = event.get("tool").and_then(Value::as_str).unwrap_or("tool");
    let arg = event.get("arg").and_then(Value::as_str).unwrap_or("");
    if arg.is_empty() {
        tool.to_string()
    } else {
        format!("{tool} {}", collapse_and_clip(arg, 160))
    }
}

/// `smartCoderSummarize(ev, at)`: the final `ChatMessage{role:"agent"}` of a turn, a tool call,
/// a stall and the run's own verification/end, for reading a stored transcript back. The
/// matching `ChatMessage{role:"you"}` that opens every turn is skipped: it just echoes the
/// prompt the transcript already shows.
fn smart_coder_summarize(event: &Value, at: i64) -> Vec<SessionEvent> {
    let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
    match event_type {
        "ChatMessage" if event.get("role").and_then(Value::as_str) == Some("agent") => {
            let text = event.get("text").and_then(Value::as_str).unwrap_or("");
            if text.is_empty() {
                Vec::new()
            } else {
                vec![SessionEvent {
                    at,
                    kind: EventKind::Text,
                    text: clip(text, 800),
                }]
            }
        }
        "ToolCall" => vec![SessionEvent {
            at,
            kind: EventKind::Tool,
            text: smart_coder_tool_text(event),
        }],
        "Stalled" => vec![SessionEvent {
            at,
            kind: EventKind::Result,
            text: "Stalled".to_string(),
        }],
        "Verification" => {
            let green = event.get("green").and_then(Value::as_bool).unwrap_or(false);
            vec![SessionEvent {
                at,
                kind: EventKind::Result,
                text: if green { "Verified" } else { "Verification failed" }.to_string(),
            }]
        }
        _ => Vec::new(),
    }
}

/// The per-session `EngineReader` for smart-coder: the turn's `ChatMessage{role:"agent"}` is both
/// the result and its own end-of-turn marker, so there's no separate state to accumulate across
/// lines the way pi/Codex track a running "last assistant text".
pub struct SmartCoderReader {
    schema: Value,
}

impl SmartCoderReader {
    pub fn new(schema: Value) -> Self {
        Self { schema }
    }
}

impl EngineReader for SmartCoderReader {
    fn line(&mut self, line: &str, known_session_id: &str) -> Option<SessionResult> {
        let event: Value = serde_json::from_str(line).ok()?;
        if event.get("type").and_then(Value::as_str) != Some("ChatMessage") {
            return None;
        }
        if event.get("role").and_then(Value::as_str) != Some("agent") {
            // The "you" echo of our own prompt — not the turn's end.
            return None;
        }
        let text = event.get("text").and_then(Value::as_str).unwrap_or("");

        // Preflight or the run itself failed: `agent_text = format!("error: {e}")`, with no
        // other events at all (`agent_rpc.rs`).
        if let Some(message) = text.strip_prefix("error: ") {
            return Some(SessionResult {
                ok: false,
                subtype: "error".to_string(),
                structured: None,
                error: Some(format!("smart-coder: {message}")),
                cost_usd: None,
                session_id: known_session_id.to_string(),
                limit_hit: false,
                signed_out: false,
                context_tokens: None,
                usage: None,
                tokens: None,
            });
        }

        let structured = extract_json(text);
        let errors = structured
            .as_ref()
            .map(|v| check_schema(&self.schema, v, ""))
            .unwrap_or_default();
        let ok = structured.is_some() && errors.is_empty();
        let subtype = if ok { "ok" } else { "invalid_result" }.to_string();
        let error = if !errors.is_empty() {
            Some(errors.join("; "))
        } else if structured.is_none() {
            Some("No structured output returned".to_string())
        } else {
            None
        };

        Some(SessionResult {
            ok,
            subtype,
            structured: if errors.is_empty() { structured } else { None },
            error,
            cost_usd: None,
            session_id: known_session_id.to_string(),
            limit_hit: false,
            signed_out: false,
            context_tokens: None,
            usage: None,
            tokens: None,
        })
    }

    /// The process exited with no `ChatMessage{role:"agent"}` at all: report that as a failure,
    /// naming the exit code, with the end of stderr attached (`noResult`).
    fn no_result(&self, exit_code: Option<i32>, stderr: &str, known_session_id: &str) -> SessionResult {
        exited_without_result("smart-coder", exit_code, stderr, known_session_id)
    }
}

/// The smart-coder engine: `resolveSmartCoder`, `smartCoderArgs`, `smartCoderPrompt` and the
/// `ChatMessage{role:"agent"}` reader above, behind the `Engine` interface the runner calls
/// through. Nothing to prepare before it's spawned, so `prepare` stays the trait's default no-op.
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
        Box::new(SmartCoderReader::new(spec.schema.clone()))
    }

    fn summarize(&self, event: &Value, at: i64) -> Vec<SessionEvent> {
        smart_coder_summarize(event, at)
    }
}

#[cfg(test)]
fn base_spec(cwd: &std::path::Path) -> SessionSpec {
    super::engine::test_spec(cwd, "plan the board")
}

#[cfg(test)]
mod tests {
    use super::*;

    // smart_coder_args / smart_coder_prompt

    #[test]
    fn smart_coder_args_passes_the_model_and_the_session_id_for_both_fresh_and_resume() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = base_spec(dir.path());
        spec.start = SessionStart::Fresh("s-1".to_string());
        assert_eq!(
            smart_coder_args(&spec),
            vec!["agent", "--json", "--model", "sonnet", "--session-id", "s-1"]
        );

        spec.start = SessionStart::Resume("s-1".to_string());
        assert_eq!(
            smart_coder_args(&spec),
            vec!["agent", "--json", "--model", "sonnet", "--session-id", "s-1"]
        );
    }

    #[test]
    fn smart_coder_args_omits_the_model_flag_when_empty_and_the_session_id_when_ephemeral() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = base_spec(dir.path());
        spec.model = String::new();
        spec.start = SessionStart::Ephemeral;
        assert_eq!(smart_coder_args(&spec), vec!["agent", "--json"]);
    }

    #[test]
    fn smart_coder_prompt_is_one_json_line_ending_in_a_newline() {
        let dir = tempfile::tempdir().unwrap();
        let spec = base_spec(dir.path());
        let text = smart_coder_prompt(&spec);
        assert!(text.ends_with('\n'));
        let line = text.trim_end();
        assert_eq!(
            line.matches('\n').count(),
            0,
            "exactly one line, as the RPC protocol reads it"
        );
        let parsed: Value = serde_json::from_str(line).unwrap();
        assert_eq!(parsed["type"], "prompt");
        let message = parsed["message"].as_str().unwrap();
        assert!(message.starts_with(&spec.prompt));
        assert!(message.contains("```json block"));
        assert!(message.ends_with(&spec.schema.to_string()));
    }

    // smart_coder_tool_text / smart_coder_summarize

    #[test]
    fn smart_coder_summarize_reports_the_agents_reply_a_tool_call_a_stall_and_verification() {
        assert_eq!(
            smart_coder_summarize(&json!({"type": "ChatMessage", "role": "agent", "text": "done"}), 1)[0].text,
            "done"
        );
        assert_eq!(
            smart_coder_summarize(&json!({"type": "ChatMessage", "role": "you", "text": "do it"}), 1),
            Vec::new(),
            "the echoed prompt isn't repeated"
        );
        assert_eq!(
            smart_coder_summarize(
                &json!({"type": "ToolCall", "tool": "read_file", "arg": "src/mod.rs"}),
                1
            )[0]
            .text,
            "read_file src/mod.rs"
        );
        assert_eq!(
            smart_coder_summarize(&json!({"type": "ToolCall", "tool": "run_command", "arg": ""}), 1)[0].text,
            "run_command"
        );
        assert_eq!(
            smart_coder_summarize(&json!({"type": "Stalled", "trigger": "loop"}), 1)[0].text,
            "Stalled"
        );
        assert_eq!(
            smart_coder_summarize(
                &json!({"type": "Verification", "green": true, "summary": "ok", "full": "ok"}),
                1
            )[0]
            .text,
            "Verified"
        );
        assert_eq!(
            smart_coder_summarize(
                &json!({"type": "Verification", "green": false, "summary": "", "full": ""}),
                1
            )[0]
            .text,
            "Verification failed"
        );
        assert_eq!(
            smart_coder_summarize(&json!({"type": "RunStarted", "task": "x", "prompt_budget": 1}), 1),
            Vec::new()
        );
    }

    // SmartCoderReader::line

    #[test]
    fn reader_returns_the_structured_result_from_the_agents_chat_message() {
        let mut r = SmartCoderReader::new(
            json!({"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}),
        );
        assert!(
            r.line(r#"{"type":"ChatMessage","role":"you","text":"do it"}"#, "known")
                .is_none()
        );
        let result = r
            .line(
                r#"{"type":"ChatMessage","role":"agent","text":"```json\n{\"ok\":true}\n```"}"#,
                "known",
            )
            .unwrap();
        assert!(result.ok);
        assert_eq!(result.subtype, "ok");
        assert_eq!(result.structured, Some(json!({"ok": true})));
        assert_eq!(result.session_id, "known");
        assert_eq!(result.error, None);
    }

    #[test]
    fn reader_names_a_schema_miss_as_invalid_result() {
        let mut r = SmartCoderReader::new(
            json!({"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}),
        );
        let result = r
            .line(
                r#"{"type":"ChatMessage","role":"agent","text":"```json\n{\"ok\":\"yes\"}\n```"}"#,
                "known",
            )
            .unwrap();
        assert!(!result.ok);
        assert_eq!(result.subtype, "invalid_result");
        assert_eq!(result.structured, None);
        assert!(result.error.unwrap().contains("ok: must be a boolean"));
    }

    #[test]
    fn reader_reports_no_structured_output_when_the_reply_has_none() {
        let mut r = SmartCoderReader::new(json!({"type": "object"}));
        let result = r
            .line(r#"{"type":"ChatMessage","role":"agent","text":"I forgot"}"#, "known")
            .unwrap();
        assert!(!result.ok);
        assert_eq!(result.error, Some("No structured output returned".to_string()));
    }

    #[test]
    fn reader_reports_a_preflight_or_run_failure_as_a_smart_coder_error() {
        let mut r = SmartCoderReader::new(json!({"type": "object"}));
        let result = r
            .line(
                r#"{"type":"ChatMessage","role":"agent","text":"error: model endpoint unreachable"}"#,
                "known",
            )
            .unwrap();
        assert!(!result.ok);
        assert_eq!(result.subtype, "error");
        assert_eq!(
            result.error,
            Some("smart-coder: model endpoint unreachable".to_string())
        );
    }

    #[test]
    fn reader_ignores_every_other_event_until_the_agents_chat_message() {
        let mut r = SmartCoderReader::new(json!({"type": "object"}));
        assert!(
            r.line(r#"{"type":"ToolCall","tool":"read_file","arg":"a.rs"}"#, "known")
                .is_none()
        );
        assert!(r.line(r#"{"type":"Stalled","trigger":"loop"}"#, "known").is_none());
    }

    // SmartCoderReader::no_result

    #[test]
    fn no_result_names_the_exit_code_and_tails_stderr() {
        let r = SmartCoderReader::new(json!({"type": "object"}));
        let long_stderr = format!("  {}  ", "x".repeat(2000));
        let result = r.no_result(Some(1), &long_stderr, "known");
        assert!(!result.ok);
        assert_eq!(result.subtype, "exited");
        assert_eq!(result.session_id, "known");
        assert!(
            result
                .error
                .unwrap()
                .starts_with("smart-coder exited with code 1 and no result.")
        );
    }

    // SmartCoderEngine dispatch

    #[test]
    fn engine_dispatches_id_args_prompt_and_reader_through_the_trait() {
        let dir = tempfile::tempdir().unwrap();
        let engine = SmartCoderEngine;
        let spec = base_spec(dir.path());
        assert_eq!(engine.id(), EngineId::SmartCoder);
        assert_eq!(engine.args(&spec), smart_coder_args(&spec));
        assert_eq!(engine.env(&spec), Vec::<(String, String)>::new());
        assert_eq!(engine.prompt(&spec), smart_coder_prompt(&spec));
        assert!(engine.prepare(&spec).is_ok());
        let mut reader = engine.reader(&spec);
        assert!(
            reader
                .line(r#"{"type":"ChatMessage","role":"you","text":"hi"}"#, "known")
                .is_none()
        );
        assert!(
            reader
                .line(
                    r#"{"type":"ChatMessage","role":"agent","text":"```json\n{}\n```"}"#,
                    "known"
                )
                .unwrap()
                .ok
        );
    }
}
