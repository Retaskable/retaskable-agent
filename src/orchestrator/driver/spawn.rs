//! What starts the orchestrator running (`spawn_all`).
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use tokio::time::MissedTickBehavior;

use super::{OrchestratorMode, ProjectLoop, RunStarter, SessionStarter};
use crate::backlog::Client;
use crate::backlog::access::AccessTokens;
use crate::config::{CursorModels, EngineChoiceConfig, ProjectConfig};
use crate::env::Env;
use crate::orchestrator::guard::PortGuard;
use crate::orchestrator::live::LiveHandle;
use crate::view::ItemCommands;

use super::machine::{EVERY, Links, Machine, SetupChecksHandle};

/// What `spawn_all` starts the orchestrator from.
pub struct SpawnArgs<'a> {
    pub dir: &'a Path,
    pub projects: &'a [ProjectConfig],
    pub lane_count: u32,
    /// `concurrency`: how many sessions may run at once, across every project.
    pub concurrency: u32,
    /// `pollIntervalSec`: how often the loop steps between the minute's passes.
    pub poll_every: Duration,
    pub backlog_url: &'a str,
    pub access: &'a Arc<dyn AccessTokens>,
    pub item_commands: &'a ItemCommands,
    pub work: &'a crate::work_signal::WorkSignals,
    pub live: &'a LiveHandle,
    pub guard: Option<&'a PortGuard>,
    pub machine: String,
    pub environment: String,
    pub tags: crate::tags::LiveTags,
    pub expert_only: crate::expert_only::LiveExpertOnly,
    /// Projects held at this start because they were set to the old `local` engine
    /// (`start_paused::old_local_holds`).
    pub old_engine_hold: std::collections::HashSet<String>,
    /// Runs sessions for claimed work. None in production until the implementer session is built.
    pub starter: Option<Arc<dyn SessionStarter>>,
    /// Runs spec drafts in `claim` and `runs` mode. None claims no draft.
    pub drafts: Option<Arc<dyn super::DraftHost>>,
    /// Runs the jobs the store sends as tasks (`task.job`) in `claim` and `runs` mode. None runs none and reports no `can`.
    pub jobs: Option<Arc<dyn crate::jobs::host::JobHost>>,
    /// Answers the chat's asks in `claim` and `runs` mode. None answers none.
    pub asks: Option<Arc<dyn super::AskHost>>,
    /// Runs the expert sessions in `claim` and `runs` mode. None runs none.
    pub experts: Option<Arc<dyn super::ExpertHost>>,
    /// Watches the open pull requests in `claim` and `runs` mode, report only, where `runners` says this computer is the project's
    /// rollout runner. None watches none.
    pub ci_watch: Option<Arc<dyn super::CiWatchHost>>,
    /// Which projects this computer is the rollout runner of (written by the rollout loops).
    pub runners: crate::rollout::Runners,
    /// The runners of `runs` mode, one per set of kinds. Empty until the kind runners are built.
    pub run_starters: Vec<Arc<dyn RunStarter>>,
    /// `MachineConfig::max_resume_context_tokens`: a resumed session over this size starts fresh instead.
    pub max_resume_context_tokens: u32,
    /// `MachineConfig::expert_idle`: how long an idle expert session keeps its lane before it parks.
    pub expert_idle: Duration,
    /// Read for `RETASKABLE_CLAUDE`/`PATH` when a playtest grouping round resolves its Claude binary.
    pub env: Env,
    /// Which engine a playtest grouping round's `Role::Planner` session runs on.
    pub engine_choice: EngineChoiceConfig,
    pub cursor_models: CursorModels,
    pub checks: SetupChecksHandle,
    pub bugs: std::collections::HashMap<String, Arc<crate::connector::bug_link::BugLink>>,
    pub bug_version: String,
}

/// Starts the computer's one orchestrator task when the mode isn't `Off`. A project that can't loop (no
/// GitHub repo, unreadable state) is logged and left out; the others go on.
pub fn spawn_all(args: SpawnArgs) {
    if args.live.snapshot().mode == OrchestratorMode::Off {
        return;
    }
    let mut machine = Machine::new(
        args.lane_count,
        args.concurrency,
        Links {
            backlog_url: args.backlog_url.to_string(),
            access: args.access.clone(),
            item_commands: args.item_commands.clone(),
            work: args.work.clone(),
            machine: args.machine,
            environment: args.environment,
            tags: args.tags,
            expert_only: args.expert_only,
            old_engine_hold: args.old_engine_hold,
            env: args.env.clone(),
            engine_choice: args.engine_choice,
            cursor_models: args.cursor_models,
            checks: args.checks,
            bugs: args.bugs,
            bug_version: args.bug_version,
        },
    );
    // The start removed every lane past the count but those it kept (`lanes::ensure`).
    for project in args.projects {
        let worktrees = Path::new(&project.worktrees_dir);
        let found = crate::lanes::existing_lane_numbers(worktrees).unwrap_or_default();
        machine
            .pool
            .keep(found.into_iter().filter(|lane| *lane > args.lane_count));
        machine.pool.keep(crate::lanes::kept_lanes(worktrees));
    }
    machine = machine.with_disk(crate::disk_keeper::Keeper::from_env(
        args.dir.to_path_buf(),
        &args.env,
        std::time::Instant::now(),
    ));
    machine.engine_limits = args.live.sessions().limits();
    if args.live.snapshot().mode == OrchestratorMode::Runs {
        machine = machine.with_run_starters(args.run_starters);
        let kinds = machine.run_starters.kinds();
        args.live.set_run_kinds(
            kinds
                .iter()
                .filter_map(|k| serde_json::to_value(k).ok()?.as_str().map(String::from))
                .collect(),
        );
    }
    let runs = args.live.snapshot().mode == OrchestratorMode::Runs;
    // What claim and runs modes both run, which needs no claim starter: the asks, experts, drafts, the CI
    // watcher, the merge into main and the PR into main.
    if args.starter.is_some() || runs {
        machine = machine.with_draft_wanted();
        if let Some(drafts) = args.drafts {
            machine = machine.with_drafts(drafts);
        }
        if let Some(jobs) = args.jobs {
            machine = machine.with_job_host(jobs);
        }
        if let Some(asks) = args.asks {
            machine = machine.with_asks(asks);
        }
        if let Some(experts) = args.experts {
            machine = machine.with_experts(experts);
        }
        if let Some(watch) = args.ci_watch {
            machine = machine.with_ci_watch(watch, args.runners);
        }
        // A merge into main and an Open PR to main need no item held. `runs` mode leaves the rows that name an item (a
        // merge, a take-over, Done) to a computer that claims (`MergeHandler::without_items`).
        machine = machine.with_merge_host(Arc::new(super::merge_item::GhMergeHost {
            env: crate::env::Env::from_process(),
        }));
        machine = machine.with_main_pr_host(Arc::new(super::main_pr::GhMainPrHost {
            env: crate::env::Env::from_process(),
        }));
    }
    if let Some(starter) = args.starter {
        machine = machine.with_starter(starter);
        machine = machine.with_take_overs();
        machine = machine.with_finish_host(Arc::new(super::finish_steps::GitFinishHost));
    } else if args.live.snapshot().mode == OrchestratorMode::Claim {
        tracing::warn!("claim mode: no session runner yet, running dry");
    }
    for project in args.projects {
        let id = project.id_or_derived();
        if project.github_repo.is_empty() {
            tracing::warn!("{id}: orchestrator skipped: the project has no githubRepo, so no backlog repo id");
            continue;
        }
        let client = Client::with_access(args.backlog_url, args.access.clone());
        match ProjectLoop::open(
            args.dir,
            project,
            client,
            args.live.clone(),
            args.guard.cloned(),
            args.max_resume_context_tokens,
        ) {
            Ok(mut lp) => {
                lp.experts.idle = args.expert_idle;
                lp.run_loop.kicked_by(args.work.kick_handle());
                lp.running.kicked_by(args.work.kick_handle());
                machine.add(lp);
            }
            Err(e) => tracing::warn!("{id}: orchestrator skipped: {e:#}"),
        }
    }
    if !machine.projects.is_empty() {
        tokio::spawn(run(machine, args.poll_every));
    }
}

/// The poll's period: at least a second. The file's `pollIntervalSec` is used as written (only its environment
/// variable is range-checked), and a hand-edited `0` would panic `tokio::time::interval` and end the loop.
pub(super) fn poll_period(poll_every: Duration) -> Duration {
    poll_every.max(Duration::from_secs(1))
}

/// The least time between two passes from the fast kick ([`crate::work_signal::WorkSignals::kick_handle`]): a burst
/// (several runs ending close together, say) makes one pass, not a pass each, while staying well inside what a
/// person waiting on an answer notices.
const KICK_FLOOR: Duration = Duration::from_secs(1);

/// The least time between two passes from the background kick
/// ([`crate::work_signal::WorkSignals::background_kick_handle`]). The store broadcasts the pushes that raise this
/// kick to every open socket of the project, including this computer's own, so a write this computer just made can
/// come back as a push and kick the loop again; without a floor well past a pass's own round trip, that chain
/// repeats at the rate bucket's limit around the clock. Floored here, a burst of such pushes (a `reconnected`'s, or
/// a chain of echoes) makes one pass every [`BACKGROUND_KICK_FLOOR`], not one every [`KICK_FLOOR`]
/// (docs/specs/backlog-socket.md).
const BACKGROUND_KICK_FLOOR: Duration = Duration::from_secs(12);

/// The loop (section 7's pseudocode): every `poll_every` a poll, and about once a minute (at the first poll
/// too) the fetch and the pass that reads every backlog and writes the `tick`s in its place. A fast kick (a run's
/// end, a queued Approve, a landing task's end, a person's draft answer) ends the wait early, but not within
/// [`KICK_FLOOR`] of the last pass; a background kick (a push the loop cares about) ends it too, but not within
/// [`BACKGROUND_KICK_FLOOR`]; while it waits, the beat and the fast kick carry on, and either one's pass answers it.
/// The first kick of either kind after a quiet spell runs at once. The pass is the same
/// either way, so the store's `wait` and the fail-closed gates apply as ever.
async fn run(mut machine: Machine, poll_every: Duration) {
    let kick = machine.links.work.kick_handle();
    let background = machine.links.work.background_kick_handle();
    run_until_kicked(&mut machine, poll_every, &kick, &background, |_| false).await;
}

/// [`run`]'s body; `stop` is asked after each pass with the number of passes so far (tests stop it).
pub(super) async fn run_until_kicked(
    machine: &mut Machine,
    poll_every: Duration,
    kick: &tokio::sync::Notify,
    background: &tokio::sync::Notify,
    stop: impl Fn(u32) -> bool,
) {
    let mut every = tokio::time::interval(poll_period(poll_every));
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut minute_at: Option<tokio::time::Instant> = None;
    let mut last_pass: Option<tokio::time::Instant> = None;
    let mut passes = 0;
    // A background wake that waits out its floor. It is waited for beside the other two, never in place of them.
    let mut held = false;
    loop {
        let due = last_pass.map_or_else(tokio::time::Instant::now, |last| last + BACKGROUND_KICK_FLOOR);
        let now = tokio::select! {
            at = every.tick() => at,
            () = kick.notified() => {
                if let Some(last) = last_pass {
                    tokio::time::sleep_until(last + KICK_FLOOR).await;
                }
                // The next beat is a period after this pass, not a moment after it.
                every.reset();
                tokio::time::Instant::now()
            }
            () = background.notified(), if !held => {
                held = true;
                continue;
            }
            () = tokio::time::sleep_until(due), if held => {
                every.reset();
                tokio::time::Instant::now()
            }
        };
        // A wake (of either floor) that came before this pass is answered by it.
        kick.notified().now_or_never();
        background.notified().now_or_never();
        held = false;
        if minute_at.is_none_or(|at| now.duration_since(at) >= EVERY) {
            minute_at = Some(now);
            machine.fetch().await;
            machine.pass().await;
        } else {
            machine.fetch_due().await;
            machine.poll().await;
        }
        machine.run_passes().await;
        last_pass = Some(tokio::time::Instant::now());
        passes += 1;
        if stop(passes) {
            return;
        }
    }
}
