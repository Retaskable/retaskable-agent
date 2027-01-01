//! The item, draft, expert and read commands the connector queues for the orchestrator loop, and the [`ItemCommands`] queue.
use std::sync::Arc;

use serde_json::Value;

use super::{CloudLinkSlot, ProjectCommands, ProjectView};
use crate::config::ProjectConfig;

/// The pictures a command carries, by the ids the store gave them (`pictureIds`): the loop fetches them and adds their
/// paths after the command's notes (`orchestrator::driver::attached`), then answers command `command_id`, which went
/// up as `pending`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attached {
    pub command_id: String,
    pub ids: Vec<String>,
}

/// A command about one item, queued by [`commands`](crate::commands) for the orchestrator loop to carry out on
/// its next pass (agent/09-web-ui.md section 9.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemCommand {
    /// **Continue** on a stopped item: `notes` (with the paths of `attached` pictures, once the loop has them) are the
    /// implementer's next message.
    Continue {
        project: String,
        item: String,
        notes: Option<String>,
        attached: Option<Attached>,
    },
    /// **Start over** on a stopped item: the slice starts again on a new branch, `notes` in its first prompt.
    StartOver {
        project: String,
        item: String,
        notes: Option<String>,
        attached: Option<Attached>,
    },
    /// A person's answers to the questions the session asked about `item`, in order; the paths of `attached` pictures go
    /// after the last.
    Answer {
        project: String,
        item: String,
        answers: Vec<String>,
        attached: Option<Attached>,
    },
    /// A person's answer to the playtest of item `id`; `notes` carry the paths of any `attached` pictures.
    Playtest {
        project: String,
        id: String,
        passed: bool,
        notes: Option<String>,
        attached: Option<Attached>,
        /// When the item merged, for a deferred playtest's try-out key `<id>@<mergedAt>`.
        merged_at: Option<String>,
    },
    /// **Skip** on a stopped item: it's let go and skipped in the store, its branch kept.
    Skip { project: String, item: String },
    /// **Play** in lane `lane` (> 0), decided by the loop, which owns the lanes.
    Play { project: String, lane: u32 },
    /// **Stop** the game in lane `lane`.
    Stop { project: String, lane: u32 },
    /// **Restart** the game in lane `lane`: stop it if one runs, then play again.
    RestartPlay { project: String, lane: u32 },
    /// **Play this build** (`play { itemId }`): item `item`'s build, in its lane or in the project's play checkout. The loop
    /// answers command `command_id` once the game has started, or with why not.
    PlayItem {
        project: String,
        item: String,
        command_id: String,
    },
    /// **Stop** the game of item `item`'s build (`stop_play { itemId }`).
    StopItem {
        project: String,
        item: String,
        command_id: String,
    },
    /// **Restart** item `item`'s build (`restart_play { itemId }`): stop its game if one runs, then play it again.
    RestartItem {
        project: String,
        item: String,
        command_id: String,
    },
}

impl ItemCommand {
    fn is_lane(&self) -> bool {
        matches!(
            self,
            Self::Play { .. }
                | Self::Stop { .. }
                | Self::RestartPlay { .. }
                | Self::PlayItem { .. }
                | Self::StopItem { .. }
                | Self::RestartItem { .. }
        )
    }

    fn is_playtest(&self) -> bool {
        matches!(self, Self::Playtest { .. })
    }

    fn project(&self) -> &str {
        match self {
            Self::Continue { project, .. }
            | Self::StartOver { project, .. }
            | Self::Skip { project, .. }
            | Self::Answer { project, .. }
            | Self::Playtest { project, .. }
            | Self::Play { project, .. }
            | Self::Stop { project, .. }
            | Self::RestartPlay { project, .. }
            | Self::PlayItem { project, .. }
            | Self::StopItem { project, .. }
            | Self::RestartItem { project, .. } => project,
        }
    }
}

/// A press on a draft waiting for a person (**Approve**, **Merge into main** or **Discard**), carried out whether or not the
/// project is paused (agent/06.5-spec-drafts.md step 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftCommand {
    Approve {
        project: String,
        draft: String,
    },
    Merge {
        project: String,
        draft: String,
    },
    /// A `merge_requested` row's **Merge into main**: the same press as `Merge`, with the row waiting on its answer.
    MergeFor {
        project: String,
        draft: String,
        reply: Reply,
    },
    Discard {
        project: String,
        draft: String,
    },
}

impl DraftCommand {
    fn project(&self) -> &str {
        match self {
            Self::Approve { project, .. }
            | Self::Merge { project, .. }
            | Self::MergeFor { project, .. }
            | Self::Discard { project, .. } => project,
        }
    }
}

/// Where a press's answer goes: `Ok` once the draft merged, or why it didn't. Answered once; a press dropped before it
/// was answered (the loop stopping) leaves its waiter with no answer.
#[derive(Debug, Clone)]
pub struct Reply(Arc<std::sync::Mutex<Option<Sender>>>);

type Sender = tokio::sync::oneshot::Sender<Result<(), String>>;

impl Reply {
    pub fn new(sender: Sender) -> Self {
        Self(Arc::new(std::sync::Mutex::new(Some(sender))))
    }

    /// Answers, the first time only.
    pub fn send(&self, answer: Result<(), String>) {
        if let Some(sender) = crate::sync::lock(&self.0).take() {
            let _ = sender.send(answer);
        }
    }
}

/// Two replies are equal when they are the same one.
impl PartialEq for Reply {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Reply {}

/// What an expert command (`expert_start`, `expert_say`, `expert_stop`, `expert_end`) asks of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpertAction {
    /// `drive_start`: a Direct Drive ticket and its session, on the engine and model picked.
    Drive {
        request: String,
        engine: crate::engines::EngineId,
        model: Option<String>,
        /// "No session" (`place: "source-root"`): it runs in the project's source root, not in a lane.
        source_root: bool,
        /// A child in the owner's care drives it: their age in years, from the hub (direct-drive.md section 8).
        viewer_age: Option<u8>,
    },
    Start {
        request: String,
        /// A Claude Code session of this computer to carry on (`continue`), by its id.
        continue_from: Option<String>,
        /// The engine the session runs on for its life, and the model the person picked (`None`: the engine's
        /// default), checked against what this computer lists (`expert::engines::pick`).
        engine: crate::engines::EngineId,
        model: Option<String>,
    },
    Say {
        item: String,
        text: String,
        pictures: Vec<String>,
        now: bool,
    },
    Stop {
        item: String,
    },
    /// `outcome`: `park` or `discard`; the others are refused by the loop.
    End {
        item: String,
        outcome: String,
    },
    /// `expert_helper`: a helper for the session, with a lane of its own when `lane`.
    Helper {
        item: String,
        task: String,
        lane: bool,
    },
}

/// An expert command waiting for the loop, which checks that `by` may drive the session, carries it out and answers
/// command `command_id` (`orchestrator::driver::experts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpertCommand {
    pub project: String,
    pub command_id: String,
    /// The login of whoever sent it.
    pub by: String,
    pub action: ExpertAction,
}

/// A read the site still sends as a command (`release_status`), waiting for the loop, which has the store link it needs, runs
/// it and answers command `command_id` with the answer as the `ack`'s `result` (`orchestrator::driver::reads`).
#[derive(Debug, Clone, PartialEq)]
pub struct ReadCommand {
    pub project: String,
    pub command_id: String,
    pub kind: String,
    pub args: Value,
}

/// The queue of [`ItemCommand`]s, shared between the connector's thread and the orchestrator `Machine`
/// (held and passed like [`PauseState`]), plus whether the orchestrator is in `claim` mode, the only mode
/// that carries them out.
#[derive(Debug, Clone, Default)]
pub struct ItemCommands {
    claim: Arc<std::sync::atomic::AtomicBool>,
    runs: Arc<std::sync::atomic::AtomicBool>,
    queue: Arc<std::sync::Mutex<Vec<ItemCommand>>>,
    drafts: Arc<std::sync::Mutex<Vec<DraftCommand>>>,
    experts: Arc<std::sync::Mutex<Vec<ExpertCommand>>>,
    reads: Arc<std::sync::Mutex<Vec<ReadCommand>>>,
    /// The commands on a project as a whole (`unlink_project`, the release notes' page).
    pub projects: ProjectCommands,
    /// The agent's own cloud, which only it may publish release notes to.
    pub cloud: CloudLinkSlot,
    /// The shared backlog store's own link (its URL and short-lived tokens), for a read the settings page makes
    /// itself (the wizard's backlog counts). Not the cloud's: the store refuses a cloud token.
    pub store: CloudLinkSlot,
    /// Each open connection's outbound messages, by project, for the answer to a command the loop settles.
    out: Arc<std::sync::Mutex<std::collections::HashMap<String, tokio::sync::mpsc::UnboundedSender<Value>>>>,
    /// Each project's allowed commands, kept by its loop.
    gates: crate::command_gate::CommandGates,
    /// The organisation each project's store record names, for the hello.
    pub organisations: crate::store_organisation::StoreOrganisations,
    /// Whether this computer takes expert and Direct Drive sessions, set once at start.
    expert_only: Arc<std::sync::OnceLock<crate::expert_only::LiveExpertOnly>>,
}

impl PartialEq for ItemCommands {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.queue, &other.queue)
    }
}

impl ItemCommands {
    /// Set once at start: whether the orchestrator really runs in `claim` mode.
    pub fn set_claim(&self, claim: bool) {
        self.claim.store(claim, std::sync::atomic::Ordering::SeqCst);
    }

    /// Set once at start: the computer's word on expert sessions, read as it is now each time.
    pub fn set_expert_only(&self, expert_only: crate::expert_only::LiveExpertOnly) {
        let _ = self.expert_only.set(expert_only);
    }

    /// Whether a Direct Drive session can start on this computer.
    pub fn takes_drives(&self) -> bool {
        self.acts()
            && !self
                .expert_only
                .get()
                .is_some_and(crate::expert_only::LiveExpertOnly::no_experts)
    }

    pub fn claim(&self) -> bool {
        self.claim.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Set once at start: whether the orchestrator really runs in `runs` mode.
    pub fn set_runs(&self, runs: bool) {
        self.runs.store(runs, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether the orchestrator runs the passes that aren't about an item (experts, ideas, drafts): `claim` or `runs`.
    /// The item commands stay [`claim`](Self::claim) only; lane play, stop and restart take either.
    pub fn acts(&self) -> bool {
        self.claim() || self.runs.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A project's `cfg` as it may run: with the allowed commands over it. Everything that runs a project
    /// command takes its config through here.
    pub fn allowed_config(&self, project: &str, cfg: &ProjectConfig) -> ProjectConfig {
        self.gates.config(project, cfg)
    }

    /// [`allowed_config`](Self::allowed_config) for a project as the connector holds it.
    pub fn allowed_view(&self, project: &ProjectView) -> ProjectView {
        self.gates.view(project)
    }

    pub fn gates(&self) -> &crate::command_gate::CommandGates {
        &self.gates
    }

    pub fn push(&self, command: ItemCommand) {
        crate::sync::lock(&self.queue).push(command);
    }

    pub fn push_draft(&self, command: DraftCommand) {
        crate::sync::lock(&self.drafts).push(command);
    }

    /// A connection to the hub for `project` opened (`None`: it closed): [`answer`](Self::answer) goes up it.
    pub fn set_out(&self, project: &str, out: Option<tokio::sync::mpsc::UnboundedSender<Value>>) {
        let mut map = crate::sync::lock(&self.out);
        match out {
            Some(out) => map.insert(project.to_string(), out),
            None => map.remove(project),
        };
    }

    /// Sends a command's `ack` or `nack` that was settled later, by the loop. Dropped when the connection is gone.
    pub fn answer(&self, project: &str, answer: Value) {
        if let Some(out) = crate::sync::lock(&self.out).get(project) {
            let _ = out.send(answer);
        }
    }

    pub fn push_read(&self, command: ReadCommand) {
        crate::sync::lock(&self.reads).push(command);
    }

    /// Removes and returns the reads queued for `project`, oldest first.
    pub fn take_reads(&self, project: &str) -> Vec<ReadCommand> {
        let mut queue = crate::sync::lock(&self.reads);
        let (mine, rest) = std::mem::take(&mut *queue)
            .into_iter()
            .partition(|c| c.project == project);
        *queue = rest;
        mine
    }

    pub fn push_expert(&self, command: ExpertCommand) {
        crate::sync::lock(&self.experts).push(command);
    }

    /// Whether an expert command waits for `project`.
    pub fn has_experts(&self, project: &str) -> bool {
        crate::sync::lock(&self.experts).iter().any(|c| c.project == project)
    }

    /// Removes and returns the expert commands queued for `project`, oldest first.
    pub fn take_experts(&self, project: &str) -> Vec<ExpertCommand> {
        let mut queue = crate::sync::lock(&self.experts);
        let (mine, rest) = std::mem::take(&mut *queue)
            .into_iter()
            .partition(|c| c.project == project);
        *queue = rest;
        mine
    }

    /// Removes and returns the draft presses queued for `project`, oldest first.
    pub fn take_drafts(&self, project: &str) -> Vec<DraftCommand> {
        let mut queue = crate::sync::lock(&self.drafts);
        let (mine, rest) = std::mem::take(&mut *queue)
            .into_iter()
            .partition(|c| c.project() == project);
        *queue = rest;
        mine
    }

    /// Removes and returns `project`'s queued commands, oldest first.
    pub fn take(&self, project: &str) -> Vec<ItemCommand> {
        self.take_where(project, |c| !c.is_lane())
    }

    /// Removes and returns `project`'s queued Play and Stop of a lane, oldest first.
    pub fn take_lane(&self, project: &str) -> Vec<ItemCommand> {
        self.take_where(project, ItemCommand::is_lane)
    }

    /// Removes and returns `project`'s queued playtest answers, oldest first: what the `runs` loop takes, where no
    /// other item command runs ([`take`](Self::take) is the `claim` loop's).
    pub fn take_playtests(&self, project: &str) -> Vec<ItemCommand> {
        self.take_where(project, ItemCommand::is_playtest)
    }

    fn take_where(&self, project: &str, keep: impl Fn(&ItemCommand) -> bool) -> Vec<ItemCommand> {
        let mut queue = crate::sync::lock(&self.queue);
        let (mine, rest) = std::mem::take(&mut *queue)
            .into_iter()
            .partition(|c| c.project() == project && keep(c));
        *queue = rest;
        mine
    }
}
