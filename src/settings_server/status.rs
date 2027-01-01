//! The settings page's Now tab (agent-settings.md section 4.5): `GET /api/settings/status`, a
//! read-only snapshot of the computer's lanes and engines, ported from `agent/src/computerStatus.ts`
//! and `shared/computerStatus.ts`. Names and numbers only. An engine's limit is "Not reported".
//! Behind the `live-sessions-reporting` flag, each lane shows the session on it from the live
//! registry (`orchestrator::live::sessions`), the `sessions` list holds every session with no lane,
//! and lanes busy counts lanes with a session; Off, lanes the orchestrator loop holds
//! (`orchestrator::live`) show busy, a project's spec draft is the one lane-less row, and the rest
//! are free. A session row holds names and times, never a prompt or transcript. The shape is the same as the TypeScript
//! agent's so the page reads either, plus an `orchestrator` block for the loop's mode and decisions.
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::Result;
use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use super::SettingsServer;

use crate::config::{self, CursorModels, Engine, EngineChoiceConfig};
use crate::engines::choose::{self, Role};
use crate::orchestrator::driver::OrchestratorMode;
use crate::orchestrator::live::sessions::SessionRow as SessionRowLive;
use crate::orchestrator::live::{LiveHandle, LiveState};
use crate::setup_check::{SetupCheck, SetupChecks};
use crate::store::MachineStore;
use crate::view::AgentView;

/// What the status is built from beyond the config files: the agent's own view of itself, when it
/// started, and the latest setup checks (none until the first run finishes).
pub struct StatusSource {
    pub view: AgentView,
    pub started: Instant,
    pub checks: Arc<Mutex<Option<SetupChecks>>>,
    /// What the orchestrator loop is doing; off and empty when it isn't running.
    pub live: LiveHandle,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Header {
    pub name: String,
    pub state: &'static str,
    pub state_text: &'static str,
    pub version: String,
    pub uptime_sec: u64,
    pub projects: usize,
    pub lanes_busy: usize,
    pub lanes_total: usize,
    /// How many projects this computer may release (release-allowed-switch.md section 3.3).
    pub releases_on: usize,
    /// Why it may not release the others, one line each (section 3.2).
    pub releases_off: Vec<String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Alert {
    pub tone: &'static str,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Lane {
    pub k: u32,
    pub engine: String,
    pub own: bool,
    pub state: &'static str,
    pub state_text: &'static str,
    pub note: String,
    /// The session on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionRow>,
}

/// A running session with no lane (or, on a lane, the session on it).
#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionRow {
    pub id: String,
    pub project: String,
    pub title: String,
    /// What the session does, and on what.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_sec: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quiet_sec: Option<u64>,
}

impl SessionRow {
    fn live(r: &SessionRowLive) -> Self {
        let i = &r.info;
        Self {
            id: i.item_id.clone(),
            project: i.project.clone(),
            title: i.title.clone().unwrap_or_else(|| i.item_id.clone()),
            role: Some(format!("{:?}", i.role).to_lowercase()),
            engine: Some(i.engine.to_string()),
            model: Some(i.model.clone()),
            run_sec: Some(r.started.elapsed().as_secs()),
            quiet_sec: Some(r.last_output.elapsed().as_secs()),
        }
    }
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Limit {
    pub used_pct: Option<u32>,
    pub label: &'static str,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EngineRow {
    pub id: String,
    pub name: &'static str,
    pub in_use: bool,
    pub found: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Claude Code only: `Some(None)` when it couldn't be told.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<Option<bool>>,
    pub state: &'static str,
    pub state_text: &'static str,
    pub used_for: Vec<String>,
    /// Every kind of work runs on it (the Now tab says "Used for everything").
    pub used_for_all: bool,
    /// What each tier runs on under this company: "Smart: opus, Fast: sonnet, Cheap: haiku".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tiers: Option<String>,
    pub running: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<Limit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub today_tokens: Option<u64>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct ComputerStatus {
    pub header: Header,
    pub alerts: Vec<Alert>,
    pub lanes: Vec<Lane>,
    /// Sessions that hold no lane: every one with live sessions on, else a project's spec draft.
    pub sessions: Vec<SessionRow>,
    pub engines: Vec<EngineRow>,
    pub orchestrator: Orchestrator,
}

/// The orchestrator loop as the page shows it: a note for the whole computer and a line per project.
#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Orchestrator {
    pub mode: &'static str,
    /// Quiet when off; says plainly that nothing is claimed when dry.
    pub note: String,
    pub projects: Vec<OrchestratorProject>,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OrchestratorProject {
    pub project: String,
    pub paused: bool,
    pub last_tick: Option<String>,
    pub decision: Option<String>,
    /// "Chores today: 2 of 3", once the store has answered a count.
    pub chores: Option<String>,
    /// What the idle baseline last found on the base branch, when it matters.
    pub fix_main: Option<String>,
    /// Why the last main sync didn't start, when it didn't.
    pub sync_main: Option<String>,
    /// The last vet run, "12 suggestions: 2 ideas, 1 duplicate, 9 binned"; absent before a run.
    pub vet: Option<String>,
}

/// The store's vet summary as one line; zero counts are left out.
fn vet_line(v: &crate::backlog::shown::VetView) -> String {
    let total = v.ideas + v.duplicates + v.binned + v.asked;
    let parts: Vec<String> = [
        (v.ideas, "idea", "ideas"),
        (v.duplicates, "duplicate", "duplicates"),
        (v.binned, "binned", "binned"),
        (v.asked, "asked", "asked"),
        (v.left, "left", "left"),
    ]
    .iter()
    .filter(|(n, ..)| *n > 0)
    .map(|(n, one, many)| format!("{n} {}", if *n == 1 { one } else { many }))
    .collect();
    format!(
        "{total} suggestion{}: {}",
        if total == 1 { "" } else { "s" },
        parts.join(", ")
    )
}

fn orchestrator_note(live: &LiveState) -> String {
    match live.mode {
        OrchestratorMode::Off => "Orchestrator off".into(),
        OrchestratorMode::Dry => "Orchestrator running dry: it reads the backlog and claims nothing".into(),
        OrchestratorMode::Claim => "Orchestrator running dry (claim isn't built yet): it claims nothing".into(),
        OrchestratorMode::Runs if live.run_kinds.is_empty() => {
            "Orchestrator running on runs: it can take no kinds of run yet, so it takes nothing".into()
        }
        OrchestratorMode::Runs => format!(
            "Orchestrator running on runs: it can take {} runs",
            live.run_kinds.join(", ")
        ),
    }
}

/// `2026-10-29T14:03:05Z` as `2026-10-29 14:03 UTC`; anything else as it came.
fn friendly_time(iso: &str) -> String {
    match (iso.get(..10), iso.get(11..16)) {
        (Some(day), Some(hm)) if iso.len() > 16 => format!("{day} {hm} UTC"),
        _ => iso.to_string(),
    }
}

/// Every engine row, in the order the page lists them.
const ENGINES: [Engine; 6] = [
    Engine::Claude,
    Engine::Cursor,
    Engine::Pi,
    Engine::Codex,
    Engine::OpenCode,
    Engine::SmartCoder,
];

pub(super) fn engine_name(e: Engine) -> &'static str {
    match e {
        Engine::Claude => "Claude Code",
        Engine::Cursor => "Cursor",
        Engine::Pi => "pi",
        Engine::Codex => "Codex",
        Engine::OpenCode => "OpenCode",
        Engine::SmartCoder => "smart-coder",
    }
}

/// "Smart: opus, Fast: sonnet, Cheap: haiku": the model each tier runs on under `engine`; an empty one is the program's own.
fn tiers_text(engine: Engine, models: &CursorModels) -> String {
    use crate::tier_models::{Tier, model_for};
    [("Smart", Tier::Smart), ("Fast", Tier::Fast), ("Cheap", Tier::Cheap)]
        .iter()
        .map(|(name, tier)| {
            let model = model_for(engine, models, *tier);
            format!("{name}: {}", if model.is_empty() { "its own default" } else { &model })
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn group_word(group: &str) -> &'static str {
    match group {
        "planner" => "Planning",
        "implementer" => "Building",
        "review" => "Review",
        "drafter" => "Drafting specs",
        "chat" => "Chat",
        _ => "Writing",
    }
}

/// What the status reads from the config, apart from the agent's live view.
pub struct Settled {
    pub choice: EngineChoiceConfig,
    pub lanes: u32,
    /// The model each tier runs on (`config::tier_models`).
    pub models: CursorModels,
    pub codex_tokens: Option<u64>,
    pub cursor_tokens: Option<u64>,
}

/// `computerStatus`: builds the snapshot. Pure, so it's tested without a server.
pub fn build(
    settled: &Settled,
    source: &StatusSource,
    checks: Option<&SetupChecks>,
    live: &LiveState,
) -> ComputerStatus {
    let view = &source.view;
    let choice = &settled.choice;
    let mut lanes: Vec<Lane> = (1..=settled.lanes)
        .map(|k| {
            let engine = choose::engine_for(choice, None, Role::Implementer, Some(k));
            let note = if view.chore_lane == Some(k) {
                "chore lane: playtest fixes first, then roadmap items, then chores"
            } else {
                "Nothing on it"
            };
            Lane {
                k,
                engine: engine.to_string(),
                own: choose::lane_engine(choice, k).is_some(),
                state: "free",
                state_text: "Free",
                note: note.to_string(),
                session: None,
            }
        })
        .collect();
    let mut lanes_busy = 0;
    let rows = source.live.sessions().snapshot();
    let mut lane_less = Vec::new();
    for r in &rows {
        let Some(lane) = r.info.lane.and_then(|k| lanes.iter_mut().find(|l| l.k == k)) else {
            lane_less.push(SessionRow::live(r));
            continue;
        };
        lanes_busy += 1;
        lane.state = "busy";
        lane.state_text = "Busy";
        lane.note = format!("Running for {}", r.info.project);
        lane.session = Some(SessionRow::live(r));
    }

    let mut alerts = Vec::new();
    if checks.is_some_and(|c| c.claude_signed_in.ok == Some(false)) {
        alerts.push(Alert {
            tone: "bad",
            title: "Claude Code is signed out".to_string(),
            detail: "Nothing runs on Claude Code until it is signed in again. Run claude auth login on this computer."
                .to_string(),
        });
    }
    for (project, p) in &live.projects {
        if let Some(f) = &p.store_error {
            alerts.push(Alert {
                tone: "warn",
                title: format!(
                    "Can't reach the backlog for {project} since {}",
                    friendly_time(&f.since)
                ),
                detail: format!("{} Nothing is started for it until the backlog answers.", f.message),
            });
        }
    }
    // There is no pause any more (docs/specs/agent/07-orchestrator-loop.md's `[Decided]` note); the only hold left
    // is the loop's own (`Machine::paused`: an expert-only computer, or one still set to the old `local` engine),
    // reported back here through `live.projects[..].paused`.
    for (project, p) in &live.projects {
        if p.paused {
            let title = view
                .projects
                .iter()
                .find(|pr| pr.id == *project)
                .map(|pr| {
                    if pr.github_repo.is_empty() {
                        &pr.id
                    } else {
                        &pr.github_repo
                    }
                })
                .unwrap_or(project);
            alerts.push(Alert {
                tone: "warn",
                title: format!("{title} is paused"),
                detail: "Expert sessions only, or this computer still needs an engine picked for it.".into(),
            });
        }
    }
    // Every configured project, not just the ones with a live entry so far (a stub still being cloned, Part A's
    // auto-started projects among them, has none yet and is not itself a hold on anything).
    let all_paused = !view.projects.is_empty()
        && view
            .projects
            .iter()
            .all(|p| live.projects.get(&p.id).is_some_and(|lp| lp.paused));

    let releases: Vec<_> = view
        .projects
        .iter()
        .filter_map(|p| view.settings.releases(&p.id))
        .collect();
    let engines = ENGINES.iter().map(|&e| engine_row(e, settled, checks)).collect();
    let (state, state_text) = if all_paused {
        ("paused", "Paused")
    } else {
        ("running", "Running")
    };
    ComputerStatus {
        header: Header {
            name: view.machine.clone(),
            state,
            state_text,
            version: view.version.clone(),
            uptime_sec: source.started.elapsed().as_secs(),
            projects: view.projects.len(),
            lanes_busy,
            lanes_total: lanes.len(),
            releases_on: releases.iter().filter(|r| r.on).count(),
            releases_off: releases.iter().filter_map(|r| r.why.clone()).collect(),
        },
        alerts,
        lanes,
        sessions: lane_less,
        engines,
        orchestrator: Orchestrator {
            mode: live.mode.name(),
            note: orchestrator_note(live),
            projects: live
                .projects
                .iter()
                .map(|(project, p)| OrchestratorProject {
                    project: project.clone(),
                    paused: p.paused,
                    last_tick: p.last_tick.clone(),
                    decision: p.decision.clone(),
                    fix_main: p.fix_main.clone(),
                    sync_main: p.sync_main.clone(),
                    vet: p.vet.as_ref().map(vet_line),
                    chores: p.chores.map(|c| format!("Chores today: {} of {}", c.today, c.limit)),
                })
                .collect(),
        },
    }
}

fn engine_row(e: Engine, settled: &Settled, checks: Option<&SetupChecks>) -> EngineRow {
    let (groups, own) = choose::used_for(&settled.choice, None, e, settled.lanes);
    let used_for: Vec<String> = groups
        .iter()
        .map(|g| group_word(g).to_string())
        .chain(own.iter().map(|k| format!("Lane {k}")))
        .collect();
    let in_use = !used_for.is_empty();
    let check: Option<&SetupCheck> = match (e, checks) {
        (Engine::Claude, Some(c)) => Some(&c.claude),
        (Engine::Cursor, Some(c)) => Some(&c.cursor),
        (Engine::Pi, Some(c)) => c.pi.as_ref(),
        (Engine::Codex, Some(c)) => c.codex.as_ref(),
        (Engine::OpenCode, Some(c)) => c.opencode.as_ref(),
        (Engine::SmartCoder, Some(c)) => c.smart_coder.as_ref(),
        _ => None,
    };
    let found = match e {
        Engine::Pi | Engine::Codex | Engine::OpenCode | Engine::SmartCoder => {
            checks.map(|_| check.is_some_and(|c| !c.detail.contains("isn't installed")))
        }
        _ => check.map(|c| c.ok == Some(true) || !c.detail.contains("isn't installed")),
    };
    let signed_in = (e == Engine::Claude).then(|| checks.and_then(|c| c.claude_signed_in.ok));
    let version = check.map(|c| c.detail.clone());
    let (mut state, mut state_text) = ("ok", "Ready");
    if signed_in == Some(Some(false)) {
        (state, state_text) = ("problem", "Signed out");
    } else if found == Some(false) {
        (state, state_text) = if in_use {
            ("problem", "Not installed")
        } else {
            ("off", "Not installed")
        };
    } else if signed_in == Some(Some(true)) {
        state_text = "Signed in";
    } else if matches!(e, Engine::Cursor | Engine::Codex)
        && check.is_some_and(|c| c.ok == Some(false) && c.detail.contains("isn't signed in"))
    {
        (state, state_text) = ("problem", "Not signed in");
    }
    EngineRow {
        id: e.to_string(),
        name: engine_name(e),
        in_use,
        found,
        version,
        signed_in,
        state,
        state_text,
        used_for_all: groups.len() == choose::GROUP_ROLES.len(),
        tiers: Some(tiers_text(e, &settled.models)),
        used_for,
        running: 0,
        limit: Some(Limit {
            used_pct: None,
            label: "Not reported",
        }),
        today_tokens: match e {
            Engine::Codex => settled.codex_tokens,
            Engine::Cursor => settled.cursor_tokens,
            _ => None,
        },
    }
}

/// `GET /api/settings/status`: same sign-in as the settings themselves.
pub(super) async fn get_status(State(settings): State<Arc<SettingsServer>>, headers: HeaderMap) -> Response {
    if settings.authenticate(&headers).is_none() {
        return super::unauthorized("Sign in first.");
    }
    match settings.current_status() {
        Some(Ok(status)) => Json(status).into_response(),
        Some(Err(e)) => super::internal_error(&e.to_string()),
        None => super::internal_error("The agent hasn't finished starting."),
    }
}

impl SettingsServer {
    /// The Now tab's snapshot, from the config on disk now and the agent's live view. `None`
    /// before the agent has given this server one (a test server, or the first moments of a start).
    pub(super) fn current_status(&self) -> Option<Result<ComputerStatus>> {
        let source = self.status.get()?;
        Some((|| {
            let env = &self.env;
            let cfg = config::load(&self.dir)?;
            let machine = MachineStore::load(&self.dir)?;
            let settled = Settled {
                choice: config::engine_choice(&cfg, env),
                lanes: config::lanes(&cfg, env),
                models: config::tier_models(&cfg, env),
                codex_tokens: machine.codex_today_tokens(),
                cursor_tokens: machine.cursor_today_tokens(),
            };
            let checks = source.checks.lock().unwrap().clone();
            Ok(build(&settled, source, checks.as_ref(), &source.live.snapshot()))
        })())
    }

    /// The agent's own view of itself, once handed over (`set_status_source`): what the Projects card's Pause and
    /// Resume change and read.
    pub(crate) fn agent_view(&self) -> Option<&AgentView> {
        self.status.get().map(|s| &s.view)
    }

    /// Hands the server what the Now tab reads beyond the config files. Set once, at start.
    pub fn set_status_source(&self, source: StatusSource) {
        let _ = self.status.set(source);
    }
}

#[cfg(test)]
mod tests;
