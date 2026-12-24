//! The OpenCode engine: `opencode run --format json` with the prompt on stdin, behind the `Engine` interface the
//! runner calls through (docs/specs/engines/15-the-opencode-engine.md). Like pi it never resumes: the runner's own
//! transcript is the session's identity, and a follow-up starts a fresh OpenCode session.
use crate::env::Env;
use std::path::PathBuf;

use anyhow::Result;
use serde_json::Value;

use super::engine::{
    Engine, EngineId, EngineReader, EventKind, SessionEvent, SessionResult, SessionSpec, exited_without_result,
};
use super::json_result::{event_type, fenced_json_instructions, final_text_result};
use super::resolve::{home, resolve_opencode};
use crate::text::{clip, collapse_and_clip, is_blank};

/// The step reason OpenCode gives when a step ends only to run its tools; any other ends the run.
const TOOL_STEP: &str = "tool-calls";

/// json events, the tier's model when one is set (`provider/model`; empty or unset is OpenCode's own default), and
/// OpenCode's read-only `plan` agent for a role that only reads. Never `--auto`.
fn opencode_args(spec: &SessionSpec) -> Vec<String> {
    let mut args = vec!["run".to_string(), "--format".to_string(), "json".to_string()];
    if let Some(model) = crate::tier_models::session_model(EngineId::OpenCode, &spec.model).filter(|m| !m.is_empty()) {
        args.push("-m".to_string());
        args.push(model);
    }
    if spec.readonly {
        args.push("--agent".to_string());
        args.push("plan".to_string());
    }
    args
}

fn opencode_prompt(spec: &SessionSpec) -> String {
    format!("{}\n\n{}", spec.prompt, fenced_json_instructions(&spec.schema))
}

fn part(event: &Value) -> &Value {
    event.get("part").unwrap_or(&Value::Null)
}

/// The run's last step: a `step_finish` whose reason isn't a pause to run tools.
fn run_finished(event: &Value) -> bool {
    event.get("type").and_then(Value::as_str) == Some("step_finish")
        && part(event).get("reason").and_then(Value::as_str) != Some(TOOL_STEP)
}

/// An `error` event's own words: `error.data.message`, else `error.name`.
fn error_text(event: &Value) -> Option<String> {
    let error = event.get("error")?;
    error
        .pointer("/data/message")
        .or_else(|| error.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// A tool call's key argument (command, file path or pattern), else the tool's name.
fn tool_text(event: &Value) -> String {
    let p = part(event);
    let input = p.pointer("/state/input").unwrap_or(&Value::Null);
    ["command", "filePath", "path", "pattern", "url"]
        .iter()
        .find_map(|k| input.get(k).and_then(Value::as_str))
        .map(|arg| collapse_and_clip(arg, 160))
        .unwrap_or_else(|| p.get("tool").and_then(Value::as_str).unwrap_or("tool").to_string())
}

fn opencode_summarize(event: &Value, at: i64) -> Vec<SessionEvent> {
    let one = |kind, text: String| {
        vec![SessionEvent {
            at,
            kind,
            text,
            extra: Default::default(),
        }]
    };
    match event_type(event) {
        "text" => match part(event).get("text").and_then(Value::as_str) {
            Some(text) if !is_blank(text) => one(EventKind::Text, clip(text.trim(), 800)),
            _ => Vec::new(),
        },
        "tool_use" => one(EventKind::Tool, tool_text(event)),
        "error" => one(
            EventKind::Result,
            format!("OpenCode: {}", error_text(event).unwrap_or_else(|| "error".into())),
        ),
        _ if run_finished(event) => one(EventKind::Result, "Finished".to_string()),
        _ => Vec::new(),
    }
}

/// Keeps the last text part and the last error, and reads the result when the run's last step finishes.
pub struct OpenCodeReader {
    schema: Value,
    last_text: String,
    last_error: Option<String>,
}

impl OpenCodeReader {
    pub fn new(schema: Value) -> Self {
        Self {
            schema,
            last_text: String::new(),
            last_error: None,
        }
    }

    fn failure(&self) -> Option<String> {
        self.last_error.as_ref().map(|e| format!("OpenCode: {e}"))
    }
}

impl EngineReader for OpenCodeReader {
    fn line(&mut self, line: &str, known_session_id: &str) -> Option<SessionResult> {
        let event: Value = serde_json::from_str(line).ok()?;
        match event_type(&event) {
            "text" => {
                if let Some(text) = part(&event)
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|t| !is_blank(t))
                {
                    self.last_text = text.to_string();
                }
            }
            "error" => self.last_error = Some(error_text(&event).unwrap_or_else(|| "error".into())),
            _ => {}
        }
        run_finished(&event).then(|| final_text_result(&self.schema, &self.last_text, self.failure(), known_session_id))
    }

    /// Exited with no last step: OpenCode's own error when it printed one, else the exit code and stderr's tail.
    fn no_result(&self, exit_code: Option<i32>, stderr: &str, known_session_id: &str) -> SessionResult {
        let mut result = exited_without_result("OpenCode", exit_code, stderr, known_session_id);
        if let Some(failure) = self.failure() {
            result.error = Some(failure);
        }
        result
    }
}

pub struct OpenCodeEngine;

impl Engine for OpenCodeEngine {
    fn id(&self) -> EngineId {
        EngineId::OpenCode
    }

    fn binary(&self, env: &Env, windows: bool, path_dirs: &[PathBuf]) -> Result<PathBuf> {
        Ok(resolve_opencode(env, windows, path_dirs, home(env)))
    }

    fn args(&self, spec: &SessionSpec) -> Vec<String> {
        opencode_args(spec)
    }

    fn env(&self, _spec: &SessionSpec) -> Vec<(String, String)> {
        Vec::new()
    }

    fn prompt(&self, spec: &SessionSpec) -> String {
        opencode_prompt(spec)
    }

    fn reader(&self, spec: &SessionSpec) -> Box<dyn EngineReader> {
        Box::new(OpenCodeReader::new(spec.schema.clone()))
    }

    fn summarize(&self, event: &Value, at: i64) -> Vec<SessionEvent> {
        opencode_summarize(event, at)
    }

    fn reply_text(&self, event: &Value) -> Option<String> {
        (event_type(event) == "text")
            .then(|| part(event).get("text").and_then(Value::as_str))?
            .map(str::to_string)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Lines as OpenCode 1.19 prints them, trimmed to the fields read.
    const TOOL: &str = r#"{"type":"tool_use","sessionID":"ses_1","part":{"type":"tool","tool":"read","state":{"status":"completed","input":{"filePath":"/w/a.txt"}}}}"#;
    const TOOL_STEP_END: &str = r#"{"type":"step_finish","part":{"type":"step-finish","reason":"tool-calls","tokens":{"input":10,"output":2}}}"#;
    const LAST_STEP_END: &str =
        r#"{"type":"step_finish","part":{"type":"step-finish","reason":"stop","tokens":{"input":10,"output":2}}}"#;

    fn text(t: &str) -> String {
        json!({"type": "text", "part": {"type": "text", "text": t}}).to_string()
    }

    fn schema() -> Value {
        json!({"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]})
    }

    #[test]
    fn a_model_that_is_no_tiers_goes_to_m_as_is() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = super::super::engine::test_spec(dir.path(), "look");
        spec.model = "anthropic/claude-opus-4-6".to_string();
        assert_eq!(
            opencode_args(&spec),
            ["run", "--format", "json", "-m", "anthropic/claude-opus-4-6"]
        );
    }

    #[test]
    fn args_are_json_events_with_the_plan_agent_only_for_a_reader_and_never_auto() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = super::super::engine::test_spec(dir.path(), "look");
        spec.readonly = true;
        assert_eq!(opencode_args(&spec), ["run", "--format", "json", "--agent", "plan"]);
        spec.readonly = false;
        let writing = opencode_args(&spec);
        assert_eq!(
            writing,
            ["run", "--format", "json"],
            "a Claude tier name is never sent as -m"
        );
        assert!(!writing.iter().any(|a| a == "--auto"));
    }

    #[test]
    fn the_prompt_ends_with_the_schema() {
        let dir = tempfile::tempdir().unwrap();
        let spec = super::super::engine::test_spec(dir.path(), "look");
        let prompt = opencode_prompt(&spec);
        assert!(prompt.starts_with("look") && prompt.contains("```json block"));
        assert!(prompt.ends_with(&spec.schema.to_string()));
    }

    #[test]
    fn the_result_is_read_at_the_last_step_not_a_tool_step() {
        let mut r = OpenCodeReader::new(schema());
        assert!(r.line(TOOL, "known").is_none());
        assert!(r.line(&text("```json\n{\"ok\":true}\n```"), "known").is_none());
        assert!(r.line(TOOL_STEP_END, "known").is_none());
        let result = r.line(LAST_STEP_END, "known").unwrap();
        assert!(result.ok);
        assert_eq!(result.subtype, "ok");
        assert_eq!(result.structured, Some(json!({"ok": true})));
        assert_eq!(result.session_id, "known");
        assert!(!result.limit_hit && result.cost_usd.is_none());
    }

    #[test]
    fn a_schema_miss_is_invalid_result_and_a_missing_block_says_so() {
        let mut r = OpenCodeReader::new(schema());
        r.line(&text("```json\n{\"ok\":\"yes\"}\n```"), "k");
        let miss = r.line(LAST_STEP_END, "k").unwrap();
        assert_eq!((miss.ok, miss.subtype.as_str()), (false, "invalid_result"));
        assert!(miss.error.unwrap().contains("ok: must be a boolean"));

        let mut none = OpenCodeReader::new(schema());
        none.line(&text("I forgot"), "k");
        let result = none.line(LAST_STEP_END, "k").unwrap();
        assert_eq!(result.error.as_deref(), Some("No structured output returned"));
    }

    #[test]
    fn a_blank_text_part_keeps_the_earlier_one() {
        let mut r = OpenCodeReader::new(schema());
        r.line(&text("```json\n{\"ok\":true}\n```"), "k");
        r.line(&text("  "), "k");
        assert!(r.line(LAST_STEP_END, "k").unwrap().ok);
    }

    #[test]
    fn an_error_event_is_the_reason_when_the_process_exits() {
        let mut r = OpenCodeReader::new(schema());
        let error = r#"{"type":"error","sessionID":"s","error":{"name":"UnknownError","data":{"message":"Unexpected server error."}}}"#;
        assert!(r.line(error, "k").is_none());
        let result = r.no_result(Some(1), "", "k");
        assert!(!result.ok);
        assert_eq!(result.subtype, "exited");
        assert_eq!(result.error.as_deref(), Some("OpenCode: Unexpected server error."));
        assert!(!result.limit_hit, "OpenCode never reports a usage limit");

        let bare = OpenCodeReader::new(schema()).no_result(Some(2), "boom", "k");
        assert!(
            bare.error
                .unwrap()
                .starts_with("OpenCode exited with code 2 and no result.")
        );
    }

    #[test]
    fn error_text_falls_back_to_the_name() {
        assert_eq!(
            error_text(&json!({"error": {"name": "ProviderAuthError"}})).as_deref(),
            Some("ProviderAuthError")
        );
        assert_eq!(error_text(&json!({})), None);
    }

    #[test]
    fn the_transcript_shows_text_tools_errors_and_the_end() {
        let summarize = |l: &str| opencode_summarize(&serde_json::from_str(l).unwrap(), 1);
        assert_eq!(
            summarize(&text(" hi ")),
            vec![SessionEvent {
                at: 1,
                kind: EventKind::Text,
                text: "hi".into(),
                extra: Default::default()
            }]
        );
        assert!(summarize(&text("")).is_empty());
        assert_eq!(summarize(TOOL)[0].text, "/w/a.txt");
        assert_eq!(
            summarize(r#"{"type":"tool_use","part":{"tool":"bash","state":{"input":{"command":"cargo  test"}}}}"#)[0]
                .text,
            "cargo test"
        );
        assert_eq!(
            summarize(r#"{"type":"tool_use","part":{"tool":"todowrite","state":{"input":{}}}}"#)[0].text,
            "todowrite"
        );
        assert!(summarize(TOOL_STEP_END).is_empty());
        assert_eq!(summarize(LAST_STEP_END)[0].text, "Finished");
        assert_eq!(
            summarize(r#"{"type":"error","error":{"name":"X"}}"#)[0].text,
            "OpenCode: X"
        );
        assert!(summarize(r#"{"type":"step_start","part":{}}"#).is_empty());
    }

    #[test]
    fn engine_dispatches_through_the_trait() {
        let dir = tempfile::tempdir().unwrap();
        let spec = super::super::engine::test_spec(dir.path(), "go");
        let engine = OpenCodeEngine;
        assert_eq!(engine.id(), EngineId::OpenCode);
        assert_eq!(engine.args(&spec), opencode_args(&spec));
        assert_eq!(engine.prompt(&spec), opencode_prompt(&spec));
        assert!(engine.env(&spec).is_empty() && engine.prepare(&spec).is_ok());
        let named = Env::from_pairs([("RETASKABLE_OPENCODE", "/x/opencode")]);
        assert_eq!(engine.binary(&named, false, &[]).unwrap(), PathBuf::from("/x/opencode"));
        let mut reader = engine.reader(&spec);
        reader.line(&text("```json\n{}\n```"), "k");
        assert!(reader.line(LAST_STEP_END, "k").unwrap().ok);
    }
}
