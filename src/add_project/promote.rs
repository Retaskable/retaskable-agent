//! Clone on first work (agent-settings.md section 4.9, auto-projects.md section 4.3 in Retaskable.com): a stub (a project of
//! the owner's this computer can reach but has no checkout of) is cloned the first time it is **resumed** here or gets an
//! **expert start**. It is the Add project flow ([`AddProject`]) with the stub's repo and organisation: the same clone folder,
//! the same scan and the same entry in config.json, held paused. Then the agent restarts to take the project, as every add
//! does (it is built from the project list once, at start).
//!
//! A resume ends with the project resumed: it is written unpaused before the restart ([`crate::start_paused::resumed`]).
//! An expert start clones and the project stays paused (experts ignore pause); the command can't live through the restart,
//! so it is answered at once with "send it again in a minute".
use std::sync::Arc;
use std::time::Duration;

use super::{AddProject, Refusal, Status};
use crate::view::AgentView;

/// What the add is waited for: a big clone is slow, but not an hour.
const LIMIT: Duration = Duration::from_secs(30 * 60);
const EVERY: Duration = Duration::from_millis(250);

impl AddProject {
    /// Waits for the add of `repo` that is running: its new project's id, or why it failed.
    pub async fn wait(&self, repo: &str) -> Result<String, String> {
        let began = std::time::Instant::now();
        loop {
            match self.status() {
                Status::Done { repo: r, id, .. } if r.eq_ignore_ascii_case(repo) => return Ok(id),
                Status::Failed { repo: r, message } if r.eq_ignore_ascii_case(repo) => return Err(message),
                _ if began.elapsed() > LIMIT => {
                    return Err("Cloning took too long: check the settings page.".to_string());
                }
                _ => tokio::time::sleep(EVERY).await,
            }
        }
    }

    /// The project just added is to start unpaused (a resume asked for it).
    pub fn mark_resumed(&self, id: &str) -> anyhow::Result<()> {
        crate::start_paused::resumed(&self.dir, id)
    }
}

/// Whether `id` is a stub: one of the owner's projects with no checkout here.
pub fn is_stub(view: &AgentView, id: &str) -> bool {
    view.stubs.get(id).is_some() && !view.projects.iter().any(|p| p.id == id)
}

/// The stub's repo, for the words an answer says.
pub fn repo_of(view: &AgentView, id: &str) -> String {
    view.stubs.get(id).map(|s| s.repo).unwrap_or_default()
}

/// Starts cloning the stub `id` (at most one clone runs at a time). `Err` is why it can't start, to be answered.
pub fn start(view: &AgentView, id: &str) -> Result<(Arc<AddProject>, String), String> {
    let adder = view
        .add_project
        .get()
        .ok_or("This agent can't clone a project from retaskable.com.")?;
    let stub = view
        .stubs
        .get(id)
        .ok_or("That project isn't on this computer's list.")?;
    // A name the agent's own cloud doesn't know is no reason to refuse: the slug is kept as it is.
    let pick = (view.item_commands.organisations)
        .pick(stub.organisation_slug.as_deref(), stub.organisation_id)
        .unwrap_or_default();
    view.stubs.set_clone_failed(id, None);
    adder.start_holding_restart(&stub.repo, pick).map_err(|r| match r {
        Refusal::Bad(m) | Refusal::Conflict(m) => m,
    })?;
    Ok((adder, stub.repo))
}

/// Clones the stub `id` and waits: the new project's id, or why not. See [`finish`].
pub async fn clone_stub(view: &AgentView, id: &str, resume: bool) -> Result<String, String> {
    let started = start(view, id)?;
    finish(view, id, started, resume).await
}

/// Waits for the clone [`start`] began: the new project's id (written unpaused when `resume`), or why not, which is also kept
/// on the stub as "Can't clone: <why>". The caller answers, then calls [`restart`].
pub async fn finish(
    view: &AgentView,
    id: &str,
    (adder, repo): (Arc<AddProject>, String),
    resume: bool,
) -> Result<String, String> {
    let done = adder.wait(&repo).await.and_then(|new_id| {
        if resume {
            adder
                .mark_resumed(&new_id)
                .map_err(|e| format!("Cloned, but couldn't resume it: {e:#}"))?;
            view.paused.set(&new_id, None);
        }
        Ok(new_id)
    });
    if let Err(why) = &done {
        view.stubs.set_clone_failed(id, Some(why.clone()));
    }
    done
}

/// The stub is a project now: drops it and restarts the agent to take it (after the answer has gone out).
pub fn restart(view: &AgentView, id: &str) {
    view.stubs.remove(id);
    if let Some(adder) = view.add_project.get() {
        adder.restart_now();
    }
}

/// An expert start on a stub: starts the clone in the background and answers at once (the clone takes minutes, and the
/// session can't be queued across the restart). The project stays paused. The `String` is the words to answer with,
/// whether the clone started or why it couldn't.
pub fn expert_start(view: &AgentView, id: &str) -> String {
    let started = match start(view, id) {
        Ok(started) => started,
        Err(why) => return why,
    };
    let said = format!("Cloning {} for the first time; send it again in a minute.", started.1);
    let (view, id) = (view.clone(), id.to_string());
    tokio::spawn(async move {
        if finish(&view, &id, started, false).await.is_ok() {
            restart(&view, &id);
        }
    });
    said
}
