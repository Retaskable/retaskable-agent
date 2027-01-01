//! What the agent says about itself and its projects: the [`AgentView`] the connector sends over the
//! link and [`commands`](crate::commands) read, its [`ProjectView`]s, the [`PauseState`] they share,
//! and the [`Exit`] callback a restart runs. A leaf both `connector` and `commands` depend on, so
//! neither depends on the other for these.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::config::ProjectConfig;
use crate::hello_settings::HelloSettings;

mod cloud_link;
mod cursor;
mod item_commands;
mod orchestrator;
mod pause;
mod project_commands;
pub use cloud_link::{CloudLinkSlot, CloudToken, Link};
pub use item_commands::{
    Attached, DraftCommand, ExpertAction, ExpertCommand, ItemCommand, ItemCommands, ReadCommand, Reply,
};
pub use pause::{PauseState, StorePause, StorePauseState};
pub use project_commands::{ProjectCommand, ProjectCommands};
pub(crate) mod usage;

use crate::lane_pool::LaneSizes;
use crate::text::truncate_utf16;

/// A callback that ends the process, to run restart (connector.ts's `exit`, `commands.ts`'s `restart`).
pub type Exit = dyn Fn(i32) + Send + Sync;

/// What the agent says about itself and its projects over the link.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentView {
    /// `link::machine_name`.
    pub machine: String,
    /// This computer's tags (computer-tags.md section 3.1).
    pub tags: crate::tags::LiveTags,
    /// The projects, the first first; none before Setup.
    pub projects: Vec<ProjectView>,
    /// This crate's version in a checkout, or a release build's `build.json` one
    /// (installers/03-the-bundle-agent-bundle.md section 3.7).
    pub version: String,
    /// The computer's `lanes` and `choreLane`, for each project's lanes list.
    pub lanes: u32,
    pub chore_lane: Option<u32>,
    /// Each project's lanes' disk use; a change sends that project's snapshot again.
    pub lane_sizes: LaneSizes,
    /// Each paused project's reason, Pause and Resume's (orchestrator.ts's `paused`/`pausedReason`); a change
    /// sends that project's snapshot again, as a lane-size change does.
    pub paused: PauseState,
    /// Each project's pause as the shared backlog's store says it (`obey-shared-pause`); a change sends that
    /// project's snapshot again.
    pub store_paused: StorePauseState,
    /// Item commands (Continue) the connector's thread hands to the orchestrator loop.
    pub item_commands: ItemCommands,
    /// Each project's `work_available` wake-up for its run loop.
    pub work: crate::work_signal::WorkSignals,
    /// A pending Restart, shared with the exit that runs it (`runtime::restart_handler`).
    pub restart: Arc<crate::restart::RestartState>,
    /// The computer's settings for `hello`, and the signal that sends it again after a save.
    pub settings: HelloSettings,
    /// What the orchestrator loops are doing, for the snapshot's orchestrator block.
    pub live: crate::orchestrator::live::LiveHandle,
    /// The setup checks' runner (first-run-check.md section 3.1), for `hello` and commands.
    pub checks: Arc<crate::setup_check::SetupCheckRunner>,
    /// The GitHub login of this computer's `gh`: the owner `approve_commands` is checked against. Read once.
    pub owner: Arc<std::sync::OnceLock<String>>,
    /// Install and Sign in on Getting started (`install_tool`, `tool_sign_in`); `None` in a view that doesn't run them.
    pub setup: Option<Arc<crate::setup_tools::Setup>>,
    /// The owners and repos `gh` lists for Link project… (`github_owners`, `github_repos`).
    pub github: Arc<crate::github_pick::GithubPicker>,
    /// Starts this computer's link to the shared backlog (`backlog_link`, Link again); empty until the agent has made its links.
    pub backlog_link: BacklogLinker,
    /// Adds a project (`link_project`, the settings page's Add project); empty until the agent has made it.
    pub add_project: AddProjectSlot,
    /// The owner's other projects this computer can reach but has no checkout of (eligible.rs): hello only.
    pub stubs: crate::eligible::Stubs,
}

/// The agent's one Add project flow ([`crate::add_project::AddProject`]), filled in once the agent has made it.
#[derive(Clone, Default)]
pub struct AddProjectSlot(Arc<std::sync::OnceLock<Arc<crate::add_project::AddProject>>>);

impl AddProjectSlot {
    pub fn set(&self, add: Arc<crate::add_project::AddProject>) {
        let _ = self.0.set(add);
    }

    pub fn get(&self) -> Option<Arc<crate::add_project::AddProject>> {
        self.0.get().cloned()
    }
}

impl std::fmt::Debug for AddProjectSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AddProjectSlot")
    }
}

impl PartialEq for AddProjectSlot {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// What `backlog_link` starts: the shared backlog's device flow, in the running agent's own links
/// ([`crate::link::pending::Links`]), against the store's address. Filled in once the agent has made them.
#[derive(Clone, Default)]
pub struct BacklogLinker(Arc<std::sync::OnceLock<(crate::link::pending::Links, String)>>);

impl BacklogLinker {
    pub fn set(&self, links: crate::link::pending::Links, store_url: String) {
        let _ = self.0.set((links, store_url));
    }

    /// Starts the device flow, opening the approval page here as the tray does; one already waiting is left to wait.
    /// `Err` when there are no links to start it with.
    pub fn start(&self) -> Result<(), String> {
        let Some((links, url)) = self.0.get() else {
            return Err("This agent can't link to the shared backlog from here.".into());
        };
        links.start_flow(
            url,
            crate::link::BACKLOG_TARGET,
            crate::link::pending::StartOpts {
                open_browser: true,
                then_backlog: None,
            },
        );
        Ok(())
    }
}

impl std::fmt::Debug for BacklogLinker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BacklogLinker")
    }
}

impl PartialEq for BacklogLinker {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// A project as its hub knows it.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectView {
    pub id: String,
    pub github_repo: String,
    pub backlog_path: String,
    /// The base checkout's own clone, where its worktrees go, and which branch is the base.
    pub repo_path: PathBuf,
    pub worktrees_dir: PathBuf,
    pub base_branch: String,
    /// Play main's command (`commands.rs`'s `play`).
    pub play_command: String,
    /// Play on phone's build (`phone_run`), as allowed.
    pub phone: Option<crate::config::PhoneConfig>,
    /// The organisation config.json names (`organisationId`, this agent's own cloud's id, and the `organisationSlug` kept
    /// beside it); the store record's slug wins in the hello.
    pub organisation_id: Option<u64>,
    pub organisation_slug: Option<String>,
    /// Where the code lives and its name there, for the hello (`codeHost`, `codeHostRef`).
    pub code_host: String,
    pub code_host_ref: String,
}

impl From<&ProjectConfig> for ProjectView {
    fn from(p: &ProjectConfig) -> Self {
        Self {
            id: p.id_or_derived(),
            github_repo: p.github_repo.clone(),
            backlog_path: p.backlog_path.clone(),
            repo_path: PathBuf::from(&p.repo_path),
            worktrees_dir: PathBuf::from(&p.worktrees_dir),
            base_branch: p.base_branch.clone(),
            play_command: p.play_command.clone(),
            phone: p.phone.clone(),
            organisation_id: p.organisation_id,
            organisation_slug: p.organisation_slug.clone(),
            code_host: p.host_kind().to_string(),
            code_host_ref: p.host_ref(),
        }
    }
}

impl AgentView {
    /// A view with no projects, for tests that only need something to hand a host.
    #[cfg(test)]
    pub(crate) fn blank() -> Self {
        Self {
            machine: "pc".into(),
            tags: Default::default(),
            projects: vec![],
            version: "1".into(),
            lanes: 1,
            chore_lane: None,
            lane_sizes: Default::default(),
            paused: Default::default(),
            store_paused: Default::default(),
            item_commands: Default::default(),
            work: Default::default(),
            restart: Default::default(),
            settings: Default::default(),
            live: Default::default(),
            checks: Default::default(),
            owner: Default::default(),
            setup: None,
            github: Default::default(),
            backlog_link: Default::default(),
            add_project: Default::default(),
            stubs: Default::default(),
        }
    }

    /// This computer's owner (`repo::github_login`), read on first use; `None` while `gh` can't say.
    pub fn owner(&self) -> Option<String> {
        if let Some(o) = self.owner.get() {
            return Some(o.clone());
        }
        let login = crate::repo::github_login()?;
        Some(self.owner.get_or_init(|| login).clone())
    }

    /// The hubs to connect to: each project's by its id, or the agent's own ("") before the first project.
    pub(crate) fn keys(&self) -> Vec<String> {
        if self.projects.is_empty() {
            vec![String::new()]
        } else {
            self.projects.iter().map(|p| p.id.clone()).collect()
        }
    }

    /// `hello` (cloud.md section 5.3): the agent's version, OS and machine, and the project's repo and backlog, or
    /// null until Setup is done.
    pub async fn hello(&self, project: &str) -> Value {
        let own = self.item_commands.organisations.primary().unwrap_or_default();
        self.hello_on(project, &own).await
    }

    /// [`hello`](Self::hello) to the cloud at `cloud`, which is told its own id for the project's organisation.
    pub async fn hello_on(&self, project: &str, cloud: &str) -> Value {
        let stub = self
            .stubs
            .get(project)
            .filter(|_| !self.projects.iter().any(|p| p.id == project));
        let stub = stub.map(|s| s.view());
        let repo = self
            .projects
            .iter()
            .find(|p| p.id == project && !p.github_repo.is_empty())
            .or(stub.as_ref());
        let mut hello = json!({
            "type": "hello",
            "agentVersion": truncate_utf16(&self.version, 50),
            "os": platform(),
            "machine": truncate_utf16(&self.machine, 200),
            // The TypeScript agent lists `chat_context` (its `ask` takes `context`) and `peer_code`; this coding agent's `ask` is the Chat Agent's and it has no peer code (agent-settings.md section 2.1). `viewer_age`: its `drive_start` takes a child's age (direct-drive.md section 8).
            "capabilities": [crate::expert::viewer::VIEWER_AGE_CAPABILITY],
            "policy": {},
            "project": repo.map(|p| self.hello_project(p, cloud)),
            "tags": self.tags.get(),
        });
        if let Some(r) = self.settings.releases(project) {
            hello["policy"] = json!({ "releases": r.on });
        }
        if let Some(computer) = self.settings.computer(project) {
            hello["computer"] = computer;
        }
        if let Some(checks) = self.checks.latest() {
            hello["checks"] = checks.to_json();
        }
        // Sent even when empty, so the page knows this agent installs (setup-in-app.md section 5.4).
        if let Some(setup) = &self.setup {
            hello["setup"] = setup.activity();
        }
        hello
    }

    /// The project a `hello` reports (`helloProject` in the TypeScript agent): its repo and backlog, where its code
    /// lives, and its organisation when known: its slug, which is the same on every cloud (the store record's, else the
    /// own cloud's for config.json's id, else the one config.json kept), and for the agent's own cloud alone its id there
    /// too, for a hub that still reads only the id (`StoreOrganisations::naming`), so the hub attaches it there and not in
    /// the person's oldest organisation. None sent while unknown; the hello goes again once it is.
    fn hello_project(&self, p: &ProjectView, cloud: &str) -> Value {
        let mut project = json!({
            "githubRepo": p.github_repo,
            "codeHost": p.code_host,
            "codeHostRef": p.code_host_ref,
        });
        // A stub has no checkout, so no backlog file: none is said rather than an empty one.
        if !p.backlog_path.is_empty() {
            project["backlogPath"] = json!(p.backlog_path);
        }
        let named = self.item_commands.organisations.naming(
            &p.id,
            cloud,
            crate::store_organisation::Configured {
                id: p.organisation_id,
                slug: p.organisation_slug.as_deref(),
            },
        );
        if let Some(slug) = named.slug {
            project["organisationSlug"] = json!(slug);
        }
        if let Some(id) = named.own_id {
            project["organisationId"] = json!(id);
        }
        project
    }

    /// The engines and models an expert session can start on here (expert-chat.md, "Choosing the engine and
    /// model"); `None` until the setup checks have run.
    pub fn expert_engines(&self) -> Option<Vec<crate::expert::engines::ExpertEngine>> {
        self.checks.latest().map(|c| crate::expert::engines::here(&c))
    }

    /// The project's snapshot (cloud.md section 5.2): every list the hub needs. Most are still
    /// empty, since this agent runs no work yet, and an orchestrator that says so.
    pub fn snapshot(&self, project: &str, data_dir: &Path) -> Value {
        let orchestrator = self.orchestrator_block(project);
        let mut state = json!({
                "orchestrator": orchestrator,
                "usage": {},
                "milestones": [],
                "items": [],
                "sessions": [],
                "lanes": self.lanes_list(project),
                "mainPlaying": crate::play::running(project),
                "drafts": [],
                "asks": [],
        });
        if let Some(lane) = self.loop_state(project).and_then(|s| s.added_lane) {
            state["addedLane"] = json!(lane);
        }
        if let Some(engines) = self.expert_engines() {
            state["expertEngines"] = crate::expert::engines::to_json(&engines);
        }
        // A Direct Drive session can run in the source root here ("No session"): the site offers it only on this word, since an
        // agent that doesn't know `place` would run a session that merges by itself.
        let has_root = (self.projects.iter()).any(|p| p.id == project && p.repo_path.is_dir());
        if has_root && self.item_commands.takes_drives() {
            state["driveSourceRoot"] = json!(true);
        }
        if let Some(item) = self
            .loop_state(project)
            .and_then(|s| s.projects.get(project)?.playing_item.clone())
        {
            state["playingItem"] = json!(item);
        }
        // The hub finds the project's backlog in the store by this (storeKeyOf): without it every store command from
        // the site is refused with "Reading the shared backlog".
        if let Some(id) = self.loop_state(project).and_then(|s| s.projects.get(project)?.repo_id) {
            state["repoId"] = json!(id);
        }
        if let Some((items, milestones)) = self.items_block(project) {
            state["items"] = items;
            state["milestones"] = milestones;
        }
        // Each expert session whose turn runs, so the site watches it and its steps stream (expert-chat.md, "Live steps").
        state["sessions"] = json!(self.running_sessions(project));
        // The sessions that ended, for the Agents page's timeline and Spend by Hour (agents-timeline.md): each one's cost goes to the
        // hour it ended in, once by its id.
        let history = self.live.sessions().history(project);
        if !history.is_empty() {
            state["sessionHistory"] = Value::Array(
                history
                    .iter()
                    .map(super::orchestrator::live::sessions::EndedSession::to_json)
                    .collect(),
            );
        }
        if let Some(window) = self.usage_block(project, data_dir) {
            state["usage"] = window;
        }
        if let Some(cursor) = self.cursor_usage() {
            state["usage"]["cursor"] = cursor;
        }
        if let Some(waiting) = self.commands_waiting_json(project) {
            state["commandsWaiting"] = waiting;
        }
        if let Some(phone) = self
            .projects
            .iter()
            .find(|p| p.id == project)
            .and_then(|p| crate::phone_run::view_json(&self.item_commands.allowed_view(p), data_dir))
        {
            state["phone"] = phone;
        }
        json!({ "type": "snapshot", "state": state })
    }

    /// The snapshot's `commandsWaiting`: the version of a shared project's commands that waits for the owner's
    /// approval, with the text to show. The values are never sent.
    pub fn commands_waiting_json(&self, project: &str) -> Option<Value> {
        let w = self.item_commands.gates().waiting(project)?;
        let mut out = json!({ "version": w.version, "text": w.text, "by": w.by });
        // Guarded auto's reason it didn't approve (auto-projects.md section 5.2), shown where the waiting version is.
        if let Some(why) = w.why {
            out["why"] = json!(why);
        }
        Some(out)
    }

    /// The snapshot's `sessions`: the rows of the expert sessions with a turn running. No other session is listed yet.
    fn running_sessions(&self, project: &str) -> Vec<Value> {
        (self
            .loop_state(project)
            .and_then(|s| s.projects.get(project).map(|p| p.items.clone())))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| i.session)
        .collect()
    }

    /// The snapshot's `items` and `milestones` (09.2): the items this agent holds a
    /// lease on, and the Chores milestone when one is a chore.
    fn items_block(&self, project: &str) -> Option<(Value, Value)> {
        let held = self
            .loop_state(project)
            .and_then(|s| s.projects.get(project).map(|p| p.items.clone()))
            .unwrap_or_default();
        let items: Vec<Value> = held
            .iter()
            .map(|i| {
                let mut item = json!({
                    "id": i.id, "title": i.title, "state": i.state, "branch": i.branch,
                    "attempt": i.attempt, "chore": i.chore,
                });
                if let Some(lane) = i.lane {
                    item["lane"] = json!(lane);
                }
                if let Some(pr) = &i.pr_url {
                    item["prUrl"] = json!(pr);
                }
                if let Some(expert) = &i.expert {
                    item["expert"] = expert.clone();
                }
                item
            })
            .collect();
        let milestones = if held.iter().any(|i| i.chore) {
            json!([{ "id": "chores", "title": "Chores" }])
        } else {
            json!([])
        };
        Some((json!(items), milestones))
    }

    /// The snapshot's lanes (pageView.ts): each of the computer's lanes with its disk use, none holding work yet.
    fn lanes_list(&self, project: &str) -> Vec<Value> {
        // With `snapshot-reporting` On a lane shows the item it holds, and a lane held past `lanes` (lowered since)
        // stays listed until it finishes (pageView.ts).
        let held = self
            .loop_state(project)
            .and_then(|s| s.projects.get(project).map(|p| p.held.clone()))
            .unwrap_or_default();
        let top = held.iter().map(|h| h.lane).max().unwrap_or(0).max(self.lanes);
        (1..=top)
            .filter(|k| *k <= self.lanes || held.iter().any(|h| h.lane == *k))
            .map(|k| {
                let mut lane = json!({ "k": k, "diskGb": self.lane_sizes.gb(project, k), "playing": false });
                if let Some(h) = held.iter().find(|h| h.lane == k) {
                    lane["itemId"] = json!(h.item_id);
                    lane["playing"] = json!(h.playing);
                    if let Some(branch) = &h.branch {
                        lane["branch"] = json!(branch);
                    }
                }
                if Some(k) == self.chore_lane {
                    lane["note"] = json!(CHORE_LANE_NOTE);
                }
                lane
            })
            .collect()
    }
}

/// The chore lane's note in the lanes list (pageView.ts).
pub const CHORE_LANE_NOTE: &str = "chore lane: playtest fixes first, then roadmap items, then chores";

/// Why a project's orchestrator reads as paused.
pub const NO_WORK_YET: &str = "This computer's agent doesn't run work yet.";

/// `process.platform`'s name for this OS, as the hub keeps it.
fn platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

#[cfg(test)]
mod hub_tests;
#[cfg(test)]
mod tests;
