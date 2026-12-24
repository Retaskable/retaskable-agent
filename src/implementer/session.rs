//! Running the implementer (section 6.2's prompt-building and the "fresh vs. follow-up" shape in
//! `agent/src/steps.ts`): a fresh session gets the full rendered template plus "Where to start"
//! (`super::prompt::build_prompt`); a follow-up to one already running gets just the new message,
//! with any answers a person gave appended (`decisions_text`) — never re-templated.
use std::future::Future;
use std::path::Path;

use anyhow::{Result, anyhow};
use serde_json::Value;

use crate::backlog::Item;
use crate::config::{CheckConfig, CodeGates, ProjectType};
use crate::decisions::{Decision, decisions_text};
use crate::engines::engine::{CursorOptions, Effort, EngineId, LocalTarget};
use crate::engines::{SessionResult, SessionSpec, SessionStart, describe_failure};

use super::model::{ImplementerResult, implementer_result_schema};
use super::prompt::{PiecePrompt, Prompt, build_chore_prompt, build_piece_prompt, build_prompt};
use crate::backlog::runs::{RunKind, RunPiece};
use crate::runs::chore::Chore;

/// What an implementer session runs with, besides how it starts ([`Start`]).
pub struct Session<'a> {
    /// `prompts/implementer.md`.
    pub template: &'a str,
    pub project_type: ProjectType,
    pub item: &'a Item,
    pub branch: &'a str,
    pub base_branch: &'a str,
    pub github_repo: &'a str,
    pub checks: &'a [CheckConfig],
    pub code_gates: CodeGates,
    /// [`super::start_files::render`]'s output, or empty for a session that needs none yet. Only
    /// read on a [`Start::Fresh`] session: a follow-up's prompt is just the new message.
    pub where_to_start: &'a str,
    /// A Start over's notes, shown as notes from the last attempt.
    pub notes: Option<&'a str>,
    /// The project's items, for the fresh prompt's **Items not built yet** list.
    pub items: &'a [Item],
    pub cwd: &'a Path,
    pub model: String,
    pub budget_usd: f64,
    pub max_turns: Option<u32>,
    pub engine: Option<EngineId>,
    pub cursor: Option<CursorOptions>,
    pub local: Option<LocalTarget>,
    pub sandbox: bool,
}

/// Ends every follow-up (an answer, a person's note, a CI or checks fix, a restart). A resumed session may not
/// weigh the first prompt's rule again, and a person's "carry on to merge" note could read as an order to merge:
/// a session once pushed its own branch and opened a PR, and another ran `gh pr merge`.
pub(crate) const COMMIT_ONLY: &str =
    "\n\nCommit your work, but don't push, and don't open, merge or close a pull request: Retaskable does that.";

/// How this session begins (`SessionStart`, keyed to this one item rather than a bare id/prompt
/// pair, so the caller can't accidentally re-template a follow-up).
pub enum Start<'a> {
    /// A brand new session: Retaskable names its id itself ([`new_session_id`]) so a later
    /// follow-up can resume it.
    Fresh,
    /// A brand new session on a piece, with the piece as its brief (pieces.md section 3.2): `template` is
    /// `prompts/implementer-piece.md`, `kind` is `Build` or `Fix`, and the session's `branch` is the piece's.
    Piece {
        template: &'a str,
        kind: RunKind,
        piece: &'a RunPiece,
    },
    /// A brand new session on a chore piece (section 6.7): `template` is `prompts/chore.md`.
    Chore {
        template: &'a str,
        kind: RunKind,
        piece: &'a RunPiece,
        chore: &'a Chore,
    },
    /// A fresh session that picks up where one just ran out of turns left off (06.2-implementer.md
    /// "at most maxTurns turns"): a new id ([`new_session_id`]), never `--resume` (a maxed-out
    /// session has nothing left to resume into), and `follow_up` as the whole prompt — never the
    /// template again, so the caller keeps the lane and its branch exactly as that session left
    /// them rather than resetting onto a new one.
    Continuing { follow_up: &'a str },
    /// A follow-up to a session already running: `follow_up` plus whatever a person has decided
    /// since (`decisions_text`) is the whole prompt — never the template again.
    Resume {
        session_id: String,
        follow_up: &'a str,
        decisions: &'a [Decision],
    },
}

/// A fresh v4 UUID (`crypto.randomUUID()`'s shape), hand-rolled from `rand` rather than adding a
/// `uuid` dependency this agent otherwise has no use for.
pub fn new_session_id() -> String {
    let mut bytes = [0u8; 16];
    for b in &mut bytes {
        *b = rand::random::<u8>();
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn piece_prompt<'a>(s: &Session<'a>, kind: RunKind, piece: &'a RunPiece) -> PiecePrompt<'a> {
    PiecePrompt {
        kind,
        piece,
        project_type: s.project_type,
        branch: s.branch,
        base_branch: s.base_branch,
        github_repo: s.github_repo,
        checks: s.checks,
        code_gates: s.code_gates,
        where_to_start: s.where_to_start,
    }
}

/// The `SessionSpec` for `s`, either starting fresh (templating the full prompt) or resuming one
/// already running (the follow-up text alone).
pub fn session_spec(s: &Session<'_>, start: Start<'_>) -> Result<SessionSpec> {
    // A chore is small, whatever it's about (section 6.7).
    let effort = match start {
        Start::Chore { .. } => Effort::Low,
        _ => Effort::default(),
    };
    let (session_start, prompt) = match start {
        Start::Fresh => {
            let prompt = build_prompt(
                s.template,
                &Prompt {
                    item: s.item,
                    project_type: s.project_type,
                    branch: s.branch,
                    base_branch: s.base_branch,
                    github_repo: s.github_repo,
                    checks: s.checks,
                    code_gates: s.code_gates,
                    where_to_start: s.where_to_start,
                    notes: s.notes,
                    items: s.items,
                },
            )?;
            (SessionStart::Fresh(new_session_id()), prompt)
        }
        Start::Piece { template, kind, piece } => (
            SessionStart::Fresh(new_session_id()),
            build_piece_prompt(template, &piece_prompt(s, kind, piece))?,
        ),
        Start::Chore {
            template,
            kind,
            piece,
            chore,
        } => (
            SessionStart::Fresh(new_session_id()),
            build_chore_prompt(template, chore, &piece_prompt(s, kind, piece))?,
        ),
        Start::Continuing { follow_up } => (
            SessionStart::Fresh(new_session_id()),
            format!("{follow_up}{COMMIT_ONLY}"),
        ),
        Start::Resume {
            session_id,
            follow_up,
            decisions,
        } => (
            SessionStart::Resume(session_id),
            format!("{follow_up}{}{COMMIT_ONLY}", decisions_text(decisions)),
        ),
    };
    Ok(SessionSpec {
        engine: s.engine,
        model: s.model.clone(),
        prompt,
        schema: implementer_result_schema(),
        cwd: s.cwd.to_path_buf(),
        max_turns: s.max_turns,
        budget_usd: s.budget_usd,
        start: session_start,
        readonly: false,
        shell: true,
        cursor: s.cursor.clone(),
        local: s.local.clone(),
        sandbox: s.sandbox,
        effort,
    })
}

/// Marks a failed run's error as the quiet-output watchdog's own kill (`killed_for_silence`,
/// `engines::runner`'s `spawn_and_read`), rather than the implementer giving up: the session may
/// have just stalled on something slow, so the caller treats this like an own failure (back to the
/// queue) instead of escalating to a person (`orchestrator::session::run`'s `downcast_ref`).
#[derive(Debug)]
pub struct SilenceKilled(pub String);

impl std::fmt::Display for SilenceKilled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SilenceKilled {}

/// Marks a failed run's error as the Cursor time limit's kill (`cursor_time`, `budget.cursorMaxMinutes`,
/// `engines::runner`): handled like a watchdog kill ([`SilenceKilled`]), resumed by id up to 3 times.
#[derive(Debug)]
pub struct CursorTimeKilled(pub String);

impl std::fmt::Display for CursorTimeKilled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CursorTimeKilled {}

/// Marks a failed run's error as a cut session's own kill (`interrupted`, `engines::runner`'s
/// `spawn_and_read`, set when its `ProcessTree` reports `was_cut()`): something outside this
/// session — a restart or Quit (07.4-stopping-and-restarting.md) — killed it before it answered,
/// not the implementer giving up. The caller (`orchestrator::session::run`'s `downcast_ref`) keeps
/// the item's run record and lease exactly as they were rather than treating this like an ordinary
/// failure or escalating to a person.
#[derive(Debug)]
pub struct Interrupted(pub String);

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Interrupted {}

/// Marks a failed run's error as `error_max_turns` (06.2-implementer.md "at most maxTurns turns"): the
/// session looped to its turn cap rather than giving up. The orchestrator loop (`orchestrator::session`'s
/// `downcast_ref`) starts a fresh [`Start::Continuing`] session in the same lane instead of giving the item
/// back to the queue.
#[derive(Debug)]
pub struct MaxTurns(pub String);

impl std::fmt::Display for MaxTurns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MaxTurns {}

/// Marks a failed run's error as the engine's usage limit (engines/03-choosing-the-engine.md section 3):
/// `resets_in` is how long until the usage reading says the limit lifts, when it said.
#[derive(Debug)]
pub struct LimitHit {
    pub why: String,
    pub resets_in: Option<std::time::Duration>,
}

impl std::fmt::Display for LimitHit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for LimitHit {}

/// Runs `spec` through `run` (the caller's [`crate::engines::run_session`]) and parses its
/// structured answer, alongside the latest usage reading the session's stream reported — set
/// whenever the stream sent one, whether the session went on to succeed or fail, since that
/// reading (section 7.1: "The latest one is kept in `state.usage`") is often exactly the one a
/// failed session would otherwise throw away (a rejection at the usage limit, say). `None` only
/// when the session's stream never reported a reading at all, or `run` itself never produced a
/// result (no session actually ran). A session that failed, or answered with something other than
/// the result Retaskable asked for, is an error: unlike a release note, there's no plain fallback
/// for code that was never written — the caller (the orchestrator loop) decides whether to retry,
/// escalate, or ask a person from there, except a watchdog kill ([`SilenceKilled`]), which already
/// says which.
pub async fn run_implementer<F, Fut>(spec: SessionSpec, run: F) -> (Result<ImplementerResult>, Option<Value>)
where
    F: FnOnce(SessionSpec) -> Fut,
    Fut: Future<Output = Result<SessionResult>>,
{
    let budget_usd = spec.budget_usd;
    let r = match run(spec).await {
        Ok(r) => r,
        Err(e) => return (Err(e), None),
    };
    let usage = r.usage.clone();
    if !r.ok {
        let why = describe_failure(&r, budget_usd);
        let err = if r.limit_hit {
            anyhow::Error::new(LimitHit {
                why,
                resets_in: crate::engines::engine::resets_in(usage.as_ref()),
            })
        } else if r.subtype == "killed_for_silence" {
            anyhow::Error::new(SilenceKilled(why))
        } else if r.subtype == "cursor_time" {
            anyhow::Error::new(CursorTimeKilled(why))
        } else if r.subtype == "error_max_turns" {
            anyhow::Error::new(MaxTurns(why))
        } else if r.subtype == "interrupted" {
            anyhow::Error::new(Interrupted(why))
        } else {
            anyhow!(why)
        };
        return (Err(err), usage);
    }
    let result = r
        .structured
        .and_then(|v| serde_json::from_value::<ImplementerResult>(v).ok())
        .ok_or_else(|| anyhow!("the session finished but didn't answer with the result Retaskable asked for"));
    (result, usage)
}

#[cfg(test)]
mod tests {
    use regex::Regex;
    use serde_json::json;

    use super::*;
    use crate::implementer::test_support::{checks, item};

    fn session<'a>(it: &'a Item, chks: &'a [CheckConfig], cwd: &'a Path) -> Session<'a> {
        Session {
            template: "Item {{itemId}}, slice {{slice}}: {{remaining}}\n{{checks}}{{codeLimits}}",
            project_type: ProjectType::Cli,
            item: it,
            branch: "retaskable/implementer-session-s2",
            base_branch: "main",
            github_repo: "Retaskable/retaskable-agent",
            checks: chks,
            code_gates: CodeGates::default(),
            where_to_start: "## Where to start\n\n- `src/implementer/mod.rs`",
            notes: None,
            items: &[],
            cwd,
            model: "sonnet".to_string(),
            budget_usd: 5.0,
            max_turns: None,
            engine: None,
            cursor: None,
            local: None,
            sandbox: false,
        }
    }

    fn result(ok: bool, subtype: &str, structured: Option<serde_json::Value>) -> SessionResult {
        result_with_usage(ok, subtype, structured, None)
    }

    fn result_with_usage(
        ok: bool,
        subtype: &str,
        structured: Option<serde_json::Value>,
        usage: Option<serde_json::Value>,
    ) -> SessionResult {
        SessionResult {
            ok,
            subtype: subtype.to_string(),
            structured,
            error: None,
            cost_usd: Some(1.5),
            session_id: "s".to_string(),
            limit_hit: false,
            signed_out: false,
            context_tokens: None,
            usage,
            tokens: None,
        }
    }

    #[test]
    fn new_session_id_is_a_version_4_variant_1_uuid() {
        let pattern = Regex::new("^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$").unwrap();
        let a = new_session_id();
        let b = new_session_id();
        assert!(pattern.is_match(&a), "{a} doesn't look like a v4 uuid");
        assert_ne!(a, b);
    }

    #[test]
    fn a_fresh_session_spec_templates_the_full_prompt_under_a_new_id() {
        let it = item(&["docs/specs/agent/06.2-implementer.md"], Some("Wire the session."));
        let cwd = Path::new("repo");
        let spec = session_spec(&session(&it, &checks(), cwd), Start::Fresh).unwrap();
        assert!(!spec.readonly);
        assert_eq!(spec.schema, implementer_result_schema());
        assert_eq!(spec.cwd, cwd);
        assert!(
            spec.prompt
                .starts_with("Item implementer-session, slice 2: Wire the session.")
        );
        assert!(spec.prompt.contains("cargo test"));
        assert!(spec.prompt.ends_with("- `src/implementer/mod.rs`"));
        match spec.start {
            SessionStart::Fresh(id) => assert_eq!(id.len(), 36),
            other => panic!("expected a fresh session, got {other:?}"),
        }
    }

    #[test]
    fn a_resumed_session_spec_is_just_the_follow_up_and_any_decisions() {
        let it = item(&[], None);
        let cwd = Path::new("repo");
        let decisions = vec![Decision {
            question: "Squash or merge?".to_string(),
            answer: "Squash".to_string(),
            at: "t".to_string(),
        }];
        let spec = session_spec(
            &session(&it, &[], cwd),
            Start::Resume {
                session_id: "abc-123".to_string(),
                follow_up: "The checks failed: fix the lint error.",
                decisions: &decisions,
            },
        )
        .unwrap();
        assert_eq!(spec.start, SessionStart::Resume("abc-123".to_string()));
        assert!(spec.prompt.starts_with("The checks failed: fix the lint error."));
        assert!(spec.prompt.ends_with(COMMIT_ONLY), "{}", spec.prompt);
        assert!(spec.prompt.contains("Q: Squash or merge?\n  A: Squash"));
        assert!(!spec.prompt.contains("{{"), "a resumed prompt is never re-templated");
    }

    #[tokio::test]
    async fn run_implementer_parses_the_structured_answer() {
        let it = item(&[], None);
        let cwd = Path::new("repo");
        let spec = session_spec(&session(&it, &[], cwd), Start::Fresh).unwrap();
        let (r, usage) = run_implementer(spec, |spec| async move {
            assert!(!spec.readonly);
            Ok(result(
                true,
                "success",
                Some(json!({ "status": "pr_opened", "summary": "Wired the session." })),
            ))
        })
        .await;
        let r = r.unwrap();
        assert_eq!(r.status, "pr_opened");
        assert_eq!(r.summary, "Wired the session.");
        assert_eq!(usage, None);
    }

    #[tokio::test]
    async fn run_implementer_fails_on_a_failed_session_or_a_missing_answer() {
        let it = item(&[], None);
        let cwd = Path::new("repo");

        let spec = session_spec(&session(&it, &[], cwd), Start::Fresh).unwrap();
        let (r, usage) = run_implementer(spec, |_| async { Ok(result(false, "error_max_budget_usd", None)) }).await;
        assert_eq!(r.unwrap_err().to_string(), "hit its $5 budget (spent $1.50)");
        assert_eq!(usage, None);

        let spec = session_spec(&session(&it, &[], cwd), Start::Fresh).unwrap();
        let (r, usage) = run_implementer(spec, |_| async { Ok(result(true, "success", None)) }).await;
        assert_eq!(
            r.unwrap_err().to_string(),
            "the session finished but didn't answer with the result Retaskable asked for"
        );
        assert_eq!(usage, None);
    }

    #[tokio::test]
    async fn a_failed_sessions_rate_limit_info_still_reaches_the_usage_reading() {
        let it = item(&[], None);
        let cwd = Path::new("repo");
        let rate_limit_info = json!({"status": "rejected", "resetsAt": i64::MAX});

        let spec = session_spec(&session(&it, &[], cwd), Start::Fresh).unwrap();
        let for_closure = rate_limit_info.clone();
        let (r, usage) = run_implementer(spec, |_| async move {
            Ok(result_with_usage(
                false,
                "error_during_execution",
                None,
                Some(for_closure),
            ))
        })
        .await;
        assert!(r.is_err());
        assert_eq!(usage, Some(rate_limit_info));
    }

    #[tokio::test]
    async fn a_watchdog_kill_is_tagged_as_silence_killed_not_a_plain_failure() {
        let it = item(&[], None);
        let cwd = Path::new("repo");

        let spec = session_spec(&session(&it, &[], cwd), Start::Fresh).unwrap();
        let rate_limit_info = json!({"status": "allowed_warning", "resetsAt": i64::MAX});
        let for_closure = rate_limit_info.clone();
        let (err, usage) = run_implementer(spec, |_| async move {
            Ok(result_with_usage(false, "killed_for_silence", None, Some(for_closure)))
        })
        .await;
        let err = err.unwrap_err();
        assert!(
            err.downcast_ref::<SilenceKilled>().is_some(),
            "a watchdog kill should be distinguishable from an ordinary failure, got {err:#}"
        );
        assert_eq!(
            usage,
            Some(rate_limit_info),
            "the watchdog kill still carries whatever the stream reported"
        );

        let spec = session_spec(&session(&it, &[], cwd), Start::Fresh).unwrap();
        let (err, _) = run_implementer(spec, |_| async { Ok(result(false, "error_during_execution", None)) }).await;
        let err = err.unwrap_err();
        assert!(err.downcast_ref::<SilenceKilled>().is_none());
    }

    #[tokio::test]
    async fn a_cursor_time_kill_is_tagged_as_cursor_time_killed() {
        let it = item(&[], None);
        let spec = session_spec(&session(&it, &[], Path::new("repo")), Start::Fresh).unwrap();
        let (err, _) = run_implementer(spec, |_| async { Ok(result(false, "cursor_time", None)) }).await;
        let err = err.unwrap_err();
        assert!(err.downcast_ref::<CursorTimeKilled>().is_some(), "got {err:#}");
        assert!(err.downcast_ref::<SilenceKilled>().is_none());
    }

    #[tokio::test]
    async fn a_cut_session_is_tagged_as_interrupted_not_a_plain_failure() {
        let it = item(&[], None);
        let cwd = Path::new("repo");

        let spec = session_spec(&session(&it, &[], cwd), Start::Fresh).unwrap();
        let (err, _) = run_implementer(spec, |_| async { Ok(result(false, "interrupted", None)) }).await;
        let err = err.unwrap_err();
        assert!(
            err.downcast_ref::<Interrupted>().is_some(),
            "a cut session should be distinguishable from an ordinary failure, got {err:#}"
        );
        assert!(err.downcast_ref::<SilenceKilled>().is_none());
    }

    #[tokio::test]
    async fn run_implementer_reports_running_out_of_turns_distinctly() {
        let it = item(&[], None);
        let cwd = Path::new("repo");
        let spec = session_spec(&session(&it, &[], cwd), Start::Fresh).unwrap();
        let (err, _) = run_implementer(spec, |_| async { Ok(result(false, "error_max_turns", None)) }).await;
        assert!(err.unwrap_err().downcast_ref::<MaxTurns>().is_some());
    }

    #[tokio::test]
    async fn run_implementer_reports_a_usage_limit_distinctly() {
        let it = item(&[], None);
        let cwd = Path::new("repo");
        let spec = session_spec(&session(&it, &[], cwd), Start::Fresh).unwrap();
        let (err, _) = run_implementer(spec, |_| async {
            let mut r = result(false, "error", None);
            r.limit_hit = true;
            Ok(r)
        })
        .await;
        assert!(err.unwrap_err().downcast_ref::<LimitHit>().is_some());
    }

    #[test]
    fn a_continuing_session_spec_is_just_the_follow_up_under_a_fresh_id() {
        let it = item(&[], None);
        let cwd = Path::new("repo");
        let spec = session_spec(
            &session(&it, &[], cwd),
            Start::Continuing {
                follow_up: "An earlier session ran out of turns before it finished.",
            },
        )
        .unwrap();
        assert_eq!(
            spec.prompt,
            format!("An earlier session ran out of turns before it finished.{COMMIT_ONLY}")
        );
        match spec.start {
            SessionStart::Fresh(id) => assert_eq!(id.len(), 36),
            other => panic!("expected a fresh session, got {other:?}"),
        }
    }

    #[test]
    fn a_piece_start_builds_the_piece_prompt() {
        let it = item(&[], None);
        let piece: RunPiece =
            serde_json::from_value(serde_json::json!({"title": "Do it", "what": "w", "doneWhen": "d"})).unwrap();
        let template = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("prompts")
                .join("implementer-piece.md"),
        )
        .unwrap();
        let spec = session_spec(
            &session(&it, &[], Path::new("repo")),
            Start::Piece {
                template: &template,
                kind: RunKind::Build,
                piece: &piece,
            },
        )
        .unwrap();
        assert!(spec.prompt.contains("**Do it**") && !spec.prompt.contains("{{"));
        assert!(matches!(spec.start, SessionStart::Fresh(_)));
    }
}
