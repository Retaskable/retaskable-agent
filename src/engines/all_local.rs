//! With the local model as the company (`engine: local`), every Claude Code session runs on it, whatever its role or
//! tier, except the final reviewer, which stays on Anthropic (docs/specs/agent/07.2-local-model.md, "Everything on the
//! local model"). The runner moves a session over just before it starts, so `claude.rs`'s `local_target` still decides
//! the args, the environment and the reader from the one spec.
use std::future::Future;
use std::sync::OnceLock;

use super::engine::{Effort, EngineId, LocalTarget, SessionSpec};
use crate::tiers::LOCAL;

static TARGET: OnceLock<LocalTarget> = OnceLock::new();

tokio::task_local! {
    /// Set around a session that stays on Anthropic (the final reviewer).
    static ON_ANTHROPIC: ();
}

/// Hands over the local model every Claude session runs on, once, at start: only when `local` is the company.
pub fn set_global(target: LocalTarget) {
    let _ = TARGET.set(target);
}

/// Runs `fut` with its sessions kept on Anthropic: the session it starts, and the row it lists, are not moved.
pub async fn on_anthropic<F: Future>(fut: F) -> F::Output {
    ON_ANTHROPIC.scope((), fut).await
}

fn kept() -> bool {
    ON_ANTHROPIC.try_with(|_| ()).is_ok()
}

fn moves(target: Option<&LocalTarget>, engine: EngineId, model: &str) -> bool {
    target.is_some() && engine == EngineId::Claude && model != LOCAL && !kept()
}

/// `spec` moved onto `target`, or `None` when it stays as it is: not Claude Code, already local, kept on Anthropic, or
/// the local model isn't the company.
fn moved_onto(target: Option<&LocalTarget>, spec: &SessionSpec) -> Option<SessionSpec> {
    moves(target, spec.engine.unwrap_or_default(), &spec.model).then(|| SessionSpec {
        model: LOCAL.to_string(),
        local: target.cloned(),
        // The cheap tier's work is small: sorting a message, a question about the board.
        effort: if spec.model == "haiku" {
            Effort::Low
        } else {
            spec.effort
        },
        ..spec.clone()
    })
}

/// [`moved_onto`] the computer's local model.
pub fn moved(spec: &SessionSpec) -> Option<SessionSpec> {
    moved_onto(TARGET.get(), spec)
}

fn label_on(target: Option<&LocalTarget>, engine: EngineId, model: &str) -> String {
    if moves(target, engine, model) { LOCAL } else { model }.to_string()
}

/// The model a Claude Code session actually runs on when the runner moves it onto the local model: that model's name.
fn local_model_on(target: Option<&LocalTarget>, engine: EngineId) -> Option<String> {
    target.filter(|_| engine == EngineId::Claude).map(|t| t.model.clone())
}

/// The local model's name, for a Claude Code session that runs on it (`None`: it stays where it is).
pub fn local_model(engine: EngineId) -> Option<String> {
    local_model_on(TARGET.get(), engine)
}

/// The model a session's row shows: `local` for a session the runner will move.
pub fn label(engine: EngineId, model: &str) -> String {
    label_on(TARGET.get(), engine, model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claude_session_on_the_local_model_names_that_model_and_no_other_engine_does() {
        let t = target();
        assert_eq!(local_model_on(Some(&t), EngineId::Claude).as_deref(), Some("inkling"));
        assert_eq!(local_model_on(Some(&t), EngineId::Pi), None);
        assert_eq!(local_model_on(None, EngineId::Claude), None);
    }

    fn target() -> LocalTarget {
        LocalTarget {
            base_url: "http://192.168.0.101:8081".into(),
            model: "inkling".into(),
        }
    }

    fn spec(engine: Option<EngineId>, model: &str) -> SessionSpec {
        SessionSpec {
            engine,
            model: model.into(),
            prompt: String::new(),
            schema: serde_json::json!({}),
            cwd: ".".into(),
            max_turns: None,
            budget_usd: 2.5,
            start: crate::engines::SessionStart::Ephemeral,
            readonly: false,
            shell: true,
            cursor: None,
            local: None,
            sandbox: false,
            effort: Effort::default(),
        }
    }

    #[test]
    fn every_claude_tier_moves_onto_the_local_model() {
        for model in ["opus", "sonnet", "haiku", ""] {
            for engine in [None, Some(EngineId::Claude)] {
                let moved = moved_onto(Some(&target()), &spec(engine, model)).expect(model);
                assert_eq!((moved.model.as_str(), moved.local), (LOCAL, Some(target())), "{model}");
                assert_eq!(label_on(Some(&target()), EngineId::Claude, model), LOCAL);
                let small = if model == "haiku" { Effort::Low } else { Effort::Medium };
                assert_eq!(moved.effort, small, "{model}");
            }
        }
    }

    #[test]
    fn nothing_moves_when_the_local_model_is_not_the_company() {
        assert!(moved_onto(None, &spec(None, "sonnet")).is_none());
        assert_eq!(label_on(None, EngineId::Claude, "sonnet"), "sonnet");
    }

    #[test]
    fn other_programs_and_local_sessions_stay_as_they_are() {
        for engine in [EngineId::Cursor, EngineId::Pi, EngineId::Codex] {
            assert!(moved_onto(Some(&target()), &spec(Some(engine), "sonnet")).is_none());
            assert_eq!(label_on(Some(&target()), engine, "sonnet"), "sonnet");
        }
        assert!(moved_onto(Some(&target()), &spec(None, LOCAL)).is_none());
    }

    #[tokio::test]
    async fn a_session_kept_on_anthropic_is_not_moved() {
        let (kept_spec, label) = on_anthropic(async {
            (
                moved_onto(Some(&target()), &spec(None, "opus")),
                label_on(Some(&target()), EngineId::Claude, "opus"),
            )
        })
        .await;
        assert!(kept_spec.is_none());
        assert_eq!(label, "opus");
        // Outside the scope it moves again.
        assert!(moved_onto(Some(&target()), &spec(None, "opus")).is_some());
    }
}
