//! Every one of the owner's projects, as stubs (auto-projects.md sections 4.1-4.3 and 10 in Retaskable.com; the owner's
//! 2026-12-18 decisions): a linked computer is on every project its owner has, so it reads the site's list
//! (`GET /api/agents/projects`) at start, every 30 minutes and when the settings page says Check again, and for each GitHub
//! project it has no entry for, asks `gh` whether this computer can reach the repo. A reachable one becomes a [`Stub`]:
//! its hub opens at once (the connector follows [`Stubs`]), and it is cloned later. One out of reach is listed with why.
//! A stub is never given to the orchestrator: it has no checkout. Projects on other hosts than GitHub are skipped for now.
//!
//! Reach is `gh api repos/<owner/name> --jq .id`, the numeric id the store's `repoId` is ([`crate::repo_id`]); when the site
//! knows a `repoId` it must be the same, else the name has been taken over by another repo and the project is refused.
pub mod clone;
pub mod organisation;
mod stubs;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

pub use stubs::{Cant, Stub, Stubs};
use tokio::task::JoinHandle;

use crate::github_pick::Runner;
use crate::settings_server::wizard::projects::{CloudProject, CloudSource, Listed, ProjectSource};
use crate::view::AgentView;

/// How often the list is read again.
pub const EVERY: Duration = Duration::from_secs(30 * 60);
/// How soon it is read again after a try that failed (not linked yet, no network).
const RETRY: Duration = Duration::from_secs(60);

/// Where the site's list comes from, asked each time (the cloud link exists only once the connector has started).
pub type Source = Arc<dyn Fn() -> Option<Arc<dyn ProjectSource>> + Send + Sync>;

/// The agent's own cloud link as the source.
pub fn cloud_source(view: Arc<AgentView>, http: reqwest::Client) -> Source {
    Arc::new(move || {
        let link = view.item_commands.cloud.get()?;
        Some(Arc::new(CloudSource {
            link,
            http: http.clone(),
        }) as Arc<dyn ProjectSource>)
    })
}

/// What `gh` said about one repo.
enum Reach {
    Id(u64),
    /// Not there for this computer: the words to show, and the stub (if any) goes.
    Gone(String),
    /// `gh` couldn't answer (signed out, limited, not installed): nothing is learned, a kept stub stays.
    Unknown(String),
}

fn reach(gh: &Runner, repo: &str) -> Reach {
    // An argument list, and only a plain owner/name goes in it.
    if crate::add_project::parse_repo(repo).as_deref() != Some(repo) {
        return Reach::Gone(format!("{repo} isn't a GitHub repository name."));
    }
    let path = format!("repos/{repo}");
    let out = match gh(&["api", path.as_str(), "--jq", ".id"]) {
        Ok(out) => out,
        Err(e) => return Reach::Unknown(e),
    };
    let said = format!("{}\n{}", out.stderr, out.stdout);
    if out.code == 0 {
        return match out.stdout.trim().parse::<u64>() {
            Ok(id) if id > 0 => Reach::Id(id),
            _ => Reach::Unknown(format!("gh couldn't say the id of {repo}.")),
        };
    }
    if crate::gh_limit::is_limited(&said) {
        let reset = crate::gh_limit::reset_in(&said, crate::gh_limit::now());
        return Reach::Unknown(crate::gh_limit::message(reset));
    }
    let first = crate::github_pick::said_line(&out).unwrap_or("gh failed").to_string();
    let lower = said.to_lowercase();
    if lower.contains("404") || lower.contains("not found") || lower.contains("could not resolve") {
        Reach::Gone(format!("This computer's GitHub can't see {repo} ({first})"))
    } else {
        Reach::Unknown(first)
    }
}

/// The id a new stub takes: the one its folder will derive when it is cloned (the repo's name, kebab-cased), made
/// different from `taken` with `-2`, `-3`...
fn new_id(repo: &str, taken: &[String]) -> String {
    let name = repo.split('/').next_back().unwrap_or(repo);
    let base = crate::config::ProjectConfig {
        repo_path: name.to_string(),
        ..Default::default()
    }
    .id_or_derived();
    let mut id = base.clone();
    let mut n = 2;
    while taken.contains(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// The stubs and the projects out of reach, from the site's list. `have` is each project with a checkout here (its id and
/// repo): never a stub. `before` are the stubs now, whose ids stay and which survive a `gh` that couldn't answer.
/// `unlinked` are repos this computer's owner took off it by hand (agent-settings.md section 4.9): left out of both
/// lists entirely, as if they weren't on the site's list at all, so Unlink is never undone by the next pass.
pub fn check(
    listed: &[CloudProject],
    have: &[(String, String)],
    before: &[Stub],
    unlinked: &[String],
    gh: &Runner,
) -> (Vec<Stub>, Vec<Cant>) {
    let mut taken: Vec<String> = have.iter().map(|(id, _)| id.clone()).collect();
    let (mut stubs, mut cant): (Vec<Stub>, Vec<Cant>) = (vec![], vec![]);
    let mut seen: Vec<String> = have.iter().map(|(_, r)| r.to_lowercase()).collect();
    for p in listed {
        let Some(repo) = p.repo.as_deref().filter(|_| p.code_host == "github") else {
            continue; // other hosts: later
        };
        if seen.contains(&repo.to_lowercase()) {
            continue;
        }
        seen.push(repo.to_lowercase());
        if unlinked.iter().any(|r| r.eq_ignore_ascii_case(repo)) {
            continue; // unlinked from this computer by hand: never cloned back by itself
        }
        let kept = before.iter().find(|s| s.repo.eq_ignore_ascii_case(repo));
        let refused = |why: String| Cant {
            repo: repo.to_string(),
            why,
        };
        let ok = match reach(gh, repo) {
            Reach::Id(id) if p.repo_id.is_some_and(|known| known != id) => {
                cant.push(refused(format!(
                    "{repo} on GitHub isn't the repository this project was made from."
                )));
                false
            }
            Reach::Id(_) => true,
            Reach::Gone(why) => {
                cant.push(refused(why));
                false
            }
            Reach::Unknown(why) => {
                if kept.is_none() {
                    cant.push(refused(why));
                }
                kept.is_some()
            }
        };
        if !ok {
            continue;
        }
        let id = kept.map_or_else(|| new_id(repo, &taken), |s| s.id.clone());
        taken.push(id.clone());
        stubs.push(Stub {
            id,
            repo: repo.to_string(),
            organisation_slug: Some(p.organisation_slug.clone()),
            organisation_id: kept.and_then(|s| s.organisation_id),
            base_branch: kept.and_then(|s| s.base_branch.clone()),
        });
    }
    (stubs, cant)
}

/// One look: reads the list and brings the stubs up to it. `false` when the list couldn't be read (the stubs stay).
pub async fn run_once(view: &Arc<AgentView>, source: &Source, gh: &Runner) -> bool {
    let Some(source) = source() else {
        view.stubs
            .set_note(Some("Link this agent to retaskable.com first.".into()));
        return false;
    };
    match source.list().await {
        Listed::Projects(listed) => {
            fill_organisations(view, &listed).await;
            let have: Vec<(String, String)> = view
                .projects
                .iter()
                .map(|p| (p.id.clone(), p.github_repo.clone()))
                .collect();
            // A repo marked unlinked (section 4.9) that is checked out here again, by any explicit add, is forgotten:
            // it's already in `have`, so the mark does nothing any more, and a later Unlink marks it again fresh.
            for (_, repo) in &have {
                view.stubs.forget_unlinked(repo);
            }
            let (before, unlinked, gh) = (view.stubs.list(), view.stubs.unlinked(), gh.clone());
            let Ok((stubs, cant)) =
                tokio::task::spawn_blocking(move || check(&listed, &have, &before, &unlinked, &gh)).await
            else {
                return false;
            };
            view.stubs.set_note(None);
            view.stubs.replace(stubs, cant);
            true
        }
        Listed::NotDeployed => {
            view.stubs
                .set_note(Some("retaskable.com can't list your projects yet.".into()));
            false
        }
        Listed::Failed(why) => {
            view.stubs.set_note(Some(why));
            false
        }
    }
}

/// Writes the organisation the list gives into each project that names none, and restarts the agent once to say it in
/// the hello ([`organisation`]).
async fn fill_organisations(view: &Arc<AgentView>, listed: &[CloudProject]) {
    let fills = organisation::missing(&view.projects, listed);
    let Some(adder) = view.add_project.get().filter(|_| !fills.is_empty()) else {
        return;
    };
    let writer = adder.clone();
    match tokio::task::spawn_blocking(move || writer.fill_organisations(&fills)).await {
        Ok(Ok(0)) => {}
        Ok(Ok(n)) => {
            tracing::info!("Filled in the organisation of {n} project(s) from retaskable.com; restarting to say it.");
            adder.restart_now();
        }
        Ok(Err(e)) => tracing::error!("Couldn't fill in the projects' organisations: {e:#}"),
        Err(e) => tracing::error!("Couldn't fill in the projects' organisations: {e}"),
    }
}

/// Looks now, then every [`EVERY`] and whenever the page asks. After each list read that succeeds, also clones
/// every current stub and, at most once per pass, restarts to pick them up (section 4.9, `clone::pass`); a
/// restart deferred because something was still running stays owed into the next pass.
pub fn spawn(view: Arc<AgentView>, source: Source, gh: Runner) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut restart_owed = false;
        loop {
            let wait = if run_once(&view, &source, &gh).await {
                restart_owed = clone::pass(&view, restart_owed).await;
                EVERY
            } else {
                RETRY
            };
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = view.stubs.asked() => {}
            }
        }
    })
}
