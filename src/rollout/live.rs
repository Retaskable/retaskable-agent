//! Starts each project's rollout loop (docs/specs/rollout-on-server.md section 3, step 1).
use std::path::Path;
use std::sync::Arc;

use tokio::sync::Mutex;

use super::deps::Live;
use super::{Rollout, Runners, uses_store};
use crate::backlog::Client;
use crate::backlog::access::AccessTokens;
use crate::config::ProjectConfig;
use crate::env::Env;
use crate::rollout_tools;
use crate::view::ItemCommands;

pub struct SpawnArgs<'a> {
    pub dir: &'a Path,
    pub projects: &'a [ProjectConfig],
    pub backlog_url: &'a str,
    pub access: &'a Arc<dyn AccessTokens>,
    pub item_commands: &'a ItemCommands,
    pub machine: String,
    /// Each project's flag for whether this computer is its runner, for the CI watcher.
    pub runners: &'a Runners,
    /// An expert-only computer (agent-settings.md section 3.1) never takes the runner role: it does not poll.
    pub expert_only: &'a crate::expert_only::LiveExpertOnly,
    /// Read for [`rollout_tools::missing`]: whether this computer can actually run the project's rollout commands.
    pub env: &'a Env,
}

/// Why this computer does not poll for `id` this round, or `Ok` when it may: expert-only, or its commands not
/// approved as a rollout, or not runnable here ([`rollout_allowed`]). There is no pause any more
/// (docs/specs/agent/07-orchestrator-loop.md's `[Decided]` note).
pub(super) fn gate<T>(expert_only: bool, uses: Result<T, String>) -> Result<(), String> {
    match uses {
        _ if expert_only => Err("expert sessions only".to_string()),
        Ok(_) => Ok(()),
        Err(why) => Err(why),
    }
}

/// Whether this computer may run `cfg`'s rollout: the store's settings say there is one (`uses_store`) **and**
/// this computer can run its commands (`rollout_tools::missing`: the program is on PATH and, for one that reaches
/// Cloudflare, the account id and API token are set). A computer that can't run them offers nothing, so the
/// store's lease goes to a computer that can, instead of this one taking it, failing every command with its own
/// error (an `npm error`, a missing program), and the store reading that as the site itself being unhealthy and
/// stopping the rollout for everyone (2027-01-01).
pub(super) fn rollout_allowed<T>(
    uses: Result<T, &'static str>,
    cfg: &ProjectConfig,
    env: &Env,
    on_path: &dyn Fn(&str) -> bool,
) -> Result<T, String> {
    let ready = uses.map_err(str::to_string)?;
    match rollout_tools::missing(&cfg.deploy, env, on_path) {
        Some(why) => Err(why),
        None => Ok(ready),
    }
}

/// One task per project that rolls out through the store. A computer that may not release the project (its
/// commands wait for approval) sends no report and does not poll; the gate is re-read each round.
pub fn spawn_all(args: SpawnArgs) {
    for project in args.projects {
        let id = project.id_or_derived();
        if project.github_repo.is_empty() || project.repo_path.is_empty() {
            continue;
        }
        let project_dir = args.dir.join("projects").join(&id);
        let commands = args.item_commands.clone();
        let file_project = project.clone();
        let expert_only = args.expert_only.clone();
        let env = args.env.clone();
        let runner = args.runners.flag(&id);
        let wake = args.runners.wake(&id);
        let live = Live {
            project: project.clone(),
            project_dir: project_dir.clone(),
            machine: args.machine.clone(),
            backlog_url: args.backlog_url.to_string(),
            access: args.access.clone(),
            client: Client::with_access(args.backlog_url, args.access.clone()),
            repo_id: Mutex::new(crate::store::saved_repo_id(&project_dir, &project.github_repo)),
            gh: std::path::PathBuf::from("gh"),
        };
        tokio::spawn(async move {
            let (mut live, mut rollout, mut said) = (Some(live), None::<Rollout<Live>>, String::new());
            loop {
                // This computer's own gate: a rollout in the commands as approved now. A project whose commands
                // arrive later (from the store, or a saved settings change) starts then.
                let mut allowed = commands.allowed_config(&id, &file_project);
                // Production only: no staging, and production is the default branch (TS `effectiveDeploy`).
                allowed.deploy = allowed.deploy.effective(&allowed.base_branch);
                let on_path = |program: &str| rollout_tools::on_path(program, &env);
                let uses = rollout_allowed(uses_store(&allowed), &allowed, &env, &on_path);
                let gate = gate(expert_only.get(), uses);
                match gate {
                    Ok(()) => {
                        if rollout.is_none() {
                            let sink_id = id.clone();
                            let sink = Box::new(move |line: &str| tracing::info!("{sink_id}: rollout: {line}"));
                            rollout = live
                                .take()
                                .and_then(|l| Rollout::new(l, &allowed, sink).ok())
                                .map(|r| r.with_runner(runner.clone()));
                        }
                        let Some(r) = rollout.as_mut() else { return };
                        r.apply(&allowed);
                        let wait = r.cycle().await;
                        // A fetch that moved main cuts a long wait short: its report goes out at once.
                        tokio::select! {
                            () = tokio::time::sleep(wait) => {}
                            () = wake.notified() => r.report_soon(),
                        }
                    }
                    Err(why) => {
                        // Not polling, so no longer the runner as far as this computer can say.
                        runner.store(false, std::sync::atomic::Ordering::SeqCst);
                        if said != why {
                            tracing::info!("{id}: rollout: not running: {why}");
                            said = why.to_string();
                        }
                        tokio::time::sleep(super::WAIT).await;
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DeployConfig, DeployTarget, RolloutConfig};

    #[test]
    fn an_expert_only_computer_never_polls_and_otherwise_the_commands_decide() {
        let ok = || Ok::<_, String>(("main".to_string(), None::<String>));
        assert_eq!(gate(false, ok()), Ok(()));
        assert_eq!(gate(true, ok()), Err("expert sessions only".to_string()));
        assert_eq!(
            gate(false, Err::<(), _>("no rollout".to_string())),
            Err("no rollout".to_string())
        );
    }

    /// A project whose rollout runs through Cloudflare (`npm run rollout:traffic`/`rollout:health`, as
    /// retaskable.com's own settings are, rollout-on-server.md section 2).
    fn cloudflare_project() -> ProjectConfig {
        let target = |branch: &str, rollout: bool| DeployTarget {
            branch: branch.into(),
            url: Some("https://x.test".into()),
            smoke: None,
            version_path: None,
            rollout: rollout.then(|| RolloutConfig {
                traffic: Some("npm run rollout:traffic".into()),
                health: Some("npm run rollout:health".into()),
            }),
        };
        ProjectConfig {
            deploy: DeployConfig {
                staging: Some(target("staging", false)),
                production: Some(target("main", true)),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn a_computer_without_the_cloudflare_credentials_does_not_offer_to_run_the_rollout() {
        // 2027-01-01: a computer with no Cloudflare credentials took the rollout's lease anyway (its commands
        // were approved in settings), then every `traffic` and `health` command failed with its own `npm
        // error`, which the store counted as the site itself being unhealthy and stopped the rollout for
        // everyone. This computer must never offer to run it in the first place.
        let cfg = cloudflare_project();
        let on_path = |_: &str| true;
        let without_creds = rollout_allowed(uses_store(&cfg), &cfg, &Env::empty(), &on_path);
        let why = without_creds.unwrap_err();
        assert!(why.starts_with("CLOUDFLARE_ACCOUNT_ID"), "{why}");
        assert_eq!(gate(false, Err::<(), _>(why.clone())), Err(why));

        let env = Env::from_pairs([("CLOUDFLARE_ACCOUNT_ID", "acc"), ("CLOUDFLARE_API_TOKEN", "tok")]);
        let with_creds = rollout_allowed(uses_store(&cfg), &cfg, &env, &on_path);
        assert!(with_creds.is_ok(), "{with_creds:?}");
    }

    #[test]
    fn a_project_with_no_rollout_is_still_said_even_when_tools_are_missing() {
        // `uses_store`'s own refusal wins: there is nothing to check tools for.
        let cfg = ProjectConfig::default();
        let on_path = |_: &str| false;
        assert_eq!(
            rollout_allowed(uses_store(&cfg), &cfg, &Env::empty(), &on_path),
            Err("no rollout: its settings don't have both a traffic and a health command".to_string())
        );
    }
}
