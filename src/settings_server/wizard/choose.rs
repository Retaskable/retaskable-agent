//! The wizard's first step, **What this computer does** (docs/specs/setup-wizard.md section 3.4, step 1): the engine and
//! models it runs on, and which work it takes. `POST /api/wizard/choose` saves only settings the page already has
//! (`engine`, `models`, `expertOnly`, `noExperts`, `expertCi`, `ciSlots`), each checked before any is written.
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};

use super::routes::{answer, may_change};
use super::steps::{Facts, Step};
use super::{fresh, keep};
use crate::config::{self, Engine};
use crate::page_host::{ProgramUpdate, bad_request, internal_error};
use crate::settings_server::SettingsServer;
use crate::settings_server::save::{SettingsUpdate, TierModelsUpdate, save_error_response};
use crate::settings_server::status::engine_name;
use crate::tier_models;

/// An engine as this computer has it: ready, or what to do about it, and the models it lists itself.
#[derive(Clone, Debug, PartialEq)]
pub struct EngineFound {
    pub engine: Engine,
    pub ready: Result<(), String>,
    pub models: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ChoiceFacts {
    /// Somebody chose: an engine is set, or this computer already has a project (one set up before this step existed).
    pub made: bool,
    pub engine: Engine,
    /// Smart, Fast and Cheap as set; empty is the engine's own default.
    pub models: [String; 3],
    pub found: Vec<EngineFound>,
    pub drive: bool,
    pub backlog: bool,
    pub ci: bool,
    /// The running agent still uses another engine or other models: they are read once, at start.
    pub restart: bool,
}

impl ChoiceFacts {
    /// Whether the chosen engine can run here, or why not.
    pub fn engine_ready(&self) -> Result<(), String> {
        (self.found.iter().find(|f| f.engine == self.engine)).map_or_else(
            || Err(format!("Couldn't check {}.", engine_name(self.engine))),
            |f| f.ready.clone(),
        )
    }

    fn does(&self) -> String {
        let on: Vec<&str> = [
            (self.drive, "Direct Drive"),
            (self.backlog, "the backlog"),
            (self.ci, "CI"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        on.join(", ")
    }
}

pub(super) fn step(f: &Facts) -> Step {
    let c = &f.choice;
    let data = json!({
        "engine": c.engine.to_string(),
        "models": { "smart": c.models[0], "fast": c.models[1], "cheap": c.models[2] },
        "engines": c.found.iter().map(|e| json!({
            "id": e.engine.to_string(), "name": engine_name(e.engine), "ready": e.ready.is_ok(),
            "why": e.ready.as_ref().err(), "models": e.models, "defaults": tier_models::defaults(e.engine),
        })).collect::<Vec<_>>(),
        "drive": c.drive, "backlog": c.backlog, "ci": c.ci, "restart": c.restart,
    });
    let step = Step::new("choose", "What this computer does").data(data);
    if !c.made {
        return step.needs("Choose what runs the work and what this computer should do. You can change it later.");
    }
    let name = engine_name(c.engine);
    let restart = if c.restart {
        format!(" Restart Retaskable to start using {name} and its models.")
    } else {
        String::new()
    };
    step.done(format!("Runs on {name}. Does: {}.{restart}", c.does()))
        .summary(format!("{name}: {}", c.does()))
}

impl SettingsServer {
    pub(super) async fn choice_facts(&self, has_projects: bool, force: bool) -> ChoiceFacts {
        let found = match (!force).then(|| fresh(&self.wizard.engines, "")).flatten() {
            Some(found) => found,
            None => {
                let found = self.probes().engines().await;
                keep(&self.wizard.engines, "", found.clone());
                found
            }
        };
        let cfg = config::load(&self.dir).unwrap_or_default();
        let set = config::engine_choice(&cfg, &self.env).default;
        let engine = set.unwrap_or(Engine::Claude);
        let tiers = config::tier_models(&cfg, &self.env);
        let restart = tier_models::chosen().is_some_and(|(e, m)| (*e, m) != (engine, &tiers));
        ChoiceFacts {
            made: set.is_some() || has_projects,
            engine,
            models: [tiers.top, tiers.implementer, tiers.scout].map(Option::unwrap_or_default),
            found,
            drive: !config::no_experts(&cfg, &self.env),
            backlog: !config::expert_only(&cfg, &self.env),
            ci: !self.ci_off(&cfg),
            restart,
        }
    }

    /// Whether CI is off here. In Docker the runner is a container of its own with its own slots; installed beside this
    /// program, it is started by it and follows this computer's CI slots too.
    pub(super) fn ci_off(&self, cfg: &config::ConfigFile) -> bool {
        let own = crate::program_settings::ci::read(&crate::paths::ci_dir(&self.dir)).is_ok_and(|f| f.slots == Some(0));
        own || (!crate::page_host::docker_trust::enabled(&self.env) && config::ci_slots(cfg, &self.env) == 0)
    }

    /// The runner's own slots: 0, or back to the default. A runner that never ran here
    /// doesn't refuse it, so CI can be turned off (and setup finished) on a computer without one.
    pub(super) fn save_runner_slots(&self, off: bool) -> Result<(), Box<Response>> {
        let folder = crate::paths::ci_dir(&self.dir);
        let saved = crate::program_settings::ci::read(&folder).ok().and_then(|f| f.slots);
        if (saved == Some(0)) == off {
            return Ok(());
        }
        let slots = if off { json!(0) } else { Value::Null };
        let now = (self.now)().saturating_mul(1000);
        if crate::program_status::state_in(&folder, now) == crate::program_status::State::NotInstalled {
            // Beside this program the computer's own CI slots decide, and a folder made here would read as a runner that stopped.
            if !crate::page_host::docker_trust::enabled(&self.env) {
                return Ok(());
            }
            let fields = [("slots".to_string(), slots)].into_iter().collect();
            return crate::program_settings::ci::apply(&folder, &crate::env::Env::empty(), &fields)
                .map_err(|r| Box::new(bad_request(&r.0)));
        }
        let mut update = ProgramUpdate::default();
        update.settings.insert("slots".to_string(), slots);
        self.save_program("ci-runner", &update, true)
    }

    /// This computer's part of turning CI on or off: its slots, and CI beside "Expert sessions only" when that is on.
    /// Only what changes is sent, so a setting a variable holds is refused only when it would change.
    pub(super) fn ci_update(&self, on: bool, expert_only: bool, cfg: &config::ConfigFile) -> SettingsUpdate {
        let slots = config::ci_slots_set(cfg, &self.env);
        SettingsUpdate {
            ci_slots: match (on, slots) {
                (true, 0) => Some(1),
                (false, n) if n > 0 => Some(0),
                _ => None,
            },
            expert_ci: (on && expert_only).then_some(true),
            ..SettingsUpdate::default()
        }
    }

    /// Checks and writes a wizard save, then tells the running agent to read its settings again.
    pub(super) fn save_choice(&self, update: &SettingsUpdate) -> Result<(), Box<Response>> {
        self.saver()
            .apply(update)
            .map_err(|e| Box::new(save_error_response(e)))?;
        if let Some(signal) = self.saved.get() {
            signal.fire();
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChooseBody {
    engine: String,
    #[serde(default)]
    models: TierModelsUpdate,
    drive: bool,
    backlog: bool,
    ci: bool,
}

pub(in crate::settings_server) async fn post_choose(
    State(settings): State<Arc<SettingsServer>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Err(r) = may_change(&settings, &peer, &headers) {
        return *r;
    }
    let Ok(want) = serde_json::from_slice::<ChooseBody>(&body) else {
        return bad_request("No JSON body with an engine, models, drive, backlog and ci.");
    };
    if !want.drive && !want.backlog {
        return bad_request("Choose Direct Drive, the backlog or both: with neither, this computer has no work to do.");
    }
    let cfg = match config::load(&settings.dir) {
        Ok(cfg) => cfg,
        Err(e) => return internal_error(&format!("config.json can't be read: {e:#}")),
    };
    let env = &settings.env;
    let expert_only = !want.backlog;
    let differs = |now: bool, to: bool| (now != to).then_some(to);
    let engine_env = env.get("RETASKABLE_ENGINE").or_else(|| env.get("RETASKABLE_ENGINES"));
    let engine_now = config::engine_choice(&cfg, env).default.map(|e| e.to_string());
    let update = SettingsUpdate {
        // Set by a variable and left as it is: nothing to save.
        engine: (engine_env.is_none() || engine_now.as_deref() != Some(want.engine.as_str())).then_some(want.engine),
        models: env.get("RETASKABLE_CURSOR_MODELS").is_none().then_some(want.models),
        expert_only: differs(config::expert_only(&cfg, env), expert_only),
        no_experts: differs(config::no_experts_set(&cfg, env), !want.drive),
        ..settings.ci_update(want.ci, expert_only, &cfg)
    };
    if let Err(r) = settings
        .save_choice(&update)
        .and_then(|()| settings.save_runner_slots(!want.ci))
    {
        return *r;
    }
    answer(&settings, "choose").await
}
