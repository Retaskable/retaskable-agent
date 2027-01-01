//! What the start may do with a lane's folder (docs/specs/agent/04-architecture.md section 4.1, "No half-removed lanes" and
//! "Changing the pool"): files are deleted only once their work is on a branch, and a folder git can't read stays.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{git, head_sha, is_worktree, kill_processes_in, remove_worktree, run};

const REMOVING: &str = "removing-";

/// `<worktrees_dir>/lanes.json`: what the last start left, so the next knows which lanes may hold a session's work.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct LastStart {
    /// The lane count: expert sessions worked in the lanes past it.
    count: u32,
    /// The lanes it kept as they were, within the count or past it.
    kept: Vec<u32>,
}

impl LastStart {
    fn path(worktrees_dir: &Path) -> PathBuf {
        worktrees_dir.join("lanes.json")
    }

    /// `None` before the first start that wrote one.
    pub(super) fn read(worktrees_dir: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(Self::path(worktrees_dir)).ok()?).ok()
    }

    pub(super) fn write(worktrees_dir: &Path, count: u32, kept: Vec<u32>) -> Result<()> {
        let path = Self::path(worktrees_dir);
        std::fs::write(&path, serde_json::to_vec(&Self { count, kept })?)
            .with_context(|| format!("writing {}", path.display()))
    }

    pub(super) fn may_hold_work(&self, lane: u32) -> bool {
        lane > self.count || self.kept.contains(&lane)
    }
}

/// The lanes the last start kept as they were: no session is given one ([`crate::lane_pool::LanePool::keep`]).
pub fn kept_lanes(worktrees_dir: &Path) -> Vec<u32> {
    LastStart::read(worktrees_dir).map(|l| l.kept).unwrap_or_default()
}

/// Whether git can read the worktree at `path`.
pub(super) fn is_readable(path: &Path) -> bool {
    is_worktree(path) && head_sha(path).is_ok()
}

/// Makes the lane folder at `path` one git can read again, by writing back the `.git` it lost when the repo still has the
/// lane on its list. An empty folder is deleted instead. An `Err` is a folder whose files may be the only copy of some work.
pub(super) fn reconnect(repo_path: &Path, path: &Path) -> Result<()> {
    if is_readable(path) {
        return Ok(());
    }
    let repaired = run(git(repo_path).args(["worktree", "repair"]));
    if is_readable(path) {
        tracing::warn!(
            "{}: its .git was missing or unreadable; git wrote it again",
            path.display()
        );
        return Ok(());
    }
    if std::fs::remove_dir(path).is_ok() {
        return Ok(());
    }
    let why = repaired.err().map(|e| format!(" ({e:#})")).unwrap_or_default();
    bail!(
        "git can't read it as a worktree, so its files are left alone{why}; move out what you need and delete the folder"
    )
}

/// Removes the lane at `path`, whose work is saved. The folder is renamed first: one that can't go whole (a file open in it
/// on Windows) stays whole, and one cut off half way is never taken for a lane with work.
pub(super) fn remove_lane(repo_path: &Path, path: &Path) -> Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let going = path.with_file_name(format!("{REMOVING}{name}"));
    if going.exists() {
        std::fs::remove_dir_all(&going).with_context(|| format!("removing {}", going.display()))?;
    }
    std::fs::rename(path, &going).with_context(|| format!("removing {}", path.display()))?;
    // Only the repo's own record of it is left to remove.
    if let Err(e) = remove_worktree(repo_path, path) {
        let _ = std::fs::rename(&going, path);
        return Err(e);
    }
    delete_rest(&going);
    Ok(())
}

/// Deletes what a removal before this start left of its folder.
pub(crate) fn finish_removals(worktrees_dir: &Path) {
    for entry in std::fs::read_dir(worktrees_dir).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(REMOVING) {
            delete_rest(&entry.path());
        }
    }
}

/// Drops all this module keeps in `worktrees_dir` beside the lanes, when the project is unlinked.
pub(crate) fn forget(worktrees_dir: &Path) {
    finish_removals(worktrees_dir);
    let _ = std::fs::remove_file(LastStart::path(worktrees_dir));
}

fn delete_rest(going: &Path) {
    let _ = kill_processes_in(going);
    if let Err(e) = std::fs::remove_dir_all(going) {
        tracing::warn!("{} is left for the next start to delete: {e}", going.display());
    }
}
