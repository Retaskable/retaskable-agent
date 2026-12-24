//! The engine-neutral core of a session: what it's asked to do (`SessionSpec`), what it reports
//! back (`SessionResult`), the `Engine` interface each AI tool implements behind
//! `runner::run_session`, and `describe_failure` — following `agent/src/engines/engine.ts` in
//! Retaskable.com (the ground truth this is porting) and docs/specs/engines/02-the-engine-layer.md.
use crate::env::Env;
use std::path::PathBuf;
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use serde_json::Value;

/// `EngineId` in `shared/types.ts`: which AI tool a session runs on. Missing on a `SessionSpec`
/// means `Claude`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineId {
    #[default]
    Claude,
    Cursor,
    Pi,
    Codex,
    #[serde(rename = "opencode")]
    OpenCode,
    #[serde(rename = "smart-coder")]
    SmartCoder,
}

impl EngineId {
    /// Every engine, Claude Code first.
    pub const ALL: [EngineId; 6] = [
        EngineId::Claude,
        EngineId::Cursor,
        EngineId::Pi,
        EngineId::Codex,
        EngineId::OpenCode,
        EngineId::SmartCoder,
    ];

    /// An engine that never resumes a session: every follow-up starts fresh (engines/03-choosing-the-engine.md
    /// section 3.3).
    pub fn starts_fresh(self) -> bool {
        matches!(
            self,
            EngineId::Pi | EngineId::Codex | EngineId::OpenCode | EngineId::SmartCoder
        )
    }

    /// An engine whose work never falls over to another while it is out (section 3.5): pi, OpenCode and
    /// smart-coder, which run on the person's own providers.
    pub fn never_falls_over(self) -> bool {
        matches!(self, EngineId::Pi | EngineId::OpenCode | EngineId::SmartCoder)
    }
}

impl std::fmt::Display for EngineId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            EngineId::Claude => "claude",
            EngineId::Cursor => "cursor",
            EngineId::Pi => "pi",
            EngineId::Codex => "codex",
            EngineId::OpenCode => "opencode",
            EngineId::SmartCoder => "smart-coder",
        })
    }
}

/// `engineOf`'s id lookup, for a value read back from disk rather than a live `SessionSpec`:
/// missing or unrecognized both mean Claude Code (`engines[id ?? "claude"] ?? claude`).
pub fn engine_id_from_str(id: Option<&str>) -> EngineId {
    match id {
        Some("cursor") => EngineId::Cursor,
        Some("pi") => EngineId::Pi,
        Some("codex") => EngineId::Codex,
        Some("opencode") => EngineId::OpenCode,
        Some("smart-coder") => EngineId::SmartCoder,
        _ => EngineId::Claude,
    }
}

/// How hard a session on the local model thinks (07-orchestrator-loop.md section 7.2): the server's tokens are free but
/// slow, so small work asks for little and planning for much. Sessions elsewhere keep their engine's own default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Effort {
    Low,
    #[default]
    Medium,
    High,
}

impl Effort {
    /// As Claude Code's `--effort` takes it.
    pub fn name(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
        }
    }
}

/// What a session is asked to do, following `engine.ts`'s `SessionSpec`.
#[derive(Debug, Clone)]
pub struct SessionSpec {
    /// Missing means `EngineId::Claude` (`engineOf`, `runner.rs`).
    pub engine: Option<EngineId>,
    /// "opus" | "sonnet" | "haiku", or "local" (a local server has no sign-in or usage limit, and
    /// its tokens cost nothing). A local session's `local` field below carries where that server
    /// is and which model it's running (07-orchestrator-loop.md section 7.2).
    pub model: String,
    pub prompt: String,
    pub schema: Value,
    pub cwd: PathBuf,
    pub max_turns: Option<u32>,
    /// 0 (or anything <= 0) means no cap, matching `claude.ts`'s `budget > 0` check. `run_session_tracked` runs
    /// it as 0 on a Claude subscription (`tiers::signal_on`), whatever the settings say.
    pub budget_usd: f64,
    pub start: SessionStart,
    /// A role that only reads (e.g. a scout): Cursor's `--mode ask` and a read-only allowlist,
    /// Claude Code's `--disallowedTools "Edit Write NotebookEdit"` (`claude.rs`'s
    /// `READONLY_DISALLOWED_TOOLS`). `--permission-mode` itself never changes — that flag is about
    /// not prompting for approval, not about which tools are available.
    pub readonly: bool,
    /// Whether a readonly session may still use Bash (e.g. a scout's or the final reviewer's own
    /// `git diff`). Ignored unless `readonly` is set; a writing session always has Bash. `false`
    /// for a role with no reason to run anything at all (e.g. the playtest planner), so
    /// `claude.rs` disallows Bash outright instead of trusting a pattern denylist to catch every
    /// way a shell command can still write a file.
    pub shell: bool,
    /// Cursor-only settings; `None` means none of a project's `cursor.*` config was given.
    pub cursor: Option<CursorOptions>,
    /// Where this session's local server is, set alongside `model == "local"`
    /// (07-orchestrator-loop.md section 7.2). `claude.rs`'s `local_target(spec)` is the one place
    /// that reads `model` and `local` together to decide whether a session is actually local, so
    /// the args, the environment and the reader can't disagree about it.
    pub local: Option<LocalTarget>,
    /// Whether this session should run inside Claude Code's own sandbox
    /// (04-architecture.md section 4.2): `cfg.sandbox == Auto` and the platform supports it
    /// (`claude.rs`'s `sandbox_supported`/`sandbox_enabled`). Cursor and pi have no sandbox of
    /// their own, so they ignore this field.
    pub sandbox: bool,
    /// Read for a local session only.
    pub effort: Effort,
}

/// A `SessionSpec` for a read-only session with nothing to resume (a `writer`, e.g. release notes'
/// or ideas', both interactive-like-an-ask and run once): no `max_turns` cap, `start:
/// SessionStart::Ephemeral`, `readonly: true`.
#[allow(clippy::too_many_arguments)]
pub fn ephemeral_readonly_spec(
    engine: Option<EngineId>,
    model: String,
    prompt: String,
    schema: Value,
    cwd: PathBuf,
    budget_usd: f64,
    cursor: Option<CursorOptions>,
    local: Option<LocalTarget>,
    sandbox: bool,
    shell: bool,
) -> SessionSpec {
    SessionSpec {
        engine,
        model,
        prompt,
        schema,
        cwd,
        max_turns: None,
        budget_usd,
        start: SessionStart::Ephemeral,
        readonly: true,
        shell,
        cursor,
        local,
        sandbox,
        effort: Effort::default(),
    }
}

/// The engine/model/budget/local/cursor/sandbox bundle every read-only `writer`-style role
/// (release notes, ideas, scouts, the triager) carries alongside its own prompt inputs —
/// factored out so each role's struct holds one `session: EphemeralSessionConfig` field instead
/// of repeating these seven fields and the [`ephemeral_readonly_spec`] call that reads them back
/// off.
#[derive(Debug, Clone)]
pub struct EphemeralSessionConfig<'a> {
    /// A checkout where the session may read specs/diffs/code, per the role's own doc comment.
    pub cwd: &'a std::path::Path,
    pub budget_usd: f64,
    pub model: String,
    pub local: Option<LocalTarget>,
    /// [`crate::engines::engine_for`] with the role's own [`crate::engines::Role`].
    pub engine: Option<EngineId>,
    pub cursor: Option<CursorOptions>,
    pub sandbox: bool,
    /// [`SessionSpec::shell`]: `false` only for a role whose prompt never asks it to run
    /// anything, like the playtest planner.
    pub shell: bool,
}

impl EphemeralSessionConfig<'_> {
    /// [`ephemeral_readonly_spec`] for this bundle, with the caller's own `prompt` and `schema`.
    pub fn spec(&self, prompt: String, schema: Value) -> SessionSpec {
        ephemeral_readonly_spec(
            self.engine,
            self.model.clone(),
            prompt,
            schema,
            self.cwd.to_path_buf(),
            self.budget_usd,
            self.cursor.clone(),
            self.local.clone(),
            self.sandbox,
            self.shell,
        )
    }
}

/// `spec.cursor` in `engine.ts`: the Cursor-specific knobs a `SessionSpec` can carry.
#[derive(Debug, Clone, Default)]
pub struct CursorOptions {
    /// Cursor's own model name (e.g. "gpt-5", "sonnet-4.5"); empty or missing means "auto".
    pub model: Option<String>,
    /// Extra allow entries for a writing session, beyond the fixed list (a project's checks
    /// and `engines.allow`).
    pub allow: Vec<String>,
    /// The code host's CLI program to allow (`"gh"`, `"glab"`), or `None` for a project with no
    /// remote. Only meaningful when this `CursorOptions` itself is present — a `SessionSpec` with
    /// no `cursor` at all defaults to `"gh"` (`cursor.rs`'s `allowlist`/`prepare_cursor`).
    pub cli: Option<String>,
}

/// Where a local session's server is and which model it's running
/// (07-orchestrator-loop.md section 7.2's `local` config).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTarget {
    /// `http://` or `https://` (the computer's settings refuse anything else when local is on).
    pub base_url: String,
    /// The local server's model name, mapped onto Claude Code's own model env vars.
    pub model: String,
}

/// How this session begins, following docs/specs/agent/06.2-implementer.md: a fresh invocation
/// names its own id up front (`--session-id <uuid>`) so a later follow-up can resume it
/// (`claude -p "<follow-up>" --resume <sessionId> ...same flags...`); one that will never be
/// resumed (e.g. a scout) skips persistence entirely.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionStart {
    /// `--no-session-persistence`: no transcript is kept, so there's nothing to resume later.
    Ephemeral,
    /// `--session-id <id>`: a brand new session, started under a known id.
    Fresh(String),
    /// `--resume <id>`: a follow-up that continues a session that already has history.
    Resume(String),
}

/// Claude Code's words when its sign-in on the computer ran out or was never made
/// (claude-signed-out.md section 3.1 / `engine.ts` `SIGNED_OUT`).
static SIGNED_OUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)failed to authenticate|oauth (session|token).*(expired|revoked)|not logged in|please run /login|invalid api key|authentication_error",
    )
    .expect("signed-out pattern")
});

/// Whether `text` (a session's error, or an item's needs-help reason quoting one) says Claude Code
/// is signed out (`signedOutText`).
pub fn signed_out_text(text: Option<&str>) -> bool {
    SIGNED_OUT.is_match(text.unwrap_or(""))
}

/// A Claude Code result that failed only because Claude's sign-in ran out: the computer's problem,
/// not the item's. Plain code on the error's words, never a model's call. A Cursor result never is
/// (`signedOut` in `engine.ts`). `engine` missing means Claude Code.
pub fn is_signed_out(ok: bool, error: Option<&str>, engine: Option<&str>) -> bool {
    engine.unwrap_or("claude") == "claude" && !ok && signed_out_text(error)
}

/// What a session did, following `engine.ts`'s `SessionResult`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionResult {
    pub ok: bool,
    /// The `result` event's `subtype` (e.g. "success", "error_during_execution"), or "exited"
    /// when the process ended with no `result` event at all.
    pub subtype: String,
    pub structured: Option<Value>,
    pub error: Option<String>,
    /// `None` means unknown, not free — Cursor never reports a cost (`can.cost: false`), so this
    /// is never `0.0` standing in for "didn't say."  Claude Code always knows its own (`Some`,
    /// `0.0` for a local model, which really does cost nothing).
    pub cost_usd: Option<f64>,
    pub session_id: String,
    /// The session ended because the usage limit was hit (`limitHit` in `claude.ts`).
    pub limit_hit: bool,
    /// The session ended because Claude Code's sign-in on this computer ran out (claude-signed-out.md).
    pub signed_out: bool,
    /// The last turn's own context size (prompt + cache), not counting subagents' turns.
    pub context_tokens: Option<u64>,
    /// The latest `rate_limit_info` the stream reported (07-orchestrator-loop.md section 7.1),
    /// kept whole and saved as `state.usage` once the implementer session settles. `None` when
    /// the stream never sent one.
    pub usage: Option<Value>,
    /// A result's own token counts (`tokensOf` in `cursor.ts`): Cursor's stand-in for a cost,
    /// since it never reports one. `None` when the engine doesn't report tokens, or reported none.
    pub tokens: Option<Tokens>,
}

/// Seconds from now until a `rejected` usage reading's `resetsAt` (epoch seconds), if it has one ahead. When the weekly window is what rejected it, that is the week's reset: a
/// top-level `rateLimitType: "seven_day"` uses its own `resetsAt`; a reading with `unifiedWindows.seven_day`
/// rejected (or full) takes the later of that window's `resetsAt` and the top-level one.
pub fn resets_in(usage: Option<&Value>) -> Option<std::time::Duration> {
    let usage = usage.filter(|u| u["status"] == "rejected")?;
    let mut at = usage["resetsAt"].as_u64();
    if let Some(week) = usage.get("unifiedWindows").and_then(|w| w.get("seven_day"))
        && (week["status"] == "rejected" || week["utilization"].as_f64().is_some_and(crate::tiers::utilization_full))
    {
        at = at.max(week["resetsAt"].as_u64());
    }
    let now = u64::try_from(crate::telemetry::now_secs()).ok()?;
    at?.checked_sub(now).map(std::time::Duration::from_secs)
}

/// One result's token counts (`tokensOf` in `cursor.ts`). `input` and `output` are what the session was billed for;
/// `cache` (cache reads and writes, when the engine says) is only for the event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache: u64,
}

/// The common shape of every engine's `no_result`: a process that exited with no `result` event
/// at all. Builds the "{name} exited with code N and no result. <stderr tail>" error and a
/// `SessionResult` for it, with every field an individual engine might know better (`limit_hit`,
/// `signed_out`, `cost_usd`, `context_tokens`, `usage`, `session_id`) left at its "unknown"
/// default for the caller to override.
pub fn exited_without_result(
    name: &str,
    exit_code: Option<i32>,
    stderr: &str,
    known_session_id: &str,
) -> SessionResult {
    let code = exit_code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let error = format!(
        "{name} exited with code {code} and no result. {}",
        crate::text::tail(crate::text::plain(stderr).trim(), 1500)
    );
    SessionResult {
        ok: false,
        subtype: "exited".to_string(),
        structured: None,
        error: Some(error),
        cost_usd: None,
        session_id: known_session_id.to_string(),
        limit_hit: false,
        signed_out: false,
        context_tokens: None,
        usage: None,
        tokens: None,
    }
}

/// "hit its $5 budget", "found Claude signed out on this computer (…)", "ended with …"
/// (`describeFailure` in `engine.ts`).
pub fn describe_failure(r: &SessionResult, budget_usd: f64) -> String {
    if r.subtype == "error_max_budget_usd" {
        let spent = format!("${:.2}", r.cost_usd.unwrap_or(0.0));
        return format!("hit its ${budget_usd} budget (spent {spent})");
    }
    if r.limit_hit {
        return "hit the usage limit".to_string();
    }
    if r.signed_out {
        return format!(
            "found Claude signed out on this computer ({})",
            r.error.as_deref().unwrap_or("")
        );
    }
    match &r.error {
        Some(err) if !err.is_empty() && err != &r.subtype => {
            format!("ended with {}: {err}", r.subtype)
        }
        _ => format!("ended with {}", r.subtype),
    }
}

/// One session's reader: turns an engine's raw output lines into a `SessionResult`, following
/// `engine.ts`'s `reader(spec, id)` member — one instance per session.
pub trait EngineReader: Send {
    /// Feeds one line of the engine's output. Returns `Some(result)` once the session is done;
    /// every other line returns `None`, having updated tracked state as a side effect.
    fn line(&mut self, line: &str, known_session_id: &str) -> Option<SessionResult>;
    /// The result just given stands although the process means to go on: it is ended at once, before it changes
    /// anything more (smart-coder, whose own judge refused to let it finish).
    fn cut_short(&self) -> bool {
        false
    }
    /// The process exited with no result reported at all (a crash, or killed before it could
    /// finish): report that as a failure, with `known_session_id` as the result's id.
    fn no_result(&self, exit_code: Option<i32>, stderr: &str, known_session_id: &str) -> SessionResult;
}

/// One line of a transcript, boiled down for a UI drawer to show (`shared/types.ts`'s
/// `SessionEvent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Tool,
    Text,
    Result,
}

/// `shared/types.ts`'s `SessionEvent`: one readable line from a transcript, at the time it
/// happened.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionEvent {
    pub at: i64,
    pub kind: EventKind,
    pub text: String,
    /// A Direct Drive step's detail (`expert/detail.rs`), as the page's optional fields; empty everywhere else.
    pub extra: serde_json::Map<String, Value>,
}

/// What differs per AI tool a session can run on, following `engine.ts`'s `Engine` interface.
/// Everything else — spawning the process, teeing its lines to the run's `.jsonl`, the watchdog,
/// killing — stays in `runner.rs`, the same whichever engine this is.
pub trait Engine: Send + Sync {
    fn id(&self) -> EngineId;
    /// Finds this engine's binary on the computer (`resolveClaude()`/`resolveCursor()`), given the
    /// environment and `PATH` to search, so the search stays pure and testable.
    fn binary(&self, env: &Env, windows: bool, path_dirs: &[PathBuf]) -> Result<PathBuf>;
    /// The invocation's argument list for `spec` (the prompt itself goes in on stdin, so it's
    /// never here — docs/specs/agent/04-architecture.md, clear of Windows's command-line length
    /// limit).
    fn args(&self, spec: &SessionSpec) -> Vec<String>;
    /// Environment variables layered on top of the agent's own for this session.
    fn env(&self, spec: &SessionSpec) -> Vec<(String, String)>;
    /// The prompt as sent to this engine (as is for Claude Code; Cursor appends its own result
    /// instructions, section 5).
    fn prompt(&self, spec: &SessionSpec) -> String;
    /// Readies anything a session needs before it's spawned (Claude Code: a local session's git ignore file; Cursor: the
    /// lane's allowlist and isolate config dirs, sections 4 and 6).
    fn prepare(&self, _spec: &SessionSpec) -> Result<()> {
        Ok(())
    }
    /// A fresh reader for one session.
    fn reader(&self, spec: &SessionSpec) -> Box<dyn EngineReader>;
    /// Turns one stored transcript line back into events, for reading a run back
    /// (`summarize(ev, at)` in `engine.ts`; `readTranscripts`).
    fn summarize(&self, event: &Value, at: i64) -> Vec<SessionEvent>;
    /// The whole text of the model's message this transcript line carries, uncut, when it is one: where an engine with no
    /// native structured output ends its reply with the result's fenced block. `None` for any other line, and for Claude
    /// Code, whose result is its own `structured_output`.
    fn reply_text(&self, _event: &Value) -> Option<String> {
        None
    }
    /// Its process can linger after the result (a sandboxed child still running), so the runner ends
    /// it a moment after one, and the result stands (`endsOnResult`; Codex).
    fn ends_on_result(&self) -> bool {
        false
    }
}

/// A `SessionSpec` test fixture shared by every engine module's tests: cloud, ephemeral, no
/// Cursor or local target. Callers override `prompt`, and whatever else their test needs, on the
/// result.
#[cfg(test)]
pub(crate) fn test_spec(cwd: &std::path::Path, prompt: &str) -> SessionSpec {
    SessionSpec {
        engine: None,
        model: "sonnet".to_string(),
        prompt: prompt.to_string(),
        schema: serde_json::json!({"type": "object"}),
        cwd: cwd.to_path_buf(),
        max_turns: None,
        budget_usd: 0.0,
        start: SessionStart::Ephemeral,
        readonly: false,
        shell: true,
        cursor: None,
        local: None,
        sandbox: false,
        effort: Effort::default(),
    }
}

/// A `SessionResult` test fixture shared by `write_note`'s and `run_round`'s own tests: a result
/// with a cost, and nothing else interesting. Callers set `ok`, `subtype`, `structured` and `error`.
#[cfg(test)]
/// A read-only session config for tests: sonnet, $1, no engine, local or cursor settings.
#[cfg(test)]
pub(crate) fn test_config() -> EphemeralSessionConfig<'static> {
    EphemeralSessionConfig {
        cwd: std::path::Path::new("."),
        budget_usd: 1.0,
        model: "sonnet".into(),
        local: None,
        engine: None,
        cursor: None,
        sandbox: false,
        shell: true,
    }
}

#[cfg(test)]
pub(crate) fn test_result(ok: bool, subtype: &str, structured: Option<Value>, error: Option<&str>) -> SessionResult {
    SessionResult {
        ok,
        subtype: subtype.to_string(),
        structured,
        error: error.map(str::to_string),
        cost_usd: Some(0.12),
        session_id: "s".to_string(),
        limit_hit: false,
        signed_out: false,
        context_tokens: None,
        usage: None,
        tokens: None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn in_secs(n: u64) -> u64 {
        u64::try_from(crate::telemetry::now_secs()).unwrap() + n
    }

    fn secs(d: Option<std::time::Duration>) -> u64 {
        d.expect("a reset ahead").as_secs()
    }

    #[test]
    fn resets_in_a_top_level_weekly_rejection_is_its_own_reset() {
        let u = json!({"status": "rejected", "rateLimitType": "seven_day", "resetsAt": in_secs(500_000)});
        assert!(secs(resets_in(Some(&u))) > 499_000);
    }

    #[test]
    fn resets_in_a_weekly_window_rejection_takes_the_later_reset() {
        let u = json!({"status": "rejected", "resetsAt": in_secs(3600), "unifiedWindows": {
            "five_hour": {"utilization": 0.4, "resetsAt": in_secs(3600)},
            "seven_day": {"status": "rejected", "utilization": 1.0, "resetsAt": in_secs(500_000)}}});
        assert!(secs(resets_in(Some(&u))) > 499_000);
        let pct = json!({"status": "rejected", "resetsAt": in_secs(3600), "unifiedWindows": {
            "seven_day": {"utilization": 100, "resetsAt": in_secs(500_000)}}});
        assert!(secs(resets_in(Some(&pct))) > 499_000);
    }

    #[test]
    fn resets_in_a_five_hour_rejection_is_unchanged_and_no_rejection_is_none() {
        let u = json!({"status": "rejected", "resetsAt": in_secs(3600), "unifiedWindows": {
            "seven_day": {"utilization": 0.3, "resetsAt": in_secs(500_000)}}});
        assert!(secs(resets_in(Some(&u))) <= 3600);
        let ok = json!({"status": "allowed", "resetsAt": in_secs(3600)});
        assert_eq!(resets_in(Some(&ok)), None);
        assert_eq!(resets_in(None), None);
    }

    #[test]
    fn signed_out_is_only_a_failed_claude_result_never_cursor() {
        assert!(is_signed_out(false, Some("Failed to authenticate"), Some("claude")));
        assert!(!is_signed_out(false, Some("Failed to authenticate"), Some("cursor")));
        assert!(!is_signed_out(true, Some("Failed to authenticate"), None));
        assert!(signed_out_text(Some(
            "Implementer ended with error: Failed to authenticate: OAuth session expired"
        )));
    }

    #[test]
    fn describe_failure_names_signed_out_limit_budget_and_ordinary_errors() {
        let signed = SessionResult {
            ok: false,
            subtype: "error".to_string(),
            structured: None,
            error: Some("Not logged in".to_string()),
            cost_usd: Some(0.0),
            session_id: "s".to_string(),
            limit_hit: false,
            signed_out: true,
            context_tokens: None,
            usage: None,
            tokens: None,
        };
        assert_eq!(
            describe_failure(&signed, 5.0),
            "found Claude signed out on this computer (Not logged in)"
        );

        let limit = SessionResult {
            signed_out: false,
            limit_hit: true,
            error: Some("rate limited".to_string()),
            ..signed.clone()
        };
        assert_eq!(describe_failure(&limit, 5.0), "hit the usage limit");

        let budget = SessionResult {
            subtype: "error_max_budget_usd".to_string(),
            cost_usd: Some(4.2),
            limit_hit: false,
            signed_out: false,
            error: None,
            ..signed.clone()
        };
        assert_eq!(describe_failure(&budget, 5.0), "hit its $5 budget (spent $4.20)");

        let ordinary = SessionResult {
            subtype: "error_during_execution".to_string(),
            error: Some("tool crashed".to_string()),
            limit_hit: false,
            signed_out: false,
            ..signed
        };
        assert_eq!(
            describe_failure(&ordinary, 5.0),
            "ended with error_during_execution: tool crashed"
        );
    }

    #[test]
    fn engine_id_displays_its_lowercase_name() {
        assert_eq!(EngineId::Claude.to_string(), "claude");
        assert_eq!(EngineId::Cursor.to_string(), "cursor");
        assert_eq!(EngineId::Pi.to_string(), "pi");
        assert_eq!(EngineId::Codex.to_string(), "codex");
        assert_eq!(EngineId::OpenCode.to_string(), "opencode");
        assert_eq!(EngineId::SmartCoder.to_string(), "smart-coder");
    }

    #[test]
    fn every_engine_reads_back_from_its_own_name_and_its_serde_name() {
        for e in EngineId::ALL {
            assert_eq!(engine_id_from_str(Some(&e.to_string())), e);
            assert_eq!(serde_json::to_value(e).unwrap(), serde_json::json!(e.to_string()));
        }
    }

    #[test]
    fn only_claude_and_cursor_resume() {
        let resume: Vec<_> = EngineId::ALL.into_iter().filter(|e| !e.starts_fresh()).collect();
        assert_eq!(resume, vec![EngineId::Claude, EngineId::Cursor]);
        let stay: Vec<_> = EngineId::ALL.into_iter().filter(|e| e.never_falls_over()).collect();
        assert_eq!(stay, vec![EngineId::Pi, EngineId::OpenCode, EngineId::SmartCoder]);
    }

    #[test]
    fn engine_id_from_str_reads_pi_and_falls_back_to_claude() {
        assert_eq!(engine_id_from_str(Some("pi")), EngineId::Pi);
        assert_eq!(engine_id_from_str(Some("codex")), EngineId::Codex);
        assert_eq!(engine_id_from_str(Some("cursor")), EngineId::Cursor);
        assert_eq!(engine_id_from_str(Some("steam")), EngineId::Claude);
        assert_eq!(engine_id_from_str(None), EngineId::Claude);
    }
}
