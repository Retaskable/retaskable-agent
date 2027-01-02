//! A project never starts paused just because it was added or because the computer restarted
//! (docs/specs/agent-settings.md section 3.4, **[Revised 2027-01-01, the owner]**). This used to hold a
//! freshly added project, and `RETASKABLE_START_PAUSED=1` held every project on a fresh computer, until a
//! resume; both are removed, since a restart's own hold could silently undo a Resume already pressed on the
//! site (docs/specs/auto-projects.md section 4.5 on jcnash-linux-3, 2027-01-01). Pause itself is gone too
//! (docs/specs/agent/07-orchestrator-loop.md's `[Decided]` note): there is no `paused.json` or computer pause
//! left to hold a project on.
//!
//! The one hold still applied at start is for a computer still set to the old `local` engine:
//! [`old_local_holds`]. It isn't a pause: it is recomputed fresh from `config` at every start (never
//! persisted), and it only ever holds a project whose engine needs picking, nothing else.
use std::collections::HashSet;

/// Why a project is held (shown in its log line only; there is no pause reason in its status any more).
pub const OLD_LOCAL_REASON: &str = "This computer was set to run its work on the local model, which Retaskable no longer \
    does. Pick a program and its models in this computer's settings, then restart the agent";

/// The ids of every project still set to run on the old `local` engine (`config::was_local`): held at this
/// start so its work doesn't move to the person's Claude plan unasked. A project whose engine is now picked
/// isn't held, from this start on; nothing here needs clearing later; the next restart simply computes this
/// fresh.
pub fn old_local_holds(projects: &[(String, bool)]) -> HashSet<String> {
    let held: HashSet<String> = projects
        .iter()
        .filter(|(_, was_local)| *was_local)
        .map(|(id, _)| id.clone())
        .collect();
    for id in &held {
        tracing::warn!("Holding {id}. {OLD_LOCAL_REASON}.");
    }
    held
}

#[cfg(test)]
mod tests;
