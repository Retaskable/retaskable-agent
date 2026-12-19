//! The budget check of an item (spec 06.11, "Measuring" and "Failing"): after the item's change is built and before it
//! goes on to review and merge, its diff is counted, the plan's `run` command is run, and the plan's whole size so far
//! is held to its limits. A key measured over its limit is a failed blocking check named `budget`, so the item goes back
//! to its implementer by the same path as any failed check, with the overage in plain words.
use std::collections::BTreeMap;
use std::path::Path;

use super::model::{Budget, CODE_KEYS};
use super::result::{self, BudgetResult};
use super::{diff, kept, run};
use crate::checks::CheckRun;

/// The name of the failed check.
pub const NAME: &str = "budget";

/// What measuring one item found.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    pub result: BudgetResult,
    /// The failed check to add to the item's checks, when a measured key is over.
    pub failed: Option<CheckRun>,
}

/// The failed check for a result that has a key over: blocking, with the overage and the rule as its output.
pub fn failed_check(result: &BudgetResult, seconds: f64) -> Option<CheckRun> {
    if result.ok {
        return None;
    }
    Some(CheckRun {
        name: NAME.into(),
        command: "plan size budget".into(),
        blocking: true,
        exit_code: 1,
        timed_out: false,
        output_tail: format!(
            "{}\nThe plan's limits are for the whole plan, so this counts what its other items added too. {}.\nTrim: remove what this replaces, add no dependency the plan doesn't name, and commit.",
            result.overage_text(),
            super::text::RULE
        ),
        preexisting: false,
        seconds,
    })
}

/// Measures the plan's budget for `item` in `lane`. `measured` is what the item's diff counted (`None` when git
/// couldn't say: those keys are unmeasured), `run_numbers` what the `run` command printed.
pub fn evaluate(
    budget: &Budget,
    tallied: Option<&BTreeMap<String, f64>>,
    run_numbers: &BTreeMap<String, f64>,
    at: i64,
) -> BudgetResult {
    let mut numbers: BTreeMap<String, f64> = run_numbers
        .iter()
        .filter(|(k, _)| !CODE_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    numbers.extend(tallied.into_iter().flatten().map(|(k, v)| (k.clone(), *v)));
    result::build(budget, &numbers, at)
}

/// The whole check for an item of a plan that has a budget: `None` when the plan has none here. `run_allowed` is
/// false while the project's commands are not approved on this computer: the `run` command is then not run and its
/// keys are unmeasured. Blocking work (git, a command): call it from `spawn_blocking`.
pub fn check_item(
    project_dir: &Path,
    plan: &str,
    item: &str,
    lane: &Path,
    base_branch: &str,
    run_allowed: bool,
) -> Option<Checked> {
    let budget = kept::budget(project_dir, plan)?;
    let began = std::time::Instant::now();
    let tallied = match diff::measure(lane, base_branch) {
        Ok(counts) => Some(kept::tally(project_dir, plan, item, &counts.measured())),
        Err(e) => {
            tracing::warn!("couldn't count {item}'s size for plan {plan}: {e:#}");
            None
        }
    };
    let numbers = match (&budget.run, run_allowed) {
        (Some(command), true) => run::run(command, lane, run::TIMEOUT),
        _ => BTreeMap::new(),
    };
    let at = crate::telemetry::now_ms();
    let result = evaluate(&budget, tallied.as_ref(), &numbers, at);
    kept::put_result(project_dir, plan, &result, at / 1000);
    let failed = failed_check(&result, began.elapsed().as_secs_f64());
    Some(Checked { result, failed })
}

/// The line the item's history gets: `Size: code added 120 of 200, memory not measured here`.
pub fn note(result: &BudgetResult) -> String {
    let parts: Vec<String> = result
        .rows
        .iter()
        .map(|r| match r.actual {
            Some(a) => format!("{} {} of {}", super::text::words(&r.key), a.round() as i64, r.limit),
            None => format!("{} not measured here", super::text::words(&r.key)),
        })
        .collect();
    format!("Size: {}", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget(v: serde_json::Value) -> Budget {
        Budget::from_value(&v).unwrap()
    }

    fn nums(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn an_over_key_is_a_failed_blocking_check_that_names_it() {
        let b = budget(serde_json::json!({ "limits": { "lines": 100, "deps": 0 } }));
        let r = evaluate(&b, Some(&nums(&[("lines", 140.0), ("deps", 0.0)])), &nums(&[]), 1);
        let check = failed_check(&r, 0.5).unwrap();
        assert!(check.blocking && !check.passed() && check.name == "budget");
        assert!(check.output_tail.contains("code added 140 (limit 100)"));
        assert!(check.output_tail.contains("trim, do not add"));
        assert!(
            failed_check(
                &evaluate(&b, Some(&nums(&[("lines", 90.0), ("deps", 0.0)])), &nums(&[]), 1),
                0.0
            )
            .is_none()
        );
    }

    #[test]
    fn the_run_commands_numbers_cannot_override_the_diffs() {
        let b = budget(serde_json::json!({ "limits": { "lines": 100 } }));
        let r = evaluate(&b, Some(&nums(&[("lines", 140.0)])), &nums(&[("lines", 1.0)]), 1);
        assert_eq!(r.over, ["lines"]);
    }

    #[test]
    fn a_git_that_could_not_count_leaves_the_code_keys_unmeasured_and_the_plan_passing() {
        let b = budget(serde_json::json!({ "limits": { "lines": 100, "memMb": 64 } }));
        let r = evaluate(&b, None, &nums(&[("memMb", 32.0)]), 1);
        assert!(r.ok);
        assert_eq!(r.unmeasured, ["lines"]);
        assert_eq!(
            note(&r),
            "Size: code added not measured here, peak memory (MB) 32 of 64"
        );
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        assert!(
            crate::spawn::command("git")
                .current_dir(dir)
                .args(["-c", "user.email=a@b", "-c", "user.name=t"])
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }

    /// The orchestrator-level case with a fake plan: two items of one plan build in two lanes; the second pushes the
    /// plan's total over, and the budget fails it; the result is kept to send.
    #[test]
    fn two_items_of_a_plan_are_held_to_one_budget() {
        let data = tempfile::tempdir().unwrap();
        let lane = tempfile::tempdir().unwrap();
        let p = lane.path();
        git_ok(p, &["init", "-q", "-b", "main"]);
        std::fs::write(p.join("a.rs"), "x\n").unwrap();
        git_ok(p, &["add", "-A"]);
        git_ok(p, &["commit", "-q", "-m", "base"]);
        git_ok(p, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        kept::put_budget(
            data.path(),
            "draft-9",
            &budget(serde_json::json!({ "limits": { "lines": 10, "deps": 0 } })),
        );
        std::fs::write(p.join("b.rs"), "l\n".repeat(6)).unwrap();
        git_ok(p, &["add", "-A"]);
        git_ok(p, &["commit", "-q", "-m", "item one"]);
        let one = check_item(data.path(), "draft-9", "one", p, "main", true).unwrap();
        assert!(one.failed.is_none() && one.result.ok, "{:?}", one.result);
        // The second item is measured in its own lane (here the same folder, reset to base): 6 more lines.
        git_ok(p, &["reset", "-q", "--hard", "refs/remotes/origin/main"]);
        std::fs::write(p.join("c.rs"), "l\n".repeat(6)).unwrap();
        git_ok(p, &["add", "-A"]);
        git_ok(p, &["commit", "-q", "-m", "item two"]);
        let two = check_item(data.path(), "draft-9", "two", p, "main", true).unwrap();
        assert_eq!(two.result.over, ["lines"]);
        assert!(
            two.failed
                .is_some_and(|c| c.output_tail.contains("code added 12 (limit 10)"))
        );
        let owed = kept::owed(data.path(), crate::telemetry::now_secs());
        assert_eq!(owed.len(), 1);
        assert_eq!(owed[0].1.result["over"], serde_json::json!(["lines"]));
        // A plan with no budget changes nothing.
        assert!(check_item(data.path(), "draft-none", "x", p, "main", true).is_none());
    }
}
