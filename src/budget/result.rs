//! The `budgetResult` of a plan (spec 06.11, "The result"): each limit beside what was measured, which keys are
//! over and which could not be measured here.
use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::model::{Budget, KEYS};

/// One limit and what was measured against it. `actual` and `ok` are `None` when it was not measured.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: String,
    pub limit: u64,
    pub actual: Option<f64>,
    pub ok: Option<bool>,
}

/// What `draft_report`'s `budgetResult` carries: `{ at, ok, rows, unmeasured, over }`.
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetResult {
    /// Epoch milliseconds.
    pub at: i64,
    /// No measured key is over its limit. A result with nothing measured is `ok` too: it blocks nothing.
    pub ok: bool,
    pub rows: Vec<Row>,
    pub unmeasured: Vec<String>,
    pub over: Vec<String>,
}

/// A number as JSON: a whole one with no `.0`.
fn number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 {
        json!(n as i64)
    } else {
        json!((n * 100.0).round() / 100.0)
    }
}

/// Builds the result: every limit of `budget` is a row, in [`KEYS`] order. A limit with no measured number is
/// unmeasured (`actual: null`, `ok: null`); a measured number above its limit is over.
pub fn build(budget: &Budget, measured: &BTreeMap<String, f64>, at: i64) -> BudgetResult {
    let mut rows = Vec::new();
    let (mut unmeasured, mut over) = (Vec::new(), Vec::new());
    for key in KEYS {
        let Some(limit) = budget.limits.get(key).copied() else {
            continue;
        };
        let actual = measured.get(key).copied().filter(|n| n.is_finite());
        let ok = actual.map(|a| a <= limit as f64);
        match ok {
            None => unmeasured.push(key.to_string()),
            Some(false) => over.push(key.to_string()),
            Some(true) => {}
        }
        rows.push(Row {
            key: key.to_string(),
            limit,
            actual,
            ok,
        });
    }
    BudgetResult {
        at,
        ok: over.is_empty(),
        rows,
        unmeasured,
        over,
    }
}

impl BudgetResult {
    /// Every limit is unmeasured: spec rule 5 wants a person to measure it on the real hardware.
    pub fn all_unmeasured(&self) -> bool {
        !self.rows.is_empty() && self.unmeasured.len() == self.rows.len()
    }

    /// The payload `draft_report`'s `budgetResult` takes.
    pub fn to_value(&self) -> Value {
        json!({
            "at": self.at,
            "ok": self.ok,
            "rows": self.rows.iter().map(|r| json!({
                "key": r.key,
                "limit": r.limit,
                "actual": r.actual.map(number),
                "ok": r.ok,
            })).collect::<Vec<_>>(),
            "unmeasured": self.unmeasured,
            "over": self.over,
        })
    }

    /// The overage in plain words, for the failed check the implementer is sent back with and the re-plan hint the
    /// store passes on: "Over its size limit: code added 320 (limit 200)." Empty when nothing is over.
    pub fn overage_text(&self) -> String {
        let parts: Vec<String> = self
            .rows
            .iter()
            .filter(|r| r.ok == Some(false))
            .map(|r| {
                format!(
                    "{} {} (limit {})",
                    super::text::words(&r.key),
                    r.actual.map_or(String::new(), |a| number(a).to_string()),
                    r.limit
                )
            })
            .collect();
        if parts.is_empty() {
            return String::new();
        }
        format!(
            "This change is over the size limit set for its plan: {}.",
            parts.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget(pairs: &[(&str, u64)]) -> Budget {
        Budget {
            limits: pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            run: None,
            proposed_by: "agent".into(),
        }
    }

    fn measured(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn within_limits_is_ok_with_a_row_per_limit_in_key_order() {
        let r = build(
            &budget(&[("deps", 0), ("lines", 200)]),
            &measured(&[("lines", 120.0), ("deps", 0.0)]),
            7,
        );
        assert!(r.ok && r.over.is_empty() && r.unmeasured.is_empty());
        assert_eq!(
            r.rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
            ["lines", "deps"]
        );
        assert_eq!(r.rows[0].ok, Some(true));
        assert!(r.overage_text().is_empty());
    }

    #[test]
    fn a_measured_number_over_its_limit_fails_and_equal_passes() {
        let r = build(
            &budget(&[("lines", 200), ("files", 3)]),
            &measured(&[("lines", 320.0), ("files", 3.0)]),
            7,
        );
        assert!(!r.ok);
        assert_eq!(r.over, ["lines"]);
        assert_eq!(r.rows[1].ok, Some(true));
        assert_eq!(
            r.overage_text(),
            "This change is over the size limit set for its plan: code added 320 (limit 200)."
        );
    }

    #[test]
    fn an_unmeasured_limit_is_listed_and_never_fails() {
        let r = build(
            &budget(&[("lines", 200), ("memMb", 512)]),
            &measured(&[("lines", 10.0)]),
            7,
        );
        assert!(r.ok);
        assert_eq!(r.unmeasured, ["memMb"]);
        assert_eq!((r.rows[1].actual, r.rows[1].ok), (None, None));
        assert!(!r.all_unmeasured());
        let none = build(&budget(&[("memMb", 512), ("cpuPct", 50)]), &measured(&[]), 7);
        assert!(none.ok && none.all_unmeasured());
    }

    #[test]
    fn a_measured_key_over_beside_an_unmeasured_one_still_fails() {
        let r = build(&budget(&[("deps", 0), ("memMb", 64)]), &measured(&[("deps", 2.0)]), 7);
        assert!(!r.ok);
        assert_eq!(
            (r.over.clone(), r.unmeasured.clone()),
            (vec!["deps".to_string()], vec!["memMb".to_string()])
        );
    }

    #[test]
    fn the_payload_is_exactly_at_ok_rows_unmeasured_over() {
        let r = build(
            &budget(&[("lines", 200), ("memMb", 512)]),
            &measured(&[("lines", 320.0)]),
            1234,
        );
        assert_eq!(
            r.to_value(),
            json!({
                "at": 1234,
                "ok": false,
                "rows": [
                    { "key": "lines", "limit": 200, "actual": 320, "ok": false },
                    { "key": "memMb", "limit": 512, "actual": null, "ok": null }
                ],
                "unmeasured": ["memMb"],
                "over": ["lines"]
            })
        );
    }

    #[test]
    fn a_fractional_measure_keeps_two_decimals() {
        let r = build(&budget(&[("cpuPct", 50)]), &measured(&[("cpuPct", 34.567)]), 1);
        assert_eq!(r.to_value()["rows"][0]["actual"], json!(34.57));
    }
}
