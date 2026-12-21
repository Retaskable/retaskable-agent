//! What a session's `engine`/`model` pick (`expert_start`, expert-chat.md section 16) resolves to for `run_turn`:
//! the [`Placement`] to start on and, once placed, the model string the session is given. Split out of
//! `expert_host.rs` to keep that file under its own line budget.
use std::path::PathBuf;

use crate::config::{CursorModels, Engine};
use crate::engines::place::{Placement, place};
use crate::engines::resolve::{resolve_opencode_on_path, resolve_smart_coder_on_path};
use crate::engines::{EngineId, Role};
use crate::env::Env;
use crate::expert::engines::{DEFAULT_CLAUDE_MODEL, ExpertEngines};
use crate::orchestrator::driver::ExpertJob;
use crate::orchestrator::session::exists;
use crate::tiers::LOCAL;

/// What a session's engine and model pick resolve to: the `config::Engine` to place, and whether this is the
/// special local pick (Cursor's own model is carried on `Placement.cursor` instead, so it isn't handled here).
fn engine_choice(job: &ExpertJob) -> (Engine, bool) {
    let picked = job.engine.unwrap_or(crate::expert::engines::DEFAULT);
    // `local` isn't a program of its own: it's Claude Code pinned to this computer's local model, the same rule
    // `claude.rs`'s `local_target` reads back off `spec.model` (`orchestrator::session`'s `attempt`).
    let local_pick = picked == EngineId::Claude && job.model.as_deref() == Some(LOCAL);
    let chosen = if local_pick {
        Engine::Local
    } else {
        match picked {
            EngineId::Claude => Engine::Claude,
            EngineId::Cursor => Engine::Cursor,
            EngineId::Pi => Engine::Pi,
            EngineId::Codex => Engine::Codex,
            EngineId::SmartCoder | EngineId::OpenCode => {
                unreachable!("placement() special-cases these before engine_choice is ever called")
            }
        }
    };
    (chosen, local_pick)
}

/// A session's own binary found directly (no `config::Engine`/`place()` for it — docs/specs/engines/15-/16-),
/// the same "name the binary, say where it looked" shape `place()`'s own error takes.
fn place_directly(engine: EngineId, bin: PathBuf, env: &Env) -> Result<Placement, String> {
    if !exists(&bin, env) {
        return Err(format!("the {engine} binary wasn't found ({})", bin.display()));
    }
    Ok(Placement {
        engine,
        bin,
        cursor: None,
        local: false,
    })
}

/// What a session's engine pick (`job.engine`, [`crate::expert::engines::DEFAULT`] when unset) resolves to for
/// `run_turn`: smart-coder and OpenCode are placed directly, since neither has a `config::Engine` of its own
/// (expert-session-only, never a machine-wide default); every other pick goes through the usual
/// `config::Engine` + `place()` path, unchanged, including the special local pick.
pub(super) fn placement(job: &ExpertJob, env: &Env, cursor_models: &CursorModels) -> Result<(Placement, bool), String> {
    match job.engine.unwrap_or(crate::expert::engines::DEFAULT) {
        EngineId::SmartCoder => {
            let bin = resolve_smart_coder_on_path(env);
            Ok((place_directly(EngineId::SmartCoder, bin, env)?, false))
        }
        EngineId::OpenCode => {
            let bin = resolve_opencode_on_path(env).map_err(|e| format!("{e:#}"))?;
            Ok((place_directly(EngineId::OpenCode, bin, env)?, false))
        }
        _ => {
            let (chosen, local_pick) = engine_choice(job);
            let placed = place(chosen, Role::Implementer, env, cursor_models)?;
            Ok((placed, local_pick))
        }
    }
}

/// The model `run_turn` gives the session: the local pick stays the literal `"local"` (`claude.rs` reads it back
/// so), an explicit pick that isn't Cursor's own (carried on `Placement.cursor` instead) goes straight through, an
/// engine picked with no model takes that engine's own default (`expertEngines`'s own first), and no pick at all is
/// today's unchanged default.
pub(super) fn model_choice(
    expert_engines: &ExpertEngines,
    job: &ExpertJob,
    engine: EngineId,
    local_pick: bool,
) -> String {
    if local_pick {
        return LOCAL.to_string();
    }
    if let Some(m) = &job.model {
        return m.clone();
    }
    if job.engine.is_some() {
        return expert_engines
            .list()
            .into_iter()
            .find(|e| e.engine == engine)
            .and_then(|e| e.models.first().cloned())
            .unwrap_or_default();
    }
    DEFAULT_CLAUDE_MODEL.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProjectConfig;
    use crate::env::Env;
    use crate::local_model::LocalModel;
    use std::sync::Arc;
    use tokio::sync::Notify;

    fn job(engine: Option<EngineId>, model: Option<&str>) -> ExpertJob {
        ExpertJob {
            project: ProjectConfig::default(),
            item: "expert-x".into(),
            branch: "retaskable/expert-x-x".into(),
            lane: 1,
            session_id: None,
            message: "hi".into(),
            said: None,
            pictures: Default::default(),
            prepare: false,
            from_branch: false,
            stop: Arc::new(Notify::new()),
            sessions: Default::default(),
            steer: None,
            engine,
            model: model.map(str::to_string),
        }
    }

    /// retaskable.com always sends `engine` when the Engine row shows, so "Its default" on Claude Code must run the
    /// same model an unpicked session does: both take `job.engine.is_some()` and no pick at all through the same
    /// `DEFAULT_CLAUDE_MODEL`, so the two can't drift the way `expertEngines`'s list once did (`opus` first while an
    /// unpicked session ran `sonnet`).
    #[test]
    fn an_engine_only_pick_of_claude_runs_the_same_default_an_unpicked_session_runs() {
        let dir = tempfile::tempdir().unwrap();
        let file = if cfg!(windows) { "claude.exe" } else { "claude" };
        std::fs::write(dir.path().join(file), "").unwrap();
        let env = Env::from_pairs([("PATH", dir.path().to_string_lossy().into_owned())]);
        let expert_engines = ExpertEngines::new(env, Default::default(), LocalModel::off());

        let unpicked = job(None, None);
        assert_eq!(
            model_choice(&expert_engines, &unpicked, EngineId::Claude, false),
            DEFAULT_CLAUDE_MODEL
        );

        let claude_only = job(Some(EngineId::Claude), None);
        assert_eq!(
            model_choice(&expert_engines, &claude_only, EngineId::Claude, false),
            DEFAULT_CLAUDE_MODEL
        );
    }
}
