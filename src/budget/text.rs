//! The budget in words: for the drafter (the envelope and what earlier plans measured), for the implementer (its
//! plan's limits and the rule) and for the plain names of the keys.
use serde_json::{Map, Value};

use super::model::{Budget, ENVELOPE_KEYS, KEYS, envelope_of};
use crate::text::truncate;

/// The rule the implementer prompts carry, with or without a budget named.
pub const RULE: &str = "trim, do not add; remove what this replaces; do not add a dependency unless the plan says so";

const HISTORY_MAX: usize = 5;
const NOTE_MAX: usize = 300;

/// A key in plain words.
pub fn words(key: &str) -> &'static str {
    match key {
        "lines" => "code added",
        "linesChanged" => "code changed",
        "files" => "new files",
        "deps" => "new dependencies",
        "cpuPct" => "peak processor use (percent of one core)",
        "memMb" => "peak memory (MB)",
        "gpuPct" => "peak graphics processor use (percent)",
        "vramMb" => "peak graphics memory (MB)",
        "ms" => "time of the plan's workload (ms)",
        "kb" => "size of what is shipped (KB)",
        _ => "other",
    }
}

fn one_line(s: &str) -> String {
    truncate(&s.split_whitespace().collect::<Vec<_>>().join(" "), NOTE_MAX)
}

fn number(n: f64) -> String {
    if n.fract() == 0.0 {
        format!("{}", n as i64)
    } else {
        format!("{n:.1}")
    }
}

/// The block the drafter's prompt gets after the planning notes: the project's envelope when the store sent one, and
/// the sizes the project's last plans measured against their limits, newest first (`budgetHistory`: `[{ title?,
/// budgetResult: { rows: [{ key, limit, actual }] } }]`). Empty when the draft carries neither, as from an older store.
pub fn context_text(other: &Map<String, Value>) -> String {
    let mut blocks = Vec::new();
    if let Some(env) = other.get("envelope").and_then(Value::as_object) {
        let named = envelope_of(other);
        let note = env
            .get("note")
            .and_then(Value::as_str)
            .map(one_line)
            .unwrap_or_default();
        if !named.is_empty() || !note.is_empty() {
            let limits: Vec<String> = ENVELOPE_KEYS
                .iter()
                .filter_map(|k| Some(format!("{}: {}", words(k), named.get(*k)?)))
                .collect();
            let mut text = String::from("The project's envelope, the hardware and size the whole project must run in");
            if !note.is_empty() {
                text += &format!(" ({note})");
            }
            text += if limits.is_empty() {
                "."
            } else {
                ". Your plan's resource limits stay inside it, and only these may be limited:"
            };
            if !limits.is_empty() {
                text += &format!(
                    "\n{}",
                    limits.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n")
                );
            }
            blocks.push(text);
        }
    }
    let history: Vec<String> = other
        .get("budgetHistory")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(history_line).take(HISTORY_MAX).collect())
        .unwrap_or_default();
    if !history.is_empty() {
        blocks.push(format!(
            "What the project's last plans measured against their size limits, newest first. Propose limits that track what the project really uses (step 10):\n{}",
            history.join("\n")
        ));
    }
    blocks.join("\n\n")
}

fn history_line(entry: &Value) -> Option<String> {
    let rows = entry.get("budgetResult")?.get("rows")?.as_array()?;
    let parts: Vec<String> = rows
        .iter()
        .filter_map(|r| {
            let key = r.get("key")?.as_str().filter(|k| KEYS.contains(k))?;
            let limit = r.get("limit")?.as_f64()?;
            Some(match r.get("actual").and_then(Value::as_f64) {
                Some(a) => format!("{} {} of {}", words(key), number(a), number(limit)),
                None => format!("{} not measured, limit {}", words(key), number(limit)),
            })
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    let title = entry
        .get("title")
        .and_then(Value::as_str)
        .map(one_line)
        .filter(|t| !t.is_empty());
    Some(format!(
        "- {}{}",
        title.map(|t| format!("{t}: ")).unwrap_or_default(),
        parts.join("; ")
    ))
}

/// The block an implementer session is told after its brief: the plan's limits and the rule. Empty for no budget.
pub fn implementer_text(budget: &Budget) -> String {
    let limits: Vec<String> = KEYS
        .iter()
        .filter_map(|k| Some(format!("- {}: at most {}", words(k), budget.limits.get(*k)?)))
        .collect();
    format!(
        "## This plan's size budget\n\nThe plan this work belongs to has size limits (tests, docs, lockfiles and generated files are not counted, so never skip a test to stay small). Retaskable measures the finished work against them and sends it back when one is over, so stay inside them: {RULE}.\n{}",
        limits.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn other(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn nothing_from_an_older_store_adds_nothing() {
        assert_eq!(context_text(&Map::new()), "");
        assert_eq!(
            context_text(&other(json!({ "envelope": "big", "budgetHistory": 3 }))),
            ""
        );
        assert_eq!(context_text(&other(json!({ "envelope": {}, "budgetHistory": [] }))), "");
    }

    #[test]
    fn the_envelope_names_what_may_be_limited() {
        let t = context_text(&other(
            json!({ "envelope": { "memMb": 512, "cpuPct": 100, "note": "on-prem box,\n 1 core" } }),
        ));
        assert!(t.contains("(on-prem box, 1 core)"));
        assert!(t.contains("- peak memory (MB): 512") && t.contains("- peak processor use (percent of one core): 100"));
        assert!(!t.contains("graphics"));
    }

    #[test]
    fn history_lists_what_was_measured_newest_first_and_skips_junk() {
        let t = context_text(&other(json!({ "budgetHistory": [
            { "title": "Search", "budgetResult": { "rows": [
                { "key": "lines", "limit": 200, "actual": 120 },
                { "key": "memMb", "limit": 512, "actual": null },
                { "key": "weird", "limit": 1, "actual": 1 } ] } },
            { "title": "no rows" },
            { "budgetResult": { "rows": [ { "key": "deps", "limit": 0, "actual": 0 } ] } }
        ] })));
        assert!(t.contains("- Search: code added 120 of 200; peak memory (MB) not measured, limit 512"));
        assert!(t.contains("- new dependencies 0 of 0"));
        assert!(!t.contains("no rows") && !t.contains("weird"));
    }

    #[test]
    fn at_most_five_plans_of_history() {
        let entry = json!({ "budgetResult": { "rows": [ { "key": "lines", "limit": 9, "actual": 1 } ] } });
        let t = context_text(&other(json!({ "budgetHistory": vec![entry; 8] })));
        assert_eq!(t.matches("- code added").count(), 5);
    }

    #[test]
    fn the_implementer_is_told_the_limits_and_the_rule() {
        let b = Budget::from_value(&json!({ "limits": { "lines": 200, "deps": 0 } })).unwrap();
        let t = implementer_text(&b);
        assert!(t.contains("- code added: at most 200") && t.contains("- new dependencies: at most 0"));
        assert!(t.contains(RULE));
    }
}
