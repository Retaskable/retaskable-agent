//! The budget's shape and the plain-code check of what the drafter proposes (spec 06.11, "The budget").
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Every limit a budget may set, in the order they are shown and sent.
pub const KEYS: [&str; 10] = [
    "lines",
    "linesChanged",
    "files",
    "deps",
    "cpuPct",
    "memMb",
    "gpuPct",
    "vramMb",
    "ms",
    "kb",
];
/// The limits the diff measures, on any computer.
pub const CODE_KEYS: [&str; 4] = ["lines", "linesChanged", "files", "deps"];
/// The limits the project's envelope may name (`ms` is the plan's own workload, so it has none).
pub const ENVELOPE_KEYS: [&str; 5] = ["cpuPct", "memMb", "gpuPct", "vramMb", "kb"];

/// The longest `run` command kept, in UTF-16 units (the store counts a text like JavaScript's `length`).
pub const RUN_MAX: usize = 500;

/// A plan's budget, as `draft_report`'s `budget` carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    /// The limits that are set, by key.
    pub limits: BTreeMap<String, u64>,
    /// The command that prints the resource numbers: one JSON line last on stdout, such as `{"memMb": 180}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    #[serde(rename = "proposedBy", default = "agent")]
    pub proposed_by: String,
}

fn agent() -> String {
    "agent".to_string()
}

/// The biggest limit a key may carry. A number past it is cut to it, so a wild number never reaches the store.
pub fn cap(key: &str) -> u64 {
    match key {
        "gpuPct" => 100,
        "cpuPct" => 6_400,
        "files" => 10_000,
        "deps" => 1_000,
        "lines" | "linesChanged" => 1_000_000,
        "ms" => 86_400_000,
        _ => 10_000_000,
    }
}

/// A number the model gave, whole and inside its key's range, or `None` when it isn't a number (a string, `null`, a
/// negative, NaN). `deps` and `files` may be 0; every other limit must be at least 1.
pub fn clean_limit(key: &str, v: &Value) -> Option<u64> {
    let n = v.as_f64().filter(|n| n.is_finite() && *n >= 0.0)?;
    let n = n.round().min(cap(key) as f64) as u64;
    (n > 0 || matches!(key, "deps" | "files")).then_some(n)
}

impl Budget {
    /// The budget as the store sends it back (a draft's `budget`): every known key kept, nothing else; `None` when it
    /// has no limit.
    pub fn from_value(v: &Value) -> Option<Budget> {
        Self::sanitize(Some(v), &|_| true, &BTreeMap::new())
    }

    /// The model's `budget`, checked. A key counts only when `allow` says so; a limit above what the envelope has
    /// (`room`) is cut to it. `None` when nothing is left.
    pub fn sanitize(raw: Option<&Value>, allow: &dyn Fn(&str) -> bool, room: &BTreeMap<String, u64>) -> Option<Budget> {
        let raw = raw?.as_object()?;
        let limits_raw = raw.get("limits")?.as_object()?;
        let mut limits = BTreeMap::new();
        for key in KEYS {
            let Some(n) = limits_raw.get(key).and_then(|v| clean_limit(key, v)) else {
                continue;
            };
            if !allow(key) {
                continue;
            }
            limits.insert(key.to_string(), room.get(key).map_or(n, |r| n.min(*r)));
        }
        if limits.is_empty() {
            return None;
        }
        let run = raw
            .get("run")
            .and_then(Value::as_str)
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .map(|s| crate::text::truncate_utf16(&s, RUN_MAX))
            .filter(|s| !s.is_empty());
        Some(Budget {
            limits,
            run,
            proposed_by: agent(),
        })
    }

    /// The payload `draft_report`'s `budget` takes: `{ limits, run?, proposedBy: "agent" }`.
    pub fn to_value(&self) -> Value {
        let mut v = json!({ "limits": self.limits, "proposedBy": self.proposed_by });
        if let Some(run) = &self.run {
            v["run"] = json!(run);
        }
        v
    }
}

/// What the project's envelope names, as the store hands it over with the draft (`envelope`): the numbers of
/// [`ENVELOPE_KEYS`] that are set. An older store, or a project with no envelope, gives none.
pub fn envelope_of(other: &Map<String, Value>) -> BTreeMap<String, u64> {
    let Some(env) = other.get("envelope").and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    ENVELOPE_KEYS
        .iter()
        .filter_map(|k| Some((k.to_string(), clean_limit(k, env.get(*k)?)?)))
        .collect()
}

/// The size an item of the plan's breakdown is guessed at, in lines, when the drafter gave no `lines` limit.
fn size_lines(size: &str) -> u64 {
    match size {
        "S" => 100,
        "M" => 300,
        "L" => 800,
        _ => 1_500,
    }
}

/// The budget to propose for a plan: the drafter's own, checked ([`Budget::sanitize`]). Resource limits stay only
/// when the project's envelope names them (and are cut to what it has), and `ms` only beside a `run` command. A plan
/// that builds code (`sizes` lists its build steps' sizes) always has `lines` and `deps`: a missing `deps` is 0, a
/// missing `lines` is the sum of the steps' guessed sizes. A plan that builds no code gets only what the drafter said.
pub fn propose(raw: Option<&Value>, envelope: &BTreeMap<String, u64>, sizes: &[&str]) -> Option<Budget> {
    let has_run = raw
        .and_then(|r| r.get("run"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let allow = |key: &str| CODE_KEYS.contains(&key) || envelope.contains_key(key) || (key == "ms" && has_run);
    let mut budget = Budget::sanitize(raw, &allow, envelope);
    if sizes.is_empty() {
        return budget;
    }
    let b = budget.get_or_insert_with(|| Budget {
        limits: BTreeMap::new(),
        run: None,
        proposed_by: agent(),
    });
    b.limits.entry("deps".into()).or_insert(0);
    b.limits
        .entry("lines".into())
        .or_insert_with(|| sizes.iter().map(|s| size_lines(s)).sum::<u64>().min(cap("lines")));
    budget
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, u64)]) -> BTreeMap<String, u64> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn non_numbers_negatives_and_unknown_keys_are_dropped() {
        let raw = json!({ "limits": { "lines": "200", "files": -3, "deps": 0, "linesChanged": null, "bogus": 5, "kb": 1.0 } });
        let b = propose(Some(&raw), &env(&[]), &[]).unwrap();
        // `lines` is a string, `files` negative, `linesChanged` null, `bogus` unknown, `kb` has no envelope.
        assert_eq!(b.limits, env(&[("deps", 0)]));
    }

    #[test]
    fn numbers_are_rounded_and_clamped() {
        let raw = json!({ "limits": { "lines": 99_999_999, "files": 2.6, "deps": 5000 } });
        let b = propose(Some(&raw), &env(&[]), &[]).unwrap();
        assert_eq!(b.limits, env(&[("lines", 1_000_000), ("files", 3), ("deps", 1_000)]));
    }

    #[test]
    fn resource_limits_need_the_envelope_and_are_cut_to_it() {
        let raw = json!({ "limits": { "lines": 100, "memMb": 900, "cpuPct": 50, "gpuPct": 10 }, "run": "bench.sh" });
        let b = propose(Some(&raw), &env(&[("memMb", 512), ("cpuPct", 100)]), &[]).unwrap();
        assert_eq!(b.limits, env(&[("lines", 100), ("memMb", 512), ("cpuPct", 50)]));
        assert_eq!(b.run.as_deref(), Some("bench.sh"));
        // With no envelope at all, only the code limits stay.
        let b = propose(Some(&raw), &env(&[]), &[]).unwrap();
        assert_eq!(b.limits, env(&[("lines", 100)]));
    }

    #[test]
    fn ms_needs_a_run_command() {
        let with = json!({ "limits": { "ms": 800, "lines": 5 }, "run": "  ./t   --fast " });
        let b = propose(Some(&with), &env(&[]), &[]).unwrap();
        assert_eq!(b.limits.get("ms"), Some(&800));
        assert_eq!(b.run.as_deref(), Some("./t --fast"));
        let without = json!({ "limits": { "ms": 800, "lines": 5 } });
        assert!(
            !propose(Some(&without), &env(&[]), &[])
                .unwrap()
                .limits
                .contains_key("ms")
        );
    }

    #[test]
    fn the_run_command_is_cut_by_utf16_units() {
        let long = "😀".repeat(400);
        let raw = json!({ "limits": { "lines": 5 }, "run": long });
        let run = propose(Some(&raw), &env(&[]), &[]).unwrap().run.unwrap();
        assert_eq!(run.encode_utf16().count(), RUN_MAX);
        assert_eq!(run.chars().count(), 250);
    }

    #[test]
    fn a_plan_that_builds_code_always_has_lines_and_deps() {
        let b = propose(None, &env(&[]), &["S", "L"]).unwrap();
        assert_eq!(b.limits, env(&[("lines", 900), ("deps", 0)]));
        let raw = json!({ "limits": { "lines": 50, "deps": 2 } });
        let b = propose(Some(&raw), &env(&[]), &["XL"]).unwrap();
        assert_eq!(b.limits, env(&[("lines", 50), ("deps", 2)]));
        // No code built and nothing proposed: no budget.
        assert!(propose(None, &env(&[]), &[]).is_none());
        assert!(propose(Some(&json!({ "limits": {} })), &env(&[]), &[]).is_none());
        assert!(propose(Some(&json!("big")), &env(&[]), &[]).is_none());
    }

    #[test]
    fn the_payload_is_limits_run_and_proposed_by() {
        let b = Budget {
            limits: env(&[("lines", 200), ("deps", 0)]),
            run: Some("cargo run --bin bench".into()),
            proposed_by: "agent".into(),
        };
        assert_eq!(
            b.to_value(),
            json!({ "limits": { "deps": 0, "lines": 200 }, "run": "cargo run --bin bench", "proposedBy": "agent" })
        );
        let plain = Budget { run: None, ..b.clone() };
        assert!(plain.to_value().get("run").is_none());
        assert_eq!(Budget::from_value(&b.to_value()), Some(b));
    }

    #[test]
    fn the_envelope_is_read_leniently() {
        let other = json!({ "envelope": { "memMb": 512, "cpuPct": "100", "note": "1 core", "kb": 0 } });
        assert_eq!(envelope_of(other.as_object().unwrap()), env(&[("memMb", 512)]));
        assert!(envelope_of(&Map::new()).is_empty());
    }
}
