//! The head's CI, read right before a change lands (`gh pr view --json statusCheckRollup`). The host has no branch
//! protection to refuse a red merge, and a passed change that is only behind its base merges as it is, so landing
//! relies on CI having passed on this exact head: a failing check ends the run `red` (`ci_failed` to the store, which
//! sends the piece to a fix), a pending one is waited for, and a head with no checks at all merges only for a project without CI. With CI required, no checks means CI
//! hasn't started (no `ci-ready` label, or the runner is down): it is waited for like a pending one, then the turn goes back.
use serde::Deserialize;
use serde_json::json;

use std::path::PathBuf;

use super::{Job, Outcome, failed};
use crate::backlog::runs::RunOutcome;
use crate::ci_watch::{Failing, red_entry};

/// The longest a head's checks are waited on when the store gives no `mergeUnknownMinutes` to bound it (or a longer one).
const PENDING_MAX: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// One entry of `statusCheckRollup`: a check run (`name`, `status`, `conclusion`) or a commit status (`context`, `state`).
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Entry {
    name: String,
    context: String,
    details_url: String,
    status: String,
    conclusion: String,
    state: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Rollup {
    status_check_rollup: Vec<Entry>,
}

/// What the head's checks add up to.
#[derive(Debug, PartialEq)]
pub(super) enum Ci {
    /// All the checks passed (or are skipped or neutral).
    Clear,
    /// No checks at all: a pass for a project without CI, not yet for one that requires it.
    None,
    Pending,
    /// The names of the checks that failed, errored, timed out or were cancelled.
    Red(Vec<Failing>),
}

impl Rollup {
    fn ci(&self) -> Ci {
        let mut red = Vec::new();
        let mut pending = false;
        for e in &self.status_check_rollup {
            let name = if e.name.is_empty() { &e.context } else { &e.name };
            let (conclusion, state) = (e.conclusion.to_uppercase(), e.state.to_uppercase());
            if matches!(
                conclusion.as_str(),
                "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "STARTUP_FAILURE" | "ACTION_REQUIRED"
            ) || matches!(state.as_str(), "FAILURE" | "ERROR")
            {
                red.push(Failing {
                    name: name.clone(),
                    link: e.details_url.clone(),
                });
            } else if (!e.status.is_empty() && !e.status.eq_ignore_ascii_case("COMPLETED"))
                || matches!(state.as_str(), "PENDING" | "EXPECTED")
            {
                pending = true;
            }
        }
        if !red.is_empty() {
            Ci::Red(red)
        } else if pending {
            Ci::Pending
        } else if self.status_check_rollup.is_empty() {
            Ci::None
        } else {
            Ci::Clear
        }
    }
}

impl Job {
    /// `None` when the change may land; otherwise the end of the run: `red` with the failing checks' names, or the turn
    /// given back (`interrupted`) when the checks stay pending past the wait or can't be read.
    pub(super) async fn ci_gate(&self, pr: &str) -> Result<(), Outcome> {
        let asked = tokio::time::Instant::now();
        let cap = self.unknown_for().min(PENDING_MAX);
        loop {
            let rollup = match self
                .gh_json::<Rollup>(&["pr", "view", pr, "--json", "statusCheckRollup,headRefOid"])
                .await
            {
                Ok(r) => r,
                // Fail closed: checks that can't be read are not a pass.
                Err(why) => return Err(failed(why)),
            };
            if self.stopped() {
                return Err(None);
            }
            match rollup.ci() {
                Ci::Clear => return Ok(()),
                Ci::None if !self.request.context.config.ci_required() => return Ok(()),
                // CI is required and none has shown up: keep the label on, wait like a pending one.
                Ci::None if asked.elapsed() >= cap => {
                    self.ready_label(pr).await;
                    tracing::info!("no checks on {pr} yet, and CI is required: the turn goes back");
                    return Err(self.lost());
                }
                Ci::None => {
                    self.ready_label(pr).await;
                    tokio::time::sleep(self.ask_every()).await;
                    if self.stopped() {
                        return Err(None);
                    }
                }
                Ci::Red(failing) => {
                    let what = self.red_what(&failing).await;
                    if self.stopped() {
                        return Err(None);
                    }
                    let names: Vec<&str> = failing.iter().map(|f| f.name.as_str()).collect();
                    return Err(Some((RunOutcome::Red, json!({ "checks": names, "what": what }))));
                }
                Ci::Pending if asked.elapsed() >= cap => {
                    tracing::info!("the checks on {pr} are still pending: the turn goes back");
                    return Err(self.lost());
                }
                Ci::Pending => {
                    tokio::time::sleep(self.ask_every()).await;
                    if self.stopped() {
                        return Err(None);
                    }
                }
            }
        }
    }

    /// What the one who fixes a red head is told: the checks' names and the end of the first one's log. Short, as the store
    /// takes 300 characters of a merge's reason.
    async fn red_what(&self, failing: &[Failing]) -> String {
        const LOG_MAX: usize = 180;
        let names: Vec<&str> = failing.iter().map(|f| f.name.as_str()).collect();
        let what = format!("CI failed: {}.", crate::text::truncate_utf16(&names.join(", "), 80));
        let (gh, first, handle) = (self.gh.clone(), failing[0].clone(), self.handle());
        let repo = PathBuf::from(&self.request.context.config.repo_path);
        let log = tokio::task::spawn_blocking(move || red_entry(&gh, &repo, &first, &handle).log)
            .await
            .unwrap_or_default();
        let log = log.trim();
        if log.is_empty() {
            return what;
        }
        let from = log.chars().count().saturating_sub(LOG_MAX);
        let end: String = log.chars().skip(from).collect();
        format!("{what} The end of its log:\n{}", end.trim())
    }

    /// `ci-ready` on the change, so the runner checks its head (a no-op when it's on, or the project doesn't use it).
    pub(super) async fn ready_label(&self, pr: &str) {
        let Ok(number) = pr.parse::<u64>() else { return };
        let (config, gh) = (self.request.context.config.clone(), self.gh.clone());
        let put =
            tokio::task::spawn_blocking(move || crate::ci_pass::host::ensure_ready_label(&config, gh, number)).await;
        if let Ok(Err(e)) = put {
            tracing::warn!("couldn't put ci-ready on {pr}: {e:#}");
        }
    }
}
