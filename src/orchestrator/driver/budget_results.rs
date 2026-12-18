//! The plans' size results go to the store (spec 06.11, "Measuring"): the checks step keeps a plan's `budgetResult` in the
//! project's folder (`budget::kept`) as it measures each item, and this pass sends what is kept (`draft_report` with only
//! `budgetResult`) until the store answers. The same pass renews each kept budget from the store's own copy of the plan,
//! so a person's "allow the bigger size" reaches the next measure. A store that can't be reached keeps the result and
//! sends it on the next pass; a refusal that sending again can't change drops it with an error log.
use super::Shared;
use super::project::ProjectLoop;
use crate::budget::{Budget, kept};
use crate::telemetry::now_secs;

impl ProjectLoop {
    pub(super) async fn send_budget_results(&mut self, shared: &Shared<'_>) {
        let dir = self.store.dir().to_path_buf();
        let plans = kept::plans(&dir);
        let owed = kept::owed(&dir, now_secs());
        if plans.is_empty() && owed.is_empty() || shared.stopping {
            return;
        }
        let Some((repo, token)) = self.decisions_link(shared).await else {
            return;
        };
        let token = Some(token.as_str());
        if !plans.is_empty()
            && let Ok(drafts) = self.client.drafts(repo, token).await
        {
            for draft in drafts.iter().filter(|d| plans.contains(&d.id)) {
                let theirs = draft.budget.as_ref().and_then(Budget::from_value);
                if let Some(b) = theirs.filter(|b| kept::budget(&dir, &draft.id).as_ref() != Some(b)) {
                    kept::put_budget(&dir, &draft.id, &b);
                }
            }
        }
        for (plan, o) in owed {
            match self.client.draft_budget_result(repo, token, &plan, &o.result).await {
                Ok(()) => kept::sent(&dir, &plan),
                Err(e) if super::revise::definite(&e) => {
                    tracing::warn!("{}: the store refused plan {plan}'s size result: {e}", self.id);
                    self.store_error("draft_report", &e);
                    kept::sent(&dir, &plan);
                }
                Err(e) => {
                    tracing::warn!("{}: plan {plan}'s size result will be sent again: {e}", self.id);
                    self.store_error("draft_report", &e);
                }
            }
        }
    }
}
