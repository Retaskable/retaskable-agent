//! A runs-mode `build`/`fix` run's checkpoint (docs/specs/pieces.md section 2, `[Decided]` 2027-01-01: a restart
//! "should pick back up where they left"). Kept in the project's own `state.json`
//! ([`crate::store::project::PieceRunCheckpoint`]), by piece id:
//! - [`session_started`] writes it as soon as an implementer session's id is known
//!   (`orchestrator::piece_runs::session`), so the lane, branch, engine and session id a restart needs are never
//!   more than one session-round stale.
//! - [`checkpoint_lane`] is called just before a stop cuts a live run (`orchestrator::driver::runs`), and again by
//!   `orchestrator::piece_runs::run` for a `limited` end (pieces.md section 3.6, "a usage limit isn't a failure"):
//!   it commits and pushes whatever the lane hasn't, since the next run's `lanes::prepare_at` resets the branch
//!   onto its pushed ref and would otherwise discard a commit that was only ever local, then [`stopped_with_note`]
//!   refreshes the checkpoint's `note` with a short log of what's on the branch.
//! - [`resume_start`] is read when a piece's run starts, to decide whether to resume the engine session
//!   (`implementer::Start::Resume`) or start fresh in the same lane, atop the checkpoint, with a note of what's
//!   there so a fresh session doesn't start over blind.
//! - [`run_ended`] drops the checkpoint once a run ends on its own and the end isn't a stop or a `limited` (any
//!   other outcome): nothing is then left to resume, since only those two keep the lane worth coming back to.
use std::path::Path;

use anyhow::{Context, Result};

use crate::engines::EngineId;
use crate::store::{PieceRunCheckpoint, Store};

/// A brief, truthful note for a fresh session that can't resume the interrupted one: the commits the branch has
/// past `base_ref`, so it carries on instead of redoing them. Empty when there's nothing past the base yet, or the
/// log can't be read.
pub fn progress_note(dir: &Path, base_ref: &str) -> Option<String> {
    let log = crate::lanes::git_output_in_worktree(dir, &["log", "--oneline", &format!("{base_ref}..HEAD")]).ok()?;
    let log = log.trim();
    (!log.is_empty()).then(|| {
        format!(
            "A restart interrupted the last run on this piece. These commits are already on the branch; carry on \
             from them, don't redo them:\n{log}"
        )
    })
}

/// Commits any uncommitted or untracked work in the lane at `dir` as a WIP commit on `branch` (as
/// [`crate::lanes::save_work::save_work`] does for a lane kept past a restart) and pushes it: the checkpoint is
/// only as good as what's on `origin`, since the next run's `lanes::prepare_at` resets the branch onto its pushed
/// ref. Returns `Err` only when the lane can't be made to commit at all (a nested git repo's changes); a push that
/// fails (no network, a real conflict) is logged and left for the next checkpoint to retry, since the commit still
/// sits in the lane on disk either way.
pub fn checkpoint_lane(dir: &Path, branch: &str) -> Result<()> {
    crate::lanes::save_work::save_work(dir).context("saving the lane's work")?;
    if let Err(e) = crate::implementer::push::push_branch(crate::git_bin::program(), dir, branch) {
        tracing::warn!(
            "{}: pushing {branch} for a checkpoint: {e:#}; its commit stays in the lane",
            dir.display()
        );
    }
    Ok(())
}

/// The checkpoint kept for `piece`, if any. `None` for a missing or unreadable one: a piece with no checkpoint
/// starts fresh, as it always has.
pub fn read(project_dir: &Path, piece: &str) -> Option<PieceRunCheckpoint> {
    Store::load(project_dir)
        .ok()?
        .piece_run_checkpoints()
        .get(piece)
        .cloned()
}

/// Writes (or replaces) `piece`'s checkpoint with its session just started. Best effort: a checkpoint is a resume
/// hint, not state a run's outcome depends on, so a failure to load or save `state.json` is only logged.
pub fn session_started(project_dir: &Path, piece: &str, lane: u32, branch: &str, engine: EngineId, session_id: &str) {
    write(project_dir, piece, |_existing| PieceRunCheckpoint {
        lane,
        branch: branch.to_string(),
        engine,
        session_id: session_id.to_string(),
        note: None,
        saved_at: now(),
    });
}

/// Refreshes `piece`'s checkpoint with `note`, keeping its lane, branch, engine and session id: called after
/// [`checkpoint_lane`] has pushed the lane's work, just before a stop cuts the run, or once a run ends `limited`.
/// Does nothing if the piece has no checkpoint yet (its session hadn't reached [`session_started`] when the stop
/// or the limit came).
pub fn stopped_with_note(project_dir: &Path, piece: &str, note: Option<String>) {
    let mut wrote = false;
    write(project_dir, piece, |existing| match existing {
        Some(mut cp) => {
            wrote = true;
            cp.note = note.clone();
            cp.saved_at = now();
            cp
        }
        None => PieceRunCheckpoint::default(),
    });
    if !wrote {
        clear(project_dir, piece);
    }
}

/// Drops `piece`'s checkpoint: its run ended on its own, so nothing is left to resume.
pub fn run_ended(project_dir: &Path, piece: &str) {
    clear(project_dir, piece);
}

fn clear(project_dir: &Path, piece: &str) {
    let Ok(mut store) = Store::load(project_dir) else {
        return;
    };
    let mut checkpoints = store.piece_run_checkpoints();
    if checkpoints.remove(piece).is_some() {
        store.set_piece_run_checkpoints(&checkpoints);
        if let Err(e) = store.save() {
            tracing::warn!("{}: clearing {piece}'s checkpoint: {e:#}", project_dir.display());
        }
    }
}

/// Loads, lets `with` build the new record from whatever's already there, and saves. A load failure is logged and
/// nothing is written; `with` seeing `None` is a piece with no checkpoint yet.
fn write(project_dir: &Path, piece: &str, with: impl FnOnce(Option<PieceRunCheckpoint>) -> PieceRunCheckpoint) {
    let mut store = match Store::load(project_dir) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(
                "{}: loading state.json to checkpoint {piece}: {e:#}",
                project_dir.display()
            );
            return;
        }
    };
    let mut checkpoints = store.piece_run_checkpoints();
    let existing = checkpoints.get(piece).cloned();
    checkpoints.insert(piece.to_string(), with(existing));
    store.set_piece_run_checkpoints(&checkpoints);
    if let Err(e) = store.save() {
        tracing::warn!("{}: saving {piece}'s checkpoint: {e:#}", project_dir.display());
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_checkpoint_round_trips_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path(), "p1"), None);

        session_started(dir.path(), "p1", 3, "retaskable/p1", EngineId::Claude, "sess-1");
        let cp = read(dir.path(), "p1").unwrap();
        assert_eq!(cp.lane, 3);
        assert_eq!(cp.branch, "retaskable/p1");
        assert_eq!(cp.engine, EngineId::Claude);
        assert_eq!(cp.session_id, "sess-1");
        assert!(cp.note.is_none());
        assert!(cp.engine_resumes());

        stopped_with_note(dir.path(), "p1", Some("did x, y".to_string()));
        let cp = read(dir.path(), "p1").unwrap();
        assert_eq!(cp.session_id, "sess-1", "the session id survives a stop's note update");
        assert_eq!(cp.note.as_deref(), Some("did x, y"));

        run_ended(dir.path(), "p1");
        assert_eq!(read(dir.path(), "p1"), None);
    }

    #[test]
    fn an_engine_that_cant_resume_across_a_restart_reads_as_not_resumable() {
        let dir = tempfile::tempdir().unwrap();
        session_started(dir.path(), "p1", 1, "retaskable/p1", EngineId::Codex, "thread-1");
        assert!(
            !read(dir.path(), "p1").unwrap().engine_resumes(),
            "Codex only holds its resume handle in the process that started it"
        );
    }

    #[test]
    fn a_stop_note_on_a_piece_with_no_checkpoint_writes_none() {
        let dir = tempfile::tempdir().unwrap();
        stopped_with_note(dir.path(), "p1", Some("note".to_string()));
        assert_eq!(read(dir.path(), "p1"), None);
    }
}
