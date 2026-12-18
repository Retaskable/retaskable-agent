//! The stubs: projects of this computer's owner that it can reach on GitHub but has no checkout of yet (auto-projects.md
//! sections 4.1-4.3 in Retaskable.com). A stub opens its hub at once, so the site shows the computer on the project, and is
//! cloned later. They are computer-only state, kept in `stubs.json` beside `paused.json` (never in config.json, which is
//! the projects that have a checkout), and the connector follows them: it opens a socket for each stub that appears and
//! closes the one of a stub that goes.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};

use crate::view::ProjectView;

/// One eligible project with no checkout here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stub {
    /// The hub's key, the id the project will have once it is cloned.
    pub id: String,
    /// `owner/name`, in GitHub's spelling as the site gave it.
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organisation_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organisation_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
}

impl Stub {
    /// The stub as the hello reads a project: no folders, so no backlog path is said.
    pub fn view(&self) -> ProjectView {
        ProjectView {
            id: self.id.clone(),
            github_repo: self.repo.clone(),
            backlog_path: String::new(),
            repo_path: PathBuf::new(),
            worktrees_dir: PathBuf::new(),
            base_branch: self.base_branch.clone().unwrap_or_default(),
            play_command: String::new(),
            phone: None,
            organisation_id: self.organisation_id,
            organisation_slug: self.organisation_slug.clone(),
            code_host: "github".into(),
            code_host_ref: self.repo.clone(),
        }
    }
}

/// An eligible project this computer can't reach, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cant {
    pub repo: String,
    pub why: String,
}

#[derive(Debug, Default)]
struct Inner {
    list: watch::Sender<Vec<Stub>>,
    cant: Mutex<Vec<Cant>>,
    /// Why a stub's clone failed ("Can't clone: ..."), by stub id, until it is tried again or the stub goes.
    clone_failed: Mutex<HashMap<String, String>>,
    /// Why the last look at the site's list failed, until one works.
    note: Mutex<Option<String>>,
    again: Notify,
    file: Option<PathBuf>,
}

/// The stubs, shared by the eligibility loop (the writer), the connector and the hello (readers) and the settings page.
#[derive(Debug, Clone, Default)]
pub struct Stubs(Arc<Inner>);

impl PartialEq for Stubs {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Stubs {
    /// The stubs kept in `file`, none when it is missing or unreadable; later changes are written back.
    pub fn persisted(file: &Path) -> Self {
        let kept: Vec<Stub> = std::fs::read_to_string(file)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| serde_json::from_value(v.get("stubs")?.clone()).ok())
            .unwrap_or_default();
        Self(Arc::new(Inner {
            list: watch::Sender::new(kept),
            file: Some(file.to_path_buf()),
            ..Default::default()
        }))
    }

    pub fn list(&self) -> Vec<Stub> {
        self.0.list.borrow().clone()
    }

    pub fn get(&self, id: &str) -> Option<Stub> {
        self.0.list.borrow().iter().find(|s| s.id == id).cloned()
    }

    /// A stub's clone failed: the page shows `Can't clone: <why>` on its row until it is tried again.
    pub fn set_clone_failed(&self, id: &str, why: Option<String>) {
        let mut failed = self.0.clone_failed.lock().unwrap();
        match why {
            Some(why) => failed.insert(id.to_string(), format!("Can't clone: {why}")),
            None => failed.remove(id),
        };
    }

    pub fn clone_failure(&self, id: &str) -> Option<String> {
        self.0.clone_failed.lock().unwrap().get(id).cloned()
    }

    /// The stub is a project now: it goes, and its socket with it.
    pub fn remove(&self, id: &str) {
        self.set_clone_failed(id, None);
        let changed = self.0.list.send_if_modified(|now| {
            let before = now.len();
            now.retain(|s| s.id != id);
            now.len() != before
        });
        if changed {
            self.save();
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Vec<Stub>> {
        self.0.list.subscribe()
    }

    pub fn cant(&self) -> Vec<Cant> {
        self.0.cant.lock().unwrap().clone()
    }

    pub fn note(&self) -> Option<String> {
        self.0.note.lock().unwrap().clone()
    }

    pub fn set_note(&self, note: Option<String>) {
        *self.0.note.lock().unwrap() = note;
    }

    /// What a look at the site's list found: these stubs, and these projects out of reach. Watchers hear only of a change
    /// in the stubs.
    pub fn replace(&self, stubs: Vec<Stub>, cant: Vec<Cant>) {
        *self.0.cant.lock().unwrap() = cant;
        self.0
            .clone_failed
            .lock()
            .unwrap()
            .retain(|id, _| stubs.iter().any(|s| &s.id == id));
        let changed = self.0.list.send_if_modified(|now| {
            if *now == stubs {
                return false;
            }
            *now = stubs;
            true
        });
        if changed {
            self.save();
        }
    }

    fn save(&self) {
        let Some(file) = &self.0.file else { return };
        let data = serde_json::json!({ "stubs": self.list() });
        if let Err(e) = crate::fs_util::write_json_atomic(file, &data, true) {
            tracing::error!("Couldn't save {}: {e:#}", file.display());
        }
    }

    /// The settings page's Check again: wakes the loop now.
    pub fn check_again(&self) {
        self.0.again.notify_one();
    }

    pub(crate) async fn asked(&self) {
        self.0.again.notified().await;
    }
}
