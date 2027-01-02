//! The engine start rules in the project loop (docs/specs/engines/03-choosing-the-engine.md sections 3.2 and 3.5),
//! new work only takes a lane whose own engine may start now.
use std::collections::BTreeSet;
use std::time::Instant;

use super::Shared;
use super::project::ProjectLoop;
use crate::engines::start_rules::{
    Checked, engine_now, engines_out, engines_out_for_fall_over, engines_used_here, may_start,
};
use crate::engines::{EngineId, Role, engine_for, program_of};
use crate::lane_pool::LanePool;
use crate::orchestrator::{Action, decide_where};

/// Which engines this computer uses, and which of them are out right now.
pub(super) struct StartGate {
    used: Vec<EngineId>,
    out: BTreeSet<EngineId>,
    /// `out` plus Claude at the weekly cutoff: what `engine_now` falls over from (the cutoff holds nothing back).
    fall: BTreeSet<EngineId>,
    /// Whether Claude is out because it's signed out here (a fresh check or the cached until), not a usage limit:
    /// kept for [`Self::why_out`]'s wording.
    claude_signed_out: bool,
}

impl StartGate {
    pub(super) fn new(lp: &ProjectLoop, pool: &LanePool, shared: &Shared<'_>) -> StartGate {
        StartGate::for_lanes(lp, pool.rules().lanes, shared)
    }

    /// `new`, for a pass that knows the computer's lane count but holds no pool.
    pub(super) fn for_lanes(lp: &ProjectLoop, lanes: u32, shared: &Shared<'_>) -> StartGate {
        let checked = Checked::of(&shared.links.checks);
        let used = engines_used_here(&shared.links.engine_choice, lp.project.engines.as_ref(), lanes, checked);
        let now = Instant::now();
        let out = engines_out(shared.engine_limits, *shared.claude_signed_out_until, checked, now);
        let fall = engines_out_for_fall_over(shared.engine_limits, *shared.claude_signed_out_until, checked, now);
        let claude_signed_out =
            checked.claude_signed_out || shared.claude_signed_out_until.is_some_and(|until| until > now);
        StartGate {
            used,
            out,
            fall,
            claude_signed_out,
        }
    }

    /// Whether new work may start in `lane`: its engine, after `engine_now`, isn't out.
    pub(super) fn lane_may_start(&self, lp: &ProjectLoop, shared: &Shared<'_>, lane: u32) -> bool {
        !self.holds(lp, shared, lane)
    }

    /// The engine a fresh session in `lane` starts on.
    pub(super) fn engine_now(&self, lp: &ProjectLoop, shared: &Shared<'_>, lane: u32) -> EngineId {
        let chosen = program_of(engine_for(
            &shared.links.engine_choice,
            lp.project.engines.as_ref(),
            Role::Implementer,
            Some(lane),
        ));
        engine_now(chosen, &self.used, &self.fall)
    }

    /// What a new session of `role` does now: `None` while its engine is out; else `Some(engine)`, the one to start
    /// on when that isn't the role's chosen one. Only a fresh session (`switch`) moves to `engine_now`; a
    /// resume keeps the engine it ran on and waits while that is out.
    pub(super) fn role_start(
        &self,
        lp: &ProjectLoop,
        shared: &Shared<'_>,
        role: Role,
        switch: bool,
    ) -> Option<Option<EngineId>> {
        let chosen = program_of(engine_for(
            &shared.links.engine_choice,
            lp.project.engines.as_ref(),
            role,
            None,
        ));
        let now = if switch {
            engine_now(chosen, &self.used, &self.fall)
        } else {
            chosen
        };
        self.may_start(now).then_some((now != chosen).then_some(now))
    }

    /// Whether `engine` may start now.
    pub(super) fn may_start(&self, engine: EngineId) -> bool {
        may_start(engine, &self.out)
    }

    /// Plain words for why `engine` can't start now (`None` while it can): signed out, at its usage limit, or the
    /// setup checks haven't run yet. For a silent hold's log line (the ask pass, docs/specs/agent/06.6-ask-claude.md).
    pub(super) fn why_out(&self, engine: EngineId) -> Option<String> {
        if self.may_start(engine) {
            return None;
        }
        Some(if engine == EngineId::Claude && self.claude_signed_out {
            "Claude Code is signed out on this computer".to_string()
        } else {
            format!("{engine:?} is at its usage limit on this computer")
        })
    }

    /// Whether a fresh implementer in `lane` is held back: its engine is still out after `engine_now`.
    pub(super) fn holds(&self, lp: &ProjectLoop, shared: &Shared<'_>, lane: u32) -> bool {
        let engine = self.engine_now(lp, shared, lane);
        !self.may_start(engine)
    }
}

impl ProjectLoop {
    /// `decide`, with new work limited to lanes whose engine may start and, with `model_full`
    /// (the model cap), to lanes that don't run a Claude implementer.
    pub(super) fn decide_gated(
        &self,
        pool: &LanePool,
        shared: &Shared<'_>,
        gate: &StartGate,
        model_full: bool,
    ) -> Vec<Action> {
        decide_where(&self.id, false, &self.runs, pool, &self.project, |k| {
            gate.lane_may_start(self, shared, k) && !(model_full && self.runs_claude(shared, gate, k))
        })
    }

    /// Whether a fresh implementer in `lane` would run on Claude.
    pub(super) fn runs_claude(&self, shared: &Shared<'_>, gate: &StartGate, lane: u32) -> bool {
        gate.engine_now(self, shared, lane) == EngineId::Claude
    }

    /// Whether the starter says the model a fresh implementer would run on has no slot free: Claude lanes then claim
    /// and start nothing new this pass.
    pub(super) fn model_full(&self, starter: &dyn super::project::SessionStarter) -> bool {
        !starter.implementer_may_start(self.claude_starts)
    }
}

impl ProjectLoop {
    /// Whether the start rules hold a session on `lane` back: the engine it would run on is out.
    pub(super) fn start_held(&self, pool: &LanePool, shared: &Shared<'_>, lane: u32) -> bool {
        StartGate::new(self, pool, shared).holds(self, shared, lane)
    }
}

impl ProjectLoop {
    /// Tells the live state when Claude's limit lifts, while `start_blocked` says the usage limit or the weekly
    /// cutoff holds new work; otherwise clears it.
    pub(super) fn report_limit(
        &self,
        cant_start: Option<&str>,
        limits: &crate::orchestrator::fresh_start::EngineLimits,
    ) {
        let now = Instant::now();
        let resets = cant_start
            .filter(|c| *c == "usage limit")
            .and_then(|_| limits.limited_until(EngineId::Claude, now));
        self.live.set_limit(&self.id, resets);
    }
}

/// One line saying what an action would do, for the dry-run log.
pub(super) fn describe(action: &Action) -> String {
    match action {
        Action::StartImplementer { item_id, lane } => format!("start_implementer {item_id} in lane {lane}"),
        Action::NeedsHuman { item_id } => format!("needs_human {item_id}"),
        Action::AskForWork => "ask_for_work".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_names_each_action_for_the_dry_run_log() {
        let start = Action::StartImplementer {
            item_id: "widgets".into(),
            lane: 2,
        };
        assert_eq!(describe(&start), "start_implementer widgets in lane 2");
        let held = Action::NeedsHuman {
            item_id: "widgets".into(),
        };
        assert_eq!(describe(&held), "needs_human widgets");
        assert_eq!(describe(&Action::AskForWork), "ask_for_work");
    }
}
