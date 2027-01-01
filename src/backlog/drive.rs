//! The store's Direct Drive ops (Retaskable.com's `shared/backlogDriveOps.ts`, docs/specs/direct-drive.md there): a
//! ticket one session on this computer works on from start to finish. Its turns are runs of the ticket's piece, taken with
//! `drive_start` and `drive_take` and ended with `run_done`.
use serde::Deserialize;
use serde_json::{Value, json};

use super::runs::RunDoneError;
use super::{BacklogError, ClaimNextAgent, Client};

/// The `place` of a ticket whose session runs in the project's source root, not in a lane ("No session").
pub const SOURCE_ROOT: &str = "source-root";

/// The run a turn holds: its token, and what a fix is to put right.
#[derive(Debug, Clone, Deserialize)]
pub struct DriveRun {
    pub token: String,
    #[serde(default)]
    piece: Value,
}

impl DriveRun {
    /// What the run is to put right (failed checks, a conflict), when it is a fix that says so.
    pub fn what(&self) -> Option<String> {
        let what = self.piece.get("next")?.get("what")?.as_str()?.trim();
        (!what.is_empty()).then(|| what.to_string())
    }
}

/// A ticket to start: its id and title, the person's request and the engine and model picked for its session.
pub struct DriveStart<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub request: &'a str,
    pub started_by: &'a str,
    pub engine: &'a str,
    pub model: Option<&'a str>,
    /// It runs in the source root.
    pub source_root: bool,
    /// A child in the owner's care drives it: their age in years (in-your-care.md there).
    pub viewer_age: Option<u8>,
}

/// Whose session a saved ticket is, and what it runs on. `machine` names the computer; a move (Retaskable.com's
/// direct-drive.md section 3.7) changes it. `engine` and `model` are the ticket's own, picked at its start or by a move.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectDrive {
    pub started_by: String,
    #[serde(default)]
    pub machine: String,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    place: Option<String>,
    /// A child in the owner's care drives it: their age in years, for its session after a restart.
    #[serde(default)]
    pub viewer_age: Option<u8>,
}

impl DirectDrive {
    /// Whether its session runs in the project's source root rather than in a lane.
    pub fn in_source_root(&self) -> bool {
        self.place.as_deref() == Some(SOURCE_ROOT)
    }
}

/// A Direct Drive ticket as the store keeps it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedDrive {
    #[serde(flatten)]
    pub item: super::Item,
    #[serde(default)]
    pub direct_drive: Option<DirectDrive>,
    #[serde(default)]
    pub pieces: Vec<Value>,
}

/// What a ticket's open change waits for next, when nothing is running on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Its checks to be watched.
    Watch,
    Merge,
    /// Its own session, for failed checks or a conflict.
    Fix,
}

impl SavedDrive {
    /// The next step of its change, when it is one a computer has to take.
    pub fn due(&self) -> Option<Due> {
        let piece = self
            .pieces
            .iter()
            .find(|p| p["state"] != "merged" && p["state"] != "dropped")?;
        if !piece["run"].is_null() {
            return None;
        }
        let next = &piece["next"];
        match (piece["state"].as_str()?, next["kind"].as_str()) {
            ("in_ci", _) => Some(Due::Watch),
            ("ready", Some("merge")) => Some(Due::Merge),
            ("ready", Some("fix")) if next["what"].as_str().is_some_and(|w| !w.is_empty()) => Some(Due::Fix),
            _ => None,
        }
    }

    /// The commit the ticket's change was last opened at, when one is open.
    pub fn sent_head(&self) -> Option<String> {
        let piece = self.pieces.iter().rfind(|p| p["prUrl"].is_string())?;
        piece["headSha"].as_str().map(String::from)
    }
}

impl Client {
    /// `drive_start`: the ticket, in Building with its first run taken. A `conflict` is an id already taken.
    pub async fn drive_start(
        &self,
        repo_id: u64,
        token: Option<&str>,
        start: &DriveStart<'_>,
        agent: &ClaimNextAgent,
    ) -> Result<DriveRun, BacklogError> {
        let mut args = json!({
            "agent": agent, "item": { "id": start.id, "title": start.title }, "startedBy": start.started_by,
            "request": start.request, "engine": start.engine,
        });
        if let Some(model) = start.model {
            args["model"] = json!(model);
        }
        if start.source_root {
            args["place"] = json!(SOURCE_ROOT);
        }
        if let Some(age) = start.viewer_age {
            args["viewerAge"] = json!(age);
        }
        self.op(repo_id, token, "drive_start", args, "Direct Drive ticket")
            .await
    }

    /// `drive_take`: the session's next turn, for a message of its person's (`said`) or for a fix that is due. A `conflict`
    /// says why there is none: nothing is due, the change is being merged, or the ticket is finished.
    pub async fn drive_take(
        &self,
        repo_id: u64,
        token: Option<&str>,
        id: &str,
        said: bool,
        agent: &ClaimNextAgent,
    ) -> Result<DriveRun, BacklogError> {
        let args = json!({ "id": id, "agent": agent, "said": said });
        self.op(repo_id, token, "drive_take", args, "Direct Drive turn").await
    }

    /// `drive_let_go`: a ticket moved away has its work pushed, so the computer it went to may begin.
    pub async fn drive_let_go(&self, repo_id: u64, token: Option<&str>, id: &str) -> Result<(), BacklogError> {
        self.send(repo_id, token, "drive_let_go", json!({ "id": id }))
            .await
            .map(|_| ())
    }

    /// `run_done` for a Direct Drive turn, by the outcome's own word: `rested` and `stuck` are only these tickets'.
    pub async fn drive_done(
        &self,
        repo_id: u64,
        token: Option<&str>,
        run_token: &str,
        outcome: &str,
        result: &Value,
    ) -> Result<(), RunDoneError> {
        let args = json!({ "token": run_token, "outcome": outcome, "result": result });
        match self.send(repo_id, token, "run_done", args).await {
            Ok(_) => Ok(()),
            Err(e) if e.code() == Some("stale_run") => Err(RunDoneError::Stale),
            Err(e) => Err(RunDoneError::Other(e)),
        }
    }

    /// The tickets named, or every ticket when `ids` is `None`, with whose session each one is.
    pub async fn drive_saved(
        &self,
        repo_id: u64,
        token: Option<&str>,
        ids: Option<&[&str]>,
    ) -> Result<Vec<SavedDrive>, BacklogError> {
        let args = ids.map_or_else(|| json!({}), |ids| json!({ "ids": ids }));
        self.op(repo_id, token, "list", args, "Direct Drive tickets").await
    }
}
