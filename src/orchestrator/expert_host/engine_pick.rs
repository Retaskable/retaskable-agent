//! What a session's `engine`/`model` pick (`expert_start`, expert-chat.md section 16) resolves to for `run_turn`:
//! the `config::Engine` to place and, once placed, the model string the session is given. Split out of
//! `expert_host.rs` to keep that file under its own line budget.
use crate::config::Engine;
use crate::engines::EngineId;
use crate::expert::engines::ExpertEngines;
use crate::orchestrator::driver::ExpertJob;
use crate::tiers::{LOCAL, SONNET};

/// What a session's engine and model pick resolve to: the `config::Engine` to place, and whether this is the
/// special local pick (Cursor's own model is carried on `Placement.cursor` instead, so it isn't handled here).
pub(super) fn engine_choice(job: &ExpertJob) -> (Engine, bool) {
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
        }
    };
    (chosen, local_pick)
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
    SONNET.to_string()
}
