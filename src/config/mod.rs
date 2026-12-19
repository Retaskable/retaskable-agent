//! `.retaskable/config.json`, read the same way as the TypeScript agent (Retaskable.com agent/src/config.ts and
//! paths.ts), following docs/specs/agent/10-config-retaskable-config-json.md: the machine's settings at the top
//! and each project's in `projects[]` (version 2), or the whole file read as one project (version 1, no
//! `"version"` key). `engines`, `cursor` and `github` are kept as raw JSON for now: their own specs (engines.md,
//! github-workflow.md) aren't ported to this agent yet. Like the TypeScript agent, nothing here validates a
//! project's fields at parse time — a value missing from a hand-edited or partial file just reads as empty.
//!
//! Split by responsibility: this file reads the whole file and ties its two halves together; `machine` holds
//! the settings shared by every project here (docs/specs/agent-settings.md); `project` holds each project's own.
mod base_branch;
mod concurrency;
mod machine;
mod project;

use crate::env::Env;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

pub use base_branch::{checkout_default_branch, resolve_base_branches};
pub use concurrency::ModelConcurrency;
pub use machine::{
    CloudConfig, CursorModels, DEFAULT_EXPERT_IDLE_MINUTES, DEFAULT_PORT, Engine, EngineChoiceConfig, LaneEngine,
    LocalModelConfig, MachineConfig, ModelsConfig, RoleEngines, ci_slots, collapse_engine_choice, cursor_models,
    engine_choice, expert_only, lanes, local_model, no_experts, no_experts_set, poll_interval_sec, port,
    releases_switch, tier_models, trust,
};
pub(crate) use machine::{
    ci_slots_in_range, parse_engine, poll_interval_in_range, port_in_range, valid_cursor_model_name, valid_local_url,
    valid_model_name,
};
pub use project::{
    CheckConfig, CodeGates, CodeHostConfig, DeployConfig, DeployTarget, LighthouseConfig, OnOff, PhoneConfig, Plans,
    Playtests, ProjectBudget, ProjectConfig, ProjectType, ReleaseConfig, ReviewConfig, RolloutConfig, SandboxMode,
    ScanConfig, SyncMain,
};

/// The settings file: the machine's own settings, shared by every project here, and each project's.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConfigFile {
    pub machine: MachineConfig,
    pub projects: Vec<ProjectConfig>,
}

/// `RETASKABLE_DATA_DIR`, or the working folder's `.retaskable/`, as a checkout of the TypeScript agent uses.
pub fn data_dir(env: &Env) -> PathBuf {
    env.get("RETASKABLE_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(".retaskable"))
}

/// The config file, or the defaults when there's none yet.
pub fn load(dir: &Path) -> Result<ConfigFile> {
    let file = dir.join("config.json");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ConfigFile::default()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    parse(&text).with_context(|| format!("reading {}", file.display()))
}

/// Patches `<dir>/config.json`'s top-level object and writes it back indented, keeping every key
/// `patch` doesn't touch (`projects[]`, unknown fields, ...). When there's no file yet, starts
/// from an empty version 2 file rather than an empty object: an empty object has no `"version"`
/// key, so `parse` would read it back as a version 1 single project with an empty `repoPath`,
/// conjuring a phantom project out of the first setting anyone saves. Used by the settings page's
/// save paths, which change the machine's own settings and a project's `engines.allow`.
pub fn save_machine_settings(dir: &Path, patch: impl FnOnce(&mut Map<String, Value>)) -> Result<()> {
    save_with(dir, RETIRE_PROJECT_LANES.load(Ordering::Relaxed), patch)
}

/// Whether saves drop the projects' retired `lanes` keys: the `machine-settings` flag's answer, set once at
/// startup (Off, today's behaviour, until then).
static RETIRE_PROJECT_LANES: AtomicBool = AtomicBool::new(false);

pub fn set_retiring_project_lanes(on: bool) {
    RETIRE_PROJECT_LANES.store(on, Ordering::Relaxed);
}

fn save_with(dir: &Path, retire: bool, patch: impl FnOnce(&mut Map<String, Value>)) -> Result<()> {
    let file = dir.join("config.json");
    let mut obj = match std::fs::read_to_string(&file) {
        Ok(text) => match serde_json::from_str(&text)? {
            Value::Object(map) => map,
            _ => Map::new(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut obj = Map::new();
            obj.insert("version".to_string(), json!(2));
            obj.insert("projects".to_string(), json!([]));
            obj
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    if retire {
        retire_project_lanes(&mut obj);
    }
    patch(&mut obj);
    crate::fs_util::write_json_atomic(&file, &Value::Object(obj), false)
}

/// agent-settings.md section 3.1 (`retiredKeysNote`): the note logged once on startup when a project still has its
/// own `lanes` or `migrated.lanes`, which are ignored, or `None` when none does.
pub fn retired_keys_note(dir: &Path) -> Option<String> {
    let Value::Object(obj) = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).ok()?).ok()? else {
        return None;
    };
    obj.get("projects")?.as_array()?.iter().any(has_project_lanes).then(|| {
        "A project's `lanes` and `migrated.lanes` are no longer used: the computer has one number of lanes, now \
             kept at the top of config.json. They are dropped the next time settings are saved."
            .to_string()
    })
}

/// Keeps the computer's lanes (the largest the projects had, when the file has none of its own) and drops each
/// project's `lanes` and `migrated.lanes`.
fn retire_project_lanes(obj: &mut Map<String, Value>) {
    let Some(Value::Array(projects)) = obj.get("projects") else {
        return;
    };
    if obj.get("version").and_then(Value::as_u64) != Some(2) {
        return;
    }
    if !obj.contains_key("lanes") {
        let n = fallback_lanes(projects);
        if projects.iter().any(has_project_lanes) {
            obj.insert("lanes".to_string(), json!(n));
        }
    }
    if let Some(Value::Array(projects)) = obj.get_mut("projects") {
        for p in projects.iter_mut().filter_map(Value::as_object_mut) {
            p.remove("lanes");
            if let Some(Value::Object(m)) = p.get_mut("migrated") {
                m.remove("lanes");
            }
        }
    }
}

fn has_project_lanes(p: &Value) -> bool {
    p.get("lanes").is_some() || p.get("migrated").and_then(|m| m.get("lanes")).is_some()
}

/// A version 2 file as it is; a version 1 one (no `"version"` key) as one project, its id made when it has none
/// (agent/10-config-retaskable-config-json.md).
fn parse(text: &str) -> Result<ConfigFile> {
    let raw: Value = serde_json::from_str(text)?;
    let mut machine: MachineConfig = serde_json::from_value(raw.clone())?;
    if raw.get("version").and_then(Value::as_u64) == Some(2) {
        // TypeScript's migrateConfig treats a `projects` that isn't an array as `[]`.
        let projects_raw: Vec<Value> = match raw.get("projects") {
            Some(Value::Array(arr)) => arr.clone(),
            _ => Vec::new(),
        };
        if raw.get("lanes").is_none() {
            machine.lanes = fallback_lanes(&projects_raw);
        }
        let projects = projects_raw
            .into_iter()
            .map(|v| serde_json::from_value(merge_migrated(v)))
            .collect::<std::result::Result<Vec<ProjectConfig>, _>>()?;
        return Ok(ConfigFile { machine, projects });
    }
    let mut project: ProjectConfig = serde_json::from_value(raw)?;
    if project.id.is_none() {
        project.id = Some(project::project_id(&project.repo_path));
    }
    Ok(ConfigFile {
        machine,
        projects: vec![project],
    })
}

/// A version 2 project block whose settings have moved to the shared backlog keeps only the computer's own
/// fields; everything else sits under `migrated` (shared/configTypes.ts `ProjectConfig`). Read it merged, the
/// block's own keys over the migrated ones, as `projectConfig` in agent/src/config.ts does.
fn merge_migrated(mut value: Value) -> Value {
    let Value::Object(obj) = &mut value else {
        return value;
    };
    let Some(Value::Object(migrated)) = obj.remove("migrated") else {
        return value;
    };
    let mut merged = migrated;
    merged.extend(obj.iter().map(|(k, v)| (k.clone(), v.clone())));
    Value::Object(merged)
}

/// agent-settings.md section 3.1 (TypeScript's `projectLanes`): when the top-level `lanes` is missing, the
/// computer's lanes is the largest whole number of 1 or more found in any project's own `lanes` or
/// `migrated.lanes`, and the default only when there is none.
fn fallback_lanes(projects: &[Value]) -> u32 {
    projects
        .iter()
        .flat_map(|p| [p.get("lanes"), p.get("migrated").and_then(|m| m.get("lanes"))])
        .filter_map(|v| v.and_then(Value::as_u64))
        .filter_map(|n| u32::try_from(n).ok())
        .filter(|&n| n >= 1)
        .max()
        .unwrap_or_else(|| MachineConfig::default().lanes)
}

#[cfg(test)]
mod tests {
    use super::project::{Playtests, ProjectType, SandboxMode};
    use super::*;

    #[test]
    fn a_missing_file_is_the_defaults_and_no_projects() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = load(dir.path()).unwrap();
        // No "port" key at all: the file says nothing, so `port()` falls back to the caller's
        // own default rather than a value baked into the file's own defaults.
        assert_eq!(cfg.machine.port, None);
        assert!(cfg.projects.is_empty());
    }

    #[test]
    fn a_version_2_file_reads_the_machine_settings_and_each_project() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{
                "version": 2,
                "port": 4711,
                "lanes": 4,
                "projects": [
                    { "id": "void-miner", "repoPath": "C:/code/void-miner", "githubRepo": "jamez667/void-miner",
                      "backlogPath": "docs/specs/build-order.md", "baseBranch": "main", "worktreesDir": "C:/code/.wt" }
                ]
            }"#,
        )
        .unwrap();
        let cfg = load(dir.path()).unwrap();
        assert_eq!(cfg.machine.port, Some(4711));
        assert_eq!(cfg.machine.lanes, 4);
        assert_eq!(cfg.projects.len(), 1);
        let p = &cfg.projects[0];
        assert_eq!(p.id, Some("void-miner".to_string()));
        assert_eq!(p.repo_path, "C:/code/void-miner");
        assert_eq!(p.project_type, ProjectType::Game);
        assert_eq!(p.sandbox, SandboxMode::Auto);
        assert_eq!(p.playtests, Playtests::AfterMerge);
        assert_eq!(p.max_review_rounds, 3);
        assert_eq!(p.code_gates.max_file_lines, 1000);
    }

    #[test]
    fn a_migrated_project_block_reads_its_settings_from_migrated() {
        // Once a project's settings move to the shared backlog, its `projects[]` block keeps only the
        // computer's own fields; everything else (baseBranch, checks, ...) sits under `migrated`.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{
                "version": 2,
                "projects": [
                    { "id": "x", "repoPath": "C:/code/x",
                      "migrated": { "baseBranch": "main", "checks": [{ "name": "test", "command": "cargo test" }] } }
                ]
            }"#,
        )
        .unwrap();
        let cfg = load(dir.path()).unwrap();
        let p = &cfg.projects[0];
        assert_eq!(p.base_branch, "main");
        assert_eq!(p.checks.len(), 1);
        assert_eq!(p.checks[0].command, "cargo test");
    }

    #[test]
    fn a_project_blocks_own_key_wins_over_its_migrated_one() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{
                "version": 2,
                "projects": [
                    { "id": "x", "repoPath": "C:/code/x", "baseBranch": "develop",
                      "migrated": { "baseBranch": "main" } }
                ]
            }"#,
        )
        .unwrap();
        let cfg = load(dir.path()).unwrap();
        assert_eq!(cfg.projects[0].base_branch, "develop");
    }

    #[test]
    fn the_machines_lanes_falls_back_to_the_largest_a_project_or_its_migrated_block_had() {
        // agent-settings.md section 3.1: no top-level `lanes` means the computer's lanes is the largest
        // whole number of 1 or more found in any project's own `lanes` or `migrated.lanes`.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{
                "version": 2,
                "projects": [
                    { "id": "a", "repoPath": "C:/code/a", "lanes": 3 },
                    { "id": "b", "repoPath": "C:/code/b", "migrated": { "lanes": 5 } }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(load(dir.path()).unwrap().machine.lanes, 5);
    }

    #[test]
    fn project_lanes_are_noted_and_dropped_by_the_next_save_keeping_the_computers() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{"version": 2, "projects": [
                { "id": "a", "repoPath": "C:/code/a", "lanes": 3 },
                { "id": "b", "repoPath": "C:/code/b", "migrated": { "lanes": 5, "port": 1 } }
            ]}"#,
        )
        .unwrap();
        let note = retired_keys_note(dir.path()).unwrap();
        assert!(note.contains("lanes") && note.contains("migrated.lanes"));
        save_with(dir.path(), true, |_| {}).unwrap();
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("config.json")).unwrap()).unwrap();
        assert_eq!(raw["lanes"], 5);
        assert!(raw["projects"][0].get("lanes").is_none());
        assert!(raw["projects"][1]["migrated"].get("lanes").is_none());
        assert_eq!(raw["projects"][1]["migrated"]["port"], 1);
        assert_eq!(load(dir.path()).unwrap().machine.lanes, 5);
        assert!(retired_keys_note(dir.path()).is_none());
    }

    #[test]
    fn with_the_flag_off_a_save_leaves_the_project_lanes_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let text = r#"{"version": 2, "projects": [{ "id": "a", "repoPath": "C:/code/a", "lanes": 3 }]}"#;
        std::fs::write(dir.path().join("config.json"), text).unwrap();
        save_with(dir.path(), false, |_| {}).unwrap();
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("config.json")).unwrap()).unwrap();
        assert_eq!(raw, serde_json::from_str::<Value>(text).unwrap());
    }

    #[test]
    fn a_file_without_project_lanes_gets_no_note_and_its_save_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let text = r#"{"version": 2, "projects": [{ "id": "a", "repoPath": "C:/code/a" }]}"#;
        std::fs::write(dir.path().join("config.json"), text).unwrap();
        assert!(retired_keys_note(dir.path()).is_none());
        save_with(dir.path(), true, |_| {}).unwrap();
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("config.json")).unwrap()).unwrap();
        assert_eq!(raw, serde_json::from_str::<Value>(text).unwrap());
    }

    #[test]
    fn the_machines_lanes_is_the_default_when_no_project_has_one_either() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{"version": 2, "projects": [{ "id": "a", "repoPath": "C:/code/a" }]}"#,
        )
        .unwrap();
        assert_eq!(load(dir.path()).unwrap().machine.lanes, 2);
    }

    #[test]
    fn a_version_2_files_top_level_lanes_is_not_overridden_by_a_projects() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{"version": 2, "lanes": 7, "projects": [{ "id": "a", "repoPath": "C:/code/a", "lanes": 3 }]}"#,
        )
        .unwrap();
        assert_eq!(load(dir.path()).unwrap().machine.lanes, 7);
    }

    #[test]
    fn a_non_array_projects_in_a_version_2_file_reads_as_no_projects() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), r#"{"version": 2, "projects": null}"#).unwrap();
        assert!(load(dir.path()).unwrap().projects.is_empty());
    }

    #[test]
    fn a_version_1_file_is_read_as_one_project_with_an_id_from_its_repo_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{
                "repoPath": "C:/Users/mail/working/Personal/Games/void-miner",
                "projectType": "game",
                "githubRepo": "jamez667/void-miner",
                "backlogPath": "docs/specs/build-order.md",
                "baseBranch": "main",
                "requireCi": false,
                "worktreesDir": "C:/Users/mail/working/Personal/Games/.retaskable-worktrees/void-miner",
                "lanes": 2,
                "concurrency": 1,
                "checks": [{ "name": "test", "command": "cargo test", "blocking": true, "timeoutSec": 1800 }],
                "review": { "maxScoutDiffLines": 2000, "minScoutDiffLines": 1000 },
                "codeGates": { "maxFileLines": 1000, "dupLines": 8, "maxSpecChars": 40000 },
                "sandbox": "auto",
                "playCommand": "cargo run --release -- --play",
                "playtests": "after_merge",
                "chores": "on",
                "syncMain": "off",
                "triage": "on",
                "maxSlicesPerItem": 10,
                "models": { "opusAbovePct": 50, "sonnetAbovePct": 20, "pauseBelowPct": 5 },
                "budget": { "plannerUsd": 1.5, "implementerUsd": 5, "scoutUsd": 0.3, "reviewerUsd": 1.5, "drafterUsd": 2, "askUsd": 0.5, "releaseNotesUsd": 0.5, "dailyUsd": 0 },
                "port": 4700,
                "local": { "enabled": false, "baseUrl": "http://localhost:11436", "model": "" }
            }"#,
        )
        .unwrap();
        let cfg = load(dir.path()).unwrap();
        assert_eq!(cfg.machine.port, Some(4700));
        assert_eq!(cfg.machine.lanes, 2);
        assert_eq!(cfg.machine.concurrency, 1);
        assert_eq!(cfg.projects.len(), 1);
        let p = &cfg.projects[0];
        assert_eq!(p.id, Some("void-miner".to_string()));
        assert_eq!(p.repo_path, "C:/Users/mail/working/Personal/Games/void-miner");
        assert_eq!(p.github_repo, "jamez667/void-miner");
        assert_eq!(p.checks.len(), 1);
        assert_eq!(p.sync_main, SyncMain::Off);
        assert_eq!(ProjectConfig::default().sync_main, SyncMain::Auto);
        assert_eq!(p.checks[0].command, "cargo test");
        // The scout lines are the store's, never the file's.
        assert_eq!(
            p.review.max_scout_diff_lines,
            ProjectConfig::default().review.max_scout_diff_lines
        );
        assert_eq!(p.budget.release_notes_usd, 0.5);
        // dailyUsd is the machine's budget, not kept on the project (MACHINE_KEYS).
        assert_eq!(cfg.machine.budget.daily_usd, 0.0);
    }

    #[test]
    fn a_version_1_file_keeps_an_id_it_already_has() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{"id":"already-named","repoPath":"C:/code/x"}"#,
        )
        .unwrap();
        assert_eq!(
            load(dir.path()).unwrap().projects[0].id,
            Some("already-named".to_string())
        );
    }

    #[test]
    fn optional_fields_take_their_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), r#"{"repoPath":"C:/code/x"}"#).unwrap();
        let cfg = load(dir.path()).unwrap();
        let p = &cfg.projects[0];
        assert_eq!(p.max_conflict_rounds, 5);
        assert_eq!(p.max_check_rounds, 3);
        assert!(!p.require_ci);
        assert!(!p.ci_covers_checks);
        assert_eq!(p.deploy.staging, None);
        assert_eq!(p.phone, None);
    }

    #[test]
    fn an_unknown_engine_in_config_json_does_not_stop_the_agent_starting() {
        // "pi" is a real engine (ENGINE_PICKS in the TypeScript agent, engines.md section 13), and
        // an unrecognised one ("steam") in a role or a lane must not fail the whole load either.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{
                "engineChoice": {
                    "default": "pi",
                    "roles": { "implementer": "steam" },
                    "lanes": ["claude", "steam"]
                }
            }"#,
        )
        .unwrap();
        let cfg = load(dir.path()).unwrap();
        assert_eq!(cfg.machine.engine_choice.default, Some(Engine::Pi));
        assert_eq!(cfg.machine.engine_choice.roles.implementer, None);
        assert!(cfg.machine.engine_choice.lanes.is_empty());
    }

    #[test]
    fn a_broken_file_is_an_error_naming_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), "{").unwrap();
        assert!(format!("{:#}", load(dir.path()).unwrap_err()).contains("config.json"));
    }

    #[test]
    fn saving_into_a_dir_with_no_config_json_yet_writes_a_version_2_file_with_no_projects() {
        let dir = tempfile::tempdir().unwrap();
        save_machine_settings(dir.path(), |obj| {
            obj.insert("port".to_string(), serde_json::json!(4800));
        })
        .unwrap();
        let cfg = load(dir.path()).unwrap();
        assert_eq!(cfg.machine.port, Some(4800));
        assert!(cfg.projects.is_empty());
    }

    #[test]
    fn the_data_dir_comes_from_the_env_or_the_working_folder() {
        assert_eq!(data_dir(&Env::empty()), PathBuf::from(".retaskable"));
        let env = Env::from_pairs([("RETASKABLE_DATA_DIR", "x")]);
        assert_eq!(data_dir(&env), PathBuf::from("x"));
    }

    #[test]
    fn a_lanes_count_too_big_for_u32_is_ignored_not_wrapped_to_a_small_one() {
        // 2^32 + 1 used to wrap to 1 lane.
        let projects = [json!({ "lanes": 4_294_967_297u64 }), json!({ "lanes": 3 })];
        assert_eq!(fallback_lanes(&projects), 3);
        assert_eq!(
            fallback_lanes(&[json!({ "lanes": 4_294_967_297u64 })]),
            MachineConfig::default().lanes
        );
    }
}
