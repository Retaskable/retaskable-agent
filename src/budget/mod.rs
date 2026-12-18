//! The plan budget (docs/specs/agent/06.11-plan-budget.md; Retaskable.com's idea-plan-done.md section 9): a plan carries
//! limits its finished work must stay inside. The drafter proposes them ([`model::propose`]), the implementer is told
//! them ([`text`]), the checks step measures the diff and the plan's `run` command ([`diff`], [`deps`], [`run`]) and
//! builds the `budgetResult` ([`result`]), and a measured key over its limit fails the check ([`check`]). Plain code
//! throughout: no model measures anything. What is kept between the steps is in [`kept`].
pub mod check;
pub mod deps;
pub mod diff;
pub mod kept;
pub mod model;
pub mod result;
pub mod run;
pub mod text;

pub use model::{Budget, KEYS};
pub use result::{BudgetResult, Row};
