//! The `build` and `fix` runs of a piece (docs/specs/pieces.md sections 3.1 and 3.2): prepare the run's lane (a
//! fresh branch from `origin/<base>`, or the piece's pushed branch as pushed), run a fresh implementer session
//! with the piece as its brief, put its change through the code gates, push and open or update the change, and
//! report the end through `request.ends`. Modelled on [`super::session::ClaudeStarter`]: the same engine, model
//! tier and gate rounds, but a piece's own `engine` field wins. A restart resumes the run in its lane where it left
//! off (pieces.md section 2, `[Decided]` 2027-01-01; [`piece_checkpoint`]).
//! A beat's `stop` and the ceiling cut the session's process tree ([`RunProcesses`]); the loop releases the
//! lane whatever the outcome.
use std::ops::Not;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::baseline_wait::BaselineStage;
use super::driver::{RunEnd, RunProcesses, RunRequest, RunStarter, piece_id};
use super::piece_checkpoint;
use super::piece_review::{ReviewState, Reviewed, review as review_change};
use super::piece_tier;
use super::session::{Attempt, ChecksStage, GateRounds, Gated, Step, gate_rounds, piece_branch_name, watch_for};
use crate::backlog::runs::LockTake;
use crate::backlog::runs::{RunKind, RunOutcome, RunPiece};
use crate::backlog::{Item, ItemStatus};
use crate::config::{CursorModels, EngineChoiceConfig, ProjectConfig, parse_engine};
use crate::engines::claude::sandbox_enabled;
use crate::engines::cursor::with_project;
use crate::engines::engine::CursorOptions;
use crate::engines::{
    EngineId, Role, SessionStart, TranscriptSink, engine_for, engine_of, run_session_tracked, start_engine,
};
use crate::engines::{Placement, place};
use crate::env::Env;
use crate::implementer::{Session, Start, publish, run_implementer, session_spec, start_files};
use crate::orchestrator::live::sessions::{SessionInfo, Sessions, model_name};
use crate::runs::chore::{Chore, ChoreKind, Outside, chore_end, chore_lock_name, chore_of, model_for};
use crate::runs::{Pushed, end_from_answer, needs_push, person_steps_end};
use crate::store::PieceRunCheckpoint;
use crate::{lanes, paths};

const PIECE_TEMPLATE: &str = include_str!("../../prompts/implementer-piece.md");
const CHORE_TEMPLATE: &str = include_str!("../../prompts/chore.md");
const SYNC_TEMPLATE: &str = include_str!("../../prompts/sync-main.md");

/// What a resumed session is told before its own follow-up work resumes (pieces.md section 2, `[Decided]`
/// 2027-01-01).
const RESTART_FOLLOW_UP: &str =
    "A restart interrupted this run. Pick up exactly where you left off: don't start over from the base.";

/// Runs `build` and `fix` runs of the projects it was built with.
pub struct PieceStarter {
    pub data_dir: PathBuf,
    pub projects: Vec<ProjectConfig>,
    pub choice: EngineChoiceConfig,
    /// This computer's Cursor model per tier (engines/03 section 3.4).
    pub cursor_models: CursorModels,
    pub env: Env,
    pub max_turns: u32,
    /// This computer, for a chore lock's note.
    pub machine: String,
    /// The sessions running now: a run's sessions list themselves while they run.
    pub sessions: Sessions,
}

impl PieceStarter {
    /// A run on an engine this agent can't run yet isn't refused (that would send it back `interrupted`, to bounce
    /// between computers): it ends `failed`, an outside cause, so the store gives it a look that can move the
    /// piece's engine.
    fn cannot_run(&self, request: RunRequest, engine: String) -> Result<(), String> {
        let (ends, token) = (request.ends, request.token);
        tokio::spawn(async move {
            let why = format!("this computer can't run {engine} sessions yet");
            let (outcome, result) = (RunOutcome::Failed(why), json!({ "outside": true }));
            ends.send(RunEnd { token, outcome, result });
        });
        Ok(())
    }
}

impl RunStarter for PieceStarter {
    fn kinds(&self) -> Vec<RunKind> {
        vec![RunKind::Build, RunKind::Fix]
    }

    fn start(&self, request: RunRequest) -> Result<(), String> {
        let project = self
            .projects
            .iter()
            .find(|p| p.id_or_derived() == request.project)
            .ok_or_else(|| format!("no project {} is configured", request.project))?
            .clone();
        // The file's project holds none of the store's numbers (the round caps, the gates, `tuning`): the run's own
        // context has the ones the loop read, so a build's checks don't give up "after 0 rounds".
        let project = with_store_numbers(project, &request.context.config);
        let lane = request.lane.clone().ok_or("the run has no lane")?;
        // The piece's own engine wins; an unknown name is an engine this agent can't run, not Claude.
        // One that is out goes to the engine that takes over.
        let chosen = match request.piece.other.get("engine").and_then(Value::as_str) {
            Some(name) => parse_engine(name)
                .map(|e| request.context.engine_now(e))
                .ok_or(name.to_string()),
            None => Ok(start_engine(
                request.engine,
                engine_for(&self.choice, project.engines.as_ref(), Role::Implementer, None),
            )),
        };
        let engine = match chosen {
            Ok(engine) => engine,
            Err(name) => return self.cannot_run(request, name),
        };
        let placement = place(engine, Role::Implementer, &self.env, &self.cursor_models)?;
        self.run(request, project, lane, placement)
    }
}

/// `project` with the numbers the store holds (`store_effective.rs`, `tuning`) taken from `laid`, the project as the loop reads it.
pub(super) fn with_store_numbers(mut project: ProjectConfig, laid: &ProjectConfig) -> ProjectConfig {
    // Only the loop's own copy of this project has them; a context of another project (or none) leaves it as it is.
    if laid.repo_path != project.repo_path {
        return project;
    }
    project.max_review_rounds = laid.max_review_rounds;
    project.max_conflict_rounds = laid.max_conflict_rounds;
    project.max_check_rounds = laid.max_check_rounds;
    project.max_slices_per_item = laid.max_slices_per_item;
    project.review = laid.review;
    project.code_gates = laid.code_gates;
    project.budget.cursor_max_minutes = laid.budget.cursor_max_minutes;
    project.expert_helpers = laid.expert_helpers;
    project.tuning.store = laid.tuning.store;
    // What the loop's look at the base found (`.agent-ci/`), which the file's project can't know.
    project.agent_ci = laid.agent_ci;
    project
}

impl PieceStarter {
    fn run(
        &self,
        request: RunRequest,
        project: ProjectConfig,
        lane: PathBuf,
        placement: Placement,
    ) -> Result<(), String> {
        let cursor = placement.cursor.map(|c| with_project(&project, c));
        let job = Job {
            data_dir: self.data_dir.clone(),
            project,
            bin: placement.bin,
            gh: self.env.gh(),
            max_turns: self.max_turns,
            lane,
            token: request.token.clone(),
            kind: request.kind,
            engine: placement.engine,
            cursor,
            choice: self.choice.clone(),
            cursor_models: self.cursor_models.clone(),
            env: self.env.clone(),
            piece: request.piece,
            processes: request.processes,
            context: request.context,
            machine: self.machine.clone(),
            sessions: self.sessions.clone(),
            lock: None,
        };
        let ends = request.ends;
        let token = request.token;
        // The inner task is joined, so even a panic in it ends in exactly one end.
        tokio::spawn(async move {
            let (outcome, result) = match tokio::spawn(run_locked(job)).await {
                Ok(end) => end,
                Err(e) => (RunOutcome::Failed(format!("the run's task crashed: {e}")), json!({})),
            };
            ends.send(RunEnd { token, outcome, result });
        });
        Ok(())
    }
}

pub(super) struct Job {
    pub(super) data_dir: PathBuf,
    pub(super) project: ProjectConfig,
    pub(super) bin: PathBuf,
    pub(super) gh: PathBuf,
    pub(super) max_turns: u32,
    pub(super) lane: PathBuf,
    pub(super) token: String,
    pub(super) kind: RunKind,
    pub(super) engine: EngineId,
    pub(super) cursor: Option<CursorOptions>,
    pub(super) choice: EngineChoiceConfig,
    pub(super) cursor_models: CursorModels,
    pub(super) env: Env,
    pub(super) piece: RunPiece,
    pub(super) processes: RunProcesses,
    pub(super) context: crate::orchestrator::driver::RunContext,
    pub(super) machine: String,
    pub(super) sessions: crate::orchestrator::live::sessions::Sessions,
    /// The token of the chore lock the run holds, checked before it pushes.
    pub(super) lock: Option<String>,
}

impl Job {
    /// The row one of the run's sessions lists itself as.
    pub(super) fn session_info(&self, role: Role, engine: EngineId, model: String) -> SessionInfo {
        SessionInfo {
            project: self.project.id_or_derived(),
            item_id: piece_id(&self.piece).to_string(),
            title: Some(self.piece.title.clone()),
            role,
            lane: crate::lanes::lane_number(&self.lane),
            engine,
            model,
            run: Some(crate::telemetry::measure::run_ref(&self.token)),
        }
    }
}

/// A sender for a session's process tree: it goes to the run as soon as the session starts, so a stop can cut it.
pub(super) fn tree_sender(job: &Job) -> tokio::sync::oneshot::Sender<std::sync::Arc<crate::process_tree::ProcessTree>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let (processes, token) = (job.processes.clone(), job.token.clone());
    tokio::spawn(async move {
        if let Ok(tree) = rx.await {
            processes.add(&token, tree);
        }
    });
    tx
}

fn failed(why: impl Into<String>) -> (RunOutcome, Value) {
    (RunOutcome::Failed(why.into()), json!({}))
}

/// The piece as the item the session helpers want (its id, for "Where to start" and the tier).
pub(super) fn piece_item(piece: &RunPiece) -> Item {
    Item {
        id: piece_id(piece).to_string(),
        title: piece.title.clone(),
        status: ItemStatus::Building,
        size: piece.other.get("size").and_then(Value::as_str).map(str::to_string),
        ..Item::default()
    }
}

/// Whether the piece has earlier failed attempts; one that ended `limited` counts none (pieces.md section 3.2).
fn is_retry(piece: &RunPiece) -> bool {
    piece
        .attempts
        .iter()
        .any(|a| a.get("outcome").and_then(Value::as_str) != Some("limited"))
}

/// A chore holds its kind's store lock through the run (section 6.7): another holder leaves the chore to them
/// (`interrupted`, nothing started), a store that can't be asked fails closed (`failed`, outside). The lock is
/// dropped whatever the run's end. A roadmap piece and a playtest fix take none.
async fn run_locked(mut job: Job) -> (RunOutcome, Value) {
    let Some(name) = chore_of(&job.piece).and_then(|c| chore_lock_name(c.kind, &job.project.base_branch)) else {
        return run(job).await;
    };
    let ctx = job.context.clone();
    let note = format!("{} on {}", piece_id(&job.piece), job.machine);
    let token = match ctx
        .client
        .lock_take(ctx.repo, Some(ctx.token.as_str()), &name, Some(&note))
        .await
    {
        Ok(LockTake::Held(token)) => token,
        Ok(LockTake::HeldBy { by, note }) => {
            let note = note.map(|n| format!(" ({n})")).unwrap_or_default();
            tracing::info!(
                "{}: the {name} lock is held by {by}{note}; leaving the chore to them",
                job.token
            );
            return (RunOutcome::Interrupted, json!({}));
        }
        Err(e) => {
            let why = format!("Couldn't take the {name} lock: {e}");
            return (RunOutcome::Failed(why), json!({ "outside": true }));
        }
    };
    ctx.locks.add(&token);
    job.lock = Some(token.clone());
    let end = run(job).await;
    let _ = ctx.client.lock_drop(ctx.repo, Some(ctx.token.as_str()), &token).await;
    ctx.locks.remove(&token);
    end
}

/// The run's end: its lane is prepared on the piece's branch, a session runs, the gates check it and its change is
/// published. A failure before any session ran is this computer's own (`interrupted`, the run goes back); after
/// it, the run `failed`.
///
/// An `interrupted` end is itself a stop (a cut session's `Interrupted`, a lock lost mid-run, or a chore's lock
/// already held by someone else): nothing here was this run's own doing, so whatever checkpoint a stop left for
/// this piece is left alone for the next run to resume. A `limited` end isn't a failure either (pieces.md section
/// 3.6, "A usage limit isn't a failure"): the session was cut short by its engine's usage cap, not by the work, so
/// its checkpoint is carried forward too — checkpointed exactly as a stop's lane is (whatever the lane holds
/// committed and pushed, the note refreshed), since nothing here pushes it otherwise, and the piece may get this
/// same computer back, or another, at once. Any other outcome means the run finished on its own (`[Decided]`
/// 2027-01-01, "a failed run (not a stop) is still thrown away, not repaired"), so the checkpoint is now stale and
/// is cleared here.
async fn run(job: Job) -> (RunOutcome, Value) {
    let end = run_inner(&job).await;
    let project_dir = paths::project_dir(&job.data_dir, &job.project.id_or_derived());
    let piece = piece_id(&job.piece).to_string();
    match &end.0 {
        RunOutcome::Interrupted => {}
        RunOutcome::Limited { .. } => {
            let lane = job.lane.clone();
            let base_ref = format!("origin/{}", job.project.base_branch);
            let _ = tokio::task::spawn_blocking(move || {
                let Some(cp) = piece_checkpoint::read(&project_dir, &piece) else {
                    return;
                };
                if piece_checkpoint::checkpoint_lane(&lane, &cp.branch).is_err() {
                    return;
                }
                let note = piece_checkpoint::progress_note(&lane, &base_ref);
                piece_checkpoint::stopped_with_note(&project_dir, &piece, note);
            })
            .await;
        }
        _ => {
            let _ = tokio::task::spawn_blocking(move || piece_checkpoint::run_ended(&project_dir, &piece)).await;
        }
    }
    end
}

async fn run_inner(job: &Job) -> (RunOutcome, Value) {
    // A piece with a pushed branch carries on from it, whatever the run's kind: a fresh branch of the same name
    // would be rejected as non-fast-forward when published.
    // The store may have no branch for the piece while a change is open on the one a build gives it: an earlier run
    // published it and ended before the store heard. That run carries on from the branch, and its `pr_opened` says it.
    let adopted = open_branch(job).await;
    // A restart carries on from its own checkpoint's branch the same way (pieces.md section 2, `[Decided]`
    // 2027-01-01): a stop's checkpoint pushes the lane's work before the piece's change is ever opened, so the
    // store still has no branch for it and `open_branch` finds no change either; without this, the next run's
    // lane would be reset onto the base and the checkpoint's commit left stranded on a ref nothing starts from.
    let checkpoint = checkpoint_for(job).await;
    let checkpoint_branch = checkpoint.as_ref().map(|cp| cp.branch.as_str());
    let pushed_branch = job.piece.branch.as_deref().or(adopted.as_deref()).or(checkpoint_branch);
    let (branch, start_point) = match (job.kind, pushed_branch) {
        (_, Some(b)) => (b.to_string(), format!("origin/{b}")),
        (RunKind::Fix, None) => return failed("A fix run needs the piece's pushed branch, and the piece has none."),
        _ => (
            match sync_of(job).filter(|c| !c.sync_sha.is_empty()) {
                Some(c) => crate::main_sync::sync_branch_name(&c.sync_sha),
                None => piece_branch_name(&job.piece),
            },
            format!("origin/{}", job.project.base_branch),
        ),
    };
    let pushed = adopted.is_some() || checkpoint_branch.is_some();
    let cwd = match prepare(job, &branch, start_point, pushed).await {
        Ok(cwd) => cwd,
        Err(e) => {
            // `failed`, as the TypeScript agent ends a run whose lane threw: the store counts it against the
            // piece, so it waits for a person after a few. `interrupted` put it back at once, and this computer
            // took it again every pass.
            tracing::warn!("{}: preparing the lane: {e:#}", job.token);
            return failed(format!("Couldn't prepare the lane: {e:#}"));
        }
    };
    let (outcome, result) = match build(job, &cwd, &branch, checkpoint).await {
        Ok(end) => end,
        Err(e) if e.is::<Outside>() => (RunOutcome::Failed(format!("{e:#}")), json!({ "outside": true })),
        Err(e) => failed(format!("{e:#}")),
    };
    // A chore never waits on a person (section 6.7): its questions or steps become a failure, its PR closed.
    let Some(chore) = chore_of(&job.piece) else {
        return person_steps_end(outcome, result);
    };
    let waits = matches!(outcome, RunOutcome::Questions | RunOutcome::PersonSteps);
    let outcome = chore_end(chore.kind, outcome, &result);
    if let (true, RunOutcome::Failed(why)) = (waits, &outcome) {
        let (gh, dir, branch, why) = (job.gh.clone(), cwd, branch, why.clone());
        let comment = format!("Closed: a chore never waits on a person. {why}");
        let closed = tokio::task::spawn_blocking(move || publish::close_change(&gh, &dir, &branch, &comment)).await;
        if let Err(e) = closed.map_err(anyhow::Error::from).and_then(|r| r) {
            tracing::warn!("{}: closing the chore's change: {e:#}", job.token);
        }
    }
    person_steps_end(outcome, result)
}

/// The checkpoint kept for this piece, if any (pieces.md section 2, `[Decided]` 2027-01-01). Read once per run, up
/// front in `run_inner`, so both the branch a restart carries on from and whether `build` resumes its session see
/// the same record.
async fn checkpoint_for(job: &Job) -> Option<PieceRunCheckpoint> {
    let project_dir = paths::project_dir(&job.data_dir, &job.project.id_or_derived());
    let piece = piece_id(&job.piece).to_string();
    tokio::task::spawn_blocking(move || piece_checkpoint::read(&project_dir, &piece))
        .await
        .ok()
        .flatten()
}

/// The branch of the change that is open for a build with no branch on the store's piece (`gh pr list --head`), if
/// there is one. A lookup that fails is no change found: the build starts fresh, as it did before.
async fn open_branch(job: &Job) -> Option<String> {
    if job.kind != RunKind::Build || job.piece.branch.is_some() || sync_of(job).is_some() {
        return None;
    }
    let (gh, repo, branch) = (
        job.gh.clone(),
        PathBuf::from(&job.project.repo_path),
        piece_branch_name(&job.piece),
    );
    let name = branch.clone();
    let found = tokio::task::spawn_blocking(move || {
        let pr = publish::find_open(&gh, &repo, &branch)?;
        // The branch has to be on origin to carry on from it.
        let pushed = pr.is_some()
            && lanes::git_output_in_worktree(&repo, &["ls-remote", "--heads", "origin", &branch])?
                .trim()
                .is_empty()
                .not();
        Ok::<_, anyhow::Error>(pr.filter(|_| pushed))
    })
    .await;
    match found {
        Ok(Ok(Some(pr))) => {
            tracing::info!(
                "{}: change #{} is already open on {name}; carrying on from it",
                job.token,
                pr.number
            );
            Some(name)
        }
        Ok(Ok(None)) | Err(_) => None,
        Ok(Err(e)) => {
            tracing::warn!("{}: looking for an open change on {name}: {e:#}", job.token);
            None
        }
    }
}

async fn prepare(job: &Job, branch: &str, start_point: String, pushed: bool) -> Result<PathBuf> {
    let (repo, worktrees, lane, branch) = (
        PathBuf::from(&job.project.repo_path),
        PathBuf::from(&job.project.worktrees_dir),
        job.lane.clone(),
        branch.to_string(),
    );
    let fix = job.kind == RunKind::Fix || pushed;
    tokio::task::spawn_blocking(move || {
        if fix {
            // The branch was pushed by an earlier run, maybe from another computer: fetch it for sure.
            lanes::fetch_is_stale(&repo);
        }
        lanes::prepare_at(&repo, &worktrees, &lane, &branch, &start_point)
    })
    .await
    .context("preparing the lane")?
    .context("preparing the lane")
}

/// The piece's chore when it is a main sync.
fn sync_of(job: &Job) -> Option<Chore> {
    chore_of(&job.piece).filter(|c| c.kind == ChoreKind::SyncMain)
}

/// One implementer session in `cwd` (a fresh one, or the resume of a gate round's follow-up).
async fn session(
    job: &Job,
    cwd: &Path,
    branch: &str,
    start: Start<'_>,
    where_to_start: &str,
    ids: &Mutex<String>,
) -> Result<Attempt> {
    let project = &job.project;
    let item = piece_item(&job.piece);
    let chore = chore_of(&job.piece);
    let model = model_for(chore.as_ref(), crate::tiers::SONNET, &item, is_retry(&job.piece)).to_string();
    let own_prompt = matches!(start, Start::Chore { .. });
    let spec = session_spec(
        &Session {
            template: "",
            project_type: project.project_type,
            item: &item,
            branch,
            base_branch: &project.base_branch,
            github_repo: &project.github_repo,
            checks: &project.checks,
            code_gates: project.code_gates,
            where_to_start,
            notes: None,
            items: &[],
            cwd,
            model,
            budget_usd: project.budget.implementer_usd,
            max_turns: Some(job.max_turns),
            engine: Some(job.engine),
            cursor: job.cursor.clone(),
            sandbox: sandbox_enabled(project.sandbox, cfg!(windows)),
        },
        start,
    )
    // Our own template, not the work: the run ends `failed`, `outside`.
    .map_err(|e| {
        if own_prompt {
            anyhow::Error::new(Outside(format!("{e:#}")))
        } else {
            e
        }
    })?;
    let id = match &spec.start {
        SessionStart::Fresh(id) | SessionStart::Resume(id) => id.clone(),
        SessionStart::Ephemeral => String::new(),
    };
    *ids.lock().unwrap() = id.clone();
    // A restart resumes from here (pieces.md section 2, `[Decided]` 2027-01-01): keep the lane, branch, engine and
    // session id a stop's checkpoint would otherwise have to guess. Best effort, and awaited so a test (or a stop
    // landing moments later) sees it written.
    if !id.is_empty()
        && let Some(lane) = crate::lanes::lane_number(&job.lane)
    {
        let project_dir = paths::project_dir(&job.data_dir, &project.id_or_derived());
        let (piece, checkpoint_branch, engine, session_id) = (
            piece_id(&job.piece).to_string(),
            branch.to_string(),
            job.engine,
            id.clone(),
        );
        let _ = tokio::task::spawn_blocking(move || {
            piece_checkpoint::session_started(&project_dir, &piece, lane, &checkpoint_branch, engine, &session_id);
        })
        .await;
    }
    let sink = TranscriptSink {
        path: paths::run_dir(&job.data_dir, &project.id_or_derived(), piece_id(&job.piece))
            .join(format!("{id}-{}.jsonl", crate::telemetry::now_ms())),
        lane: None,
        append: false,
        said: None,
    };
    let engine = engine_of(Some(job.engine))?;
    let quiet = watch_for(project, job.engine);
    let mut context_tokens = None;
    let ctx = &mut context_tokens;
    let info = job.session_info(
        Role::Implementer,
        job.engine,
        model_name(job.engine, &spec.model, job.cursor.as_ref()),
    );
    let (answer, usage) = job
        .sessions
        .track(
            info,
            run_implementer(spec, |spec| async move {
                let r = run_session_tracked(
                    engine.as_ref(),
                    &job.bin,
                    &spec,
                    &id,
                    Some(&sink),
                    quiet,
                    Some(tree_sender(job)),
                )
                .await?;
                *ctx = r.context_tokens;
                Ok(r)
            }),
        )
        .await;
    Ok(Attempt {
        answer,
        usage,
        context_tokens,
    })
}

/// A fresh session on the piece, the code gates' rounds, and the push: the run's end. `checkpoint` is whatever
/// `run_inner` already read for this piece, before `build` is ever called (it also drives the branch carried on
/// from, in `run_inner`'s own branch/start_point choice).
async fn build(
    job: &Job,
    cwd: &Path,
    branch: &str,
    checkpoint: Option<PieceRunCheckpoint>,
) -> Result<(RunOutcome, Value)> {
    let base = &job.project.base_branch;
    let base_ref = format!("origin/{base}");
    let where_to_start = start_files::render(
        &start_files::build(crate::git_bin::program(), cwd, &base_ref, &piece_item(&job.piece)).await,
    );
    // The plan's size budget, when the piece names its plan (`draftId`) and the plan has one (`budget::text`).
    let where_to_start = crate::budget::kept::with_budget_text(
        &crate::paths::project_dir(&job.data_dir, &job.project.id_or_derived()),
        job.piece.other.get("draftId").and_then(Value::as_str),
        where_to_start,
    );
    let sync = sync_of(job).is_some();
    let chore = chore_of(&job.piece).filter(|c| c.has_prompt() && (sync || c.kind != ChoreKind::SyncMain));
    // A restart picks this piece's run back up instead of starting it over from the base (pieces.md section 2,
    // `[Decided]` 2027-01-01): a checkpoint left by an earlier stop, on this same engine and one it can resume,
    // is resumed; otherwise this starts fresh as it always has, with a note of what the checkpoint found if there
    // was one (a different engine, or one that can't resume across a restart, such as Codex or pi).
    let resumable = checkpoint
        .as_ref()
        .is_some_and(|cp| cp.engine == job.engine && cp.engine_resumes());
    let (start, where_to_start) = if resumable {
        let session_id = checkpoint
            .expect("resumable is only true for Some(checkpoint)")
            .session_id;
        (
            Start::Resume {
                session_id,
                follow_up: RESTART_FOLLOW_UP,
                decisions: &[],
            },
            String::new(),
        )
    } else {
        let where_to_start = match checkpoint.and_then(|cp| cp.note) {
            Some(note) => format!("{where_to_start}\n\n{note}"),
            None => where_to_start,
        };
        (
            match &chore {
                Some(chore) => Start::Chore {
                    template: if sync { SYNC_TEMPLATE } else { CHORE_TEMPLATE },
                    kind: job.kind,
                    piece: &job.piece,
                    chore,
                },
                None => Start::Piece {
                    template: PIECE_TEMPLATE,
                    kind: job.kind,
                    piece: &job.piece,
                },
            },
            where_to_start,
        )
    };
    let ids = Mutex::new(String::new());
    let head_before = head_of(cwd).await;
    let mut first = session(job, cwd, branch, start, &where_to_start, &ids).await?;
    // Nothing left on a branch that has work the base doesn't is that work, opened as the change (`nothing_left.rs`).
    super::nothing_left::keep_unmerged_work(cwd, &base_ref, base, &mut first).await;
    // A gate round resumes the session of this same run (section 2: a fix round inside a run may resume).
    // Stage 1 of review runs in the lane after the gates; its commands' trees go to the run like the session's.
    let stage_one = Mutex::new(None);
    let (processes, token) = (job.processes.clone(), job.token.clone());
    let on_tree = std::sync::Arc::new(move |tree| processes.add(&token, tree));
    let project_id = job.project.id_or_derived();
    let (repo_path, worktrees_dir) = (
        PathBuf::from(&job.project.repo_path),
        PathBuf::from(&job.project.worktrees_dir),
    );
    let stage = ChecksStage {
        checks: &job.project.checks,
        backlog_path: &job.project.backlog_path,
        on_tree,
        result: &stage_one,
        // The waits are the store's numbers; with none, no comparison is made and a failure counts against the change.
        baseline: job.project.tuning.store.as_ref().map(|t| BaselineStage {
            project: &project_id,
            repo_path: &repo_path,
            worktrees_dir: &worktrees_dir,
            checks: &job.project.checks,
            waits: super::baseline_wait::Waits::of(t),
        }),
    };
    let rounds = GateRounds {
        cwd,
        base_branch: base,
        code_gates: job.project.code_gates,
        max_check_rounds: job.project.max_check_rounds,
        fresh: None,
        checks: Some(&stage),
    };
    let ids = &ids;
    let resume = |step: Step| {
        let (Step::Fix(follow_up) | Step::FixFresh(follow_up, _)) = step else {
            unreachable!("a piece run has no fresh-start rules")
        };
        let id = ids.lock().unwrap().clone();
        async move {
            let start = Start::Resume {
                session_id: id,
                follow_up: &follow_up,
                decisions: &[],
            };
            session(job, cwd, branch, start, "", ids).await
        }
    };
    let decisions = crate::implementer::piece_decision_list(&job.piece);
    let mut review = ReviewState::default();
    let mut sent_back = false;
    // The change the store was last told of: a fix run on the piece's existing change tells it nothing (the store has it).
    let mut change_sent = job
        .piece
        .recorded_change()
        .and_then(|c| super::watch_run::change_ref(&c));
    let mut gated = gate_rounds(&rounds, first, &resume).await?;
    loop {
        let mut a = match gated {
            Gated::Settled(a, _) => a,
            Gated::GaveUp(_, _, why) => return Ok(failed(why)),
        };
        // A question with no options isn't passed to a person: it goes back to the session once, which is told to follow
        // the brief where it answers (one-tap-or-none.md, piece 5).
        if !sent_back && super::piece_ask::asked_without_options(&a.answer) {
            sent_back = true;
            let id = ids.lock().unwrap().clone();
            let start = Start::Resume {
                session_id: id,
                follow_up: crate::obvious::SEND_BACK,
                decisions: &[],
            };
            let next = session(job, cwd, branch, start, "", ids).await?;
            gated = gate_rounds(&rounds, next, &resume).await?;
            continue;
        }
        // Still none: asked with "Follow the brief". Every question with a recommendation a session may take: the end carries the answers for the loop to send.
        let mut auto_answer = None;
        if let Ok(r) = &mut a.answer
            && r.status == "needs_clarification"
        {
            auto_answer = super::piece_ask::auto_answer(&job.piece, job.kind, &r.questions);
            crate::obvious::fill_options(&mut r.questions);
        }
        if let Ok(r) = &a.answer
            && job.kind == RunKind::Fix
            && r.not_the_change
            && head_before.is_some()
            && head_of(cwd).await == head_before
            && !is_dirty(cwd).await
        {
            return Ok(not_the_change_end(r));
        }
        let pushed = match &a.answer {
            Ok(_) if job.lock.as_ref().is_some_and(|t| !job.context.locks.held(t)) => {
                tracing::warn!("{}: the chore's lock was lost; nothing is pushed", job.token);
                return Ok((RunOutcome::Interrupted, json!({})));
            }
            Ok(r) if needs_push(&r.status, commits_ahead(cwd, &base_ref).await) => {
                let title = non_empty(r.change_title.as_deref()).unwrap_or_else(|| job.piece.title.clone());
                // A main sync keeps its own title, not the session's.
                let sync_main = sync_of(job).map(|c| c.main);
                let body = non_empty(r.change_body.as_deref()).unwrap_or_else(|| r.summary.clone());
                let (gh, dir, branch, base) = (job.gh.clone(), cwd.to_path_buf(), branch.to_string(), base.clone());
                let published = tokio::task::spawn_blocking(move || {
                    let title = match sync_main {
                        Some(main) => {
                            let n = crate::main_sync::behind_count(&dir, &base, &main)?;
                            crate::main_sync::pr_title(&base, n as usize)
                        }
                        None => title,
                    };
                    publish::publish(crate::git_bin::program(), &gh, &dir, &branch, &base, &title, &body)
                        .map(|change| Pushed { branch, change })
                })
                .await
                .context("publishing the change")?;
                match published {
                    Ok(p) => {
                        tell_store_of_change(job, &p, &mut change_sent).await;
                        // CI only runs on a `retaskable/` change with the `ci-ready` label (ci-when-ready.md): put
                        // on as the work is pushed, as the TS agent's `startCi` does. Best effort; the watch run puts
                        // it on again if CI never starts.
                        let (project, gh, n) = (job.project.clone(), job.gh.clone(), p.change.number);
                        let put = tokio::task::spawn_blocking(move || {
                            crate::ci_pass::host::ensure_ready_label(&project, gh, n)
                        })
                        .await;
                        match put {
                            Ok(Ok(_)) => {}
                            Ok(Err(e)) => tracing::warn!("{}: the ci-ready label didn't go on: {e:#}", job.token),
                            Err(e) => tracing::warn!("{}: the ci-ready label task broke: {e}", job.token),
                        }
                        Some(p)
                    }
                    Err(e) => {
                        return Ok(failed(format!(
                            "The work is committed but couldn't be published: {e:#}"
                        )));
                    }
                }
            }
            _ => None,
        };
        let described = a
            .answer
            .as_ref()
            .ok()
            .map(|r| (r.slice_description.clone(), r.playtest.clone()));
        let engine = job.engine.to_string();
        let (outcome, mut result) = end_from_answer(a.answer, pushed.as_ref(), &decisions, &engine, chrono::Utc::now());
        if outcome == RunOutcome::Questions
            && let Some(answers) = auto_answer
        {
            result[super::piece_ask::AUTO_ANSWER] = answers;
        }
        if outcome == RunOutcome::NothingLeft {
            // Built already: a change still open for the piece is closed unmerged, saying why (TS `nothingLeft`).
            let comment = super::nothing_left::closing_comment(result["why"].as_str().unwrap_or_default());
            let (gh, dir, branch) = (job.gh.clone(), cwd.to_path_buf(), branch.to_string());
            let closed = tokio::task::spawn_blocking(move || publish::close_change(&gh, &dir, &branch, &comment)).await;
            if let Err(e) = closed.map_err(anyhow::Error::from).and_then(|r| r) {
                tracing::warn!("{}: closing the change with nothing left: {e:#}", job.token);
            }
            return Ok((outcome, result));
        }
        let (RunOutcome::PrOpened, Some(pushed), Some((description, playtest))) = (&outcome, &pushed, described) else {
            return Ok((outcome, result));
        };
        // The head pushed: the store keeps it so a passed `ci_finish` for it settles the piece without a watch's wait
        // (`pieceDone`'s `headSha`, store-push-now.md section 4).
        if let Some(head) = head_of(cwd).await {
            result["head"] = json!(head);
        }
        // The checks' evidence goes to review and to the run's result.
        let stage = stage_one.lock().unwrap().take();
        let checks = stage
            .as_ref()
            .map(|s| crate::checks::checks_summary(&s.checks))
            .unwrap_or_default();
        // A main sync skips the scouts and the review: its checks are the evidence.
        if sync {
            if let Some(stage) = stage {
                result["checks_summary"] = json!(checks);
                result["diff_stat"] = json!(stage.diff_stat);
            }
            return Ok((outcome, result));
        }
        match review_change(job, cwd, pushed, &description, playtest.as_ref(), &checks, &mut review).await? {
            Reviewed::Approved(sha) => {
                // The head a review approved, for the store to keep (the next run may reuse it).
                result["approved"] = json!(sha);
                // The real diff's facts: the store decides from them whether a person checks the change first (`held`).
                let size = job.piece.other.get("size").and_then(Value::as_str);
                let (base, backlog) = (&job.project.base_branch, &job.project.backlog_path);
                result["diff"] = piece_tier::diff_facts(cwd, base, backlog, size);
                if let Some(stage) = stage {
                    result["checks_summary"] = json!(checks);
                    result["diff_stat"] = json!(stage.diff_stat);
                }
                return Ok((outcome, result));
            }
            Reviewed::Ends(outcome, result) => return Ok((outcome, result)),
            Reviewed::Changes(follow_up) => {
                // A fix round inside the run: the same session, then the gates and checks again.
                let id = ids.lock().unwrap().clone();
                let start = Start::Resume {
                    session_id: id,
                    follow_up: &follow_up,
                    decisions: &[],
                };
                let next = session(job, cwd, branch, start, "", ids).await?;
                gated = gate_rounds(&rounds, next, &resume).await?;
            }
        }
    }
}

/// Tells the store the change a build or fix run has just opened (`run_change`), once per change: not for the change the piece
/// already had (`sent` starts as it), nor again when a round in the run pushes to the same one. Best effort: the run's end
/// (`pr_opened`) carries the change too, so a store that refuses (it lost the run, `stale_run`) or doesn't know the op is
/// ignored, and a failure is logged.
async fn tell_store_of_change(job: &Job, change: &Pushed, sent: &mut Option<String>) {
    let p = &change.change;
    let known = |s: &String| *s == p.url || *s == p.number.to_string();
    if sent.as_ref().is_some_and(known) {
        return;
    }
    let c = &job.context;
    let told = c
        .client
        .run_change(c.repo, Some(&c.token), &job.token, &change.branch, &p.url, p.number)
        .await;
    match told {
        Ok(()) => {}
        Err(e) if e.code() == Some("stale_run") => {}
        Err(e) if e.code() == Some("bad_request") && e.to_string().to_lowercase().contains("unknown operation") => {}
        Err(e) => {
            tracing::warn!("{}: telling the store the change opened failed: {e:#}", job.token);
            return;
        }
    }
    *sent = Some(p.url.clone());
}

/// How many failing names a not-the-change end carries, and the longest of them.
const FAILING_MAX: usize = 10;
const FAILING_LEN: usize = 300;

/// A fix run whose session found the failure is not the change's and committed nothing ends `failed`; the
/// result carries `notTheChange` and the `failing` names (`why` is added by `run_done_args`).
fn not_the_change_end(r: &crate::implementer::ImplementerResult) -> (RunOutcome, Value) {
    let why = non_empty(Some(&r.summary)).unwrap_or_else(|| "The failing check is not caused by this change".into());
    let failing: Vec<String> = r
        .failing
        .iter()
        .map(|f| crate::text::truncate(f.trim(), FAILING_LEN))
        .filter(|f| !f.is_empty())
        .take(FAILING_MAX)
        .collect();
    (
        RunOutcome::Failed(why),
        json!({ "notTheChange": true, "failing": failing }),
    )
}

/// Whether the lane has uncommitted changes (also when git can't say: work is assumed).
async fn is_dirty(cwd: &Path) -> bool {
    let out = crate::spawn::tokio_command(crate::git_bin::program())
        .current_dir(cwd)
        .args(["status", "--porcelain"])
        .output()
        .await;
    match out {
        Ok(o) if o.status.success() => !o.stdout.iter().all(u8::is_ascii_whitespace),
        _ => true,
    }
}

fn non_empty(s: Option<&str>) -> Option<String> {
    s.and_then(crate::text::non_blank).map(str::to_string)
}

/// The commit the lane's `HEAD` is at; `None` when git can't say.
async fn head_of(cwd: &Path) -> Option<String> {
    let out = crate::spawn::tokio_command(crate::git_bin::program())
        .current_dir(cwd)
        .args(["rev-parse", "HEAD"])
        .output()
        .await
        .ok()?;
    let head = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !head.is_empty()).then_some(head)
}

/// How many commits the lane's `HEAD` has that `base_ref` hasn't; 0 when git can't say.
async fn commits_ahead(cwd: &Path, base_ref: &str) -> u64 {
    let out = crate::spawn::tokio_command(crate::git_bin::program())
        .current_dir(cwd)
        .args(["rev-list", "--count", &format!("{base_ref}..HEAD")])
        .output()
        .await;
    out.ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
        .unwrap_or(0)
}

#[cfg(all(test, unix))]
#[path = "piece_runs_tests.rs"]
mod tests;
