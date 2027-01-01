//! The real [`ExpertHost`]: one turn of an expert session is one run of the session's engine in its lane
//! (docs/specs/expert-chat.md, "Choosing the engine and model"). On Claude Code (`claude -p`) the first turn starts
//! with the expert prompt and a new session id and each after it resumes that id with the person's bare message; on
//! any other engine (Cursor, pi, Codex, OpenCode, smart-coder) every turn is a fresh session with the expert prompt and
//! the conversation so far. The lane is set up before the first turn, and again, from the pushed branch, after a
//! park. The person's model, else the Fast tier (Sonnet on Claude Code), with no dollar cap (the person is in the
//! loop). The session's process tree registers with `process_tree`, so a restart or Quit cuts it; `stop` cuts it too
//! and what the lane left running.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use futures_util::future::BoxFuture;

use super::driver::{ExpertHost, ExpertJob, HelperJob, Opened, Ready, ReadyJob, ShipJob, TurnEnd, WorkRead};
use super::session::watch_for;
use crate::config::{CursorModels, Engine, ProjectConfig};
use crate::engines::claude::sandbox_enabled;
use crate::engines::cursor::with_project;
use crate::engines::engine::CursorOptions;
use crate::engines::{
    EngineId, Placement, Role, SessionSpec, SessionStart, TranscriptSink, engine_of, place, run_session_steered,
    run_session_tracked, start_engine,
};
use crate::env::Env;
use crate::expert::claude_sessions::Continued;
use crate::expert::helpers::{self, Ended};
use crate::expert::work;
use crate::expert::{self, claude_sessions};
use crate::git_bin::command;
use crate::implementer::publish::publish;
use crate::implementer::session::new_session_id;
use crate::merge_update::run as git;
use crate::tiers::SONNET;
use crate::{lanes, paths};

/// What a turn is cut at (`maxTurns` of an expert session).
const MAX_TURNS: u32 = 300;
/// The lighter tier a helper runs on (`scoutTier` on Claude; another engine maps it to the computer's own model for
/// that tier, or runs its own default).
const HELPER_MODEL: &str = "haiku";
/// What work a session left uncommitted is committed as.
const IN_PROGRESS: &str = "Expert session: work in progress";

pub struct ClaudeExperts {
    data_dir: PathBuf,
    env: Env,
    cursor_models: CursorModels,
}

impl ClaudeExperts {
    pub fn new(data_dir: PathBuf, env: Env, cursor_models: CursorModels) -> Arc<Self> {
        Arc::new(Self {
            data_dir,
            env,
            cursor_models,
        })
    }
}

/// `engine`'s program and binary for `role`.
fn placed_on(host: &ClaudeExperts, engine: EngineId, role: Role) -> Result<Placement> {
    place(
        start_engine(Some(engine), Engine::Claude),
        role,
        &host.env,
        &host.cursor_models,
    )
    .map_err(|why| anyhow::anyhow!("{why}"))
}

/// The model a turn runs on: the person's pick sent as is, else the Fast tier's name, which Claude Code runs as Sonnet
/// and another engine as the computer's own model for that tier, or its own default (`tier_models::session_model`).
fn turn_model(picked: Option<&str>) -> String {
    picked.map_or_else(|| SONNET.to_string(), String::from)
}

/// Cursor's options for the session: the person's model when they picked one, else the role's as `place` set it.
fn cursor_options(
    project: &ProjectConfig,
    placed: Option<CursorOptions>,
    picked: Option<&str>,
) -> Option<CursorOptions> {
    placed.map(|c| {
        let model = picked.map(String::from).or(c.model);
        with_project(project, CursorOptions { model, ..c })
    })
}

/// The model a transcript's meta line names, as the person's pick: the default [`turn_model`] gives (or none) is no
/// pick, nor is `local`, which the runner wrote until 2026-12-24 for a session it moved onto a local model: kept as a pick, the next
/// turn would ask Anthropic for a model of that name.
fn picked_model(model: &str) -> Option<String> {
    Some(model.to_string()).filter(|m| !m.is_empty() && m != SONNET && m != "local")
}

fn worktrees(project: &ProjectConfig) -> PathBuf {
    PathBuf::from(&project.worktrees_dir)
}

/// Sets up the lane for the session: on the base for a new one, on its own branch after a park or a restart.
async fn prepare(job: &ExpertJob, lane: u32) -> Result<PathBuf> {
    let project = &job.project;
    let (repo, trees, lane, branch, base) = (
        PathBuf::from(&project.repo_path),
        worktrees(project),
        lane,
        job.branch.clone(),
        project.base_branch.clone(),
    );
    let from_branch = job.from_branch;
    tokio::task::spawn_blocking(move || {
        if from_branch {
            let dir = lanes::lane_path(&trees, lane);
            lanes::resume_on_branch(&repo, &trees, &dir, &branch, &base, IN_PROGRESS)
        } else {
            lanes::prepare(&repo, &trees, lane, &branch, &base)
        }
    })
    .await?
}

/// A Direct Drive ticket's open change may have had the base merged in by the computer that merges it: the lane takes that
/// first, when it only adds to what the lane has. Best effort: a branch never pushed has nothing to take.
async fn catch_up(dir: &Path, branch: &str, base: &str) {
    let (dir, branch, base) = (dir.to_path_buf(), branch.to_string(), base.to_string());
    let _ = tokio::task::spawn_blocking(move || -> Result<()> {
        // What the review compares with, and what a conflict is put right against.
        git(&command, &dir, &["fetch", "origin", &base])?;
        git(&command, &dir, &["fetch", "origin", &branch])?;
        git(&command, &dir, &["merge", "--ff-only", "FETCH_HEAD"])?;
        Ok(())
    })
    .await;
}

/// Commits what the lane has uncommitted, and runs the project's checks when there is a change to send on.
fn ready_in(dir: &Path, project: &ProjectConfig, since: Option<&str>) -> Result<Ready> {
    git(&command, dir, &["add", "-A"])?;
    let _ = git(
        &command,
        dir,
        &["commit", "--quiet", "-m", "Direct Drive: work in progress"],
    );
    let base = format!("origin/{}", project.base_branch);
    let head = git(&command, dir, &["rev-parse", "HEAD"])?.trim().to_string();
    let ahead = git(&command, dir, &["rev-list", "--count", &format!("{base}..HEAD")])?;
    let stat = git(&command, dir, &["diff", "--stat", &format!("{base}...HEAD")])?;
    let changed = ahead.trim() != "0" && !crate::text::is_blank(&stat) && since != Some(head.as_str());
    let mut ready = Ready {
        head,
        changed,
        stat,
        ..Default::default()
    };
    if !changed {
        return Ok(ready);
    }
    ready.diff = git(&command, dir, &["diff", &format!("{base}...HEAD")])?;
    let stage = crate::checks::run(dir, &project.base_branch, &project.checks, &project.backlog_path)?;
    // Nobody else looks at this change, so one whose checks never ran must not go on as if they had passed.
    let unrunnable = stage.unrunnable();
    if !unrunnable.is_empty() {
        let each: Vec<String> = (unrunnable.iter())
            .map(|(c, program)| {
                format!(
                    "`{program}`, which the check `{}` needs, isn't on the agent's PATH",
                    c.name
                )
            })
            .collect();
        bail!(
            "{}. Install it on this computer or add it to that PATH, then restart the agent",
            each.join("; ")
        );
    }
    ready.checks = crate::checks::checks_summary(&stage.checks);
    let failed = stage.blocking_failures();
    if !failed.is_empty() {
        let each: Vec<String> = (failed.iter())
            .map(|c| format!("`{}` (`{}`) failed:\n\n{}", c.name, c.command, c.output_tail))
            .collect();
        ready.failures = Some(format!(
            "The project's checks failed on your change. Put this right:\n\n{}",
            each.join("\n\n")
        ));
    }
    Ok(ready)
}

async fn run_turn(host: &ClaudeExperts, mut job: ExpertJob) -> Result<TurnEnd> {
    let project = &job.project;
    let on = job.engine;
    let placed = placed_on(host, on, Role::Implementer)?;
    let cwd = match job.lane {
        // The source root, as the person left it: no git of the agent's own runs there.
        None => {
            let root = PathBuf::from(&project.repo_path);
            if !root.is_dir() {
                bail!("the source folder {} isn't there", root.display());
            }
            let (data, id) = (host.data_dir.clone(), project.id_or_derived());
            let _ = tokio::task::spawn_blocking(move || left_over::end(&data, &id)).await;
            root
        }
        Some(lane) if job.prepare => prepare(&job, lane).await?,
        Some(lane) => {
            let dir = lanes::lane_path(&worktrees(project), lane);
            if job.mode == expert::Mode::Drive {
                catch_up(&dir, &job.branch, &project.base_branch).await;
            }
            dir
        }
    };
    // Only Claude Code resumes; the driver never asks another engine to.
    let resume = job.session_id.clone().filter(|_| on == EngineId::Claude);
    let (prompt, start, id) = match &resume {
        Some(id) => (job.message.clone(), SessionStart::Resume(id.clone()), id.clone()),
        None => {
            let id = new_session_id();
            let prompt = expert::first_prompt(
                job.mode,
                &job.branch,
                &project.base_branch,
                &job.message,
                job.viewer_age,
            )?;
            (prompt, SessionStart::Fresh(id.clone()), id)
        }
    };
    let spec = SessionSpec {
        engine: Some(on),
        model: turn_model(job.model.as_deref()),
        prompt,
        schema: expert::schema(job.mode),
        cwd: cwd.clone(),
        max_turns: Some(MAX_TURNS),
        budget_usd: 0.0,
        start,
        readonly: false,
        shell: true,
        cursor: cursor_options(project, placed.cursor.clone(), job.model.as_deref()),
        // Only Claude Code reads it; the others run in their own sandbox, or none.
        sandbox: on == EngineId::Claude && sandbox_enabled(project.sandbox, cfg!(windows)),
        env: expert::viewer::env(job.viewer_age),
    };
    let project_id = project.id_or_derived();
    let sink = TranscriptSink {
        path: paths::run_dir(&host.data_dir, &project_id, &job.item).join(format!("{id}.jsonl")),
        lane: job.lane,
        append: true,
        said: job.said.clone(),
    };
    let engine = engine_of(Some(on))?;
    let quiet = watch_for(project, on);
    let listed = job
        .sessions
        .register_spec(&project_id, &job.item, None, Role::Implementer, &spec);
    // With an open input the turn takes the person's messages as it works (`engines::steer`): Claude Code only.
    let steer = job.steer.take().filter(|_| on == EngineId::Claude);
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let session = async {
        match steer {
            Some(steer) => {
                run_session_steered(
                    engine.as_ref(),
                    &placed.bin,
                    &spec,
                    &id,
                    Some(&sink),
                    quiet,
                    Some(tx),
                    steer,
                )
                .await
            }
            None => run_session_tracked(engine.as_ref(), &placed.bin, &spec, &id, Some(&sink), quiet, Some(tx)).await,
        }
    };
    let run = listed.scope(session);
    let (mut tree, mut asked, mut _noted) = (None, false, None);
    let r = {
        tokio::pin!(run);
        loop {
            tokio::select! {
            r = &mut run => break r?,
            t = &mut rx, if !asked => {
                (tree, asked) = (t.ok(), true);
                if let (None, Some(t)) = (job.lane, &tree) {
                    _noted = left_over::note(&host.data_dir, &project_id, t);
                }
            }
            () = job.stop.notified() => {
                // The engine by its own process: its command line needn't name the lane, which is how the rest is found.
                let tree = tree.or_else(|| if asked { None } else { rx.try_recv().ok() });
                // Never swept in the source root: the person's own editor, servers and terminals run there.
                let lane = job.lane.map(|_| cwd.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    if let Some(tree) = tree {
                        tree.cut();
                        tree.kill_and_wait(crate::process_tree::KILL_LIMIT);
                    }
                    lane.map(|dir| lanes::kill_processes_in(&dir))
                })
                .await;
                return Ok(TurnEnd::Stopped);
            }
            }
        }
    };
    if r.subtype == "interrupted" {
        return Ok(TurnEnd::Failed("a restart cut the turn".into()));
    }
    if !r.ok {
        let why = r.error.clone().unwrap_or_else(|| r.subtype.clone());
        return Ok(if r.limit_hit {
            TurnEnd::Limited(why)
        } else {
            TurnEnd::Failed(why)
        });
    }
    let session_id = if r.session_id.is_empty() {
        id
    } else {
        r.session_id.clone()
    };
    let reply = expert::parse(&r.structured.unwrap_or_default());
    Ok(TurnEnd::Done { session_id, reply })
}

/// Makes lane `lane` ready for a lane helper: on its own branch, from the session's last commit (the session's branch,
/// as this repository has it: nothing of it is pushed).
fn prepare_helper_lane(project: &ProjectConfig, lane: u32, branch: &str, from: &str) -> Result<PathBuf> {
    let (repo, trees) = (PathBuf::from(&project.repo_path), worktrees(project));
    let dir = lanes::lane_path(&trees, lane);
    lanes::prepare_at(&repo, &trees, &dir, branch, from)
}

/// One helper: a scout on the session's engine and its lighter tier, read-only in the session's lane or, with a lane of
/// its own, changing files there. Its result is the `result` of its structured output.
async fn run_helper(host: &ClaudeExperts, job: HelperJob) -> Result<Ended> {
    let project = job.project.clone();
    let on = job.engine;
    let placed = placed_on(host, on, Role::Scout)?;
    let own_branch = helpers::branch(&job.from, job.n);
    let cwd = if job.own {
        let (p, lane, b, from) = (project.clone(), job.lane, own_branch.clone(), job.from.clone());
        tokio::task::spawn_blocking(move || prepare_helper_lane(&p, lane, &b, &from)).await??
    } else {
        lanes::lane_path(&worktrees(&project), job.lane)
    };
    let id = new_session_id();
    let (branch, from) = if job.own {
        (&own_branch, Some(job.from.as_str()))
    } else {
        (&job.from, None)
    };
    let spec = SessionSpec {
        engine: Some(on),
        model: HELPER_MODEL.to_string(),
        prompt: helpers::prompt(&job.task, branch, from)?,
        schema: helpers::schema(),
        cwd: cwd.clone(),
        max_turns: Some(MAX_TURNS),
        budget_usd: 0.0,
        start: SessionStart::Fresh(id.clone()),
        readonly: !job.own,
        shell: true,
        cursor: cursor_options(&project, placed.cursor.clone(), None),
        sandbox: on == EngineId::Claude && sandbox_enabled(project.sandbox, cfg!(windows)),
        env: Vec::new(),
    };
    let project_id = project.id_or_derived();
    let sink = TranscriptSink {
        path: paths::run_dir(&host.data_dir, &project_id, &job.item).join(format!("{id}.jsonl")),
        lane: Some(job.lane),
        append: false,
        said: None,
    };
    let engine = engine_of(Some(on))?;
    let quiet = watch_for(&project, on);
    let listed = job
        .sessions
        .register_spec(&project_id, &job.item, None, Role::Scout, &spec);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let run = listed.scope(run_session_tracked(
        engine.as_ref(),
        &placed.bin,
        &spec,
        &id,
        Some(&sink),
        quiet,
        Some(tx),
    ));
    tokio::pin!(run);
    let mut tree = None;
    let mut rx = Some(rx);
    let r = loop {
        tokio::select! {
            r = &mut run => break r?,
            Ok(t) = async { rx.as_mut().expect("polled while set").await }, if rx.is_some() => {
                tree = Some(t);
                rx = None;
            }
            () = job.stop.notified() => {
                // Only this helper's own processes: a read helper shares the session's lane, and its turn goes on.
                if let Some(t) = tree.take() {
                    t.cut();
                    let _ = tokio::task::spawn_blocking(move || t.kill_and_wait(crate::process_tree::KILL_LIMIT)).await;
                }
                if job.own {
                    let dir = cwd.clone();
                    let _ = tokio::task::spawn_blocking(move || lanes::kill_processes_in(&dir)).await;
                }
                return Ok(Ended::Stopped);
            }
        }
    };
    if r.subtype == "interrupted" {
        return Ok(Ended::Failed("a restart cut it".into()));
    }
    if !r.ok {
        return Ok(Ended::Failed(r.error.clone().unwrap_or_else(|| r.subtype.clone())));
    }
    Ok(match helpers::result_of(&r.structured.unwrap_or_default()) {
        Some(result) => Ended::Finished(result),
        None => Ended::Failed(r.subtype),
    })
}

impl ExpertHost for ClaudeExperts {
    fn turn(&self, job: ExpertJob) -> BoxFuture<'static, TurnEnd> {
        let host = Self {
            data_dir: self.data_dir.clone(),
            env: self.env.clone(),
            cursor_models: self.cursor_models.clone(),
        };
        Box::pin(async move {
            match run_turn(&host, job).await {
                Ok(end) => end,
                Err(e) => TurnEnd::Failed(format!("{e:#}")),
            }
        })
    }

    fn park(&self, project: &ProjectConfig, lane: u32, branch: &str) -> BoxFuture<'static, Result<(), String>> {
        let (dir, branch) = (lanes::lane_path(&worktrees(project), lane), branch.to_string());
        Box::pin(async move {
            let pushed = tokio::task::spawn_blocking(move || {
                // Whatever the session left uncommitted is saved first, so the push carries all of it.
                let _ = git(&command, &dir, &["add", "-A"]);
                let _ = git(&command, &dir, &["commit", "--quiet", "-m", IN_PROGRESS]);
                git(
                    &command,
                    &dir,
                    &["push", "origin", &format!("HEAD:refs/heads/{branch}")],
                )
            })
            .await;
            match pushed {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(e)) => Err(format!("{e:#}")),
                Err(e) => Err(format!("{e}")),
            }
        })
    }

    fn continuing(&self, id: &str) -> Result<Continued, String> {
        claude_sessions::continuing(&claude_sessions::projects_root(&self.env), id)
    }

    fn carry_on(
        &self,
        project: &ProjectConfig,
        from: &Continued,
        name: &str,
    ) -> BoxFuture<'static, Result<(), String>> {
        let (repo, base) = (PathBuf::from(&project.repo_path), project.base_branch.clone());
        let (folder, branch, name) = (PathBuf::from(&from.folder), from.branch.clone(), name.to_string());
        Box::pin(async move {
            let done = tokio::task::spawn_blocking(move || {
                claude_sessions::branch_at_tip(&repo, &base, &folder, branch.as_deref(), &name)
            })
            .await;
            done.unwrap_or_else(|e| Err(format!("its branch couldn't be copied ({e})")))
        })
    }

    fn handover(&self, id: &str, request: &str) -> BoxFuture<'static, Option<String>> {
        let root = claude_sessions::projects_root(&self.env);
        let (id, request) = (id.to_string(), request.to_string());
        Box::pin(async move {
            let made = tokio::task::spawn_blocking(move || {
                let from = claude_sessions::continuing(&root, &id).ok()?;
                claude_sessions::handover(&from, &request)
            })
            .await;
            made.ok().flatten()
        })
    }

    fn ship(&self, job: ShipJob) -> BoxFuture<'static, Result<Opened, String>> {
        let gh = self
            .env
            .get("RETASKABLE_GH")
            .map_or_else(|| PathBuf::from("gh"), PathBuf::from);
        Box::pin(async move {
            let shipped = tokio::task::spawn_blocking(move || -> Result<Opened> {
                let (repo, trees) = (PathBuf::from(&job.project.repo_path), worktrees(&job.project));
                let dir = lanes::lane_path(&trees, job.lane);
                // A parked session's lane is set up again from its branch.
                if job.prepare {
                    let base = &job.project.base_branch;
                    lanes::resume_on_branch(&repo, &trees, &dir, &job.branch, base, IN_PROGRESS)?;
                }
                // Whatever the session left uncommitted goes in the change.
                let _ = git(&command, &dir, &["add", "-A"]);
                let _ = git(&command, &dir, &["commit", "--quiet", "-m", IN_PROGRESS]);
                // The lane carries the item's own branch from here on, as an implementer's does.
                git(&command, &dir, &["checkout", "-B", &job.target])?;
                let base = &job.project.base_branch;
                let published = publish(
                    crate::git_bin::program(),
                    &gh,
                    &dir,
                    &job.target,
                    base,
                    &job.title,
                    &job.body,
                )?;
                // The session's own copy on the remote is no longer wanted: the change is on the item's branch.
                if job.branch != job.target {
                    let _ = git(&command, &dir, &["push", "origin", "--delete", &job.branch]);
                }
                // A Direct Drive change opens from the session's own branch, and its CI may start now (ci-when-ready.md).
                if job.branch == job.target
                    && let Err(e) = crate::ci_pass::host::ensure_ready_label(&job.project, gh.clone(), published.number)
                {
                    tracing::warn!("{}: the ci-ready label didn't go on: {e:#}", job.branch);
                }
                // The commit the change is at, for the store's check.
                let head = git(&command, &dir, &["rev-parse", "HEAD"])
                    .ok()
                    .map(|h| h.trim().to_string())
                    .filter(|h| !h.is_empty());
                Ok(Opened {
                    change: published,
                    head,
                })
            })
            .await;
            match shipped {
                Ok(Ok(p)) => Ok(p),
                Ok(Err(e)) => Err(format!("{e:#}")),
                Err(e) => Err(format!("{e}")),
            }
        })
    }

    fn ready(&self, job: ReadyJob) -> BoxFuture<'static, Result<Ready, String>> {
        Box::pin(async move {
            let dir = lanes::lane_path(&worktrees(&job.project), job.lane);
            let done = tokio::task::spawn_blocking(move || ready_in(&dir, &job.project, job.since.as_deref())).await;
            match done {
                Ok(r) => r.map_err(|e| format!("{e:#}")),
                Err(e) => Err(format!("{e}")),
            }
        })
    }

    fn helper(&self, job: HelperJob) -> BoxFuture<'static, Ended> {
        let host = Self {
            data_dir: self.data_dir.clone(),
            env: self.env.clone(),
            cursor_models: self.cursor_models.clone(),
        };
        Box::pin(async move {
            match run_helper(&host, job).await {
                Ok(end) => end,
                Err(e) => Ended::Failed(format!("{e:#}")),
            }
        })
    }

    fn work(
        &self,
        project: &ProjectConfig,
        lane: Option<u32>,
        branch: &str,
        helpers: u32,
    ) -> BoxFuture<'static, WorkRead> {
        let gh = self
            .env
            .get("RETASKABLE_GH")
            .map_or_else(|| PathBuf::from("gh"), PathBuf::from);
        let (repo, base, branch) = (
            PathBuf::from(&project.repo_path),
            format!("origin/{}", project.base_branch),
            branch.to_string(),
        );
        let dir = lane.map(|l| lanes::lane_path(&worktrees(project), l));
        Box::pin(async move {
            let read = tokio::task::spawn_blocking(move || {
                let work = dir.and_then(|d| work::read(&d, &base, &branch).ok());
                // `gh` finds the repository from the checkout, as every other host call here does.
                let prs = work::prs(&gh, &repo, &branch, helpers).ok();
                WorkRead { work, prs }
            })
            .await;
            read.unwrap_or_default()
        })
    }

    fn started_on(&self, project: &ProjectConfig, item: &str) -> Option<(EngineId, Option<String>)> {
        let on = crate::engines::first_started_on(&self.data_dir, &project.id_or_derived(), item)?;
        Some((on.engine, picked_model(&on.model)))
    }

    fn discard(&self, project: &ProjectConfig, lane: Option<u32>, branch: &str) -> BoxFuture<'static, ()> {
        let (repo, dir, branch) = (
            PathBuf::from(&project.repo_path),
            lane.map(|l| lanes::lane_path(&worktrees(project), l)),
            branch.to_string(),
        );
        Box::pin(async move {
            let _ = tokio::task::spawn_blocking(move || -> Result<()> {
                if let Some(dir) = dir {
                    lanes::kill_processes_in(&dir).context("cutting what the lane runs")?;
                }
                git(&command, &repo, &["push", "origin", "--delete", &branch])?;
                Ok(())
            })
            .await;
        })
    }
}

mod left_over;
#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;
