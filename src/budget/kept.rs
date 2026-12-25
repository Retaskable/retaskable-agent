//! What the budget keeps between its steps, in the project's folder under `budget/` (a file per plan and kind, written
//! whole and read from disk each time, so the drafter's task, the checks step and the project loop share nothing in
//! memory): the plan's budget (`<plan>.budget.json`, written when the plan is reported and renewed from the store's
//! `drafts`), what each of its items measured so far (`<plan>.tally.json`, so a plan built in several items is
//! counted as a whole) and the `budgetResult` owed to the store (`<plan>.result.json`).
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::model::Budget;
use super::result::BudgetResult;

/// The most a result is kept and sent again for.
pub const RESULT_KEPT_SECS: i64 = 24 * 60 * 60;

fn dir(project_dir: &Path) -> PathBuf {
    project_dir.join("budget")
}

/// A plan id as a file name: ids are `draft-…` words, anything else becomes `_`.
fn file(project_dir: &Path, plan: &str, kind: &str) -> PathBuf {
    let safe: String = plan
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir(project_dir).join(format!("{safe}.{kind}.json"))
}

fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn write(path: &Path, value: &Value) {
    if let Err(e) = crate::fs_util::write_json_atomic(path, value, false) {
        tracing::warn!("saving {} failed: {e:#}", path.display());
    }
}

/// Keeps the plan's budget.
pub fn put_budget(project_dir: &Path, plan: &str, budget: &Budget) {
    write(&file(project_dir, plan, "budget"), &budget.to_value());
}

/// The plan's budget, if it has one here.
pub fn budget(project_dir: &Path, plan: &str) -> Option<Budget> {
    Budget::from_value(&read::<Value>(&file(project_dir, plan, "budget"))?)
}

/// The plans that have a budget here.
pub fn plans(project_dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir(project_dir))
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let name = e.ok()?.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".budget.json").map(str::to_string)
        })
        .collect()
}

/// The block a fresh implementer session gets after "Where to start": its plan's budget in words, or nothing when the
/// plan has none (or the item belongs to no plan). `with` is the text already there, which the block follows.
pub fn with_budget_text(project_dir: &Path, plan: Option<&str>, with: String) -> String {
    let Some(b) = plan.and_then(|p| budget(project_dir, p)) else {
        return with;
    };
    let block = super::text::implementer_text(&b);
    if crate::text::is_blank(&with) {
        block
    } else {
        format!("{with}\n\n{block}")
    }
}

/// What one item measured of a plan's size: counted numbers by key.
pub type Tally = BTreeMap<String, BTreeMap<String, f64>>;

/// Records what `item` measured and answers the plan's total: the sum of every item's counts (`lines`, `linesChanged`,
/// `files`, `deps`), so a plan built in several items is held to its budget as a whole. An item measured again replaces
/// its own earlier numbers.
pub fn tally(project_dir: &Path, plan: &str, item: &str, counted: &BTreeMap<String, f64>) -> BTreeMap<String, f64> {
    let path = file(project_dir, plan, "tally");
    let mut all: Tally = read(&path).unwrap_or_default();
    all.insert(item.to_string(), counted.clone());
    write(&path, &serde_json::to_value(&all).unwrap_or_default());
    total(&all)
}

/// The sum over items, key by key.
pub fn total(all: &Tally) -> BTreeMap<String, f64> {
    let mut sum = BTreeMap::new();
    for counts in all.values() {
        for (k, v) in counts {
            *sum.entry(k.clone()).or_insert(0.0) += v;
        }
    }
    sum
}

/// A result owed to the store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Owed {
    pub result: Value,
    /// Epoch seconds, when it was first kept.
    pub since: i64,
}

/// Keeps the plan's result to send, replacing the one before it (its `since` stays while the result is unsent).
pub fn put_result(project_dir: &Path, plan: &str, result: &BudgetResult, now: i64) {
    let path = file(project_dir, plan, "result");
    let since = read::<Owed>(&path).map_or(now, |o| o.since);
    write(
        &path,
        &serde_json::to_value(Owed {
            result: result.to_value(),
            since,
        })
        .unwrap_or_default(),
    );
}

/// The results owed, by plan; one kept longer than [`RESULT_KEPT_SECS`] is dropped.
pub fn owed(project_dir: &Path, now: i64) -> Vec<(String, Owed)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir(project_dir)).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(plan) = name.strip_suffix(".result.json") else {
            continue;
        };
        match read::<Owed>(&e.path()) {
            Some(o) if now - o.since <= RESULT_KEPT_SECS => out.push((plan.to_string(), o)),
            _ => {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    out.sort_by_key(|(_, o)| o.since);
    out
}

/// The store took the result (or refused it for good).
pub fn sent(project_dir: &Path, plan: &str) {
    let _ = std::fs::remove_file(file(project_dir, plan, "result"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::result::build;

    fn counts(lines: f64, deps: f64) -> BTreeMap<String, f64> {
        [("lines".to_string(), lines), ("deps".to_string(), deps)].into()
    }

    #[test]
    fn a_budget_is_kept_and_listed() {
        let dir = tempfile::tempdir().unwrap();
        let b = Budget::from_value(&serde_json::json!({ "limits": { "lines": 50 }, "run": "x" })).unwrap();
        assert!(budget(dir.path(), "draft-1").is_none() && plans(dir.path()).is_empty());
        put_budget(dir.path(), "draft-1", &b);
        assert_eq!(budget(dir.path(), "draft-1"), Some(b));
        assert_eq!(plans(dir.path()), ["draft-1"]);
    }

    #[test]
    fn items_of_one_plan_are_summed_and_an_item_measured_again_replaces_itself() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(tally(dir.path(), "p", "a", &counts(100.0, 1.0))["lines"], 100.0);
        let t = tally(dir.path(), "p", "b", &counts(50.0, 0.0));
        assert_eq!((t["lines"], t["deps"]), (150.0, 1.0));
        assert_eq!(tally(dir.path(), "p", "a", &counts(20.0, 0.0))["lines"], 70.0);
        // Another plan starts from nothing.
        assert_eq!(tally(dir.path(), "q", "a", &counts(5.0, 0.0))["lines"], 5.0);
    }

    #[test]
    fn a_result_is_owed_until_sent_and_not_for_more_than_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let b = Budget::from_value(&serde_json::json!({ "limits": { "lines": 50 } })).unwrap();
        let r = build(&b, &counts(10.0, 0.0), 5);
        put_result(dir.path(), "p", &r, 1_000);
        put_result(dir.path(), "p", &r, 2_000);
        let owed_now = owed(dir.path(), 3_000);
        assert_eq!(owed_now.len(), 1);
        assert_eq!(owed_now[0].1.since, 1_000);
        assert_eq!(owed_now[0].1.result["ok"], true);
        assert!(owed(dir.path(), 1_000 + RESULT_KEPT_SECS + 1).is_empty());
        put_result(dir.path(), "p", &r, 5);
        sent(dir.path(), "p");
        assert!(owed(dir.path(), 6).is_empty());
    }

    #[test]
    fn a_plan_id_cannot_climb_out_of_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let b = Budget::from_value(&serde_json::json!({ "limits": { "lines": 1 } })).unwrap();
        put_budget(dir.path(), "../../evil", &b);
        assert!(dir.path().join("budget").read_dir().unwrap().count() == 1);
    }
}
