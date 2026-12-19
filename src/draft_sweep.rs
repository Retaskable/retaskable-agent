//! docs/specs/docker.md section 10: the hourly cleanup also removes the leftover worktree of a finished spec draft
//! (`<worktreesDir>/draft-<id>`, `draft_worktree`) and the draft's local `retaskable/spec-<id>-*` branch. The driver
//! removes a draft's worktree where the draft ends; this catches the one a restart, an older agent or a draft finished
//! while the computer was off left behind. What goes is decided here from names and the store's drafts alone; the git
//! and the folders are touched in [`sweep`] and [`draft_folders`].
use std::collections::HashSet;
use std::path::Path;

use crate::backlog::Draft;
use crate::draft_worktree;

/// The statuses a draft ends in (`land.rs`, `drafts.rs`, `drafts/no_files.rs`): its pull request merged, or it was discarded.
const FINISHED: &[&str] = &["merged", "discarded"];

/// The folder name's prefix, and so the branch name's start: `draft-<id>`, `retaskable/spec-<id>-<slug>`.
const FOLDER_PREFIX: &str = "draft-";

/// The draft id a folder name stands for: exactly one leading `draft-` stripped (`draft_worktree::path` adds it), so a
/// legacy `draft-draft-<uuid>` is the draft `draft-<uuid>`. `None` for anything not named `draft-<id>`.
pub fn folder_id(name: &str) -> Option<&str> {
    name.strip_prefix(FOLDER_PREFIX).filter(|id| !id.is_empty())
}

/// The drafts whose folders go: not running here now, and either finished in the store or not listed by it.
/// A draft in any other status (queued, drafting, needs_person: it may wait on a person's answers) keeps its folder.
pub fn leftover_ids(folders: &[String], drafts: &[Draft], running: &[String]) -> Vec<String> {
    let finished: HashSet<&str> = (drafts.iter())
        .filter(|d| d.status.as_deref().is_some_and(|s| FINISHED.contains(&s)))
        .map(|d| d.id.as_str())
        .collect();
    let listed: HashSet<&str> = drafts.iter().map(|d| d.id.as_str()).collect();
    folders
        .iter()
        .filter_map(|name| folder_id(name))
        .filter(|id| !running.iter().any(|r| r == id))
        .filter(|id| finished.contains(id) || !listed.contains(id))
        .map(String::from)
        .collect()
}

/// The local branches that are `id`'s: `retaskable/spec-<id>-<slug>`, except one that is as much another draft's
/// (`others`, ids kept): ids may contain hyphens, so `spec-a-` also starts `spec-a-b-slug`, the branch of draft `a-b`.
pub fn branches_of(id: &str, branches: &[String], others: &[String]) -> Vec<String> {
    let start = |id: &str| draft_worktree::branch_name(id, "");
    let mine = start(id);
    branches
        .iter()
        .filter(|b| b.starts_with(&mine))
        .filter(|b| {
            !others
                .iter()
                .any(|o| o != id && start(o).len() > mine.len() && b.starts_with(&start(o)))
        })
        .cloned()
        .collect()
}

/// The names of the `draft-*` folders directly under a project's worktrees folder (never `lane-N` or `_planner`).
pub fn draft_folders(worktrees_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(worktrees_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| folder_id(name).is_some())
        .collect()
}

/// Removes each of `ids`' worktrees and then its local branches; returns the ids whose worktree is gone. `others` are
/// the other drafts' ids (see [`branches_of`]). A draft whose worktree won't go keeps its branch; one failure is
/// logged and the rest go on.
pub fn sweep(repo_path: &Path, worktrees_dir: &Path, ids: &[String], others: &[String]) -> Vec<String> {
    let mut removed = Vec::new();
    for id in ids {
        if let Err(e) = draft_worktree::remove(repo_path, worktrees_dir, id) {
            tracing::warn!("disk cleanup: couldn't remove draft {id}'s worktree: {e:#}");
            continue;
        }
        removed.push(id.clone());
        let listed = draft_worktree::git(
            repo_path,
            &["branch", "--format=%(refname:short)", "--list", "retaskable/spec-*"],
        );
        let all: Vec<String> = (listed.unwrap_or_default().lines())
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(String::from)
            .collect();
        for branch in branches_of(id, &all, others) {
            match draft_worktree::git(repo_path, &["branch", "-D", &branch]) {
                Ok(_) => tracing::info!("disk cleanup: removed draft {id}'s leftover branch {branch}"),
                Err(e) => tracing::warn!("disk cleanup: couldn't delete branch {branch}: {e:#}"),
            }
        }
        tracing::info!("disk cleanup: removed draft {id}'s leftover worktree");
    }
    removed
}

#[cfg(test)]
mod tests;
