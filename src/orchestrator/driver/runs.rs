//! A project's loop on runs (docs/specs/pieces.md section 3.1): drop the runs an earlier start left, ask for runs,
//! beat the live ones every minute, and end them. It is reached only through [`ProjectLoop::run_pass`]; the claim
//! path in `project.rs` is separate. What runs and how they are kept live is `crate::runs`; the work of a run
//! is the [`RunStarter`]'s.
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::project::ProjectLoop;
use super::ship_turn::is_ship;
use super::{LanePlay, Links, Shared};
use crate::backlog::Client;
use crate::backlog::drive::Due;
use crate::backlog::merge::{MergeNext, MergeOutcome, MergeTurn};
use crate::backlog::runs::{
    BeatVerdict, ChoreCount, Run, RunDoneError, RunKind, RunOutcome, RunPiece, RunTakeAgent, RunTakeAnswer,
    RunTakeUses, RunWant,
};
use crate::config::ProjectConfig;
use crate::config::{Engine, EngineChoiceConfig, OnOff};
use crate::engines::start_rules::{
    Checked, engine_now, engines_out, engines_out_for_fall_over, engines_used_here, lane_may_start,
};
use crate::engines::{EngineId, Role, engine_for, program_of, start_engine};
use crate::lane_pool::LanePool;
use crate::lanes::lane_path;
use crate::process_tree::{KILL_LIMIT, ProcessTree};
use crate::runs::chore::{ChoreKind, chore_of};
mod hold;
mod owed;
use crate::runs::{NoLane, RunLocks, RunStop, Runs, needs_lane};
use crate::telemetry::{Event, event};

/// How often the live runs are beaten.
pub const BEAT_EVERY: Duration = Duration::from_secs(60);
/// The least time between two beats when a push calls for one.
pub(super) const PUSHED_BEAT_GAP: Duration = Duration::from_secs(5);
/// The most runs one pass asks for, so a store that keeps handing out work can't hold the pass.
const MAX_ASKS: u32 = 16;

/// How a run ended, as its work reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct RunEnd {
    pub token: String,
    pub outcome: RunOutcome,
    pub result: Value,
}

/// The sending end of the run-end channel: cloned into every [`RunRequest`].
#[derive(Debug, Clone)]
pub struct RunEndSender(mpsc::UnboundedSender<RunEnd>, Option<Arc<tokio::sync::Notify>>);

impl RunEndSender {
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<RunEnd>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (Self(sender, None), receiver)
    }

    /// Raises `kick` on every end sent, so the loop reads the end now and not at its next beat.
    pub fn kicking(mut self, kick: Arc<tokio::sync::Notify>) -> Self {
        self.1 = Some(kick);
        self
    }

    /// Reports a run's end. A loop that has stopped hears nothing, which is fine: nothing is left to end.
    pub fn send(&self, end: RunEnd) {
        let _ = self.0.send(end);
        if let Some(kick) = &self.1 {
            kick.notify_one();
        }
    }
}

/// The sending end of the run-event channel: cloned into every [`RunRequest`], so a run's task can have the loop
/// write an event to the project's log, which only the loop holds.
#[derive(Debug, Clone)]
pub struct RunEventSender(mpsc::UnboundedSender<Event>);

impl RunEventSender {
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<Event>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (Self(sender), receiver)
    }

    pub fn send(&self, event: Event) {
        let _ = self.0.send(event);
    }
}

/// Where a run's work registers each session's process tree, so a beat's `stop` or the ceiling can cut it.
#[derive(Debug, Clone)]
pub struct RunProcesses(mpsc::UnboundedSender<(String, Arc<ProcessTree>)>);

impl RunProcesses {
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<(String, Arc<ProcessTree>)>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (Self(sender), receiver)
    }

    /// Adds `tree` to the run `token`. Taken up on the loop's next pass; if the run has ended by then, the tree
    /// is cut at once.
    pub fn add(&self, token: &str, tree: Arc<ProcessTree>) {
        if let Err(e) = self.0.send((token.to_string(), tree)) {
            e.0.1.cut();
            e.0.1.kill_and_wait(KILL_LIMIT);
        }
    }
}

/// The id of a piece as the store sent it, or its title when it sent none.
pub fn piece_id(piece: &RunPiece) -> &str {
    piece.other.get("id").and_then(Value::as_str).unwrap_or(&piece.title)
}

/// Commits and pushes each `(piece, lane)`'s uncommitted work, then refreshes its checkpoint's note, so a restart
/// resumes instead of starting the piece's run over from the base (pieces.md section 2, `[Decided]` 2027-01-01). A
/// piece with no checkpoint yet (its session hadn't reached `piece_checkpoint::session_started` when the stop
/// came) is left as it is: there's nothing saved yet to resume, so the worktree is simply left on disk, as a crash
/// leaves it anyway. Best effort throughout: a lane that can't be pushed (no network, a real conflict) keeps its
/// commit locally and is logged, for the next checkpoint or a person to sort out. A free function, not a method,
/// so it borrows nothing of the (non-`Sync`) `ProjectLoop` across its `spawn_blocking` await.
async fn checkpoint_lanes(
    data_dir: PathBuf,
    worktrees_dir: PathBuf,
    base_ref: String,
    project_id: String,
    pieces: Vec<(String, u32)>,
) {
    let _ = tokio::task::spawn_blocking(move || {
        let project_dir = crate::paths::project_dir(&data_dir, &project_id);
        for (piece, lane) in pieces {
            let Some(checkpoint) = crate::orchestrator::piece_checkpoint::read(&project_dir, &piece) else {
                continue;
            };
            let dir = lane_path(&worktrees_dir, lane);
            if let Err(e) = crate::orchestrator::piece_checkpoint::checkpoint_lane(&dir, &checkpoint.branch) {
                tracing::warn!("{project_id}: checkpointing {piece}'s lane: {e:#}");
                continue;
            }
            let note = crate::orchestrator::piece_checkpoint::progress_note(&dir, &base_ref);
            crate::orchestrator::piece_checkpoint::stopped_with_note(&project_dir, &piece, note);
        }
    })
    .await;
}

/// What a run that works without a lane needs of its project: where it is, and the store.
#[derive(Debug, Clone)]
pub struct RunContext {
    pub project: String,
    pub config: ProjectConfig,
    pub client: Arc<Client>,
    pub repo: u64,
    /// The backlog link's token.
    pub token: String,
    /// Where the run takes and drops store locks; the loop beats them.
    pub locks: RunLocks,
    /// The engines out and the ones this computer uses, so a run's own sessions (a
    /// piece's `engine`, the review roles) go to the engine that takes over. `None` (no run context) places them as chosen.
    pub fall: Option<FallOver>,
    /// The project's wakes: a `watch` run reads its checks at once on a push (`Wake::Ci`) instead of at its next poll.
    pub wakes: Option<crate::work_signal::WorkSignals>,
}

/// The engines out now and the ones this computer runs (docs/specs/engines/03-choosing-the-engine.md section 3.5).
#[derive(Debug, Clone, Default)]
pub struct FallOver {
    pub out: BTreeSet<EngineId>,
    pub used: Vec<EngineId>,
}

impl RunContext {
    /// `chosen`, or the engine that takes over while it is out. A pi choice never falls over.
    pub fn engine_now(&self, chosen: Engine) -> Engine {
        self.engine_now_out(chosen, &BTreeSet::new())
    }

    /// [`Self::engine_now`] with `more` engines out as well (ones that hit their limit since the context was made).
    pub fn engine_now_out(&self, chosen: Engine, more: &BTreeSet<EngineId>) -> Engine {
        let Some(f) = &self.fall else { return chosen };
        let program = program_of(chosen);
        let out: BTreeSet<EngineId> = f.out.union(more).copied().collect();
        match engine_now(program, &f.used, &out) {
            now if now == program => chosen,
            now => start_engine(Some(now), chosen),
        }
    }
}

// The starters' tests run on Unix only (look_run.rs, piece_runs.rs, plan_run.rs).
#[cfg(all(test, unix))]
impl RunContext {
    /// A context for project `p` whose store can't be reached, for starters' tests.
    pub(crate) fn for_test() -> Self {
        Self {
            project: "p".into(),
            config: Default::default(),
            client: Arc::new(Client::new("http://127.0.0.1:1")),
            repo: 1,
            token: "tok".into(),
            locks: Default::default(),
            fall: None,
            wakes: None,
        }
    }
}

/// A run the store handed out, for the starter to do.
#[derive(Debug, Clone)]
pub struct RunRequest {
    pub token: String,
    pub project: String,
    pub processes: RunProcesses,
    /// Set once the loop has ended the run.
    pub stop: RunStop,
    pub kind: RunKind,
    /// The piece's brief as the store sent it.
    pub piece: RunPiece,
    /// Any other field of the run the store sent (a look's `history` and `knownBugs`).
    pub other: serde_json::Map<String, serde_json::Value>,
    /// The folder of the lane the run holds; `None` for a kind that runs in none.
    pub lane: Option<PathBuf>,
    /// The engine the run's session starts on when its chosen one is out.
    pub engine: Option<EngineId>,
    pub ends: RunEndSender,
    /// Events the run's task has the loop write to the project's log.
    pub events: RunEventSender,
    pub context: RunContext,
}

impl RunRequest {
    /// How long the run may last from when it was taken: the store's `ceilingMs`. It holds none of its own; the store loses a run
    /// past it and answers `stop` on a beat.
    pub fn ceiling(&self) -> Option<Duration> {
        self.other
            .get("ceilingMs")
            .and_then(serde_json::Value::as_u64)
            .map(Duration::from_millis)
    }
}

/// Does the work of runs. Built by the pieces that run each kind.
pub trait RunStarter: Send + Sync {
    /// The kinds it can run now, so `run_take` asks for only those.
    fn kinds(&self) -> Vec<RunKind>;
    /// Starts the run and returns at once; it reports its end through `request.ends`. An `Err` gives the run back.
    fn start(&self, request: RunRequest) -> Result<(), String>;
    /// Runs `command` in `dir` as a Play of lane `lane` (visible, unsandboxed, `RETASKABLE_LANE=<lane>`): the same
    /// game a claim-mode Play starts.
    fn play_lane(&self, dir: &std::path::Path, command: &str, lane: u32) -> Result<Box<dyn LanePlay>, String> {
        crate::play::start_in_lane(dir, command, lane).map(|g| Box::new(g) as Box<dyn LanePlay>)
    }
}

/// How long a computer that only merges its own tickets waits when another change was first in the queue.
const OTHERS_FIRST: Duration = Duration::from_secs(60);

/// One project's run state: the live runs and what the loop has done so far.
pub struct RunLoop {
    runs: Runs,
    /// The ends owed as the state file holds them (`owed.rs`).
    saved_ends: Vec<crate::runs::OwedEnd>,
    /// `runs_drop` went through, so asking is allowed.
    pub(super) dropped: bool,
    /// Until when no merge is asked for on a computer that only merges its own tickets: another change was first.
    drives_wait: Option<Instant>,
    /// `merge_open` was answered after `runs_drop`.
    opened: bool,
    /// The store said it waits for something this computer lacks: no asking until `work_available`.
    waiting: bool,
    /// When the store was last answered empty or failed, and so when it is asked again (`hold.rs`).
    hold: hold::AskHold,
    last_beat: Option<Instant>,
    /// The project's wakes, kept from the last pass, for a `watch` run to listen to (`Wake::Ci`).
    wakes: crate::work_signal::WorkSignals,
    pub(super) main_sync: super::main_sync::State,
    /// Each live merge run's `merged` event, by token, until it ends (`ci-merged-events`).
    merges: std::collections::HashMap<String, event::Merged>,
    /// What the measurement events remember between their two ends (`measure.rs`).
    pub(super) measure: super::measure::Measure,
    ends_tx: RunEndSender,
    ends_rx: mpsc::UnboundedReceiver<RunEnd>,
    pub(super) events_tx: RunEventSender,
    events_rx: mpsc::UnboundedReceiver<Event>,
    processes_tx: RunProcesses,
    processes_rx: mpsc::UnboundedReceiver<(String, Arc<ProcessTree>)>,
}

impl RunLoop {
    /// Makes each run's end raise `kick` (the project loop's wake).
    pub(super) fn kicked_by(&mut self, kick: Arc<tokio::sync::Notify>) {
        self.ends_tx = self.ends_tx.clone().kicking(kick);
    }

    pub fn new(project: &str) -> Self {
        let (ends_tx, ends_rx) = RunEndSender::channel();
        let (events_tx, events_rx) = RunEventSender::channel();
        let (processes_tx, processes_rx) = RunProcesses::channel();
        Self {
            runs: Runs::new(project),
            saved_ends: Vec::new(),
            dropped: false,
            drives_wait: None,
            opened: false,
            waiting: false,
            hold: Default::default(),
            last_beat: None,
            wakes: Default::default(),
            main_sync: Default::default(),
            merges: Default::default(),
            measure: Default::default(),
            ends_tx,
            ends_rx,
            events_tx,
            events_rx,
            processes_tx,
            processes_rx,
        }
    }

    pub fn runs(&self) -> &Runs {
        &self.runs
    }
}

impl ProjectLoop {
    /// Whether the store lets this computer take a piece: with the tasks (a hybrid) it needs the store's last `health` to have
    /// said nothing holds it (`wait`); a computer that takes no tasks reports no `health` and the store decides in `run_take`.
    fn store_lets_runs_start(&self) -> bool {
        !self.takes_tasks || self.pool.wait == super::pool::Wait::Clear
    }

    /// Reads this project's `work_available` wake, if one came, and ends both paths' waits (the run loop's and
    /// the claim path's). A wake is used up once read, so it is read here only, by whichever path comes first.
    /// A `work_available` or a changed tag list ends a wait (`tags_seen`, set at each ask), so the next pass asks again.
    pub(super) async fn hear_work_wake(&mut self, shared: &Shared<'_>, now: Instant) {
        // A re-read that changed the tags ends the waits too: the next ask carries the new list.
        let generation = shared.links.tags.generation();
        let tags_changed = std::mem::replace(&mut self.tags_seen, generation) != generation;
        // A wake is used up once read. It ends a wait the store gave too (`waitingFor` may be fixed on the project's side, not
        // this computer's tags): the next ask is the store's to answer, and it says wait again if still lacking.
        let woke = shared.links.work.signal(&self.id).notified().now_or_never().is_some();
        if tags_changed || woke {
            self.run_loop.waiting = false;
            self.run_loop.hold.work_may_be_free();
        }
        // The store pushes `work_available` when a passed `ci_finish` settles a piece (store-push-now.md section 4) and
        // ends its watch: the beat says `stop`, so it is sent now, not at the minute's turn, but not more than every
        // `PUSHED_BEAT_GAP` however many pushes come.
        if woke
            && self.run_loop.runs.watching()
            && self
                .run_loop
                .last_beat
                .is_some_and(|t| now.duration_since(t) >= PUSHED_BEAT_GAP)
        {
            self.run_loop.last_beat = None;
        }
    }

    /// Writes the events the runs' tasks sent.
    pub(super) async fn write_run_events(&mut self) {
        let mut sent = Vec::new();
        while let Ok(event) = self.run_loop.events_rx.try_recv() {
            sent.push(event);
        }
        if sent.is_empty() {
            return;
        }
        for event in sent {
            self.events.add_in(&self.id, event);
        }
    }

    /// Once stopping, every live run and held lock is stopped at once, the same way a `run_beat`/`merge_beat`
    /// `stop` verdict would: its process tree cut (`KILL_LIMIT` at most), its lane released, and `run_done
    /// { interrupted }` queued (`docs/specs/pieces.md` section 3.1 "Stop and restart"). This needs no store
    /// round trip, so it still runs through an outage; it is safe to call every pass while stopping, since a
    /// run already ended or a lock already lost is just skipped. It turns the exit wait from minutes of hoping
    /// runs finish on their own into the time a cut actually takes.
    ///
    /// A `build` or `fix` run's lane is checkpointed once its tree is cut (pieces.md section 2, `[Decided]`
    /// 2027-01-01, "Agent restarts are normal but they should pick back up where they left"): a restart resumes
    /// the piece's run from there instead of starting it over from the base.
    async fn stop_every_live_run_now(&mut self, pool: &mut LanePool, now: Instant) {
        let mut verdicts: HashMap<String, BeatVerdict> = HashMap::new();
        for token in self.run_loop.runs.beat_tokens() {
            verdicts.insert(token, BeatVerdict::Stop);
        }
        for token in self.run_loop.runs.merge_tokens() {
            verdicts.insert(token, BeatVerdict::Stop);
        }
        if verdicts.is_empty() {
            return;
        }
        // Taken before the cut, since `apply_beat` ends these runs at once and they're then gone from `live()`.
        let to_checkpoint: Vec<(String, u32)> = self
            .run_loop
            .runs
            .live()
            .iter()
            .filter(|r| needs_lane(r.kind) && verdicts.contains_key(&r.token))
            .filter_map(|r| r.lane.map(|lane| (r.piece.clone(), lane)))
            .collect();
        self.run_loop.runs.apply_beat(pool, &verdicts, now);
        self.checkpoint_after_cut(to_checkpoint).await;
    }

    /// A piece whose item the store now shows `held` (`hold`, behind `unconfirm`) or whose draft's `approved`
    /// was cleared (`draft_unapprove`) isn't claimable any more (docs/specs/agent/07-orchestrator-loop.md's
    /// `[Decided]` 2027-01-01 note, replacing the removed computer pause). A live run on one is cut here at
    /// once, the same safe stop a beat's own `stop` verdict gives any other run: `apply_beat` ends it as
    /// `RunOutcome::Interrupted`, not a crash, and releases its lane back to the pool rather than dropping it,
    /// so the branch and the lane's worktree stay on disk (and on `origin`, once pushed) for a later approval
    /// to pick back up instead of starting over.
    ///
    /// Committing and pushing what a cut leaves uncommitted, so a resumed session truly doesn't redo work, is
    /// the same checkpoint `stop_every_live_run_now`'s shutdown path takes (pieces.md section 2): a held `build`
    /// or `fix` run's lane is checkpointed right after `apply_beat` cuts it.
    pub(super) async fn stop_held_pieces(&mut self, pool: &mut LanePool, now: Instant) {
        let held: Vec<(String, RunKind, String, Option<u32>)> = self
            .run_loop
            .runs
            .live()
            .iter()
            .filter(|r| {
                self.items
                    .get(&r.piece)
                    .is_some_and(|i| i.status == crate::backlog::ItemStatus::Held)
            })
            .map(|r| (r.token.clone(), r.kind, r.piece.clone(), r.lane))
            .collect();
        if held.is_empty() {
            return;
        }
        let verdicts: HashMap<String, BeatVerdict> = held
            .iter()
            .map(|(token, ..)| (token.clone(), BeatVerdict::Stop))
            .collect();
        // Taken before the cut, since `apply_beat` ends these runs at once and they're then gone from `live()`.
        let to_checkpoint: Vec<(String, u32)> = held
            .into_iter()
            .filter(|(_, kind, ..)| needs_lane(*kind))
            .filter_map(|(_, _, piece, lane)| lane.map(|lane| (piece, lane)))
            .collect();
        self.run_loop.runs.apply_beat(pool, &verdicts, now);
        self.checkpoint_after_cut(to_checkpoint).await;
    }

    /// Shared by [`Self::stop_every_live_run_now`] and [`Self::stop_held_pieces`]: checkpoints each `(piece,
    /// lane)` a cut just stopped, best effort, when this project keeps its data on disk at all (`self.data_dir`:
    /// `None` only in a test with no store-backed state).
    async fn checkpoint_after_cut(&mut self, to_checkpoint: Vec<(String, u32)>) {
        if !to_checkpoint.is_empty()
            && let Some(data_dir) = self.data_dir.clone()
        {
            checkpoint_lanes(
                data_dir,
                PathBuf::from(&self.project.worktrees_dir),
                format!("origin/{}", self.project.base_branch),
                self.id.clone(),
                to_checkpoint,
            )
            .await;
        }
    }

    /// This project's due `run_beat`/`merge_beat` (`BEAT_EVERY`), on its own: callable the moment `repo` and a
    /// token are known, with none of `run_pass`'s other, heavier work (claiming, starting, ending) in between.
    ///
    /// [`super::Machine::beat_passes`] calls this for every project up front, each tick, before any project's
    /// heavier pass runs. That sweep was first added on a theory that a project queued after a slow one (or a
    /// session's own start) could starve this call past the store's `RUN_STALE_MS` window; starting a session is
    /// `tokio::spawn`ed (`PieceStarter::start` → `run`), not awaited here, so neither actually blocks `run_pass`'s
    /// return, and that theory didn't fit an incident it was meant to explain (2027-01-01: a live run's lease
    /// lapsed and was recovered roughly every `RUN_STALE_MS`, for over twenty minutes, while everything else on
    /// the computer kept working). The real gap is upstream of this call, in [`Self::run_access`]: either of its
    /// two silent `None`s (no current access token, or a restored end still unanswered) skips the rest of
    /// `run_pass` — `beat_due` included — with nothing logged, since neither is a failure on its own. A computer's
    /// access token is shared by every project (`Links::store_token`), so `beat_passes` keeps this project's beat
    /// going on a bad tick for that project alone (a `restored_unanswered` project blocks only its own
    /// `run_access`, not the token `beat_passes` reads directly); it cannot help when the token itself is what's
    /// missing, which is why that path now logs too (`Machine::beat_passes`, `Self::run_access`)
    /// (docs/specs/agent/07.5-what-a-claim-and-a-give-back-send.md). `run_pass` still calls this too (below), so a
    /// project not yet reached by `beat_passes` (no `repo` known yet, i.e. before its first `run_access`) still
    /// gets beaten there; the shared `last_beat`/`BEAT_EVERY` gate means whichever runs first each tick is the
    /// only one that actually sends anything.
    pub(super) async fn beat_due(&mut self, pool: &mut LanePool, repo: u64, token: Option<&str>, now: Instant) {
        if self
            .run_loop
            .last_beat
            .is_some_and(|t| now.duration_since(t) < BEAT_EVERY)
        {
            return;
        }
        self.run_loop.last_beat = Some(now);
        let tokens = self.run_loop.runs.beat_tokens();
        if !tokens.is_empty() {
            match self.client.run_beat(repo, token, &tokens).await {
                Ok(mut verdicts) => {
                    // The store's `run_beat` handler answers every token it was asked about (`shared/backlogPieceOps.ts`),
                    // so one this computer sent but got no verdict back for at all is never just "still fine, say
                    // nothing": treat it the same as an explicit `stop` (fail closed, the rule `no-agent-flags.md` and
                    // this module's own doc comment already hold everywhere else), and say so, since this is the one
                    // shape of beat loss that would otherwise leave no trace anywhere (docs/specs/agent/07.5-what-a-claim-and-a-give-back-send.md).
                    for t in &tokens {
                        verdicts.entry(t.clone()).or_insert_with(|| {
                            tracing::warn!(
                                "{}: the store's run_beat answer didn't mention run {t}'s token at all; treating it as stopped",
                                self.id
                            );
                            BeatVerdict::Stop
                        });
                    }
                    self.run_loop.runs.apply_beat(pool, &verdicts, now);
                }
                // A beat that can't reach the store cuts nothing: the run goes on and its end is kept (owner's
                // outage rule, 2026-11-16, docs/specs/agent/07.5-what-a-claim-and-a-give-back-send.md). Only the store's `stop` does.
                Err(e) => self.store_error("run_beat", &e),
            }
        }
        let mut verdicts = HashMap::new();
        for turn in self.run_loop.runs.merge_tokens() {
            let phase = self.run_loop.runs.locks().phase(&turn);
            match self.client.merge_beat(repo, token, &turn, phase).await {
                Ok(true) => {}
                Ok(false) => {
                    verdicts.insert(turn, BeatVerdict::Stop);
                }
                Err(e) => self.store_error("merge_beat", &e),
            }
        }
        if !verdicts.is_empty() {
            self.run_loop.runs.apply_beat(pool, &verdicts, now);
        }
    }

    /// One pass of the run loop at `now`: `runs_drop` first (once; if it fails nothing is taken), then the
    /// ends that came back, the ceilings, the minute's beat, the ends to send, and asking for runs.
    pub async fn run_pass(&mut self, pool: &mut LanePool, starter: &dyn RunStarter, shared: &Shared<'_>, now: Instant) {
        // A lane's Play, Stop and Restart need no store, so they are carried out first: through an outage, a
        // pause (a Play is dropped, a Stop works) and a stopping computer.
        self.run_loop.wakes = shared.links.work.clone();
        self.carry_out_run_lane_commands(pool, starter, shared.links, shared.stopping);
        self.carry_out_visits(shared.links, shared.stopping).await;
        if shared.stopping {
            self.stop_every_live_run_now(pool, now).await;
        }
        let Some((repo, token)) = self.run_access(shared, now).await else {
            return;
        };
        // A person's answer to a try-out: `runs` holds no item for it, so it goes to the store (`playtest_owed.rs`).
        self.answer_playtests(repo, &token, shared.links).await;
        let token = Some(token.as_str());
        let merges = starter.kinds().contains(&RunKind::Merge);
        if merges && !self.run_loop.opened && !self.open_turn((repo, token), pool, starter, shared, now).await {
            return;
        }
        self.hear_work_wake(shared, now).await;
        while let Ok((run, tree)) = self.run_loop.processes_rx.try_recv() {
            if !self.run_loop.runs.add_process(&run, tree.clone()) {
                tree.cut();
                tree.kill_and_wait(KILL_LIMIT);
            }
        }
        self.write_run_events().await;
        while let Ok(end) = self.run_loop.ends_rx.try_recv() {
            let merged = self.run_loop.merges.remove(&end.token);
            if let Some(merged) = merged
                && end.outcome == RunOutcome::Merged
            {
                let merged = self.measure_piece_merged(merged, &end.result);
                self.events.add_in(&self.id, Event::Merged(merged));
            }
            self.measure_run_ended(&end.token, &end.outcome, &end.result);
            // A run's end frees a lane, and may unblock a merge: ask again (TS `wanted = true`).
            self.run_loop.hold.work_may_be_free();
            let live = self.run_loop.runs.live().iter().find(|r| r.token == end.token);
            if live.is_some_and(|r| self.experts.drive_moved(&r.piece)) {
                shared.links.work.kick_handle().notify_one();
            }
            self.run_loop.runs.end(pool, &end.token, end.outcome, end.result, now);
        }
        self.beat_due(pool, repo, token, now).await;
        self.send_due_ends(repo, token, now).await;
        for _ in 0..MAX_ASKS {
            if shared.stopping
                || self.run_loop.waiting
                || !self.store_lets_runs_start()
                || !self.run_loop.hold.may_ask(now)
                || !self.ask_once(repo, token, pool, starter, shared, now).await
            {
                break;
            }
        }
        crate::runs::report_held(&self.id, self.run_loop.runs.held());
    }

    /// The repo and token the store is asked with, after `runs_drop` went through (once; if it fails nothing is
    /// taken). `None` when this project can't ask yet — which also skips `run_pass`'s `beat_due` for this tick, so
    /// both of this function's own silent `None`s are logged here (2027-01-01's beat-loss incident: see
    /// [`Self::beat_due`]'s doc comment), at `warn` rather than `error` since, on their own, neither is a failure.
    pub(super) async fn run_access(&mut self, shared: &Shared<'_>, now: Instant) -> Option<(u64, String)> {
        let repo = self.repo?;
        let token = match shared.links.store_token().await {
            Ok(Some(token)) => token,
            Ok(None) => {
                tracing::warn!(
                    "{}: no current access token; this pass (including its beat) is skipped",
                    self.id
                );
                return None;
            }
            Err(e) => {
                self.cant_start(format!("reading the backlog link: {e:#}"));
                return None;
            }
        };
        if !self.run_loop.dropped {
            // A finished run's result goes first: `runs_drop` ends every run of this computer as `interrupted`, and the
            // store takes a result only while the run is still its own. A store that can't be reached holds it all.
            self.send_due_ends(repo, Some(&token), now).await;
            if self.run_loop.runs.restored_unanswered() {
                return None;
            }
            match self.client.runs_drop(repo, Some(&token)).await {
                Ok(()) => self.run_loop.dropped = true,
                Err(e) => {
                    self.store_error("runs_drop", &e);
                    return None;
                }
            }
        }
        Some((repo, token))
    }

    /// A computer that takes no work (it only runs sessions, or the project is paused on it) still sees its own Direct Drive
    /// tickets through: it watches their checks and merges them, and nothing else. The store counts it as the owner of their
    /// merges, so while it is online the other computers leave them to it.
    pub(super) async fn see_drives_through(
        &mut self,
        pool: &mut LanePool,
        starter: &dyn RunStarter,
        shared: &Shared<'_>,
        now: Instant,
    ) {
        let kinds = starter.kinds();
        if kinds.contains(&RunKind::Watch) {
            for id in self.experts.take_drives_due(Due::Watch) {
                self.run_take_piece(pool, starter, shared, &format!("{id}#1"), now)
                    .await;
            }
        }
        let waits = self.run_loop.drives_wait.is_some_and(|t| now < t);
        if waits || !kinds.contains(&RunKind::Merge) || self.run_loop.runs.merging() {
            return;
        }
        let merges = self.experts.take_drives_due(Due::Merge);
        if merges.is_empty() {
            return;
        }
        let Some((repo, token)) = self.run_access(shared, now).await else {
            return;
        };
        let start = self.start_rules(pool, shared, now);
        let machine = shared.links.machine.clone();
        self.ask_merge(
            (repo, Some(&token)),
            pool,
            starter,
            (&start, now),
            (false, &machine),
            Some(&merges),
        )
        .await;
    }

    /// Asks for one piece by name (`run_take { agent, piece }`), for a person's action on this computer, and starts
    /// the run it gets the same way a kind's run starts. True when a run started.
    pub async fn run_take_piece(
        &mut self,
        pool: &mut LanePool,
        starter: &dyn RunStarter,
        shared: &Shared<'_>,
        piece: &str,
        now: Instant,
    ) -> bool {
        if shared.stopping {
            return false;
        }
        let Some((repo, token)) = self.run_access(shared, now).await else {
            return false;
        };
        self.ask(repo, Some(&token), pool, starter, shared, RunWant::Piece(piece), now)
            .await
    }

    /// One `run_take`, with its `claim` event. Whether to ask again: a run was handed out and started.
    async fn ask_once(
        &mut self,
        repo: u64,
        token: Option<&str>,
        pool: &mut LanePool,
        starter: &dyn RunStarter,
        shared: &Shared<'_>,
        now: Instant,
    ) -> bool {
        let start = self.start_rules(pool, shared, now);
        let want = pool.run_want(&self.id, "");
        let lane_free = pool.claim_lane_where(&want, |k| start.lane_may_start(k)).is_some();
        let mut kinds: Vec<RunKind> = starter
            .kinds()
            .into_iter()
            .filter(|k| (lane_free || !needs_lane(*k)) && start.kind_may_start(*k))
            .collect();
        if kinds.contains(&RunKind::Merge) {
            // A piece's merge comes from the store's queue, never from `run_take`.
            kinds.retain(|k| *k != RunKind::Merge);
            // With no other kind to ask for, an empty answer is all this ask gets: it holds the asking (`hold.rs`).
            let last = kinds.is_empty();
            if !self.run_loop.runs.merging()
                && self
                    .ask_merge(
                        (repo, token),
                        pool,
                        starter,
                        (&start, now),
                        (last, &shared.links.machine),
                        None,
                    )
                    .await
            {
                return true;
            }
            // A refused `merge_next` is not followed by a `run_take` the store would refuse the same way.
            if !self.run_loop.hold.may_ask(now) {
                return false;
            }
        }
        if kinds.is_empty() {
            return false;
        }
        self.ask(repo, token, pool, starter, shared, RunWant::Kinds(&kinds), now)
            .await
    }

    /// Writes the `claim` event for what the store answered.
    fn write_claim(&mut self, op: &str, answer: Value) {
        self.events.add_in(
            &self.id,
            Event::Claim(event::Claim {
                op: Some(op.into()),
                answer: Some(answer),
                ..Default::default()
            }),
        );
    }

    /// Starts the merge run for a turn the store handed out (or still holds), with the answer for its `claim` event.
    /// A turn with no piece is an item's merge, not this run's: it is given back, keeping its place. A ship's turn
    /// (`ship-<base>`, `ship_turn.rs`) is withdrawn instead: released it would queue again, and nothing here is still
    /// shipping it.
    async fn start_turn(
        &mut self,
        (repo, token): (u64, Option<&str>),
        pool: &mut LanePool,
        starter: &dyn RunStarter,
        (start, now): (&StartRules, Instant),
        turn: MergeTurn,
    ) -> (Value, bool) {
        let Some(piece) = turn.piece else {
            let ship = turn.entry.get("item").and_then(Value::as_str).filter(|i| is_ship(i));
            if let Some(item) = ship {
                if let Err(e) = self.client.merge_withdraw(repo, token, item).await {
                    self.store_error("merge_withdraw", &e);
                }
                return (json!("withdrawn"), false);
            }
            if let Err(e) = self
                .client
                .merge_result(repo, token, &turn.token, &MergeOutcome::Released)
                .await
            {
                self.store_error("merge_result", &e);
            }
            // Which entry was passed back, so a turn handed out again and again can be traced to its item.
            let item = turn.entry.get("item").cloned().unwrap_or(Value::Null);
            let piece = turn.entry.get("piece").cloned().unwrap_or(Value::Null);
            return (json!({ "passed": { "item": item, "piece": piece } }), false);
        };
        let answer = json!(piece.title);
        let run = Run {
            token: turn.token,
            kind: RunKind::Merge,
            piece,
            other: turn.other,
        };
        (answer, self.begin(repo, token, pool, starter, run, start, now).await)
    }

    /// Once after `runs_drop`, before any `run_take` (docs/specs/merge-queue-from-store.md section 3.5):
    /// `merge_open` for the turn this computer still holds. A held turn's run starts again and reads the change on
    /// the host before it pushes or merges (`merge_run`: merged → `merged`, head moved → carries on from there);
    /// with no turn (or a lease gone) it goes back to `merge_next`. Nothing is rebuilt from `state.json`. False when
    /// the store couldn't say: nothing more is asked this pass.
    async fn open_turn(
        &mut self,
        access: (u64, Option<&str>),
        pool: &mut LanePool,
        starter: &dyn RunStarter,
        shared: &Shared<'_>,
        now: Instant,
    ) -> bool {
        let (repo, token) = access;
        match self.client.merge_open(repo, token).await {
            Err(e) => {
                self.store_error("merge_open", &e);
                false
            }
            Ok(held) => {
                self.run_loop.opened = true;
                if let Some(turn) = held {
                    let start = self.start_rules(pool, shared, now);
                    let (answer, _) = self.start_turn(access, pool, starter, (&start, now), turn).await;
                    self.write_claim("merge_open", answer);
                }
                true
            }
        }
    }

    /// One `merge_next` for a piece's merge, with its `claim` event. Whether a merge run started.
    async fn ask_merge(
        &mut self,
        (repo, token): (u64, Option<&str>),
        pool: &mut LanePool,
        starter: &dyn RunStarter,
        (start, now): (&StartRules, Instant),
        (last, machine): (bool, &str),
        only: Option<&[String]>,
    ) -> bool {
        // A ship's turn is held: `merge_next` would answer it as this computer's own, so none is asked for.
        // An item's merge turn is held: `merge_next` would answer it too, pieceless, and it would be given back (TS `held()`).
        if self.merging.ship_turn.is_some() || self.turns.holds() {
            return false;
        }
        let base = self.project.base_branch.clone();
        let (answer, more) = match self.client.merge_next(repo, token, &base, Some(machine)).await {
            Err(e) => {
                self.store_error("merge_next", &e);
                self.run_loop.hold.failed(&e, now);
                (json!("failed"), false)
            }
            Ok(MergeNext::Nothing) => {
                if last {
                    self.run_loop.hold.nothing(now);
                }
                (json!("none"), false)
            }
            Ok(MergeNext::Waiting { place, ahead }) => {
                (json!({ "waiting": { "place": place, "ahead": ahead } }), false)
            }
            // Someone else's change was first: not this computer's to merge, so its turn is given back, and ours is asked
            // for again in a while.
            Ok(MergeNext::Turn(turn))
                if only.is_some_and(|ids| {
                    (turn.entry.get("item").and_then(Value::as_str)).is_none_or(|i| !ids.iter().any(|id| id == i))
                }) =>
            {
                if let Err(e) = (self.client)
                    .merge_result(repo, token, &turn.token, &MergeOutcome::Released)
                    .await
                {
                    self.store_error("merge_result", &e);
                }
                self.run_loop.drives_wait = Some(now + OTHERS_FIRST);
                (json!({ "passed": { "item": turn.entry.get("item") } }), false)
            }
            Ok(MergeNext::Turn(turn)) => self.start_turn((repo, token), pool, starter, (start, now), *turn).await,
        };
        self.write_claim("merge_next", answer);
        more
    }

    /// One `run_take` for `want`, with its `claim` event. Whether a run was handed out and started.
    #[allow(clippy::too_many_arguments)]
    async fn ask(
        &mut self,
        repo: u64,
        token: Option<&str>,
        pool: &mut LanePool,
        starter: &dyn RunStarter,
        shared: &Shared<'_>,
        want: RunWant<'_>,
        now: Instant,
    ) -> bool {
        let start = self.start_rules(pool, shared, now);
        self.tags_seen = shared.links.tags.generation();
        let agent = RunTakeAgent {
            machine: shared.links.machine.clone(),
            environment: shared.links.environment.clone(),
            base_branch: self.project.base_branch.clone(),
            tags: shared.links.tags.get(),
            engines: engines_here(shared.links, &start),
            uses: uses_here(shared.links, self.project.engines.as_ref(), &start),
            chores: self.chores_off().then_some(false),
            week: self.week_use(),
        };
        let (answer, more) = match self.client.run_take(repo, token, &agent, want).await {
            Err(e) => {
                self.store_error("run_take", &e);
                self.run_loop.hold.failed(&e, now);
                (json!("failed"), false)
            }
            Ok(RunTakeAnswer::Nothing) => {
                self.run_loop.hold.nothing(now);
                (json!("none"), false)
            }
            Ok(RunTakeAnswer::WaitingFor(waiting)) => {
                self.run_loop.waiting = true;
                (json!({ "waitingFor": waiting }), false)
            }
            // Another computer with more of its Claude week left takes the run; nothing is claimed here.
            Ok(RunTakeAnswer::Passed(passed)) => (json!({ "passed": { "to": passed.to } }), false),
            Ok(RunTakeAnswer::Run(run)) => {
                if let Some(count) = ChoreCount::read(&run.other) {
                    self.live.set_chores(&self.id, count);
                }
                let answer = json!(run.piece.title);
                let more = self.begin(repo, token, pool, starter, *run, &start, now).await;
                (answer, more)
            }
        };
        self.write_claim("run_take", answer);
        more
    }

    /// Which engines are out now and which this computer runs
    /// (docs/specs/engines/03-choosing-the-engine.md sections 3.2 and 3.5).
    fn start_rules(&self, pool: &LanePool, shared: &Shared<'_>, now: Instant) -> StartRules {
        let checked = Checked::of(&shared.links.checks);
        let out = engines_out(shared.engine_limits, *shared.claude_signed_out_until, checked, now);
        let fall = engines_out_for_fall_over(shared.engine_limits, *shared.claude_signed_out_until, checked, now);
        let used = engines_used_here(
            &shared.links.engine_choice,
            self.project.engines.as_ref(),
            pool.rules().lanes,
            checked,
        );
        StartRules {
            out,
            fall,
            used,
            choice: shared.links.engine_choice.clone(),
            project_engines: self.project.engines.clone(),
        }
    }

    fn chores_off(&self) -> bool {
        self.project.chores == OnOff::Off
    }

    /// Starts a run the store handed out. False when it didn't start, and the store has it back as `interrupted`.
    #[allow(clippy::too_many_arguments)]
    async fn begin(
        &mut self,
        repo: u64,
        token: Option<&str>,
        pool: &mut LanePool,
        starter: &dyn RunStarter,
        run: Run,
        start: &StartRules,
        now: Instant,
    ) -> bool {
        let piece_id = piece_id(&run.piece).to_string();
        let chore = super::measure::chore_kind(&run.piece);
        // An older store may hand out a rotation chore though chores are off: given back before any lane work.
        let stray = self.chores_off()
            && chore_of(&run.piece).is_some_and(|c| {
                matches!(
                    c.kind,
                    ChoreKind::Tidy | ChoreKind::Tests | ChoreKind::Bugs | ChoreKind::Specs
                )
            });
        if stray {
            let ended = self
                .client
                .run_done(repo, token, &run.token, &RunOutcome::Interrupted, json!({}))
                .await;
            if let Err(RunDoneError::Other(e)) = &ended {
                self.store_error("run_done", e);
            }
            // The lane is still free, so the next ask may find other work.
            return true;
        }
        let started = self
            .run_loop
            .runs
            .start_where(pool, &run.token, run.kind, &piece_id, now, |k| start.lane_may_start(k));
        if let Err(NoLane) = started {
            // Not queued: the run never held anything here, so its end is sent now, once.
            let ended = self
                .client
                .run_done(repo, token, &run.token, &RunOutcome::Interrupted, json!({}))
                .await;
            if let Err(RunDoneError::Other(e)) = &ended {
                self.store_error("run_done", e);
            }
            return false;
        }
        if run.kind == RunKind::Merge {
            self.run_loop.runs.locks().add_turn(&run.token);
        }
        if run.kind == RunKind::Merge
            && let Some(pr) = run
                .piece
                .change
                .as_ref()
                .and_then(super::super::watch_run::change_ref)
                .and_then(|c| {
                    c.trim_end_matches('/')
                        .rsplit(['/', '#'])
                        .next()
                        .and_then(|n| n.parse::<u64>().ok())
                })
        {
            let merged = event::Merged {
                item: Some(piece_id.clone()),
                pr: Some(pr),
                chore: Some(chore_of(&run.piece).is_some()),
                ..Default::default()
            };
            self.run_loop.merges.insert(run.token.clone(), merged);
        }
        let change = super::measure::Change::of_piece(&run.piece);
        let live = self.run_loop.runs.live().iter().find(|r| r.token == run.token);
        let stop = live.map(|r| r.stop.clone()).unwrap_or_default();
        let lane = live
            .and_then(|r| r.lane)
            .map(|k| lane_path(Path::new(&self.project.worktrees_dir), k));
        let request = RunRequest {
            token: run.token.clone(),
            project: self.id.clone(),
            processes: self.run_loop.processes_tx.clone(),
            stop,
            kind: run.kind,
            piece: run.piece,
            other: run.other,
            lane,
            engine: start.takes_over(run.kind),
            ends: self.run_loop.ends_tx.clone(),
            events: self.run_loop.events_tx.clone(),
            context: RunContext {
                project: self.id.clone(),
                config: self.project.clone(),
                client: self.client.clone(),
                repo,
                token: token.unwrap_or_default().to_string(),
                locks: self.run_loop.runs.locks(),
                fall: Some(FallOver {
                    out: start.fall.clone(),
                    used: start.used.clone(),
                }),
                wakes: Some(self.run_loop.wakes.clone()),
            },
        };
        if let Err(why) = starter.start(request) {
            tracing::warn!("{}: the run {} didn't start: {why}", self.id, run.token);
            self.run_loop.runs.locks().remove(&run.token);
            self.run_loop
                .runs
                .end(pool, &run.token, RunOutcome::Interrupted, json!({}), now);
            return false;
        }
        self.measure_run_started(&run.token, run.kind, &piece_id, chore, change);
        true
    }
}

/// The engines out now, the ones this computer uses and its choices, for the start rules.
struct StartRules {
    out: BTreeSet<EngineId>,
    /// `out` plus Claude at the weekly cutoff: the engines `engine_now` falls over from. The cutoff holds nothing back.
    fall: BTreeSet<EngineId>,
    used: Vec<EngineId>,
    choice: EngineChoiceConfig,
    project_engines: Option<Value>,
}

impl StartRules {
    fn lane_may_start(&self, lane: u32) -> bool {
        lane_may_start(
            &self.choice,
            self.project_engines.as_ref(),
            lane,
            &self.used,
            &self.fall,
            &self.out,
        )
    }

    /// The engine a role starts on now: its chosen one, or the one that takes over while that is out.
    fn engine_now(&self, role: Role) -> EngineId {
        let chosen = program_of(engine_for(&self.choice, self.project_engines.as_ref(), role, None));
        engine_now(chosen, &self.used, &self.fall)
    }

    /// Whether a run of `kind` may be asked for: its role's engine, after `engine_now`, isn't out.
    fn kind_may_start(&self, kind: RunKind) -> bool {
        role_of(kind).is_none_or(|role| !self.out.contains(&self.engine_now(role)))
    }

    /// The engine a run of `kind` starts on when that isn't its role's chosen one.
    fn takes_over(&self, kind: RunKind) -> Option<EngineId> {
        let role = role_of(kind)?;
        let now = self.engine_now(role);
        (now != program_of(engine_for(&self.choice, self.project_engines.as_ref(), role, None))).then_some(now)
    }
}

/// The role whose session a run of `kind` is.
fn role_of(kind: RunKind) -> Option<Role> {
    match kind {
        RunKind::Plan => Some(Role::Planner),
        RunKind::Build | RunKind::Fix => Some(Role::Implementer),
        RunKind::Look => Some(Role::Triager),
        RunKind::Watch | RunKind::Merge => None,
    }
}

/// The engines this computer tells the store it has: the latest setup checks' (Claude when installed and signed
/// in, Cursor, pi, Codex, OpenCode and smart-coder when present and passing). Empty until the checks have run.
fn engines_here(links: &Links, start: &StartRules) -> Vec<String> {
    let guard = links.checks.lock().unwrap();
    let Some(c) = guard.as_ref() else { return Vec::new() };
    c.passing_engines()
        .into_iter()
        .filter(|e| !start.out.contains(e))
        .map(|e| e.to_string())
        .collect()
}

/// The engine each kind's role runs on here: the one it would start on now.
fn uses_here(links: &Links, project_engines: Option<&Value>, start: &StartRules) -> RunTakeUses {
    let on = |role| {
        let chosen = engine_for(&links.engine_choice, project_engines, role, None);
        let now = start.engine_now(role);
        if now != program_of(chosen) {
            now.to_string()
        } else {
            chosen.to_string()
        }
    };
    RunTakeUses {
        plan: on(Role::Planner),
        build: on(Role::Implementer),
        fix: on(Role::Implementer),
        look: on(Role::Triager),
    }
}
