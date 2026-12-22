//! Which engines and models an expert session can start on here, and checking the person's pick
//! (docs/specs/expert-chat.md, "Choosing the engine and model"; Retaskable.com's expert-chat.md section 16).
//! Pure: the caller hands in which engines passed their setup check and each one's models.
use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use crate::engines::{EngineId, engine_id_from_str};

/// `MODEL_ID` in Retaskable.com's `shared/cloudCommands.ts`: what a model name may be. JavaScript's `\w` is ASCII
/// only, so it is spelled out (Rust's `\w` would take letters the hub refuses, and the hub drops the whole snapshot).
static MODEL_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.:/@-]{1,200}$").unwrap());
/// The most models an engine lists, and the most engines (`shared/cloud.ts`'s `expertEngines`).
pub const MAX_MODELS: usize = 300;
pub const MAX_ENGINES: usize = 12;

/// Claude Code's models for an expert session, its default (Sonnet) first.
pub const CLAUDE_MODELS: [&str; 3] = ["sonnet", "opus", "haiku"];

/// One engine an expert session can start on, with its models, its default first (none: the program's own default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpertEngine {
    pub engine: EngineId,
    pub models: Vec<String>,
}

/// Whether `model` is a name `MODEL_ID` takes.
pub fn model_ok(model: &str) -> bool {
    MODEL_ID.is_match(model)
}

/// The engines in the order the site shows them: `chosen` (the computer's own engine) first, then the rest of
/// `passing` in [`EngineId::ALL`] order. Each one's models are `models`' list for it (Claude Code's are
/// [`CLAUDE_MODELS`] when it has none), kept to those `MODEL_ID` takes, without repeats, at most [`MAX_MODELS`].
pub fn list(
    passing: &[EngineId],
    chosen: Option<EngineId>,
    models: &BTreeMap<EngineId, Vec<String>>,
) -> Vec<ExpertEngine> {
    let mut order: Vec<EngineId> = chosen.filter(|c| passing.contains(c)).into_iter().collect();
    order.extend(
        EngineId::ALL
            .into_iter()
            .filter(|e| passing.contains(e) && Some(*e) != chosen),
    );
    order
        .into_iter()
        .take(MAX_ENGINES)
        .map(|engine| {
            let given = models.get(&engine).filter(|m| !m.is_empty());
            let raw: Vec<String> = match (engine, given) {
                (_, Some(m)) => m.clone(),
                (EngineId::Claude, None) => CLAUDE_MODELS.map(String::from).to_vec(),
                (_, None) => Vec::new(),
            };
            let mut seen = Vec::new();
            for m in raw.into_iter().map(|m| m.trim().to_string()) {
                if model_ok(&m) && !seen.contains(&m) && seen.len() < MAX_MODELS {
                    seen.push(m);
                }
            }
            ExpertEngine { engine, models: seen }
        })
        .collect()
}

/// What this computer lists now, from its latest setup checks: the engines passing them, the computer's own engine
/// first, and each one's models ([`models_here`]).
pub fn here(checks: &crate::setup_check::SetupChecks) -> Vec<ExpertEngine> {
    let chosen = crate::tier_models::chosen().map(|(e, _)| crate::engines::program_of(*e));
    list(&checks.passing_engines(), chosen, &models_here(checks))
}

/// Each engine's models: the tier models set in Settings for the computer's own engine when it isn't Claude Code
/// (smart, fast, cheap, the ones set), then the ones the engine listed itself at the setup checks (OpenCode, pi).
/// [`list`] drops the repeats.
pub fn models_here(checks: &crate::setup_check::SetupChecks) -> BTreeMap<EngineId, Vec<String>> {
    let tier = crate::tier_models::chosen().and_then(|(engine, models)| {
        let program = crate::engines::program_of(*engine);
        (program != EngineId::Claude).then(|| {
            let set: Vec<String> = [&models.top, &models.implementer, &models.scout]
                .into_iter()
                .filter_map(|m| m.as_deref().map(str::trim).filter(|m| !m.is_empty()).map(String::from))
                .collect();
            (program, set)
        })
    });
    merge_models(tier, &checks.models)
}

/// The tier models for one engine first, then each engine's probed list.
fn merge_models(
    tier: Option<(EngineId, Vec<String>)>,
    probed: &BTreeMap<EngineId, Vec<String>>,
) -> BTreeMap<EngineId, Vec<String>> {
    let mut out: BTreeMap<EngineId, Vec<String>> = tier.into_iter().collect();
    for (engine, models) in probed {
        out.entry(*engine).or_default().extend(models.iter().cloned());
    }
    out
}

/// `expertEngines` as the snapshot carries it.
pub fn to_json(engines: &[ExpertEngine]) -> Value {
    Value::Array(
        engines
            .iter()
            .map(|e| json!({ "engine": e.engine.to_string(), "models": e.models }))
            .collect(),
    )
}

/// The person's pick at Start, checked against what this computer lists: the engine (the first listed when none
/// was named) and the model (`None` for the engine's own default). Refused in words when the engine or the model
/// isn't listed, or nothing is.
pub fn pick(
    engines: &[ExpertEngine],
    engine: Option<&str>,
    model: Option<&str>,
) -> Result<(EngineId, Option<String>), String> {
    let found = match engine {
        None => engines
            .first()
            .ok_or("This computer has no engine it can run an expert session on now.")?,
        Some(name) => {
            let id = engine_id_from_str(Some(name));
            engines
                .iter()
                .find(|e| e.engine == id && e.engine.to_string() == name)
                .ok_or_else(|| format!("This computer can't run {name} now."))?
        }
    };
    match model {
        None => Ok((found.engine, None)),
        Some(m) if found.models.iter().any(|x| x == m) => Ok((found.engine, Some(m.to_string()))),
        Some(m) => Err(format!("{} here has no model {m}.", found.engine)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use EngineId::*;

    fn models(pairs: &[(EngineId, &[&str])]) -> BTreeMap<EngineId, Vec<String>> {
        pairs
            .iter()
            .map(|(e, m)| (*e, m.iter().map(|s| s.to_string()).collect()))
            .collect()
    }

    #[test]
    fn the_computers_own_engine_comes_first_then_the_rest_in_order() {
        let got = list(&[SmartCoder, Claude, OpenCode, Pi], Some(OpenCode), &BTreeMap::new());
        let ids: Vec<_> = got.iter().map(|e| e.engine).collect();
        assert_eq!(ids, vec![OpenCode, Claude, Pi, SmartCoder]);
        let none_chosen: Vec<_> = list(&[Pi, Claude], None, &BTreeMap::new())
            .iter()
            .map(|e| e.engine)
            .collect();
        assert_eq!(none_chosen, vec![Claude, Pi]);
        let chosen_missing: Vec<_> = list(&[Pi], Some(Claude), &BTreeMap::new())
            .iter()
            .map(|e| e.engine)
            .collect();
        assert_eq!(
            chosen_missing,
            vec![Pi],
            "an engine that isn't passing is never listed, even when chosen"
        );
    }

    #[test]
    fn models_are_claudes_own_or_the_given_list_cleaned() {
        let m = models(&[
            (OpenCode, &["v100/qwen", "bad model", "v100/qwen", " local/x "]),
            (Pi, &[]),
        ]);
        let got = list(&[Claude, OpenCode, Pi], None, &m);
        assert_eq!(got[0].models, CLAUDE_MODELS.map(String::from).to_vec());
        assert_eq!(got[2].models, vec!["v100/qwen", "local/x"]);
        assert!(got[1].models.is_empty(), "pi comes before OpenCode");
        let long: Vec<String> = (0..400).map(|i| format!("p/m{i}")).collect();
        let lots = BTreeMap::from([(OpenCode, long)]);
        assert_eq!(list(&[OpenCode], None, &lots)[0].models.len(), MAX_MODELS);
    }

    #[test]
    fn the_snapshot_shape_names_each_engine_by_its_id() {
        let got = list(&[Claude, SmartCoder], None, &BTreeMap::new());
        assert_eq!(
            to_json(&got),
            json!([{ "engine": "claude", "models": ["sonnet", "opus", "haiku"] }, { "engine": "smart-coder", "models": [] }])
        );
    }

    #[test]
    fn a_pick_must_be_listed() {
        let engines = list(
            &[Claude, OpenCode],
            Some(OpenCode),
            &models(&[(OpenCode, &["v100/qwen"])]),
        );
        assert_eq!(pick(&engines, None, None), Ok((OpenCode, None)));
        assert_eq!(
            pick(&engines, Some("claude"), Some("opus")),
            Ok((Claude, Some("opus".into())))
        );
        assert_eq!(
            pick(&engines, Some("opencode"), Some("v100/qwen")),
            Ok((OpenCode, Some("v100/qwen".into())))
        );
        assert_eq!(
            pick(&engines, Some("pi"), None),
            Err("This computer can't run pi now.".into())
        );
        assert_eq!(
            pick(&engines, Some("steam"), None),
            Err("This computer can't run steam now.".into())
        );
        assert_eq!(
            pick(&engines, Some("opencode"), Some("gpt-9")),
            Err("opencode here has no model gpt-9.".into())
        );
        assert!(pick(&[], None, None).is_err());
    }

    #[test]
    fn tier_models_come_before_the_probed_ones_and_repeats_go() {
        let probed = models(&[
            (OpenCode, &["v100/qwen", "opencode/big-pickle"]),
            (Pi, &["local/sonnet"]),
        ]);
        let merged = merge_models(Some((OpenCode, vec!["opencode/big-pickle".into()])), &probed);
        assert_eq!(merged[&Pi], vec!["local/sonnet"]);
        let got = list(&[OpenCode, Pi], Some(OpenCode), &merged);
        assert_eq!(got[0].models, vec!["opencode/big-pickle", "v100/qwen"]);
        assert_eq!(got[1].models, vec!["local/sonnet"]);
        let tier_only = merge_models(Some((Codex, vec!["gpt-5".into()])), &BTreeMap::new());
        assert_eq!(tier_only, models(&[(Codex, &["gpt-5"])]));
        assert!(merge_models(None, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn model_ok_follows_model_id() {
        assert!(model_ok("anthropic/claude-opus-4-6") && model_ok("qwen3:8b") && model_ok("a@b.c"));
        assert!(!model_ok("") && !model_ok("two words") && !model_ok("x;rm") && !model_ok(&"m".repeat(201)));
        assert!(!model_ok("modèle"), "JavaScript's \\w takes ASCII only");
    }
}
