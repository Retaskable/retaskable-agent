//! Each project's own settings (version 2's `projects[]`, or version 1's whole file, read as the one project),
//! and the types that make it up.
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

/// `projectType` (default "game"): picks the UI's words (project-types.md).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProjectType {
    #[default]
    Game,
    Web,
    Server,
    Cli,
    Other,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxMode {
    #[default]
    Auto,
    Off,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnOff {
    #[default]
    On,
    Off,
}

/// `syncMain`: `auto` (the default) keeps the base branch caught up with main through a `sync_main` chore; `off`
/// never starts one (team-branch.md section 4).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncMain {
    #[default]
    Auto,
    Off,
}

/// `plans`: `risky` (the default) lets a plan someone asked for go ahead on that yes unless the drafter marked it
/// risky; `ask` waits for Approve on every plan (agent/06.5-spec-drafts.md).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Plans {
    #[default]
    Risky,
    Ask,
}

/// on: wait for the playtest before merging. after_merge: merge, then ask. off: never ask.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Playtests {
    On,
    #[default]
    AfterMerge,
    Off,
}

#[derive(Debug, Clone, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckConfig {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub blocking: bool,
    #[serde(default)]
    pub timeout_sec: u64,
}

/// Scouts split the correctness scout above `max_scout_diff_lines`, and don't run below `min_scout_diff_lines`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewConfig {
    pub max_scout_diff_lines: u32,
    pub min_scout_diff_lines: u32,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            max_scout_diff_lines: held(4000),
            min_scout_diff_lines: held(2000),
        }
    }
}

/// What a setting the store holds a default for is in a config the store has not been asked about: nothing. The tests' configs stand
/// for a project whose store has answered, with the store's defaults (`shared/settingDefaults.ts`).
fn held(test: u32) -> u32 {
    if cfg!(test) { test } else { 0 }
}

/// Tuning knobs for the orchestrator loop itself (07-orchestrator-loop.md's watchdog). The three thresholds of the watchdog
/// are this agent's own; every other number is the store's, in [`TuningConfig::store`].
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TuningConfig {
    /// `watchdog.lease_idle`'s threshold (docs/specs/agent-telemetry.md section 4).
    #[serde(default = "default_lease_idle_minutes")]
    pub lease_idle_minutes: u32,
    /// `watchdog.idle_lanes`'s threshold.
    #[serde(default = "default_idle_lanes_minutes")]
    pub idle_lanes_minutes: u32,
    /// `watchdog.no_progress`'s threshold.
    #[serde(default = "default_no_progress_minutes")]
    pub no_progress_minutes: u32,
    /// The numbers the store sent in its last `health` answer (`maxReasks`, `maxMergeRetries`, `ciMaxMinutes`, ...): never
    /// read from the file, and with no default. `None` before the first answer and after one that carried none, and what
    /// needs one then waits (pools-on-server.md section 14.6). The project loop lays them over its config each pass.
    #[serde(skip)]
    pub store: Option<crate::store_tuning::StoreTuning>,
}

impl Default for TuningConfig {
    fn default() -> Self {
        Self {
            lease_idle_minutes: default_lease_idle_minutes(),
            idle_lanes_minutes: default_idle_lanes_minutes(),
            no_progress_minutes: default_no_progress_minutes(),
            // The tests' configs stand for a project whose store has answered (the defaults of `shared/tuning.ts`).
            store: default_store(),
        }
    }
}

#[cfg(test)]
fn default_store() -> Option<crate::store_tuning::StoreTuning> {
    Some(crate::store_tuning::StoreTuning::test())
}

#[cfg(not(test))]
fn default_store() -> Option<crate::store_tuning::StoreTuning> {
    None
}

fn default_lease_idle_minutes() -> u32 {
    crate::telemetry::watchdog::LEASE_IDLE_MINUTES
}

fn default_idle_lanes_minutes() -> u32 {
    crate::telemetry::watchdog::IDLE_LANES_MINUTES
}

fn default_no_progress_minutes() -> u32 {
    crate::telemetry::watchdog::NO_PROGRESS_MINUTES
}

/// Checked before every push (agent.md section 6.2). 0 turns one off.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeGates {
    pub max_file_lines: u32,
    pub dup_lines: u32,
    pub max_spec_chars: u32,
}

impl Default for CodeGates {
    fn default() -> Self {
        Self {
            max_file_lines: held(1000),
            dup_lines: held(8),
            max_spec_chars: held(40_000),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectBudget {
    #[serde(default)]
    pub planner_usd: f64,
    #[serde(default)]
    pub implementer_usd: f64,
    #[serde(default)]
    pub scout_usd: f64,
    #[serde(default)]
    pub reviewer_usd: f64,
    #[serde(default)]
    pub drafter_usd: f64,
    #[serde(default)]
    pub ask_usd: f64,
    #[serde(default)]
    pub release_notes_usd: f64,
    /// Minutes a Cursor session may run before it's killed (engines/04-running-cursor-agent.md): the store's `cursorMaxMinutes`
    /// (`settings_get`'s `effective`), never read from a file.
    #[serde(skip, default = "default_cursor_max_minutes")]
    pub cursor_max_minutes: u32,
}

fn default_cursor_max_minutes() -> u32 {
    held(60)
}

impl Default for ProjectBudget {
    fn default() -> Self {
        Self {
            planner_usd: 0.0,
            implementer_usd: 0.0,
            scout_usd: 0.0,
            reviewer_usd: 0.0,
            drafter_usd: 0.0,
            ask_usd: 0.0,
            release_notes_usd: 0.0,
            cursor_max_minutes: default_cursor_max_minutes(),
        }
    }
}

/// Where the project deploys from (environments.md section 4.1). Missing: none.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployConfig {
    /// `deploy.mergesTo` (`mergesTo` in `shared/deployFlow.ts`): `"production"` sends merges straight to production
    /// (nothing to promote); anything else, or missing, is staging.
    #[serde(default)]
    pub merges_to: Option<String>,
    #[serde(default)]
    pub staging: Option<DeployTarget>,
    #[serde(default)]
    pub production: Option<DeployTarget>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployTarget {
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub smoke: Option<String>,
    #[serde(default)]
    pub version_path: Option<String>,
    /// `deploy.production.rollout` (rollout-on-server.md section 3): the commands the store's rollout has this
    /// computer run. A saved `site` flag is not read.
    #[serde(default)]
    pub rollout: Option<RolloutConfig>,
}

impl DeployTarget {
    /// A target with nothing set: filled from the store's settings and the approved commands.
    pub fn empty() -> Self {
        Self {
            branch: String::new(),
            url: None,
            smoke: None,
            version_path: None,
            rollout: None,
        }
    }
}

impl DeployConfig {
    /// The deploy the agent acts on (TS `effectiveDeploy`, shared/deployFlow.ts): under Production only
    /// (`mergesTo: "production"`) there is no staging, and production is the default branch.
    pub fn effective(&self, default_branch: &str) -> Self {
        if self.merges_to.as_deref() != Some("production") || default_branch.is_empty() {
            return self.clone();
        }
        let mut out = self.clone();
        out.staging = None;
        out.production.get_or_insert_with(DeployTarget::empty).branch = default_branch.to_string();
        out
    }

    /// The store's `deploy` (its settings values) laid over this one: its branches, URLs and version paths win, as the
    /// project's server-kept settings do (TS `applyStoreSettings`). Its commands (`staging.smoke`,
    /// `production.rollout`) are not taken here: they run only as approved (`with_allowed`).
    pub fn with_store(&self, store: &serde_json::Value) -> Self {
        let mut out = self.clone();
        if let Some(m) = store.get("mergesTo").and_then(|v| v.as_str()) {
            out.merges_to = Some(m.to_string());
        }
        for (key, slot) in [("staging", &mut out.staging), ("production", &mut out.production)] {
            let Some(t) = store.get(key).filter(|t| t.is_object()) else {
                continue;
            };
            let target = slot.get_or_insert_with(DeployTarget::empty);
            if let Some(b) = t.get("branch").and_then(|v| v.as_str()) {
                target.branch = b.to_string();
            }
            if let Some(u) = t.get("url").and_then(|v| v.as_str()) {
                target.url = Some(u.to_string());
            }
            if let Some(v) = t.get("versionPath").and_then(|v| v.as_str()) {
                target.version_path = Some(v.to_string());
            }
        }
        out
    }
}

/// The two commands of a rollout: `traffic <percent>` sets the share of traffic on the new version, `health` says
/// whether it is well.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RolloutConfig {
    #[serde(default)]
    pub traffic: Option<String>,
    #[serde(default)]
    pub health: Option<String>,
}

/// Play on phone (play-on-phone.md section 2): builds the Android app and installs it on a phone over adb.
#[derive(Debug, Clone, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneConfig {
    #[serde(default)]
    pub app_dir: String,
    #[serde(default)]
    pub build_command: String,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub item_id: Option<String>,
}

/// The daily Lighthouse chore's setting (daily-lighthouse.md section 2): off by default. The agent only reads it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LighthouseConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_lighthouse_pages")]
    pub pages: Vec<String>,
    /// The hour of the day (project time zone) the chore becomes due.
    #[serde(default = "default_lighthouse_hour")]
    pub hour: u32,
    #[serde(default = "default_lighthouse_min_score")]
    pub min_score: u32,
}

fn default_lighthouse_pages() -> Vec<String> {
    vec!["/".to_string()]
}

fn default_lighthouse_hour() -> u32 {
    6
}

fn default_lighthouse_min_score() -> u32 {
    90
}

/// `release` (`cfg.release` in `agent/src/testflight.ts`): this computer's TestFlight settings. A saved value is on only for the
/// boolean `true`, as the TypeScript reads them: a saved `"yes"` or `1` is off, never an error. `testflight` alone is on when
/// nothing is saved (testflight-auto.md: a Mac that can build takes the build with the plan; its owner turns it off in settings).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseConfig {
    /// `release.testflight`: this computer builds for TestFlight when the website asks. On unless saved off.
    #[serde(default = "on", deserialize_with = "only_true")]
    pub testflight: bool,
    /// `release.testflightAnyMember`: it builds for any member's request, not only its owner's.
    #[serde(default, deserialize_with = "only_true")]
    pub testflight_any_member: bool,
}

impl Default for ReleaseConfig {
    fn default() -> Self {
        Self {
            testflight: true,
            testflight_any_member: false,
        }
    }
}

fn on() -> bool {
    true
}

fn only_true<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(Value::deserialize(d)? == Value::Bool(true))
}

/// The compliance scan's settings (`scan`, compliance-scan.md section 2): the security probes and the accessibility
/// sweep, each off by default, run on the staging site's `pages`. The agent only reads them.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanConfig {
    #[serde(default)]
    pub probes: bool,
    #[serde(default)]
    pub a11y: bool,
    /// Empty reads as `lighthouse.pages`, then `/`.
    #[serde(default)]
    pub pages: Vec<String>,
    /// Signed-in API paths the probes read with the staging test token.
    #[serde(default)]
    pub signed_in_paths: Vec<String>,
}

/// The daily vetting chore's setting (vet-suggestions.md): off by default. The agent only reads it.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VetSuggestionsConfig {
    #[serde(default)]
    pub enabled: bool,
}

impl Default for LighthouseConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            pages: default_lighthouse_pages(),
            hour: default_lighthouse_hour(),
            min_score: default_lighthouse_min_score(),
        }
    }
}

/// The project's `codeHost` (`CodeHostConfig` in shared/configTypes.ts): its `kind` is `github`, `gitlab`, `local`
/// or `remote`; the rest of the object (`project`, `hostname`, `ref`, ...) is not read here yet.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct CodeHostConfig {
    #[serde(default)]
    pub kind: String,
    /// A GitLab project's path there (`project`): its ref in the hello.
    #[serde(default)]
    pub project: Option<String>,
}

/// One project's settings (version 2's `projects[]`, or version 1's whole file, read as the one project).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectConfig {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub repo_path: String,
    #[serde(default)]
    pub project_type: ProjectType,
    #[serde(default)]
    pub github_repo: String,
    #[serde(default)]
    pub backlog_path: String,
    #[serde(default)]
    pub base_branch: String,
    /// The GitHub workflow pattern and branch rules (github-workflow.md, not yet ported here): kept as written.
    #[serde(default)]
    pub github: Option<Value>,
    /// Where the project's code lives (`codeHost` in the TS agent's config); missing reads as GitHub.
    #[serde(default)]
    pub code_host: Option<CodeHostConfig>,
    /// The organisation on retaskable.com the project goes in (`organisationId`), this agent's own cloud's id for it, when
    /// the link or the person named one; the shared backlog's record's slug, once read, wins (`StoreOrganisations`).
    #[serde(default)]
    pub organisation_id: Option<u64>,
    /// The same organisation by its slug, which is the same on every cloud (`organisationSlug`): written by `link_project`, so
    /// the hello can name it before the own cloud has told which id it is.
    #[serde(default)]
    pub organisation_slug: Option<String>,
    #[serde(default)]
    pub require_ci: bool,
    #[serde(default)]
    pub ci_covers_checks: bool,
    /// CI only once a change is ready (`ciWhenReady`). Left unset it follows [`agent_ci`](Self::agent_ci): on where the base
    /// branch's CI is the agent-ci runner, off elsewhere; set either way, it is what the person chose.
    #[serde(default)]
    pub ci_when_ready: Option<bool>,
    /// The base branch has `.agent-ci/` (`agentCiIn`), as last read from it: not a setting, laid on by the project's loop.
    #[serde(skip)]
    pub agent_ci: bool,
    /// People whose pull requests the CI watcher may push to (`ciWatchAllow`, a server setting: shared/projectSettings.ts).
    #[serde(default, deserialize_with = "ci_watch_allow")]
    pub ci_watch_allow: Vec<String>,
    #[serde(default)]
    pub sandbox: SandboxMode,
    #[serde(default)]
    pub worktrees_dir: String,
    #[serde(default)]
    pub checks: Vec<CheckConfig>,
    /// The store has checks for the project but this computer's owner hasn't approved them (`take_allowed_commands`
    /// sets it): `checks` is empty then, and that must not read as "none configured". Never read from config.json.
    #[serde(skip)]
    pub checks_unapproved: bool,
    #[serde(default)]
    pub play_command: String,
    #[serde(default)]
    pub playtests: Playtests,
    #[serde(default)]
    pub plans: Plans,
    #[serde(default)]
    pub chores: OnOff,
    #[serde(default)]
    pub sync_main: SyncMain,
    #[serde(default)]
    pub triage: OnOff,
    #[serde(skip, default = "default_max_review_rounds")]
    pub max_review_rounds: u32,
    #[serde(skip, default = "default_max_conflict_rounds")]
    pub max_conflict_rounds: u32,
    #[serde(skip, default = "default_max_check_rounds")]
    pub max_check_rounds: u32,
    #[serde(skip, default = "default_max_slices_per_item")]
    pub max_slices_per_item: u32,
    /// The scout diff lines, the code gates and the helpers an Expert session may start are the store's (`settings_get`'s
    /// `effective`, [`crate::store_effective`]), like the round caps above: never read from a file.
    #[serde(skip)]
    pub review: ReviewConfig,
    #[serde(skip)]
    pub code_gates: CodeGates,
    #[serde(skip, default = "default_expert_helpers")]
    pub expert_helpers: u32,
    #[serde(default)]
    pub budget: ProjectBudget,
    #[serde(default)]
    pub deploy: DeployConfig,
    #[serde(default)]
    pub phone: Option<PhoneConfig>,
    /// Claude Code vs. Cursor per role (engines.md, not yet ported here): kept as written.
    #[serde(default)]
    pub engines: Option<Value>,
    #[serde(default)]
    pub tuning: TuningConfig,
    #[serde(default)]
    pub lighthouse: LighthouseConfig,
    #[serde(default)]
    pub scan: ScanConfig,
    #[serde(default)]
    pub vet_suggestions: VetSuggestionsConfig,
    #[serde(default)]
    pub release: ReleaseConfig,
}

/// The most `ciWatchAllow` entries, and the longest one: the store checks both where it saves the list; the
/// agent keeps what fits and drops the rest, as nothing here fails a whole config over one setting.
pub const CI_WATCH_ALLOW_MAX: usize = 50;
pub const CI_WATCH_ALLOW_LOGIN_MAX: usize = 100;

fn ci_watch_allow<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let Value::Array(list) = Value::deserialize(d)? else {
        return Ok(Vec::new());
    };
    Ok(list
        .into_iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .filter(|s| !crate::text::is_blank(s) && s.chars().count() <= CI_WATCH_ALLOW_LOGIN_MAX)
        .take(CI_WATCH_ALLOW_MAX)
        .collect())
}

impl ProjectConfig {
    /// Whether CI gates a change: `requireCi`, or the base branch's CI is the agent-ci runner (the add-project default of `false`
    /// is not a choice against a runner that is there).
    pub fn ci_required(&self) -> bool {
        self.require_ci || self.agent_ci
    }

    /// CI only once a change is ready (`ciWhenReady` in `stepsCi.ts`): with CI required, the setting, else whether the base
    /// branch's CI is the agent-ci runner, which checks a `retaskable/...` change only once it has the `ci-ready` label.
    pub fn ci_when_ready_active(&self) -> bool {
        self.ci_required() && self.ci_when_ready.unwrap_or(self.agent_ci)
    }

    /// Whether the project's code is on GitHub: a config with no `codeHost` reads as GitHub, as in the TS agent's `onGitHub`.
    pub fn on_github(&self) -> bool {
        self.code_host.as_ref().is_none_or(|c| c.kind == "github")
    }

    /// The hello's `codeHost`: the configured kind, GitHub when none.
    pub fn host_kind(&self) -> &str {
        self.code_host
            .as_ref()
            .map_or("github", |c| if c.kind.is_empty() { "github" } else { &c.kind })
    }

    /// The hello's `codeHostRef` (`helloProject`): a GitLab project's path there, else the `owner/name`.
    pub fn host_ref(&self) -> String {
        match &self.code_host {
            Some(c) if c.kind == "gitlab" => c.project.clone().unwrap_or_else(|| self.github_repo.clone()),
            _ => self.github_repo.clone(),
        }
    }

    /// This project's id: the one it was given, or, for an old file that predates the field
    /// (version 1), the one derived from its `repoPath` the same way `load` fills it in.
    pub fn id_or_derived(&self) -> String {
        self.id.clone().unwrap_or_else(|| project_id(&self.repo_path))
    }
}

fn default_expert_helpers() -> u32 {
    held(2)
}
fn default_max_review_rounds() -> u32 {
    held(3)
}
fn default_max_conflict_rounds() -> u32 {
    held(5)
}
fn default_max_check_rounds() -> u32 {
    held(3)
}
fn default_max_slices_per_item() -> u32 {
    held(10)
}

/// A project's id, made once from its repo folder's name in kebab case (`retaskable.com` gives `retaskable-com`).
/// Resolved against the current directory first, as `path.resolve` does in the TypeScript agent's `projectId`,
/// so a relative `repoPath` (`.`, `..`) gives the folder's own name rather than the relative segment's.
pub(super) fn project_id(repo_path: &str) -> String {
    let resolved = std::path::absolute(repo_path).unwrap_or_else(|_| PathBuf::from(repo_path));
    let normalized = resolve_lexically(&resolved);
    let name = normalized
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    kebab_case(&name)
}

/// `std::path::absolute` resolves `..` on Windows but, per its own docs, "keeps `..` components"
/// on POSIX. A `repoPath` of `..` would then leave the resolved path ending in `..`, whose
/// `file_name()` is `None` on every platform — silently falling back to the id "project" on
/// Linux/macOS instead of naming the parent directory the way Windows (and the TypeScript
/// agent's `path.resolve`) does. Collapse `.` and `..` components ourselves so both platforms agree.
fn resolve_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn kebab_case(name: &str) -> String {
    let kebab: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = kebab.trim_matches('-');
    let collapsed: Vec<&str> = trimmed.split('-').filter(|s| !s.is_empty()).collect();
    if collapsed.is_empty() {
        "project".to_string()
    } else {
        collapsed.join("-")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_max_minutes_is_never_read_from_the_file() {
        let p: ProjectConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(p.budget.cursor_max_minutes, 60);
        let p: ProjectConfig = serde_json::from_str(r#"{"budget":{"cursorMaxMinutes":15}}"#).unwrap();
        assert_eq!(
            p.budget.cursor_max_minutes, 60,
            "a file's value is never read: the store's is"
        );
    }

    #[test]
    fn release_testflight_settings_are_on_only_for_the_boolean_true() {
        let read = |v: Value| serde_json::from_value::<ProjectConfig>(serde_json::json!({ "release": v })).unwrap();
        assert_eq!(
            serde_json::from_str::<ProjectConfig>("{}").unwrap().release,
            ReleaseConfig::default()
        );
        let on = read(serde_json::json!({ "testflight": true, "testflightAnyMember": true })).release;
        assert!(on.testflight && on.testflight_any_member);
        let off = read(serde_json::json!({ "testflight": "true", "testflightAnyMember": 1 })).release;
        assert!(!off.testflight && !off.testflight_any_member, "never an error");
        assert!(!read(serde_json::json!({ "testflight": null })).release.testflight);
        assert!(
            read(serde_json::json!({})).release.testflight,
            "on when nothing is saved"
        );
        assert!(
            !read(serde_json::json!({ "testflight": false })).release.testflight,
            "saved off stays off"
        );
        assert!(!read(serde_json::json!({})).release.testflight_any_member);
    }

    #[test]
    fn ci_watch_allow_is_empty_by_default_and_keeps_only_what_the_store_would_save() {
        let read =
            |v: Value| serde_json::from_value::<ProjectConfig>(serde_json::json!({ "ciWatchAllow": v })).unwrap();
        assert!(
            serde_json::from_str::<ProjectConfig>("{}")
                .unwrap()
                .ci_watch_allow
                .is_empty()
        );
        assert_eq!(read(serde_json::json!(["Ann", "bob"])).ci_watch_allow, ["Ann", "bob"]);
        // Not a list, a non-text entry, a blank one and a 101-character one are dropped, not an error.
        assert!(read(serde_json::json!("ann")).ci_watch_allow.is_empty());
        let long = "x".repeat(101);
        assert_eq!(
            read(serde_json::json!(["a", 3, null, "  ", long, "x".repeat(100)])).ci_watch_allow,
            ["a".to_string(), "x".repeat(100)]
        );
        let many: Vec<String> = (0..60).map(|i| format!("u{i}")).collect();
        let got = read(serde_json::json!(many)).ci_watch_allow;
        assert_eq!((got.len(), got[49].as_str()), (50, "u49"));
    }

    #[test]
    fn lighthouse_is_off_by_default_and_reads_its_fields() {
        let p: ProjectConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(
            p.lighthouse,
            LighthouseConfig {
                enabled: false,
                pages: vec!["/".into()],
                hour: 6,
                min_score: 90
            }
        );
        let p: ProjectConfig =
            serde_json::from_str(r#"{"lighthouse":{"enabled":true,"pages":["/a","/b"],"hour":3,"minScore":80}}"#)
                .unwrap();
        assert_eq!(
            p.lighthouse,
            LighthouseConfig {
                enabled: true,
                pages: vec!["/a".into(), "/b".into()],
                hour: 3,
                min_score: 80
            }
        );
    }

    #[test]
    fn vet_suggestions_is_off_by_default_and_reads_enabled() {
        let p: ProjectConfig = serde_json::from_str("{}").unwrap();
        assert!(!p.vet_suggestions.enabled);
        let p: ProjectConfig = serde_json::from_str(r#"{"vetSuggestions":{"enabled":true}}"#).unwrap();
        assert!(p.vet_suggestions.enabled);
    }

    #[test]
    fn the_stores_numbers_are_never_read_from_the_file_and_the_agent_holds_none_of_its_own() {
        // An old file that still carries the keys the store owns now: ignored, and no default stands in for them.
        let t: TuningConfig =
            serde_json::from_str(r#"{"ciGraceMinutes":3,"ciMaxMinutes":30,"maxMergeRetries":2}"#).unwrap();
        assert_eq!(t.store, None);
        let t: TuningConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(t.store, None);
        assert_eq!(t.no_progress_minutes, crate::telemetry::watchdog::NO_PROGRESS_MINUTES);
    }

    #[test]
    fn a_relative_repo_path_resolves_against_the_current_directory_first() {
        // TypeScript's projectId runs path.basename(path.resolve(repoPath)): a relative repoPath such as
        // "." or ".." gives the resolved folder's name, not the literal segment's. The expected id still
        // goes through the same kebab-casing as project_id itself, since the folder name (e.g. a worktree
        // like "_planner") isn't guaranteed to already be kebab-case.
        let current_dir_name = std::env::current_dir()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_lowercase();
        let expected = kebab_case(&current_dir_name);
        assert_eq!(project_id("."), expected);
    }

    #[test]
    fn resolve_lexically_collapses_a_trailing_parent_dir_component() {
        // std::path::absolute keeps `..` on POSIX instead of resolving it (see its own docs),
        // which is exactly the shape a repoPath of ".." produces. Without this collapsing step,
        // file_name() on a path ending in ".." returns None on every platform.
        assert_eq!(resolve_lexically(Path::new("/foo/bar/..")), Path::new("/foo"));
    }

    #[test]
    fn resolve_lexically_clamps_at_the_root_instead_of_going_above_it() {
        assert_eq!(resolve_lexically(Path::new("/foo/../..")), Path::new("/"));
    }

    #[test]
    fn project_id_of_a_parent_directory_repo_path_names_the_parent_not_project() {
        // Exercises the exact ".." example the doc comment on project_id promises, through a
        // path shape (trailing "..") that std::path::absolute leaves unresolved on POSIX.
        // A temp folder stands in for the current directory's parent, which has no name when the
        // checkout is mounted at the root of a container (`/work`).
        let parent = tempfile::tempdir().unwrap();
        let parent_name = parent.path().file_name().unwrap().to_string_lossy().to_lowercase();
        let up = parent.path().join("child").join("..");
        assert_eq!(project_id(&up.to_string_lossy()), kebab_case(&parent_name));
    }

    #[test]
    fn kebab_case_turns_dots_into_the_dash_the_doc_comment_promises() {
        // The doc comment above project_id spells out this exact example.
        assert_eq!(kebab_case("retaskable.com"), "retaskable-com");
    }

    #[test]
    fn kebab_case_leaves_an_already_kebab_name_alone() {
        assert_eq!(kebab_case("retaskable-agent"), "retaskable-agent");
    }

    #[test]
    fn kebab_case_collapses_runs_of_non_alphanumeric_characters() {
        assert_eq!(kebab_case("my_cool   game!!"), "my-cool-game");
    }

    #[test]
    fn kebab_case_trims_leading_and_trailing_separators() {
        assert_eq!(kebab_case("--retaskable--"), "retaskable");
    }

    #[test]
    fn kebab_case_of_an_empty_string_is_project() {
        assert_eq!(kebab_case(""), "project");
    }

    #[test]
    fn kebab_case_of_only_separators_is_project() {
        assert_eq!(kebab_case("..."), "project");
    }

    #[test]
    fn id_or_derived_keeps_an_explicit_id_without_deriving_one() {
        let config = ProjectConfig {
            id: Some("explicit-id".to_string()),
            ..empty_config()
        };
        assert_eq!(config.id_or_derived(), "explicit-id");
    }

    #[test]
    fn id_or_derived_falls_back_to_project_id_when_none_was_given() {
        let config = ProjectConfig {
            id: None,
            repo_path: ".".to_string(),
            ..empty_config()
        };
        assert_eq!(config.id_or_derived(), project_id("."));
    }

    fn empty_config() -> ProjectConfig {
        ProjectConfig {
            id: None,
            repo_path: String::new(),
            project_type: ProjectType::default(),
            github_repo: String::new(),
            backlog_path: String::new(),
            base_branch: String::new(),
            github: None,
            code_host: None,
            organisation_id: None,
            organisation_slug: None,
            require_ci: false,
            ci_covers_checks: false,
            ci_when_ready: None,
            agent_ci: false,
            ci_watch_allow: Vec::new(),
            sandbox: SandboxMode::default(),
            worktrees_dir: String::new(),
            checks: Vec::new(),
            checks_unapproved: false,
            play_command: String::new(),
            playtests: Playtests::default(),
            plans: Plans::default(),
            chores: OnOff::default(),
            sync_main: SyncMain::default(),
            triage: OnOff::default(),
            max_review_rounds: default_max_review_rounds(),
            max_conflict_rounds: default_max_conflict_rounds(),
            max_check_rounds: default_max_check_rounds(),
            max_slices_per_item: default_max_slices_per_item(),
            review: ReviewConfig::default(),
            code_gates: CodeGates::default(),
            expert_helpers: default_expert_helpers(),
            budget: ProjectBudget::default(),
            deploy: DeployConfig::default(),
            phone: None,
            engines: None,
            tuning: TuningConfig::default(),
            lighthouse: LighthouseConfig::default(),
            scan: ScanConfig::default(),
            vet_suggestions: VetSuggestionsConfig::default(),
            release: ReleaseConfig::default(),
        }
    }

    fn deploy_target(branch: &str) -> DeployTarget {
        DeployTarget {
            branch: branch.to_string(),
            ..DeployTarget::empty()
        }
    }

    #[test]
    fn effective_drops_staging_and_names_production_the_default_branch() {
        let deploy = DeployConfig {
            merges_to: Some("production".into()),
            staging: Some(deploy_target("staging")),
            production: Some(deploy_target("old")),
        };
        let out = deploy.effective("main");
        assert_eq!(out.staging, None);
        assert_eq!(out.production.as_ref().map(|p| p.branch.as_str()), Some("main"));
        // The input is untouched: effective returns a copy.
        assert!(deploy.staging.is_some());
    }

    #[test]
    fn effective_creates_production_when_production_only_names_none() {
        let out = DeployConfig {
            merges_to: Some("production".into()),
            staging: None,
            production: None,
        }
        .effective("trunk");
        assert_eq!(out.production.as_ref().map(|p| p.branch.as_str()), Some("trunk"));
    }

    #[test]
    fn effective_keeps_staging_and_production_as_configured_when_not_production_only() {
        for merges_to in [None, Some("staging".to_string()), Some("Production".to_string())] {
            let deploy = DeployConfig {
                merges_to: merges_to.clone(),
                staging: Some(deploy_target("staging")),
                production: Some(deploy_target("prod")),
            };
            assert_eq!(deploy.effective("main"), deploy, "merges_to {merges_to:?}");
        }
        // Production-only with no default branch known also leaves things alone.
        let deploy = DeployConfig {
            merges_to: Some("production".into()),
            staging: Some(deploy_target("staging")),
            production: None,
        };
        assert_eq!(deploy.effective(""), deploy);
    }

    #[test]
    fn with_store_lays_its_branches_urls_and_version_paths_over_the_local_ones() {
        let deploy = DeployConfig {
            merges_to: Some("staging".into()),
            staging: Some(DeployTarget {
                branch: "local-staging".into(),
                url: Some("https://local.example".into()),
                smoke: Some("npm run smoke".into()),
                version_path: None,
                rollout: None,
            }),
            production: Some(deploy_target("local-prod")),
        };
        let store = serde_json::json!({
            "mergesTo": "production",
            "staging": { "branch": "store-staging", "url": "https://store.example", "versionPath": "/v.json", "smoke": "store smoke" },
            "production": { "branch": "store-prod" }
        });
        let out = deploy.with_store(&store);
        assert_eq!(out.merges_to.as_deref(), Some("production"));
        let staging = out.staging.as_ref().unwrap();
        assert_eq!(staging.branch, "store-staging");
        assert_eq!(staging.url.as_deref(), Some("https://store.example"));
        assert_eq!(staging.version_path.as_deref(), Some("/v.json"));
        // Commands are approved locally, never taken from the store.
        assert_eq!(staging.smoke.as_deref(), Some("npm run smoke"));
        // Fields the store does not name keep the local value.
        assert_eq!(out.production.as_ref().unwrap().branch, "store-prod");
    }

    #[test]
    fn with_store_creates_missing_slots_and_ignores_non_string_and_non_object_values() {
        let out = DeployConfig::default().with_store(&serde_json::json!({
            "mergesTo": 42,
            "staging": "not-an-object",
            "production": { "branch": 7, "url": "https://p.example" }
        }));
        assert_eq!(out.merges_to, None);
        assert_eq!(out.staging, None);
        let production = out.production.as_ref().unwrap();
        assert_eq!(production.branch, "");
        assert_eq!(production.url.as_deref(), Some("https://p.example"));
        assert_eq!(
            DeployConfig::default().with_store(&serde_json::json!({})),
            DeployConfig::default()
        );
    }

    #[test]
    fn ci_required_is_the_setting_or_the_agent_ci_runner() {
        assert!(!empty_config().ci_required());
        assert!(
            ProjectConfig {
                require_ci: true,
                ..empty_config()
            }
            .ci_required()
        );
        assert!(
            ProjectConfig {
                agent_ci: true,
                ..empty_config()
            }
            .ci_required()
        );
    }

    #[test]
    fn ci_when_ready_defaults_to_the_agent_ci_runner_once_ci_is_required() {
        assert!(!empty_config().ci_when_ready_active());
        // Required by the setting alone: not when-ready unless the setting says so.
        assert!(
            !ProjectConfig {
                require_ci: true,
                ..empty_config()
            }
            .ci_when_ready_active()
        );
        assert!(
            ProjectConfig {
                require_ci: true,
                ci_when_ready: Some(true),
                ..empty_config()
            }
            .ci_when_ready_active()
        );
        assert!(
            !ProjectConfig {
                require_ci: true,
                ci_when_ready: Some(false),
                agent_ci: true,
                ..empty_config()
            }
            .ci_when_ready_active()
        );
        // The agent-ci runner checks only once ready, so it defaults to when-ready.
        assert!(
            ProjectConfig {
                agent_ci: true,
                ..empty_config()
            }
            .ci_when_ready_active()
        );
    }

    #[test]
    fn host_kind_and_ref_default_to_github_and_fall_back_for_gitlab_without_a_project() {
        let cfg = ProjectConfig {
            github_repo: "owner/repo".into(),
            ..empty_config()
        };
        assert!(cfg.on_github());
        assert_eq!(cfg.host_kind(), "github");
        assert_eq!(cfg.host_ref(), "owner/repo");
        let gitlab = ProjectConfig {
            github_repo: "owner/repo".into(),
            code_host: Some(CodeHostConfig {
                kind: "gitlab".into(),
                project: Some("group/sub".into()),
            }),
            ..empty_config()
        };
        assert!(!gitlab.on_github());
        assert_eq!(gitlab.host_kind(), "gitlab");
        assert_eq!(gitlab.host_ref(), "group/sub");
        let no_project = ProjectConfig {
            code_host: Some(CodeHostConfig {
                kind: "gitlab".into(),
                project: None,
            }),
            github_repo: "owner/repo".into(),
            ..empty_config()
        };
        assert_eq!(no_project.host_ref(), "owner/repo");
        // An empty kind reads as GitHub in the hello's codeHost.
        let blank = ProjectConfig {
            code_host: Some(CodeHostConfig {
                kind: String::new(),
                project: None,
            }),
            ..empty_config()
        };
        assert_eq!(blank.host_kind(), "github");
    }
}
