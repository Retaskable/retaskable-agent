//! Store failures met in a spawned task, which has no event log: the task keeps them here and its project's loop
//! writes them as `store_error` events on its next pass (agent-telemetry.md section 3.3).
use std::sync::{Arc, Mutex};

use super::BacklogError;

/// One failed store operation: its name, the draft or ask it was for, the store's refusal code and the message.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub op: String,
    pub item: String,
    pub code: Option<String>,
    pub error: String,
}

/// A shared list of [`Failure`]s; clones share it.
#[derive(Debug, Clone, Default)]
pub struct Failures(Arc<Mutex<Vec<Failure>>>);

impl Failures {
    pub fn add(&self, op: &str, item: &str, e: &BacklogError) {
        let failure = Failure {
            op: op.into(),
            item: item.into(),
            code: e.code().map(str::to_string),
            error: e.to_string(),
        };
        crate::sync::lock(&self.0).push(failure);
    }

    /// Everything added since the last call.
    pub fn take(&self) -> Vec<Failure> {
        std::mem::take(&mut *crate::sync::lock(&self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused() -> BacklogError {
        BacklogError::BadAnswer {
            status: 409,
            code: Some("conflict".into()),
            message: "nope".into(),
        }
    }

    #[test]
    fn add_records_op_item_code_and_message() {
        let failures = Failures::default();
        let e = refused();
        failures.add("claim", "draft-1", &e);
        assert_eq!(
            failures.take(),
            vec![Failure {
                op: "claim".into(),
                item: "draft-1".into(),
                code: Some("conflict".into()),
                error: e.to_string(),
            }]
        );
    }

    #[test]
    fn an_unreachable_store_has_no_code() {
        let failures = Failures::default();
        failures.add("post", "ask-2", &BacklogError::Unreachable("timeout".into()));
        let taken = failures.take();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].code, None);
    }

    #[test]
    fn take_drains_in_order_and_leaves_it_empty() {
        let failures = Failures::default();
        failures.add("a", "1", &refused());
        failures.add("b", "2", &refused());
        let ops: Vec<_> = failures.take().into_iter().map(|f| f.op).collect();
        assert_eq!(ops, ["a", "b"]);
        assert!(failures.take().is_empty());
    }

    #[test]
    fn clones_share_the_list() {
        let failures = Failures::default();
        let clone = failures.clone();
        clone.add("a", "1", &refused());
        assert_eq!(failures.take().len(), 1);
        assert!(clone.take().is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused() -> BacklogError {
        BacklogError::BadAnswer {
            status: 400,
            code: Some("bad_request".into()),
            message: "nope".into(),
        }
    }

    #[test]
    fn a_default_list_keeps_nothing() {
        let failures = Failures::default();
        failures.add("draft", "d1", &refused());
        assert!(failures.take().is_empty());
    }

    #[test]
    fn when_off_keeps_nothing_even_if_the_list_was_on() {
        let on = Failures::default().when(true);
        let off = on.when(false);
        off.add("draft", "d1", &refused());
        assert!(on.take().is_empty());
    }

    #[test]
    fn records_the_op_item_code_and_message() {
        let failures = Failures::default().when(true);
        failures.add("draft", "d1", &refused());
        failures.add("ask", "a1", &BacklogError::Unreachable("timeout".into()));
        assert_eq!(
            failures.take(),
            vec![
                Failure {
                    op: "draft".into(),
                    item: "d1".into(),
                    code: Some("bad_request".into()),
                    error: "the backlog store answered 400: nope".into(),
                },
                Failure {
                    op: "ask".into(),
                    item: "a1".into(),
                    code: None,
                    error: "couldn't reach the backlog store: timeout".into(),
                },
            ]
        );
    }

    #[test]
    fn take_empties_the_list_and_clones_share_it() {
        let base = Failures::default();
        let task = base.when(true);
        task.add("ask", "a1", &refused());
        assert_eq!(base.clone().take().len(), 1);
        assert!(task.take().is_empty());
    }
}
