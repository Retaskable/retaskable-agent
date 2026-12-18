//! The approval gate's wiring (agent/08-http-api.md): one [`CommandAllowing`] per
//! project, shared by the loop that reads the store's settings and by everything that runs a project command, which
//! gets its `ProjectConfig` through [`CommandGates::config`] (or [`CommandGates::view`] for the connector's
//! `ProjectView`).
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};

use crate::allowed_commands::{
    AllowedCommands, CommandAllowing, Moved, SettingsChange, StoreRecord, Waiting, allowed_commands_file, commands_of,
    with_allowed,
};
use crate::backlog::settings::StoreSettings;
use crate::config::ProjectConfig;
use crate::view::ProjectView;

#[derive(Debug)]
struct Gate {
    allowing: CommandAllowing,
    /// Whether the store has settings for the project. Until the first read it is assumed: fail closed.
    has_record: bool,
    /// The store's `deploy` (branches, URLs, version paths), laid under the allowed commands: a project added with only
    /// `mergesTo` in config.json still has its production branch, so its approved rollout runs.
    deploy: Option<Value>,
    /// Guarded auto's reason a version stays waiting: the version it was said for, and the words.
    why: Option<(u64, String)>,
    /// The waiting version Guarded auto has judged or is judging, so the loop's next pass doesn't ask again.
    judged: Option<u64>,
}

/// Whether a project's rollout commands run unasked: Allowed to release resolves on for it and the hub has said the
/// owner's role (`HelloSettings::rollout_unasked`, TypeScript's `Pool.releasesOn`).
type Releases = Arc<dyn Fn(&str) -> bool + Send + Sync>;

#[derive(Clone, Default)]
pub struct CommandGates(
    Arc<Mutex<HashMap<String, Gate>>>,
    Arc<tokio::sync::watch::Sender<u64>>,
    Arc<std::sync::OnceLock<Releases>>,
    /// The computer's trust level (`trust`).
    crate::trust::LiveTrust,
    /// Guarded auto's judge (`auto`).
    Arc<std::sync::OnceLock<auto::Auto>>,
);

impl std::fmt::Debug for CommandGates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CommandGates(..)")
    }
}

/// The command fields of `cfg`, as the store's settings values spell them.
fn command_values(cfg: &ProjectConfig) -> Value {
    let mut out = json!({
        "checks": cfg.checks,
        "playCommand": cfg.play_command,
        "phone": cfg.phone,
        "engines": cfg.engines,
    });
    if let Some(staging) = &cfg.deploy.staging {
        out["deploy"] = json!({ "staging": { "smoke": staging.smoke } });
    }
    out
}

fn record_of(s: &StoreSettings) -> StoreRecord {
    StoreRecord {
        commands_version: s.commands_version,
        values: s.values.clone(),
        updated_by: s.updated_by.clone(),
        history: (s.history.iter())
            .map(|c| SettingsChange {
                by: c.by.clone(),
                fields: c.fields.iter().map(|f| f.field.clone()).collect(),
            })
            .collect(),
    }
}

impl CommandGates {
    /// Subscribes to changes in what waits, in any project (a version starts waiting, is replaced or is approved).
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.1.subscribe()
    }

    /// Set once at start: says whether a project's rollout commands run without Approve. Until set, none do.
    pub fn set_releases(&self, releases: impl Fn(&str) -> bool + Send + Sync + 'static) {
        let _ = self.2.set(Arc::new(releases));
    }

    fn moved(&self, moved: Moved) -> Moved {
        if moved.waiting {
            self.1.send_modify(|n| *n += 1);
        }
        moved
    }

    /// What waits for `project`'s owner to approve, for the snapshot.
    pub fn waiting(&self, project: &str) -> Option<Waiting> {
        let gates = self.lock();
        let g = gates.get(project)?;
        let mut waiting = g.allowing.waiting()?;
        waiting.why = g
            .why
            .as_ref()
            .filter(|(v, _)| *v == waiting.version)
            .map(|(_, w)| w.clone());
        Some(waiting)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Gate>> {
        crate::sync::lock(&self.0)
    }

    /// Loads `project`'s allowed commands from `allowed-commands.json` (once).
    pub fn open(&self, data_dir: &Path, project: &str) {
        self.lock().entry(project.to_string()).or_insert_with(|| Gate {
            allowing: CommandAllowing::new(allowed_commands_file(data_dir, project)),
            has_record: true,
            deploy: None,
            why: None,
            judged: None,
        });
    }

    /// For a test: `project`'s gate open with nothing in the store, so config.json's commands run as written.
    #[cfg(test)]
    pub fn open_unrecorded(&self, project: &str) {
        let file = std::env::temp_dir().join(format!("retaskable-unrecorded-{project}.json"));
        let allowing = CommandAllowing::new(file);
        self.lock().insert(
            project.to_string(),
            Gate {
                allowing,
                has_record: false,
                deploy: None,
                why: None,
                judged: None,
            },
        );
    }

    /// What `cfg` is with the allowed commands over it. A project the loop never opened has nothing allowed.
    pub fn config(&self, project: &str, cfg: &ProjectConfig) -> ProjectConfig {
        match self.lock().get(project) {
            Some(g) => {
                let mut cfg = cfg.clone();
                if let Some(deploy) = &g.deploy {
                    cfg.deploy = cfg.deploy.with_store(deploy);
                }
                with_allowed(&cfg, g.allowing.allowed.as_ref(), g.has_record)
            }
            None => with_allowed(cfg, None, true),
        }
    }

    /// A successful `settings_get` of `project` (`None`: no settings yet) against config.json's `file`.
    pub fn consider(
        &self,
        project: &str,
        settings: Option<&StoreSettings>,
        file: &ProjectConfig,
    ) -> anyhow::Result<Moved> {
        let moved = self.consider_locked(project, settings, file)?;
        Ok(self.moved(moved))
    }

    fn consider_locked(
        &self,
        project: &str,
        settings: Option<&StoreSettings>,
        file: &ProjectConfig,
    ) -> anyhow::Result<Moved> {
        let mut gates = self.lock();
        let Some(g) = gates.get_mut(project) else {
            return Ok(Moved::default());
        };
        g.has_record = settings.is_some();
        g.deploy = settings.and_then(|s| s.values.get("deploy").filter(|d| d.is_object()).cloned());
        let running_cfg = with_allowed(file, g.allowing.allowed.as_ref(), g.has_record);
        let mut running = commands_of(&command_values(&running_cfg));
        // Fields the config has no place for (notes, the CI command, rollout) run as last allowed.
        if let Some(a) = &g.allowing.allowed {
            for (k, v) in &a.values {
                running.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        let record = settings.map(record_of);
        let releases = self.2.get().is_some_and(|f| f(project));
        g.allowing
            .consider(record.as_ref(), &running, &commands_of(&command_values(file)), releases)
    }

    /// `approve_commands`: runs the waiting `version`'s commands from now on.
    pub fn approve(&self, project: &str, version: u64) -> Result<Moved, String> {
        let moved = match self.lock().get_mut(project) {
            Some(g) => g.allowing.approve(version),
            None => Err(crate::allowed_commands::NOT_WAITING.to_string()),
        }?;
        Ok(self.moved(moved))
    }

    /// The allowed commands as saved, for a test or the snapshot.
    pub fn allowed(&self, project: &str) -> Option<AllowedCommands> {
        self.lock().get(project)?.allowing.allowed.clone()
    }

    /// `view` with its play command as allowed.
    pub fn view(&self, project: &ProjectView) -> ProjectView {
        let cfg = ProjectConfig {
            play_command: project.play_command.clone(),
            phone: project.phone.clone(),
            ..ProjectConfig::default()
        };
        let cfg = self.config(&project.id, &cfg);
        ProjectView {
            play_command: cfg.play_command,
            phone: cfg.phone,
            ..project.clone()
        }
    }
}

mod auto;
#[cfg(test)]
mod auto_tests;
#[cfg(test)]
mod tests;
