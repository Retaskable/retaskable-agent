//! The hourly disk cleanup's share for spec drafts (docs/specs/docker.md section 10): which finished drafts have a
//! worktree left in a project's worktrees folder. What goes is decided by [`crate::draft_sweep`]; this reads the
//! store's drafts and what this computer is drafting now. If the store can't be read, nothing of that project goes.
use std::path::{Path, PathBuf};

use super::machine::Machine;
use crate::draft_sweep;

/// One project's leftovers to remove.
pub(super) struct DraftSweep {
    pub repo_path: PathBuf,
    pub worktrees_dir: PathBuf,
    pub ids: Vec<String>,
    /// Every draft id seen for the project, so a branch is only deleted for the draft it belongs to.
    pub others: Vec<String>,
}

impl Machine {
    pub(super) async fn draft_sweeps(&mut self) -> Vec<DraftSweep> {
        // What each project needs is taken first, so no project (which isn't `Sync`) is held across an await.
        let looks: Vec<_> = (self.projects.iter())
            .filter(|lp| !lp.project.worktrees_dir.is_empty())
            .filter_map(|lp| {
                let folders = draft_sweep::draft_folders(Path::new(&lp.project.worktrees_dir));
                let running: Vec<String> = lp.draft.iter().map(|d| d.id.clone()).collect();
                let repo = lp.repo?;
                (!folders.is_empty()).then(|| {
                    (
                        lp.id.clone(),
                        repo,
                        lp.client.clone(),
                        lp.project.clone(),
                        folders,
                        running,
                    )
                })
            })
            .collect();
        let mut sweeps = Vec::new();
        for (id, repo, client, project, folders, running) in looks {
            let Ok(Some(token)) = self.links.store_token().await else {
                continue;
            };
            let drafts = match client.drafts(repo, Some(&token)).await {
                Ok(drafts) => drafts,
                Err(e) => {
                    tracing::warn!(
                        "{id}: disk cleanup left the draft worktrees alone, the store's drafts weren't read: {e}"
                    );
                    continue;
                }
            };
            let ids = draft_sweep::leftover_ids(&folders, &drafts, &running);
            if ids.is_empty() {
                continue;
            }
            let others = (drafts.iter().map(|d| d.id.clone()))
                .chain(running)
                .chain(
                    folders
                        .iter()
                        .filter_map(|f| draft_sweep::folder_id(f).map(String::from)),
                )
                .collect();
            sweeps.push(DraftSweep {
                repo_path: PathBuf::from(&project.repo_path),
                worktrees_dir: PathBuf::from(&project.worktrees_dir),
                ids,
                others,
            });
        }
        sweeps
    }
}
