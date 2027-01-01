//! The machine's own settings (`MACHINE_KEYS` in the TypeScript agent): at the top of `config.json` in both
//! versions (docs/specs/agent-settings.md). `port`, `poll_interval_sec`, `lanes`, `engine_choice`
//! and `cursor_models` read each computer-only setting's environment variable over the file (section 3.2,
//! `withEnvSettings`).
use crate::env::Env;
use crate::trust::Trust;
use std::fmt;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use super::{ConfigFile, ModelConcurrency};
pub use crate::lane_pool::LaneScaling;

pub const DEFAULT_PORT: u16 = 4700;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineConfig {
    #[serde(default = "default_lanes")]
    pub lanes: u32,
    /// `ciSlots` (agent-ci.md section 2): how many pull requests' CI runs at once in Docker; 0 turns it off.
    #[serde(default = "default_ci_slots")]
    pub ci_slots: u32,
    /// `laneScaling` (04-architecture.md section 4.1); dropped when it isn't a `{ base, belowUsedPct }`.
    #[serde(default, deserialize_with = "deserialize_lenient")]
    pub lane_scaling: Option<LaneScaling>,
    /// `choreLane`, a lane number (section 4.1); dropped when it isn't a positive whole number.
    #[serde(default, deserialize_with = "deserialize_lenient")]
    pub chore_lane: Option<u32>,
    #[serde(default = "default_concurrency")]
    pub concurrency: u32,
    /// `modelConcurrency`: a cap per model (opus, sonnet), none by default.
    #[serde(default)]
    pub model_concurrency: ModelConcurrency,
    #[serde(default = "default_poll_interval_sec")]
    pub poll_interval_sec: u32,
    /// Past this many tokens an implementer's follow-up starts a fresh session rather than resuming.
    #[serde(default = "default_max_resume_context_tokens")]
    pub max_resume_context_tokens: u32,
    /// Claude Code's `--max-turns` for an implementer session.
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
    /// `expertIdleMinutes` (expert-chat.md section 3.2): how long an idle expert session keeps its lane before it parks.
    /// Dropped when it isn't a positive whole number; read with [`MachineConfig::expert_idle`].
    #[serde(default, deserialize_with = "deserialize_lenient")]
    pub expert_idle_minutes: Option<u32>,
    #[serde(default)]
    pub models: ModelsConfig,
    /// The one company this computer runs everything on (agent-settings.md section 3.1): `claude`, `codex`, `cursor`,
    /// `pi`, `opencode` or `smart-coder`. Missing means "not chosen yet" (see [`engine_choice`]'s migration of the older keys).
    #[serde(default, deserialize_with = "deserialize_lenient_engine")]
    pub engine: Option<Engine>,
    /// The older per-kind and per-lane engines; only read, to migrate them ([`engine_choice`]). Never written back.
    #[serde(default)]
    pub engine_choice: EngineChoiceConfig,
    /// The Cursor model per tier, `auto` when missing or invalid (section 3.1 below, engines.md section 3.4).
    #[serde(default)]
    pub cursor: CursorConfig,
    /// `None` when the file sets no port at all, kept apart from an explicit value so [`port`]
    /// can fall back to this build's own default (installers/03-the-bundle-agent-bundle.md
    /// section 3.13: 4701 for a Staging release build) rather than one baked in here.
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub budget: MachineBudget,
    /// `releases` (release-allowed-switch.md section 2): `false` turns Allowed to release off; `true` or missing leaves it
    /// to the owner's role and `gh` login (`release_gate`). Dropped when it isn't a boolean.
    #[serde(default, deserialize_with = "deserialize_lenient")]
    pub releases: Option<bool>,
    /// `expertOnly` (agent-settings.md section 3.1): this computer runs only the person's expert sessions. Dropped
    /// when it isn't a boolean.
    #[serde(default, deserialize_with = "deserialize_lenient")]
    pub expert_only: Option<bool>,
    /// `expertCi` (agent-settings.md section 3.1): CI runs here too while `expertOnly` is on. Dropped when it isn't a boolean.
    #[serde(default, deserialize_with = "deserialize_lenient")]
    pub expert_ci: Option<bool>,
    /// `noExperts` (agent-settings.md section 3.1): this computer takes no expert sessions. Dropped when it isn't a boolean.
    #[serde(default, deserialize_with = "deserialize_lenient")]
    pub no_experts: Option<bool>,
    /// `trust` (auto-projects.md section 5.2): `full`, `guarded` or `ask`. Dropped when it isn't a string; a word that is
    /// none of the three reads as missing (guarded).
    #[serde(default, deserialize_with = "deserialize_lenient")]
    pub trust: Option<String>,
    /// The cloud this agent links to (`link::cloud_url`): `cloud.url`, retaskable.com when missing.
    #[serde(default)]
    pub cloud: CloudConfig,
}

impl Default for MachineConfig {
    fn default() -> Self {
        Self {
            lanes: default_lanes(),
            ci_slots: default_ci_slots(),
            lane_scaling: None,
            chore_lane: None,
            concurrency: default_concurrency(),
            model_concurrency: ModelConcurrency::default(),
            poll_interval_sec: default_poll_interval_sec(),
            max_resume_context_tokens: default_max_resume_context_tokens(),
            max_turns: default_max_turns(),
            expert_idle_minutes: None,
            models: ModelsConfig::default(),
            engine: None,
            engine_choice: EngineChoiceConfig::default(),
            cursor: CursorConfig::default(),
            port: None,
            budget: MachineBudget::default(),
            releases: None,
            expert_only: None,
            expert_ci: None,
            no_experts: None,
            trust: None,
            cloud: CloudConfig::default(),
        }
    }
}

impl MachineConfig {
    /// How long an idle expert session keeps its lane: `expertIdleMinutes`, 30 minutes when the file sets none (as the
    /// TypeScript agent's `IDLE_MINUTES`).
    pub fn expert_idle(&self) -> std::time::Duration {
        std::time::Duration::from_secs(u64::from(self.expert_idle_minutes.unwrap_or(DEFAULT_EXPERT_IDLE_MINUTES)) * 60)
    }
}

/// `expertIdleMinutes` when the file sets none.
pub const DEFAULT_EXPERT_IDLE_MINUTES: u32 = 30;

fn default_lanes() -> u32 {
    2
}
fn default_ci_slots() -> u32 {
    1
}
fn default_concurrency() -> u32 {
    1
}
fn default_poll_interval_sec() -> u32 {
    10
}
fn default_max_resume_context_tokens() -> u32 {
    150_000
}
fn default_max_turns() -> u32 {
    300
}

/// `models`: the usage cut-offs, and the model each tier runs on (`smart`, `fast`, `cheap`; engines.md section 3.4).
/// A tier's name that is missing, blank or not a valid model name is `None`, which reads as the company's default
/// ([`crate::tier_models::defaults`]).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsConfig {
    #[serde(default = "default_opus_above_pct")]
    pub opus_above_pct: u32,
    #[serde(default = "default_sonnet_above_pct")]
    pub sonnet_above_pct: u32,
    #[serde(default = "default_pause_below_pct")]
    pub pause_below_pct: u32,
    #[serde(default, deserialize_with = "deserialize_model_name")]
    pub smart: Option<String>,
    #[serde(default, deserialize_with = "deserialize_model_name")]
    pub fast: Option<String>,
    #[serde(default, deserialize_with = "deserialize_model_name")]
    pub cheap: Option<String>,
}

fn deserialize_model_name<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Value::deserialize(deserializer)?;
    Ok(raw
        .as_str()
        .map(str::trim)
        .filter(|s| valid_cursor_model_name(s))
        .map(str::to_string))
}

impl Default for ModelsConfig {
    fn default() -> Self {
        Self {
            opus_above_pct: default_opus_above_pct(),
            sonnet_above_pct: default_sonnet_above_pct(),
            pause_below_pct: default_pause_below_pct(),
            smart: None,
            fast: None,
            cheap: None,
        }
    }
}

fn default_opus_above_pct() -> u32 {
    50
}
fn default_sonnet_above_pct() -> u32 {
    20
}
fn default_pause_below_pct() -> u32 {
    5
}

/// Which program runs a kind of work: `engineChoice`'s `default` and each role in `roles`
/// (agent-settings.md section 3.1, engines.md section 3.1, 13). Where the model it runs lives is the
/// program's own business.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Claude,
    Cursor,
    Pi,
    Codex,
    #[serde(rename = "opencode")]
    OpenCode,
    #[serde(rename = "smart-coder")]
    SmartCoder,
}

impl fmt::Display for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Engine::Claude => "claude",
            Engine::Cursor => "cursor",
            Engine::Pi => "pi",
            Engine::Codex => "codex",
            Engine::OpenCode => "opencode",
            Engine::SmartCoder => "smart-coder",
        })
    }
}

pub(crate) fn parse_engine(s: &str) -> Option<Engine> {
    match s.trim().to_ascii_lowercase().as_str() {
        "claude" => Some(Engine::Claude),
        "cursor" => Some(Engine::Cursor),
        "pi" => Some(Engine::Pi),
        "codex" => Some(Engine::Codex),
        "opencode" => Some(Engine::OpenCode),
        "smart-coder" | "smartcoder" => Some(Engine::SmartCoder),
        _ => None,
    }
}

/// Reads an engine the lenient way the file allows: missing, `null`, not a string, or a name this
/// agent doesn't know (a typo, a future engine) all read as `None` rather than failing the whole
/// config load.
/// An optional setting that's left out, rather than failing the whole config load, when it doesn't read as `T`
/// (a zero `choreLane` included, since lanes count from 1).
fn deserialize_lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Lenient,
{
    let raw = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value::<T>(raw).ok().filter(Lenient::usable))
}

/// Whether a value read for a lenient setting is one it can use.
trait Lenient {
    fn usable(&self) -> bool;
}

impl Lenient for u32 {
    fn usable(&self) -> bool {
        *self > 0
    }
}

impl Lenient for bool {
    fn usable(&self) -> bool {
        true
    }
}

impl Lenient for String {
    fn usable(&self) -> bool {
        true
    }
}

impl Lenient for LaneScaling {
    fn usable(&self) -> bool {
        self.below_used_pct.is_finite()
    }
}

fn deserialize_lenient_engine<'de, D>(deserializer: D) -> Result<Option<Engine>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Value::deserialize(deserializer)?;
    Ok(raw.as_str().and_then(parse_engine))
}

/// Reads `engineChoice.lanes` the lenient way the file allows: not an array, or any entry that
/// isn't `claude`, `cursor`, `codex` or `default`, drops the whole list to empty rather than failing the
/// whole config load (mirrors `lanes_of`, used for the same list read from the environment).
fn deserialize_lenient_lanes<'de, D>(deserializer: D) -> Result<Vec<LaneEngine>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Value::deserialize(deserializer)?;
    let Some(arr) = raw.as_array() else {
        return Ok(Vec::new());
    };
    let entries: Vec<String> = arr.iter().map(|v| v.as_str().unwrap_or_default().to_string()).collect();
    Ok(lanes_of(&entries).unwrap_or_default())
}

/// One entry of `engineChoice.lanes`: the implementer's engine for that lane, lane 1 first.
/// `Default` follows the implementer's own engine (`default` above, or its role override).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaneEngine {
    Claude,
    Cursor,
    Codex,
    Default,
}

impl fmt::Display for LaneEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LaneEngine::Claude => "claude",
            LaneEngine::Cursor => "cursor",
            LaneEngine::Codex => "codex",
            LaneEngine::Default => "default",
        })
    }
}

fn parse_lane_engine(s: &str) -> Option<LaneEngine> {
    match s.trim().to_ascii_lowercase().as_str() {
        "claude" => Some(LaneEngine::Claude),
        "cursor" => Some(LaneEngine::Cursor),
        "codex" => Some(LaneEngine::Codex),
        "default" => Some(LaneEngine::Default),
        _ => None,
    }
}

/// `engineChoice.roles`: the default's override per group of roles (engines.md section 3.1).
/// Missing (`None`) follows `default`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleEngines {
    #[serde(default, deserialize_with = "deserialize_lenient_engine")]
    pub planner: Option<Engine>,
    #[serde(default, deserialize_with = "deserialize_lenient_engine")]
    pub implementer: Option<Engine>,
    #[serde(default, deserialize_with = "deserialize_lenient_engine")]
    pub review: Option<Engine>,
    #[serde(default, deserialize_with = "deserialize_lenient_engine")]
    pub drafter: Option<Engine>,
    #[serde(default, deserialize_with = "deserialize_lenient_engine")]
    pub chat: Option<Engine>,
    #[serde(default, deserialize_with = "deserialize_lenient_engine")]
    pub writer: Option<Engine>,
}

/// `engineChoice` (agent-settings.md section 3.1): missing means everything on Claude Code.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineChoiceConfig {
    #[serde(default, deserialize_with = "deserialize_lenient_engine")]
    pub default: Option<Engine>,
    #[serde(default)]
    pub roles: RoleEngines,
    #[serde(default, deserialize_with = "deserialize_lenient_lanes")]
    pub lanes: Vec<LaneEngine>,
}

/// `cursor.models`: the Cursor model name per tier, `None` meaning `auto`, Cursor's own pick
/// (engines.md section 3.4). A name read from the file that isn't a valid model name is dropped
/// to `auto` the same way an invalid one from the environment is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorModels {
    #[serde(default)]
    pub top: Option<String>,
    #[serde(default)]
    pub implementer: Option<String>,
    #[serde(default)]
    pub scout: Option<String>,
}

/// A name read with `top`/`implementer`/`scout` empty or invalid, however it got there (a
/// hand-edited file, or the struct built directly), reads as `auto`.
fn sanitize_cursor_models(models: &CursorModels) -> CursorModels {
    let clean = |name: &Option<String>| name.clone().filter(|s| valid_cursor_model_name(s));
    CursorModels {
        top: clean(&models.top),
        implementer: clean(&models.implementer),
        scout: clean(&models.scout),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorConfig {
    #[serde(default)]
    pub models: CursorModels,
}

/// "A name is one or more of letters, digits, `_`, `.`, `:`, `/` and `-`, not starting with `-`"
/// (engines.md section 3.4, so `--force` can't be slipped in as a model).
pub(crate) fn valid_cursor_model_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '/' | '-'))
}

/// `cloud`: only its `url` is read here (`link::cloud_url`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct CloudConfig {
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineBudget {
    #[serde(default)]
    pub daily_usd: f64,
}

// agent-settings.md section 3.1: "Port: a whole number from 1024 to 65535." Anything below
// that (0 included) is as invalid as an unparseable value and falls through the same way.
pub(crate) fn port_in_range(p: u16) -> bool {
    p >= 1024
}

/// `default` is this build's own fallback (installers/03-the-bundle-agent-bundle.md section
/// 3.13: a Staging release build's own 4701, [`DEFAULT_PORT`] otherwise, from
/// `release::default_port`), used only once neither `RETASKABLE_PORT` nor the file's own `port`
/// says a valid one.
pub fn port(cfg: &ConfigFile, env: &Env, default: u16) -> u16 {
    env.get("RETASKABLE_PORT")
        .and_then(|p| p.parse().ok())
        .filter(|&p| port_in_range(p))
        .or_else(|| cfg.machine.port.filter(|&p| port_in_range(p)))
        .unwrap_or(default)
}

/// "How often it checks": 2 to 3600 seconds (agent-settings.md section 3.1), the settings page's
/// save validates the same range the environment variable does.
pub(crate) fn poll_interval_in_range(n: u32) -> bool {
    (2..=3600).contains(&n)
}

// agent-settings.md section 3.2 (`withEnvSettings`): each computer-only setting's environment
// variable wins over config.json. "A value that doesn't read ... is left out": an env value
// outside the documented range (or unparseable) falls through to the file's, unvalidated here,
// the same as every other field `load` reads.

/// "How often it checks": `RETASKABLE_POLL_SEC`, 2 to 3600 seconds.
pub fn poll_interval_sec(cfg: &ConfigFile, env: &Env) -> u32 {
    env.get("RETASKABLE_POLL_SEC")
        .and_then(|v| v.parse().ok())
        .filter(|&n| poll_interval_in_range(n))
        .unwrap_or(cfg.machine.poll_interval_sec)
}

/// "Allowed to release": `RETASKABLE_RELEASES` (on, true, 1, yes, or off, false, 0, no, in any case) over the file's
/// `releases`; `None` is the default (on where the owner's role and `gh` login allow it).
pub fn releases_switch(cfg: &ConfigFile, env: &Env) -> Option<bool> {
    let word = env.get("RETASKABLE_RELEASES");
    match word.as_deref().map(str::trim) {
        Some(w) if ["on", "true", "1", "yes"].iter().any(|k| w.eq_ignore_ascii_case(k)) => Some(true),
        Some(w) if ["off", "false", "0", "no"].iter().any(|k| w.eq_ignore_ascii_case(k)) => Some(false),
        _ => cfg.machine.releases,
    }
}

/// "Lanes": `RETASKABLE_LANES`, a whole number from 1 to 64.
pub fn lanes(cfg: &ConfigFile, env: &Env) -> u32 {
    env.get("RETASKABLE_LANES")
        .and_then(|v| v.parse().ok())
        .filter(|&n| (1..=64).contains(&n))
        .unwrap_or(cfg.machine.lanes)
}

pub(crate) fn ci_slots_in_range(n: u32) -> bool {
    n <= 8
}

/// "CI slots": `RETASKABLE_CI_SLOTS`, a whole number from 0 to 8 (0 turns agent CI off). A file value out of range
/// is the default, 1.
pub fn ci_slots(cfg: &ConfigFile, env: &Env) -> u32 {
    if expert_only(cfg, env) && !expert_ci(cfg, env) {
        return 0;
    }
    ci_slots_set(cfg, env)
}

/// "CI slots" as set, before "Expert sessions only" turns CI off.
pub fn ci_slots_set(cfg: &ConfigFile, env: &Env) -> u32 {
    env.get("RETASKABLE_CI_SLOTS")
        .and_then(|v| v.parse().ok())
        .filter(|&n| ci_slots_in_range(n))
        .unwrap_or(if ci_slots_in_range(cfg.machine.ci_slots) {
            cfg.machine.ci_slots
        } else {
            default_ci_slots()
        })
}

/// One on/off setting: the variable (on, true, 1, yes, or off, false, 0, no, in any case) over the file's value;
/// anything else reads the file, and off is the default.
fn flag(env: &Env, var: &str, file: Option<bool>) -> bool {
    let word = env.get(var);
    match word.as_deref().map(str::trim) {
        Some(w) if ["on", "true", "1", "yes"].iter().any(|k| w.eq_ignore_ascii_case(k)) => true,
        Some(w) if ["off", "false", "0", "no"].iter().any(|k| w.eq_ignore_ascii_case(k)) => false,
        _ => file.unwrap_or(false),
    }
}

/// The computer's trust level: `RETASKABLE_TRUST` (`full`, `guarded`, `ask`) over the file's `trust`; anything else
/// reads the file, and Guarded auto is the default (new computers, and ones with no setting).
pub fn trust(cfg: &ConfigFile, env: &Env) -> Trust {
    env.get("RETASKABLE_TRUST")
        .and_then(|w| Trust::parse(&w))
        .or_else(|| cfg.machine.trust.as_deref().and_then(Trust::parse))
        .unwrap_or_default()
}

/// "Expert sessions only": `RETASKABLE_EXPERT_ONLY` over the file's `expertOnly`.
pub fn expert_only(cfg: &ConfigFile, env: &Env) -> bool {
    flag(env, "RETASKABLE_EXPERT_ONLY", cfg.machine.expert_only)
}

/// Whether CI runs here beside "Expert sessions only": `RETASKABLE_EXPERT_CI` over the file's `expertCi`. Off by default,
/// so a computer set to expert sessions only before this existed still runs no CI.
pub fn expert_ci(cfg: &ConfigFile, env: &Env) -> bool {
    flag(env, "RETASKABLE_EXPERT_CI", cfg.machine.expert_ci)
}

/// "No expert sessions": `RETASKABLE_NO_EXPERTS` over the file's `noExperts`. When "Expert sessions only" is on too,
/// that wins and this reads off.
pub fn no_experts(cfg: &ConfigFile, env: &Env) -> bool {
    no_experts_set(cfg, env) && !expert_only(cfg, env)
}

/// "No expert sessions" as set, before "Expert sessions only" overrides it.
pub fn no_experts_set(cfg: &ConfigFile, env: &Env) -> bool {
    flag(env, "RETASKABLE_NO_EXPERTS", cfg.machine.no_experts)
}

/// The one company this computer runs on, in the shape the rest of the agent reads (`engine_for`): `default` is the
/// chosen engine, with no per-role or per-lane override left. Where it comes from, first set wins:
/// 1. `RETASKABLE_ENGINE` (one name);
/// 2. the older `RETASKABLE_ENGINES` (one engine, or `name=engine` pairs), migrated by [`collapse_engine_choice`];
/// 3. the file's `engine`;
/// 4. the file's older `engineChoice`, migrated the same way.
///
/// With none of them set, `default` is `None`, and a project's own older `engines.default` still counts
/// (`choose::engine_for`). Nothing in the older shape is written back: saving the new `engine` drops it.
pub fn engine_choice(cfg: &ConfigFile, env: &Env) -> EngineChoiceConfig {
    let chosen = if let Some(engine) = env.get("RETASKABLE_ENGINE").as_deref().and_then(parse_engine) {
        Some(engine)
    } else if let Some(raw) = env.get("RETASKABLE_ENGINES") {
        let mut old = EngineChoiceConfig::default();
        apply_engines_env(&mut old, &raw);
        collapse_engine_choice(&old)
    } else {
        cfg.machine
            .engine
            .or_else(|| collapse_engine_choice(&cfg.machine.engine_choice))
    };
    EngineChoiceConfig {
        default: chosen,
        ..EngineChoiceConfig::default()
    }
}

/// Whether work on a project was set to run on `local`, the engine Retaskable had until 2026-12-24 (agent/07.2): the
/// name reads as no choice now, which would be Claude, so the caller holds the project instead
/// (`start_paused::old_local_holds`). The first source to name an engine decides, in [`engine_choice`]'s order, then the
/// project's own older `engines`.
pub fn was_local(dir: &Path, env: &Env, project_engines: Option<&Value>) -> bool {
    /// The first of `names` that is an engine, or was one: whether it is `local`.
    fn first<'a>(names: impl IntoIterator<Item = Option<&'a str>>) -> Option<bool> {
        names.into_iter().flatten().find_map(|name| {
            let local = name.trim().eq_ignore_ascii_case("local");
            (local || parse_engine(name).is_some()).then_some(local)
        })
    }
    fn chosen(choice: Option<&Value>) -> [Option<&str>; 2] {
        let at = |path| choice.and_then(|c| c.pointer(path)).and_then(Value::as_str);
        [at("/roles/implementer"), at("/default")]
    }
    if let Some(local) = first([env.get("RETASKABLE_ENGINE").as_deref()]) {
        return local;
    }
    let of_computer = if let Some(raw) = env.get("RETASKABLE_ENGINES") {
        let named = |key: &str| {
            let mut pairs = raw.split(',').filter_map(|part| part.split_once('='));
            pairs.rfind(|(name, _)| name.trim() == key).map(|(_, v)| v)
        };
        if raw.contains('=') {
            first([named("implementer"), named("default")])
        } else {
            first([Some(raw.as_str())])
        }
    } else {
        let file = std::fs::read_to_string(dir.join("config.json")).ok();
        let file: Value = file.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        first([file.get("engine").and_then(Value::as_str)]).or_else(|| first(chosen(file.get("engineChoice"))))
    };
    of_computer.or_else(|| first(chosen(project_engines))).unwrap_or(false)
}

/// Migrates the older per-kind and per-lane engines to the one company: the engine the building work ran on (its own
/// role's, else the default), else the default, else the first lane's own engine. `None` when the older shape named none.
pub fn collapse_engine_choice(old: &EngineChoiceConfig) -> Option<Engine> {
    old.roles.implementer.or(old.default).or_else(|| {
        old.lanes.iter().find_map(|l| match l {
            LaneEngine::Claude => Some(Engine::Claude),
            LaneEngine::Cursor => Some(Engine::Cursor),
            LaneEngine::Codex => Some(Engine::Codex),
            LaneEngine::Default => None,
        })
    })
}

fn apply_engines_env(result: &mut EngineChoiceConfig, raw: &str) {
    if !raw.contains('=') {
        if let Some(engine) = parse_engine(raw) {
            result.default = Some(engine);
        }
        return;
    }
    for part in raw.split(',') {
        let Some((name, value)) = part.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name == "lanes" {
            let entries: Vec<String> = value.split('+').map(str::to_string).collect();
            if let Some(lanes) = lanes_of(&entries) {
                result.lanes = lanes;
            }
            continue;
        }
        let Some(engine) = parse_engine(value) else { continue };
        match name {
            "default" => result.default = Some(engine),
            "planner" => result.roles.planner = Some(engine),
            "implementer" => result.roles.implementer = Some(engine),
            "review" => result.roles.review = Some(engine),
            "drafter" => result.roles.drafter = Some(engine),
            "chat" => result.roles.chat = Some(engine),
            "writer" => result.roles.writer = Some(engine),
            _ => {}
        }
    }
}

/// TypeScript's `lanesOf` (machineSettings.ts): a lane engine per entry (trimmed and lowercased),
/// trailing `default` entries dropped; `None` when any entry isn't `claude`, `cursor` or `default`
/// — a half-read list would put later lanes on the wrong engines. A single empty entry (an empty
/// string split on `+`, or `lanes=` with nothing after it) is a real empty list, not an invalid
/// one. Used for `lanes` read from both the environment and the file.
pub(crate) fn lanes_of(entries: &[String]) -> Option<Vec<LaneEngine>> {
    if entries.len() == 1 && crate::text::is_blank(&entries[0]) {
        return Some(Vec::new());
    }
    let mut lanes = Vec::with_capacity(entries.len());
    for entry in entries {
        lanes.push(parse_lane_engine(entry)?);
    }
    while lanes.last() == Some(&LaneEngine::Default) {
        lanes.pop();
    }
    Some(lanes)
}

/// The model each tier runs on: the file's `models.smart/fast/cheap`; else, for an older config, `cursor.models`
/// (`top`, `implementer`, `scout`); `RETASKABLE_CURSOR_MODELS` (the older variable) over both. A tier with none is
/// `None`, which reads as the company's default ([`crate::tier_models::defaults`]). A name that isn't valid is left out.
pub fn tier_models(cfg: &ConfigFile, env: &Env) -> CursorModels {
    let m = &cfg.machine.models;
    let old = sanitize_cursor_models(&cfg.machine.cursor.models);
    let mut result = CursorModels {
        top: m.smart.clone().or(old.top),
        implementer: m.fast.clone().or(old.implementer),
        scout: m.cheap.clone().or(old.scout),
    };
    if let Some(raw) = env.get("RETASKABLE_CURSOR_MODELS") {
        apply_cursor_models_env(&mut result, &raw);
    }
    result
}

/// The tier models as the placement of a Cursor session reads them: `top` is Smart, `implementer` Fast, `scout` Cheap
/// (engines.md section 3.4), each filled from the company's default.
pub fn cursor_models(cfg: &ConfigFile, env: &Env) -> CursorModels {
    tier_models(cfg, env)
}

fn apply_cursor_models_env(result: &mut CursorModels, raw: &str) {
    if !raw.contains('=') {
        let name = raw.trim();
        if valid_cursor_model_name(name) {
            let name = Some(name.to_string());
            result.top = name.clone();
            result.implementer = name.clone();
            result.scout = name;
        }
        return;
    }
    for part in raw.split(',') {
        let Some((name, value)) = part.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if !valid_cursor_model_name(value) {
            continue;
        }
        match name.trim() {
            "top" => result.top = Some(value.to_string()),
            "implementer" => result.implementer = Some(value.to_string()),
            "scout" => result.scout = Some(value.to_string()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
