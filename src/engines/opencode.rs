//! The OpenCode engine: `opencode run --format json -m provider/model [-s session] "<message>"`,
//! behind the `Engine` interface the runner calls through. Following
//! docs/specs/engines/16-the-opencode-engine.md. Expert sessions only — never a machine-wide
//! default.
//!
//! Unlike every other engine here, OpenCode's `run` takes its message as a CLI argument, not
//! something it reads off stdin (its own `--file`/piped-stdin support is for *attaching* input,
//! not how the one conversational turn is driven) — so `args()` carries the full prompt (with the
//! fenced-JSON result instructions appended) as its own final argument, and `prompt()` returns an
//! empty string: the runner still writes it and closes stdin right after, harmlessly, since `run`
//! never reads stdin for its message. This is a deliberate, documented exception to the "the
//! prompt is never in the args" convention every other engine here follows (`engine.rs`'s own doc
//! comment on `Engine::args`) — OpenCode's `run` gives no other way to send it, and a prompt long
//! enough to approach Windows's command-line length limit is the tradeoff accepted for it
//! (docs/specs/engines/16-the-opencode-engine.md).
//!
//! OpenCode assigns its own session id (`sessionID` on every event, `ses_...`), so a resume is
//! tracked the same way Codex's thread id is (`codex.rs`): learned from the first turn's events,
//! kept in a static map keyed by our own session id, and passed back with `-s` on a follow-up. A
//! restart loses the map, so (like Codex, like pi) a follow-up after one starts fresh rather than
//! resuming.
//!
//! No `--dangerously-skip-permissions` is ever passed — conservative, matching the repo's stance
//! against bypassing an engine's own permission mechanism (CLAUDE.md). An OpenCode install with no
//! `permission` config of its own may then stall on its first permission-requiring action,
//! bounded by the runner's own watchdog; see the spec for the tradeoff.
use crate::env::Env;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use anyhow::Result;
use regex::Regex;
use serde_json::Value;

use super::engine::{
    Engine, EngineId, EngineReader, EventKind, SessionEvent, SessionResult, SessionSpec, SessionStart, Tokens,
    exited_without_result,
};
use super::json_result::{check_schema, extract_json, fenced_json_instructions};
use super::resolve::resolve_opencode;
use crate::text::{clip, collapse_and_clip, is_blank};

/// OpenCode's own words for a rate limit, from a crash's stderr or an `error` event's text.
static LIMIT_TEXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)usage limit|rate limit|\b429\b").unwrap());

/// OpenCode's own session id for each of our session ids, learned from any event's `sessionID`
/// field, so a resume can find it.
static SESSIONS: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn remember_session(session_id: &str, opencode_session: &str) {
    if let Ok(mut sessions) = SESSIONS.lock() {
        sessions.insert(session_id.to_string(), opencode_session.to_string());
    }
}

fn opencode_session_of(session_id: &str) -> Option<String> {
    SESSIONS.lock().ok()?.get(session_id).cloned()
}

/// `openCodeArgs(spec, resume)`: json output, the chosen model (empty lets OpenCode's own config
/// pick), OpenCode's own session id to continue when one is already known for this session
/// (`opencode_session_of`), and the message — the task plus the same fenced-JSON result
/// instructions pi and Codex use (OpenCode has no `--json-schema` either) — as the final argument
/// (see the module doc).
fn opencode_args(spec: &SessionSpec, resume: Option<&str>) -> Vec<String> {
    let mut args = vec!["run".to_string(), "--format".to_string(), "json".to_string()];
    if !spec.model.is_empty() {
        args.push("-m".to_string());
        args.push(spec.model.clone());
    }
    if let Some(session) = resume {
        args.push("-s".to_string());
        args.push(session.to_string());
    }
    args.push(format!("{}\n\n{}", spec.prompt, fenced_json_instructions(&spec.schema)));
    args
}

/// The `error` event's own message: `error.data.message` when present (the shape of the one
/// genuine error this was grounded against — a free-tier version-gate rejection), else
/// `error.name`, else a generic fallback.
fn opencode_error_text(event: &Value) -> String {
    event
        .get("error")
        .and_then(|e| e.get("data"))
        .and_then(|d| d.get("message"))
        .and_then(Value::as_str)
        .or_else(|| event.get("error").and_then(|e| e.get("name")).and_then(Value::as_str))
        .unwrap_or("error")
        .to_string()
}

/// A `tool_use` event's tool name plus its one tight argument, the same "name plus one argument"
/// shape pi's own `piToolText` uses — `part.state.input` isn't always a plain string, so a
/// compact rendering of whatever it is stands in when it isn't.
fn opencode_tool_text(part: &Value) -> String {
    let tool = part.get("tool").and_then(Value::as_str).unwrap_or("tool");
    let input = part.get("state").and_then(|s| s.get("input"));
    let arg = match input {
        Some(Value::String(s)) => s.clone(),
        Some(v @ (Value::Object(_) | Value::Array(_))) => v.to_string(),
        _ => String::new(),
    };
    if arg.is_empty() {
        tool.to_string()
    } else {
        format!("{tool} {}", collapse_and_clip(&arg, 160))
    }
}

/// A `step_finish` event's own token counts (`part.tokens.input`/`.output`, with cache reads under
/// `.cache.read`), when it reports any.
fn opencode_tokens(tokens: &Value) -> Option<Tokens> {
    let input = tokens.get("input").and_then(Value::as_u64)?;
    let output = tokens.get("output").and_then(Value::as_u64).unwrap_or(0);
    let cache = tokens
        .get("cache")
        .and_then(|c| c.get("read"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some(Tokens { input, output, cache })
}

/// `openCodeSummarize(ev, at)`: the model's own text, a tool call, an error and the run's end, for
/// reading a stored transcript back.
fn opencode_summarize(event: &Value, at: i64) -> Vec<SessionEvent> {
    let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
    match event_type {
        "text" => {
            let text = event
                .get("part")
                .and_then(|p| p.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("");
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
        "tool_use" => event
            .get("part")
            .map(|part| {
                vec![SessionEvent {
                    at,
                    kind: EventKind::Tool,
                    text: opencode_tool_text(part),
                }]
            })
            .unwrap_or_default(),
        "error" => vec![SessionEvent {
            at,
            kind: EventKind::Result,
            text: format!("Error: {}", opencode_error_text(event)),
        }],
        "step_finish" => {
            let reason = event
                .get("part")
                .and_then(|p| p.get("reason"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if reason == "stop" {
                vec![SessionEvent {
                    at,
                    kind: EventKind::Result,
                    text: "Finished".to_string(),
                }]
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

/// The per-session `EngineReader` for OpenCode: a `step_finish` whose `part.reason` is `"stop"` is
/// its own end-of-turn marker (there's no separate `result` event); the last non-empty `"text"`
/// event's `part.text` carries the final reply to read the structured result from, the same
/// running-last-text shape pi's reader keeps.
pub struct OpenCodeReader {
    schema: Value,
    last_text: String,
}

impl OpenCodeReader {
    pub fn new(schema: Value) -> Self {
        Self {
            schema,
            last_text: String::new(),
        }
    }

    fn failed(&self, known_session_id: &str, error: &str) -> SessionResult {
        SessionResult {
            ok: false,
            subtype: "error".to_string(),
            structured: None,
            error: Some(format!("opencode: {error}")),
            cost_usd: None,
            session_id: known_session_id.to_string(),
            limit_hit: LIMIT_TEXT.is_match(error),
            signed_out: false,
            context_tokens: None,
            usage: None,
            tokens: None,
        }
    }

    fn completed(&self, part: Option<&Value>, known_session_id: &str) -> SessionResult {
        let structured = extract_json(&self.last_text);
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
        let tokens = part.and_then(|p| p.get("tokens")).and_then(opencode_tokens);
        let cost_usd = part.and_then(|p| p.get("cost")).and_then(Value::as_f64);
        SessionResult {
            ok,
            subtype,
            structured: if errors.is_empty() { structured } else { None },
            error,
            cost_usd,
            session_id: known_session_id.to_string(),
            limit_hit: false,
            signed_out: false,
            context_tokens: None,
            usage: None,
            tokens,
        }
    }
}

impl EngineReader for OpenCodeReader {
    fn line(&mut self, line: &str, known_session_id: &str) -> Option<SessionResult> {
        let event: Value = serde_json::from_str(line).ok()?;
        if let Some(session) = event.get("sessionID").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            remember_session(known_session_id, session);
        }
        let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
        match event_type {
            "text" => {
                let text = event
                    .get("part")
                    .and_then(|p| p.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !is_blank(text) {
                    self.last_text = text.to_string();
                }
                None
            }
            "error" => Some(self.failed(known_session_id, &opencode_error_text(&event))),
            "step_finish" => {
                let part = event.get("part");
                let reason = part.and_then(|p| p.get("reason")).and_then(Value::as_str).unwrap_or("");
                if reason != "stop" {
                    return None;
                }
                Some(self.completed(part, known_session_id))
            }
            _ => None,
        }
    }

    /// The process exited with no `step_finish { reason: "stop" }` (and no `error`) at all:
    /// report that as a failure, naming the exit code, with the end of stderr attached.
    fn no_result(&self, exit_code: Option<i32>, stderr: &str, known_session_id: &str) -> SessionResult {
        let mut result = exited_without_result("opencode", exit_code, stderr, known_session_id);
        result.limit_hit = LIMIT_TEXT.is_match(stderr);
        result
    }
}

/// The OpenCode engine: `resolveOpenCode`, `openCodeArgs` and the `step_finish` reader above,
/// behind the `Engine` interface the runner calls through. Nothing to prepare before it's spawned,
/// so `prepare` stays the trait's default no-op.
pub struct OpenCodeEngine;

impl Engine for OpenCodeEngine {
    fn id(&self) -> EngineId {
        EngineId::OpenCode
    }

    fn binary(&self, env: &Env, windows: bool, path_dirs: &[PathBuf]) -> Result<PathBuf> {
        resolve_opencode(env, windows, path_dirs)
    }

    fn args(&self, spec: &SessionSpec) -> Vec<String> {
        let resume = match &spec.start {
            SessionStart::Resume(id) => opencode_session_of(id),
            _ => None,
        };
        opencode_args(spec, resume.as_deref())
    }

    fn env(&self, _spec: &SessionSpec) -> Vec<(String, String)> {
        Vec::new()
    }

    fn prompt(&self, _spec: &SessionSpec) -> String {
        // The message goes in as the final argument (see the module doc) — `run` never reads
        // stdin for it, so there's nothing to send here.
        String::new()
    }

    fn reader(&self, spec: &SessionSpec) -> Box<dyn EngineReader> {
        Box::new(OpenCodeReader::new(spec.schema.clone()))
    }

    fn summarize(&self, event: &Value, at: i64) -> Vec<SessionEvent> {
        opencode_summarize(event, at)
    }
}

#[cfg(test)]
fn base_spec(cwd: &std::path::Path) -> SessionSpec {
    let mut spec = super::engine::test_spec(cwd, "plan the board");
    spec.model = "anthropic/claude-sonnet".to_string();
    spec
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // opencode_args

    #[test]
    fn opencode_args_carries_the_model_and_the_message_as_its_own_argument() {
        let dir = tempfile::tempdir().unwrap();
        let spec = base_spec(dir.path());
        let args = opencode_args(&spec, None);
        assert_eq!(args[..5], ["run", "--format", "json", "-m", "anthropic/claude-sonnet"]);
        assert!(args.len() == 6, "no -s flag with no resume");
        assert!(args.last().unwrap().starts_with(&spec.prompt));
        assert!(args.last().unwrap().contains("```json block"));
    }

    #[test]
    fn opencode_args_passes_minus_s_when_a_session_is_already_known() {
        let dir = tempfile::tempdir().unwrap();
        let spec = base_spec(dir.path());
        let args = opencode_args(&spec, Some("ses_abc"));
        assert_eq!(&args[5..7], &["-s", "ses_abc"]);
    }

    #[test]
    fn opencode_args_omits_the_model_flag_when_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = base_spec(dir.path());
        spec.model = String::new();
        assert_eq!(opencode_args(&spec, None)[..3], ["run", "--format", "json"]);
    }

    // resume tracking

    #[test]
    fn a_resume_of_a_session_with_a_known_opencode_session_passes_it_and_an_unknown_one_starts_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let engine = OpenCodeEngine;
        remember_session("known-session", "ses_9");

        let mut spec = base_spec(dir.path());
        spec.start = SessionStart::Resume("known-session".to_string());
        assert!(engine.args(&spec).contains(&"ses_9".to_string()));

        spec.start = SessionStart::Resume("never-seen-session".to_string());
        assert!(!engine.args(&spec).contains(&"-s".to_string()));
    }

    // opencode_tool_text / opencode_tokens / opencode_error_text

    #[test]
    fn opencode_tool_text_reads_a_string_input_or_renders_an_object_one() {
        assert_eq!(
            opencode_tool_text(&json!({"tool": "bash", "state": {"input": "cargo test"}})),
            "bash cargo test"
        );
        assert_eq!(opencode_tool_text(&json!({"tool": "read", "state": {}})), "read");
        assert_eq!(
            opencode_tool_text(&json!({"tool": "edit", "state": {"input": {"path": "a.rs"}}})),
            format!("edit {}", json!({"path": "a.rs"}))
        );
    }

    #[test]
    fn opencode_tokens_reads_input_output_and_cache_read() {
        let tokens = opencode_tokens(&json!({"input": 10, "output": 4, "cache": {"read": 3}})).unwrap();
        assert_eq!(
            tokens,
            Tokens {
                input: 10,
                output: 4,
                cache: 3
            }
        );
        assert!(
            opencode_tokens(&json!({"output": 4})).is_none(),
            "no input means no token count at all"
        );
    }

    #[test]
    fn opencode_error_text_prefers_the_data_message_then_the_name() {
        assert_eq!(
            opencode_error_text(&json!({"error": {"name": "APIError", "data": {"message": "rate limited"}}})),
            "rate limited"
        );
        assert_eq!(opencode_error_text(&json!({"error": {"name": "APIError"}})), "APIError");
        assert_eq!(opencode_error_text(&json!({})), "error");
    }

    // opencode_summarize

    #[test]
    fn opencode_summarize_reports_text_a_tool_call_an_error_and_the_runs_end() {
        assert_eq!(
            opencode_summarize(&json!({"type": "text", "part": {"text": "hi"}}), 1)[0].text,
            "hi"
        );
        assert_eq!(
            opencode_summarize(
                &json!({"type": "tool_use", "part": {"tool": "bash", "state": {"input": "ls"}}}),
                1
            )[0]
            .text,
            "bash ls"
        );
        assert_eq!(
            opencode_summarize(&json!({"type": "error", "error": {"name": "APIError"}}), 1)[0].text,
            "Error: APIError"
        );
        assert_eq!(
            opencode_summarize(&json!({"type": "step_finish", "part": {"reason": "stop"}}), 1)[0].text,
            "Finished"
        );
        assert_eq!(
            opencode_summarize(&json!({"type": "step_finish", "part": {"reason": "tool-calls"}}), 1),
            Vec::new()
        );
    }

    // OpenCodeReader::line

    #[test]
    fn reader_returns_the_structured_result_once_step_finish_stops() {
        let mut r = OpenCodeReader::new(
            json!({"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}),
        );
        assert!(
            r.line(
                r#"{"type":"text","sessionID":"ses_1","part":{"text":"```json\n{\"ok\":true}\n```"}}"#,
                "known"
            )
            .is_none()
        );
        let result = r
            .line(
                r#"{"type":"step_finish","sessionID":"ses_1","part":{"reason":"stop"}}"#,
                "known",
            )
            .unwrap();
        assert!(result.ok);
        assert_eq!(result.subtype, "ok");
        assert_eq!(result.structured, Some(json!({"ok": true})));
        assert_eq!(result.session_id, "known");
        assert_eq!(
            opencode_session_of("known").as_deref(),
            Some("ses_1"),
            "the session id is learned as events arrive"
        );
    }

    #[test]
    fn reader_does_not_stop_on_a_tool_calls_step_finish() {
        let mut r = OpenCodeReader::new(json!({"type": "object"}));
        r.line(r#"{"type":"text","part":{"text":"```json\n{}\n```"}}"#, "known");
        assert!(
            r.line(r#"{"type":"step_finish","part":{"reason":"tool-calls"}}"#, "known")
                .is_none()
        );
        assert!(
            r.line(r#"{"type":"step_finish","part":{"reason":"stop"}}"#, "known")
                .unwrap()
                .ok
        );
    }

    #[test]
    fn reader_names_a_schema_miss_as_invalid_result() {
        let mut r = OpenCodeReader::new(
            json!({"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}),
        );
        r.line(
            r#"{"type":"text","part":{"text":"```json\n{\"ok\":\"yes\"}\n```"}}"#,
            "known",
        );
        let result = r
            .line(r#"{"type":"step_finish","part":{"reason":"stop"}}"#, "known")
            .unwrap();
        assert!(!result.ok);
        assert_eq!(result.subtype, "invalid_result");
        assert!(result.error.unwrap().contains("ok: must be a boolean"));
    }

    #[test]
    fn reader_reports_an_error_event_immediately_as_the_turns_result() {
        let mut r = OpenCodeReader::new(json!({"type": "object"}));
        let result = r
            .line(
                r#"{"type":"error","sessionID":"ses_2","error":{"name":"APIError","data":{"message":"Update OpenCode to the latest version to use free models."}}}"#,
                "known",
            )
            .unwrap();
        assert!(!result.ok);
        assert_eq!(result.subtype, "error");
        assert_eq!(
            result.error,
            Some("opencode: Update OpenCode to the latest version to use free models.".to_string())
        );
        assert!(!result.limit_hit, "a version-gate rejection isn't a rate limit");
    }

    #[test]
    fn reader_flags_a_rate_limit_error_from_its_own_text() {
        let mut r = OpenCodeReader::new(json!({"type": "object"}));
        let result = r
            .line(
                r#"{"type":"error","error":{"name":"APIError","data":{"message":"rate limit exceeded"}}}"#,
                "known",
            )
            .unwrap();
        assert!(result.limit_hit);
    }

    #[test]
    fn reader_keeps_the_last_non_empty_text_across_several_text_events() {
        let mut r = OpenCodeReader::new(json!({"type": "object"}));
        r.line(r#"{"type":"text","part":{"text":"```json\n{}\n```"}}"#, "known");
        r.line(r#"{"type":"text","part":{"text":""}}"#, "known");
        let result = r
            .line(r#"{"type":"step_finish","part":{"reason":"stop"}}"#, "known")
            .unwrap();
        assert!(
            result.ok,
            "an empty follow-up text event doesn't erase the earlier reply"
        );
    }

    // OpenCodeReader::no_result

    #[test]
    fn no_result_names_the_exit_code_tails_stderr_and_flags_a_limit_from_its_text() {
        let r = OpenCodeReader::new(json!({"type": "object"}));
        let result = r.no_result(Some(1), "rate limit exceeded", "known");
        assert!(!result.ok);
        assert_eq!(result.subtype, "exited");
        assert!(
            result
                .error
                .unwrap()
                .starts_with("opencode exited with code 1 and no result.")
        );
        assert!(result.limit_hit);
    }

    // OpenCodeEngine dispatch

    #[test]
    fn engine_dispatches_id_args_prompt_and_reader_through_the_trait() {
        let dir = tempfile::tempdir().unwrap();
        let engine = OpenCodeEngine;
        let spec = base_spec(dir.path());
        assert_eq!(engine.id(), EngineId::OpenCode);
        assert_eq!(engine.args(&spec), opencode_args(&spec, None));
        assert_eq!(engine.env(&spec), Vec::<(String, String)>::new());
        assert_eq!(engine.prompt(&spec), String::new());
        assert!(engine.prepare(&spec).is_ok());
        let mut reader = engine.reader(&spec);
        reader.line(r#"{"type":"text","part":{"text":"```json\n{}\n```"}}"#, "known");
        assert!(
            reader
                .line(r#"{"type":"step_finish","part":{"reason":"stop"}}"#, "known")
                .unwrap()
                .ok
        );
    }
}
