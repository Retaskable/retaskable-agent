//! Which engines an expert session can start on this computer, and their models: the snapshot's `expertEngines`
//! (`shared/agentState.ts`'s `ExpertEngine`, `shared/cloud.ts`) and what `expert_start`'s `engine`/`model` picks are
//! checked against (expert-chat.md section 16's `[Decided 2026-12-21]`,
//! docs/specs/engines/03-choosing-the-engine.md section 3.1's own note). The Worker's schema rejects the whole
//! snapshot if an id or model doesn't match its own regexes (`ENGINE_ID`/`MODEL_ID`, `shared/cloudCommands.ts`), or if
//! there are too many, so this filters and caps to them before anything is sent.
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, RwLock};
use std::time::Duration;

use regex::Regex;

use crate::config::{CursorModels, Engine as ChosenEngine, valid_cursor_model_name};
use crate::engines::place;
use crate::engines::resolve::{resolve_opencode_on_path, resolve_pi_on_path, resolve_smart_coder_on_path};
use crate::engines::{EngineId, Role};
use crate::env::Env;
use crate::local_model::LocalModel;
use crate::orchestrator::session::exists;

/// `ENGINE_ID` (`shared/cloudCommands.ts`): a short lowercase word.
static ENGINE_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9-]{0,30}$").unwrap());
/// `MODEL_ID` (`shared/cloudCommands.ts`): the characters a command-line argument carries safely.
static MODEL_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\w.:/@-]{1,200}$").unwrap());

/// The Worker's own caps (`shared/cloud.ts`): past these, it rejects the whole snapshot rather than trim it.
pub const MAX_ENGINES: usize = 12;
pub const MAX_MODELS: usize = 300;
/// Well under [`MAX_MODELS`], for the snapshot-diet: pi can offer far more than any session needs, and the list is
/// sent on every snapshot.
const PI_MODEL_CAP: usize = 100;
/// The same snapshot-diet cap for OpenCode's own model list (docs/specs/engines/16-the-opencode-engine.md).
const OPENCODE_MODEL_CAP: usize = 100;
/// Every engine `expertEngines` can list, [`DEFAULT`] (Claude) first.
const ALL_ENGINES: [EngineId; 6] = [
    EngineId::Claude,
    EngineId::Cursor,
    EngineId::Pi,
    EngineId::Codex,
    EngineId::SmartCoder,
    EngineId::OpenCode,
];

/// Today's expert default when `expert_start` names no engine (`orchestrator::expert_host`): the first entry
/// `expertEngines` lists, so the picker's own default matches what an unpicked Start still does.
pub const DEFAULT: EngineId = EngineId::Claude;

/// Claude's own default model, whether nothing is picked at all or only `engine: "claude"` is: the one place
/// `claude_models`'s own first and `model_choice`'s no-pick fallback (`expert_host/engine_pick.rs`) both read, so
/// "Its default" on the engine row and what an unpicked session actually runs can't drift apart.
pub const DEFAULT_CLAUDE_MODEL: &str = crate::tiers::SONNET;

/// One engine `expertEngines` lists: its models, the engine's own default first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpertEngine {
    pub engine: EngineId,
    pub models: Vec<String>,
}

/// Parses an id exactly as `expert_start`'s `engine` names it (`commands::expert`): strict, unlike
/// `engines::engine_id_from_str`'s defaulting-to-Claude, since an unknown name here must be refused, not silently
/// taken as Claude.
pub fn parse_id(s: &str) -> Option<EngineId> {
    match s {
        "claude" => Some(EngineId::Claude),
        "cursor" => Some(EngineId::Cursor),
        "pi" => Some(EngineId::Pi),
        "codex" => Some(EngineId::Codex),
        "smart-coder" => Some(EngineId::SmartCoder),
        "opencode" => Some(EngineId::OpenCode),
        _ => None,
    }
}

/// `MODEL_ID` (`shared/cloudCommands.ts`): what `expert_start`'s own `model` is checked against too, since it reaches
/// a command line.
pub fn model_id_ok(s: &str) -> bool {
    MODEL_ID.is_match(s)
}

fn id_str(id: EngineId) -> &'static str {
    match id {
        EngineId::Claude => "claude",
        EngineId::Cursor => "cursor",
        EngineId::Pi => "pi",
        EngineId::Codex => "codex",
        EngineId::SmartCoder => "smart-coder",
        EngineId::OpenCode => "opencode",
    }
}

impl ExpertEngine {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "engine": id_str(self.engine), "models": self.models })
    }
}

/// `id`'s `config::Engine`: only ever called for the four engines that have one (`installed` special-cases
/// smart-coder and OpenCode before reaching this, since neither is a machine-wide default — docs/specs/engines/
/// 15-/16-).
fn chosen(id: EngineId) -> ChosenEngine {
    match id {
        EngineId::Claude => ChosenEngine::Claude,
        EngineId::Cursor => ChosenEngine::Cursor,
        EngineId::Pi => ChosenEngine::Pi,
        EngineId::Codex => ChosenEngine::Codex,
        EngineId::SmartCoder | EngineId::OpenCode => unreachable!("installed() never reaches here for these"),
    }
}

/// Claude Code's aliases, the session's own unpicked default first ([`DEFAULT_CLAUDE_MODEL`]), then the rest, `local`
/// last when this computer's local model is enabled (not only up: a down local model still belongs on the list, for
/// when it comes back).
fn claude_models(local_enabled: bool) -> Vec<String> {
    let mut models: Vec<String> = [DEFAULT_CLAUDE_MODEL, crate::tiers::OPUS, "haiku"]
        .into_iter()
        .map(str::to_string)
        .collect();
    if local_enabled {
        models.push(crate::tiers::LOCAL.to_string());
    }
    models
}

/// Cursor's "known" models: the computer's own configured names (`cursor.models`), the implementer's first (the
/// role an expert session places on), each kept once.
fn cursor_known_models(models: &CursorModels) -> Vec<String> {
    let mut out = Vec::new();
    for name in [&models.implementer, &models.top, &models.scout] {
        if let Some(n) = name.as_deref().map(str::trim).filter(|n| valid_cursor_model_name(n))
            && !out.contains(&n.to_string())
        {
            out.push(n.to_string());
        }
    }
    out
}

/// Where smart-coder keeps its config (its own convention): `%APPDATA%\smart-coder\config.json` on Windows,
/// `$XDG_CONFIG_HOME/smart-coder/config.json` (or `$HOME/.config/smart-coder/config.json`) elsewhere. `None` with
/// nowhere to look (no `APPDATA`/`XDG_CONFIG_HOME`/`HOME` at all).
fn smart_coder_config_path(env: &Env, windows: bool) -> Option<PathBuf> {
    if windows {
        return Some(
            PathBuf::from(env.get("APPDATA")?)
                .join("smart-coder")
                .join("config.json"),
        );
    }
    if let Some(dir) = env.get("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(dir).join("smart-coder").join("config.json"));
    }
    let home = env.get("HOME")?;
    Some(
        PathBuf::from(home)
            .join(".config")
            .join("smart-coder")
            .join("config.json"),
    )
}

/// smart-coder's own chosen model, read from its config's `"model"` field only (never `gemini_key`/`key`/
/// `local_key` or anything else in it — those never leave this computer). A missing file, unreadable JSON, or no
/// string `"model"` all read as empty: smart-coder still runs fine on its own built-in default, it's just not named
/// on the snapshot.
fn smart_coder_models(env: &Env, windows: bool) -> Vec<String> {
    let Some(path) = smart_coder_config_path(env, windows) else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(config) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    config
        .get("model")
        .and_then(serde_json::Value::as_str)
        .map(|m| vec![m.to_string()])
        .unwrap_or_default()
}

fn models_for(
    id: EngineId,
    env: &Env,
    cursor_models: &CursorModels,
    local_enabled: bool,
    pi_models: &[String],
    opencode_models: &[String],
) -> Vec<String> {
    match id {
        EngineId::Claude => claude_models(local_enabled),
        EngineId::Cursor => cursor_known_models(cursor_models),
        EngineId::Pi => pi_models.to_vec(),
        // Codex has no configured or known list in this agent yet (docs/specs/engines/14-the-codex-engine.md): an
        // empty list, same as an engine with no models of its own.
        EngineId::Codex => Vec::new(),
        EngineId::SmartCoder => smart_coder_models(env, cfg!(windows)),
        EngineId::OpenCode => opencode_models.to_vec(),
    }
    .into_iter()
    .filter(|m| MODEL_ID.is_match(m))
    .take(MAX_MODELS)
    .collect()
}

/// Which engines this computer can start an expert session on right now. Claude/Cursor/Pi/Codex go through `place`
/// (the same check a session's own placement uses, so a binary removed since the last snapshot drops off without
/// waiting for a refresh); smart-coder and OpenCode have no `config::Engine`/`place` of their own (expert-session-
/// only, never a machine-wide default — docs/specs/engines/15-/16-), so their own binary resolution is checked
/// directly instead.
pub fn installed(id: EngineId, env: &Env, cursor_models: &CursorModels) -> bool {
    match id {
        EngineId::SmartCoder => exists(&resolve_smart_coder_on_path(env), env),
        EngineId::OpenCode => resolve_opencode_on_path(env).is_ok_and(|bin| exists(&bin, env)),
        _ => place(chosen(id), Role::Implementer, env, cursor_models).is_ok(),
    }
}

/// `expertEngines`: the installed engines, [`DEFAULT`] first, each with its models capped and filtered to what the
/// Worker's schema allows, the whole list capped too. `pi_models`/`opencode_models` are this computer's last
/// `pi --list-models`/`opencode models` reads (empty when one hasn't run yet or failed).
pub fn expert_engines(
    env: &Env,
    cursor_models: &CursorModels,
    local_enabled: bool,
    pi_models: &[String],
    opencode_models: &[String],
) -> Vec<ExpertEngine> {
    debug_assert!(ALL_ENGINES.into_iter().all(|id| ENGINE_ID.is_match(id_str(id))));
    let mut out: Vec<ExpertEngine> = ALL_ENGINES
        .into_iter()
        .filter(|id| installed(*id, env, cursor_models))
        .map(|id| ExpertEngine {
            engine: id,
            models: models_for(id, env, cursor_models, local_enabled, pi_models, opencode_models),
        })
        .collect();
    out.sort_by_key(|e| e.engine != DEFAULT);
    out.truncate(MAX_ENGINES);
    out
}

/// `pi --list-models`' table (docs/specs/engines/13-the-pi-engine.md): a header row, then rows of `provider`,
/// `model` and further columns this agent doesn't read. Each row becomes `provider/model` — pi's own `--model` form
/// (`pi.rs`'s `pi_args`) — kept in the program's own order.
pub fn parse_list_models(output: &str) -> Vec<String> {
    let mut lines = output.lines().filter(|l| !l.trim().is_empty());
    lines.next(); // the header row
    lines
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            let provider = cols.next()?;
            let model = cols.next()?;
            Some(format!("{provider}/{model}"))
        })
        .collect()
}

/// Runs `pi --list-models` and parses it, off the hot path: `None` with no `pi` on this computer, a 10-second
/// timeout, or a failing exit — not an error a caller need act on, just an empty list (the engine still shows).
async fn read_pi_models(bin: &std::path::Path, env: &Env) -> Vec<String> {
    if !exists(bin, env) {
        return Vec::new();
    }
    let child = crate::spawn::tokio_command(bin)
        .arg("--list-models")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(10), child).await {
        Ok(Ok(out)) if out.status.success() => parse_list_models(&String::from_utf8_lossy(&out.stdout))
            .into_iter()
            .take(PI_MODEL_CAP)
            .collect(),
        _ => Vec::new(),
    }
}

/// `opencode models`' own output (docs/specs/engines/16-the-opencode-engine.md): one `provider/model` per line,
/// already in the exact form `-m` takes — unlike pi's table, nothing here to reshape.
pub fn parse_opencode_models(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && l.contains('/'))
        .map(str::to_string)
        .collect()
}

/// Runs `opencode models` and parses it, off the hot path: no binary resolved for this computer, a 10-second
/// timeout, or a failing exit are all just an empty list (the engine still shows, with no models named).
async fn read_opencode_models(bin: Option<&std::path::Path>, env: &Env) -> Vec<String> {
    let Some(bin) = bin else {
        return Vec::new();
    };
    if !exists(bin, env) {
        return Vec::new();
    }
    let child = crate::spawn::tokio_command(bin)
        .arg("models")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(10), child).await {
        Ok(Ok(out)) if out.status.success() => parse_opencode_models(&String::from_utf8_lossy(&out.stdout))
            .into_iter()
            .take(OPENCODE_MODEL_CAP)
            .collect(),
        _ => Vec::new(),
    }
}

struct Inner {
    env: Env,
    cursor_models: CursorModels,
    local: LocalModel,
    pi_bin: PathBuf,
    /// `None` when this computer has no OpenCode binary this agent could find at startup (`resolve_opencode`'s own
    /// error) — re-resolved only on the next restart, the same limitation pi's own fixed `pi_bin` already accepts.
    opencode_bin: Option<PathBuf>,
    cache: RwLock<Vec<ExpertEngine>>,
}

/// The computer's `expertEngines`, kept current: computed once at startup (installed engines and their models, pi's
/// read as an empty list until the first refresh lands) and refreshed — [`ExpertEngines::refresh`] is run again on
/// an hourly tick by the caller that owns a runtime (`main.rs`), since reading pi's models is a process spawn, kept
/// off every other path.
#[derive(Clone)]
pub struct ExpertEngines(Arc<Inner>);

impl std::fmt::Debug for ExpertEngines {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ExpertEngines")
    }
}

impl PartialEq for ExpertEngines {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Default for ExpertEngines {
    /// An empty computer, for tests that don't care: no engines, nothing to resolve.
    fn default() -> Self {
        Self(Arc::new(Inner {
            env: Env::empty(),
            cursor_models: CursorModels::default(),
            local: LocalModel::default(),
            pi_bin: PathBuf::from("pi"),
            opencode_bin: None,
            cache: RwLock::new(Vec::new()),
        }))
    }
}

impl ExpertEngines {
    pub fn new(env: Env, cursor_models: CursorModels, local: LocalModel) -> Self {
        let pi_bin = resolve_pi_on_path(&env);
        let opencode_bin = resolve_opencode_on_path(&env).ok();
        let cache = expert_engines(&env, &cursor_models, local.enabled(), &[], &[]);
        Self(Arc::new(Inner {
            env,
            cursor_models,
            local,
            pi_bin,
            opencode_bin,
            cache: RwLock::new(cache),
        }))
    }

    /// The current list, for the snapshot.
    pub fn list(&self) -> Vec<ExpertEngine> {
        self.0.cache.read().expect("not poisoned").clone()
    }

    /// Whether `id`'s program is installed right now (`expert_start`'s own check, live rather than off the cache, so
    /// a binary installed since the last refresh is honoured at once).
    pub fn installed(&self, id: EngineId) -> bool {
        installed(id, &self.0.env, &self.0.cursor_models)
    }

    /// Re-reads pi's and OpenCode's models and recomputes the whole list.
    pub async fn refresh(&self) {
        let pi_models = read_pi_models(&self.0.pi_bin, &self.0.env).await;
        let opencode_models = read_opencode_models(self.0.opencode_bin.as_deref(), &self.0.env).await;
        let list = expert_engines(
            &self.0.env,
            &self.0.cursor_models,
            self.0.local.enabled(),
            &pi_models,
            &opencode_models,
        );
        *self.0.cache.write().expect("not poisoned") = list;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stubbed(names: &[&str]) -> (tempfile::TempDir, Env) {
        let dir = tempfile::tempdir().unwrap();
        for n in names {
            let file = if cfg!(windows) {
                format!("{n}.exe")
            } else {
                (*n).to_string()
            };
            std::fs::write(dir.path().join(file), "").unwrap();
        }
        let path = dir.path().to_string_lossy().into_owned();
        (dir, Env::from_pairs([("PATH", path)]))
    }

    #[test]
    fn only_installed_engines_are_listed_default_first() {
        let (_dir, env) = stubbed(&["cursor-agent", "codex"]);
        let got = expert_engines(&env, &CursorModels::default(), false, &[], &[]);
        let ids: Vec<_> = got.iter().map(|e| e.engine).collect();
        assert_eq!(ids, [EngineId::Cursor, EngineId::Codex]);
    }

    #[test]
    fn smart_coder_and_opencode_are_only_listed_once_their_own_binary_is_found() {
        let (_dir, env) = stubbed(&[]);
        assert!(!installed(EngineId::SmartCoder, &env, &CursorModels::default()));
        assert!(!installed(EngineId::OpenCode, &env, &CursorModels::default()));

        let (_dir2, env2) = stubbed(&["smart-coder", "opencode"]);
        assert!(installed(EngineId::SmartCoder, &env2, &CursorModels::default()));
        assert!(installed(EngineId::OpenCode, &env2, &CursorModels::default()));

        let got = expert_engines(&env2, &CursorModels::default(), false, &[], &[]);
        let ids: Vec<_> = got.iter().map(|e| e.engine).collect();
        assert_eq!(ids, [EngineId::SmartCoder, EngineId::OpenCode]);
    }

    #[test]
    fn parse_id_and_id_str_round_trip_every_engine() {
        for id in ALL_ENGINES {
            assert_eq!(parse_id(id_str(id)), Some(id), "{id:?}");
        }
        assert_eq!(parse_id("not-an-engine"), None);
    }

    #[test]
    fn claude_lists_its_own_unpicked_default_first_and_local_only_when_enabled() {
        assert_eq!(claude_models(false), ["sonnet", "opus", "haiku"]);
        assert_eq!(claude_models(true), ["sonnet", "opus", "haiku", "local"]);
    }

    #[test]
    fn cursor_lists_its_configured_names_once_each_implementer_first() {
        let models = CursorModels {
            top: Some("gpt-5".to_string()),
            implementer: Some("sonnet-4.5".to_string()),
            scout: Some("gpt-5".to_string()),
        };
        assert_eq!(cursor_known_models(&models), ["sonnet-4.5", "gpt-5"]);
        assert_eq!(cursor_known_models(&CursorModels::default()), Vec::<String>::new());
    }

    #[test]
    fn codex_has_no_list_yet() {
        let env = Env::empty();
        assert_eq!(
            models_for(EngineId::Codex, &env, &CursorModels::default(), false, &[], &[]),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_invalid_model_name_is_filtered_out() {
        let env = Env::empty();
        let models = CursorModels {
            implementer: None,
            top: None,
            scout: None,
        };
        let pi = vec![
            "anthropic/claude-opus-4-6".to_string(),
            "bad model with spaces".to_string(),
        ];
        assert_eq!(
            models_for(EngineId::Pi, &env, &models, false, &pi, &[]),
            ["anthropic/claude-opus-4-6"]
        );
    }

    #[test]
    fn the_workers_300_model_cap_is_never_crossed() {
        let env = Env::empty();
        let pi: Vec<String> = (0..350).map(|n| format!("anthropic/m{n}")).collect();
        assert_eq!(
            models_for(EngineId::Pi, &env, &CursorModels::default(), false, &pi, &[]).len(),
            MAX_MODELS
        );
    }

    #[test]
    fn opencode_models_pass_through_the_same_way_pis_do() {
        let env = Env::empty();
        let opencode = vec!["anthropic/claude-opus-4-6".to_string(), "bad model".to_string()];
        assert_eq!(
            models_for(
                EngineId::OpenCode,
                &env,
                &CursorModels::default(),
                false,
                &[],
                &opencode
            ),
            ["anthropic/claude-opus-4-6"]
        );
    }

    #[test]
    fn smart_coder_reads_only_the_configs_model_field_never_a_key() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("smart-coder")).unwrap();
        std::fs::write(
            dir.path().join("smart-coder").join("config.json"),
            r#"{"model": "local-coder-7b", "local_key": "not-a-real-key-just-a-test-fixture"}"#,
        )
        .unwrap();
        let env = Env::from_pairs([("APPDATA", dir.path().to_string_lossy().into_owned())]);
        let models = smart_coder_models(&env, true);
        assert_eq!(models, ["local-coder-7b"]);
        assert!(
            !models.iter().any(|m| m.contains("key")),
            "only the model field is ever read back"
        );
    }

    #[test]
    fn smart_coder_models_is_empty_with_no_config_or_bad_json() {
        let dir = tempfile::tempdir().unwrap();
        let env = Env::from_pairs([("APPDATA", dir.path().to_string_lossy().into_owned())]);
        assert_eq!(smart_coder_models(&env, true), Vec::<String>::new());

        std::fs::create_dir(dir.path().join("smart-coder")).unwrap();
        std::fs::write(dir.path().join("smart-coder").join("config.json"), "not json").unwrap();
        assert_eq!(smart_coder_models(&env, true), Vec::<String>::new());

        assert_eq!(smart_coder_models(&Env::empty(), true), Vec::<String>::new());
    }

    #[test]
    fn parses_opencodes_one_model_per_line_output() {
        assert_eq!(
            parse_opencode_models("anthropic/claude-sonnet\nopenai/gpt-5\n\n"),
            ["anthropic/claude-sonnet", "openai/gpt-5"]
        );
        assert_eq!(parse_opencode_models(""), Vec::<String>::new());
        assert_eq!(parse_opencode_models("not-a-model-line\n"), Vec::<String>::new());
    }

    #[test]
    fn read_pi_models_keeps_well_under_that_for_the_snapshot_diet() {
        // `read_pi_models` itself caps to `PI_MODEL_CAP` before the 300 cap ever applies; exercised through
        // `expert_engines` would need a real `pi` binary, so this just pins the constant's relationship.
        assert!(PI_MODEL_CAP < MAX_MODELS);
    }

    #[test]
    fn parses_pis_list_models_table() {
        let out = "provider        model                                                                                                        context  max-out  thinking  images\nanthropic       claude-fable-5                                                                                               1M       128K     yes       yes   \nanthropic       claude-haiku-4-5                                                                                             200K     64K      yes       yes   \n";
        assert_eq!(
            parse_list_models(out),
            ["anthropic/claude-fable-5", "anthropic/claude-haiku-4-5"]
        );
    }

    #[test]
    fn a_blank_table_parses_to_nothing() {
        assert_eq!(parse_list_models(""), Vec::<String>::new());
        assert_eq!(parse_list_models("provider  model\n"), Vec::<String>::new());
    }
}
