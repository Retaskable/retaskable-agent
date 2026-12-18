//! The Map after a merge (docs/specs/app-map.md section 3): each pass, when `origin/<default branch>` is at a commit the store has
//! no snapshot of from this computer, one background task builds the snapshot of that commit in a temporary worktree, adds the
//! model's words, and sends `map_put`. A failed build or send is logged and tried again later; it never touches a plan or a merge.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio::task::JoinHandle;

use super::Shared;
use super::drafts::DraftHost;
use super::project::ProjectLoop;
use super::signed_out::signed_out;
use crate::backlog::Client;
use crate::map::{self, BuildOptions, label, send};

/// A commit whose build failed is not tried again for this long.
const RETRY_AFTER: Duration = Duration::from_secs(10 * 60);
/// Everything after the build: the model's words and the send.
const WORDS_AND_SEND: Duration = Duration::from_secs(5 * 60);

/// What this project's loop keeps of the Map: the running task and what the last ones came to.
#[derive(Default)]
pub(super) struct MapKeep {
    task: Option<JoinHandle<Outcome>>,
    sent: Option<String>,
    failed: Option<(String, Instant)>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Sent(String),
    Failed(String),
}

/// Asks the model one question: its prompt in, its structured answer out.
pub(super) type Ask = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;

pub(super) struct Job {
    pub client: Arc<Client>,
    pub repo: u64,
    pub token: String,
    /// `owner/name`, what `map_put` names the project by.
    pub project: String,
    pub repo_path: PathBuf,
    pub commit: String,
    /// The project's state folder: the words are kept here, and the commit once it was sent.
    pub state_dir: PathBuf,
    pub ask: Ask,
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = crate::git_bin::command(dir).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Builds the snapshot of `commit` in a throwaway worktree of the repo, which is gone again when this returns.
fn build_at(repo: &Path, commit: &str) -> Result<map::builder::Built, String> {
    let short: String = commit.chars().take(12).collect();
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("retaskable-map-{}-{n}-{short}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let add = crate::git_bin::command(repo)
        .args(["worktree", "add", "--detach", "--force"])
        .arg(&tmp)
        .arg(commit)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !add.status.success() {
        return Err(format!("git worktree: {}", String::from_utf8_lossy(&add.stderr).trim()));
    }
    let built = map::builder::build_with_samples(&BuildOptions::new(&tmp)).map_err(|e| e.to_string());
    let tmp_arg = tmp.to_string_lossy().into_owned();
    git(repo, &["worktree", "remove", "--force", &tmp_arg]);
    let _ = std::fs::remove_dir_all(&tmp);
    git(repo, &["worktree", "prune"]);
    built
}

/// The whole job: build, words, send, and the note of the commit sent. Never panics the loop; says what came of it.
pub(super) async fn publish(job: Job) -> Outcome {
    let Job {
        client,
        repo,
        token,
        project,
        repo_path,
        commit,
        state_dir,
        ask,
    } = job;
    let (path, at) = (repo_path.clone(), commit.clone());
    let built = match tokio::task::spawn_blocking(move || build_at(&path, &at)).await {
        Ok(Ok(b)) => b,
        Ok(Err(e)) => {
            tracing::warn!("{project}: the Map could not be built at {commit}: {e}");
            return Outcome::Failed(commit);
        }
        Err(e) => {
            tracing::warn!("{project}: the Map build stopped at {commit}: {e}");
            return Outcome::Failed(commit);
        }
    };
    let map::builder::Built { mut snapshot, samples } = built;
    let rest = async {
        label::add_words(&mut snapshot, &samples, Some(&state_dir), |prompt| ask(prompt)).await;
        send::put(&client, repo, &token, &project, &snapshot).await
    };
    match tokio::time::timeout(WORDS_AND_SEND, rest).await {
        Ok(Ok(())) => {
            if let Err(e) = send::note_sent(&state_dir, &commit) {
                tracing::warn!("{project}: the Map was sent but its commit could not be noted: {e:#}");
            }
            tracing::debug!("{project}: Map of {commit} sent");
            Outcome::Sent(commit)
        }
        Ok(Err(e)) => {
            tracing::warn!("{project}: sending the Map of {commit} failed: {e}");
            Outcome::Failed(commit)
        }
        Err(_) => {
            tracing::warn!("{project}: sending the Map of {commit} took too long");
            Outcome::Failed(commit)
        }
    }
}

impl ProjectLoop {
    /// Starts the Map's build when the default branch has a commit nothing was sent for, and takes the result of the one before.
    /// Never waits for the build.
    pub(super) async fn map_pass(&mut self, host: &Arc<dyn DraftHost>, shared: &Shared<'_>) {
        if let Some(task) = &self.map.task {
            if !task.is_finished() {
                return;
            }
            if let Some(task) = self.map.task.take() {
                match task.await {
                    Ok(Outcome::Sent(c)) => self.map.sent = Some(c),
                    Ok(Outcome::Failed(c)) => self.map.failed = Some((c, Instant::now())),
                    Err(e) => tracing::warn!("{}: the Map task stopped: {e}", self.id),
                }
            }
        }
        if shared.stopping || signed_out(shared) || self.project.repo_path.trim().is_empty() {
            return;
        }
        let Some(repo) = self.repo else { return };
        let Ok(Some(token)) = shared.links.store_token().await else {
            return;
        };
        let branch = self
            .seen
            .default_branch
            .clone()
            .unwrap_or_else(|| self.project.base_branch.clone());
        if branch.is_empty() {
            return;
        }
        let (dir, rev) = (
            PathBuf::from(&self.project.repo_path),
            format!("origin/{branch}^{{commit}}"),
        );
        let Some(commit) = tokio::task::spawn_blocking(move || git(&dir, &["rev-parse", "--verify", "--quiet", &rev]))
            .await
            .ok()
            .flatten()
        else {
            return;
        };
        let state_dir = self.store.dir().to_path_buf();
        if self.map.sent.is_none() {
            self.map.sent = send::last_sent(&state_dir);
        }
        if self.map.sent.as_deref() == Some(commit.as_str()) {
            return;
        }
        if let Some((failed, at)) = &self.map.failed
            && *failed == commit
            && at.elapsed() < RETRY_AFTER
        {
            return;
        }
        let (host, project) = (host.clone(), self.project.clone());
        let ask: Ask = Arc::new(move |prompt| {
            let asking = host.map_label(&project, prompt);
            Box::pin(async move { asking.await.map_err(|e| e.to_string()) })
        });
        let job = Job {
            client: self.client.clone(),
            repo,
            token,
            project: self.project.github_repo.clone(),
            repo_path: PathBuf::from(&self.project.repo_path),
            commit,
            state_dir,
            ask,
        };
        self.map.task = Some(tokio::spawn(publish(job)));
    }
}

#[cfg(test)]
mod tests;
