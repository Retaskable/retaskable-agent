//! Which engine may start new work now (docs/specs/engines/03-choosing-the-engine.md sections 3.2 and 3.5):
//! `enginesOut`, `fallOver`/`engineNow`, `usesClaude`/`usesCursor` and `laneMayStart`, all plain code.
use std::collections::BTreeSet;
use std::time::Instant;

use serde_json::Value;

use super::EngineId;
use super::choose::{GROUP_ROLES, Role, engine_for, program_of};
use crate::config::EngineChoiceConfig;
use crate::orchestrator::fresh_start::EngineLimits;
use crate::setup_check::SetupChecks;

/// What the latest setup checks say about this computer's engines (section 3.5): Claude Code found signed out
/// (`claudeSignedIn` failed, not merely unknown), and pi found and passing. All false until the checks have run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Checked {
    pub claude_signed_out: bool,
    pub pi: bool,
}

impl Checked {
    pub fn of(checks: &std::sync::Mutex<Option<SetupChecks>>) -> Self {
        checks.lock().unwrap().as_ref().map_or_else(Self::default, |c| Checked {
            claude_signed_out: c.claude_signed_in.ok == Some(false),
            pi: c.pi.as_ref().is_some_and(|p| p.ok == Some(true)),
        })
    }
}

/// `enginesOut`: Cursor, pi and Codex while their own limit hasn't passed; Claude Code while it is limited
/// or signed out on this computer (`claude_signed_out_until` hasn't passed, or the setup checks found it signed out).
pub fn engines_out(
    limits: &EngineLimits,
    claude_signed_out_until: Option<Instant>,
    checked: Checked,
    now: Instant,
) -> BTreeSet<EngineId> {
    let mut out: BTreeSet<EngineId> = EngineId::ALL
        .into_iter()
        .filter(|e| limits.is_limited(*e, now))
        .collect();
    if checked.claude_signed_out || claude_signed_out_until.is_some_and(|until| until > now) {
        out.insert(EngineId::Claude);
    }
    out
}

/// [`engines_out`] plus Claude at the weekly cutoff: the engines a session falls over from. The cutoff is no start gate
/// (the store's `wait` decides whether work starts), so [`may_start`] reads [`engines_out`] only.
pub fn engines_out_for_fall_over(
    limits: &EngineLimits,
    claude_signed_out_until: Option<Instant>,
    checked: Checked,
    now: Instant,
) -> BTreeSet<EngineId> {
    let mut out = engines_out(limits, claude_signed_out_until, checked, now);
    if limits.week_cut_off(now) {
        out.insert(EngineId::Claude);
    }
    out
}

/// `fallOver` + `engineNow`: `chosen` unless it is out, then the first other engine this computer already
/// uses (`used_here`) that isn't out. A pi, OpenCode or smart-coder choice never falls over; with nothing to take over it stays `chosen`.
pub fn engine_now(chosen: EngineId, used_here: &[EngineId], out: &BTreeSet<EngineId>) -> EngineId {
    if chosen.never_falls_over() || !out.contains(&chosen) {
        return chosen;
    }
    used_here
        .iter()
        .copied()
        .find(|e| *e != chosen && !out.contains(e))
        .unwrap_or(chosen)
}

/// `usesClaude`/`usesCursor`: every engine any role group or any lane `1..=lanes` runs on, first seen first, then pi
/// when it passes here and isn't among them: the last engine anything falls over to.
pub fn engines_used_here(
    choice: &EngineChoiceConfig,
    project_engines: Option<&Value>,
    lanes: u32,
    checked: Checked,
) -> Vec<EngineId> {
    let mut used = Vec::new();
    let picks = GROUP_ROLES
        .iter()
        .map(|(_, role)| engine_for(choice, project_engines, *role, None))
        .chain((1..=lanes).map(|k| engine_for(choice, project_engines, Role::Implementer, Some(k))));
    for engine in picks.map(program_of) {
        if !used.contains(&engine) {
            used.push(engine);
        }
    }
    if checked.pi && !used.contains(&EngineId::Pi) {
        used.push(EngineId::Pi);
    }
    used
}

/// The engine and model a new expert session starts on: the person's pick, except Claude Code while the setup checks
/// find it signed out and pi passes here, which starts on pi with pi's own model (a Claude model name means nothing to it).
pub fn expert_pick(picked: (EngineId, Option<String>), checked: Checked) -> (EngineId, Option<String>) {
    match picked.0 {
        EngineId::Claude if checked.claude_signed_out && checked.pi => (EngineId::Pi, None),
        _ => picked,
    }
}

/// Whether a new session may start on `engine`: it isn't out.
pub fn may_start(engine: EngineId, out: &BTreeSet<EngineId>) -> bool {
    !out.contains(&engine)
}

/// `laneMayStart`: lane `lane`'s implementer engine, after `engine_now` (from the `fall` set), isn't `held` out.
pub fn lane_may_start(
    choice: &EngineChoiceConfig,
    project_engines: Option<&Value>,
    lane: u32,
    used_here: &[EngineId],
    fall: &BTreeSet<EngineId>,
    held: &BTreeSet<EngineId>,
) -> bool {
    let chosen = program_of(engine_for(choice, project_engines, Role::Implementer, Some(lane)));
    may_start(engine_now(chosen, used_here, fall), held)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Engine, LaneEngine};
    use EngineId::{Claude, Codex, Cursor, Pi};
    use std::time::Duration;

    fn limited(engine: EngineId, now: Instant) -> EngineLimits {
        let l = EngineLimits::default();
        l.hit(engine, now + Duration::from_secs(60));
        l
    }

    #[test]
    fn each_engine_is_out_until_its_limit_passes() {
        let now = Instant::now();
        for e in [Claude, Cursor, Pi, Codex] {
            let l = limited(e, now);
            assert_eq!(engines_out(&l, None, Checked::default(), now), BTreeSet::from([e]));
            assert!(engines_out(&l, None, Checked::default(), now + Duration::from_secs(61)).is_empty());
        }
    }

    #[test]
    fn claude_is_out_while_signed_out_and_cursor_is_not() {
        let now = Instant::now();
        let until = Some(now + Duration::from_secs(5));
        assert_eq!(
            engines_out(&EngineLimits::default(), until, Checked::default(), now),
            BTreeSet::from([Claude])
        );
        assert!(
            engines_out(
                &EngineLimits::default(),
                until,
                Checked::default(),
                now + Duration::from_secs(5)
            )
            .is_empty()
        );
        assert!(!engines_out(&limited(Claude, now), until, Checked::default(), now).contains(&Cursor));
    }

    #[test]
    fn a_chosen_engine_falls_over_only_to_one_used_here_and_not_out() {
        let c = BTreeSet::from([Cursor]);
        let l = BTreeSet::from([Claude]);
        assert_eq!(engine_now(Cursor, &[Cursor, Claude], &c), Claude);
        assert_eq!(engine_now(Claude, &[Cursor, Claude], &l), Cursor);
        assert_eq!(engine_now(Cursor, &[Cursor], &c), Cursor, "Claude isn't used here");
        assert_eq!(
            engine_now(Cursor, &[Cursor, Claude], &BTreeSet::from([Cursor, Claude])),
            Cursor
        );
        assert_eq!(engine_now(Claude, &[Claude, Cursor], &BTreeSet::new()), Claude);
        assert_eq!(engine_now(Pi, &[Pi, Claude], &BTreeSet::from([Pi])), Pi);
    }

    #[test]
    fn used_here_lists_every_role_and_lane_engine() {
        let cursor_only = EngineChoiceConfig {
            default: Some(Engine::Cursor),
            ..EngineChoiceConfig::default()
        };
        assert_eq!(
            engines_used_here(&cursor_only, None, 2, Checked::default()),
            vec![Cursor]
        );
        let mixed = EngineChoiceConfig {
            default: Some(Engine::Cursor),
            lanes: vec![LaneEngine::Claude],
            ..EngineChoiceConfig::default()
        };
        assert_eq!(
            engines_used_here(&mixed, None, 2, Checked::default()),
            vec![Cursor, Claude]
        );
        assert_eq!(engines_used_here(&mixed, None, 0, Checked::default()), vec![Cursor]);
    }

    #[test]
    fn a_lane_may_start_on_the_engine_that_takes_over() {
        let out = BTreeSet::from([Claude]);
        let mixed = EngineChoiceConfig {
            default: Some(Engine::Cursor),
            lanes: vec![LaneEngine::Claude, LaneEngine::Cursor],
            ..EngineChoiceConfig::default()
        };
        let used = engines_used_here(&mixed, None, 2, Checked::default());
        assert!(
            lane_may_start(&mixed, None, 2, &used, &out, &out),
            "a Cursor lane while Claude is out"
        );
        assert!(
            lane_may_start(&mixed, None, 1, &used, &out, &out),
            "Claude's lane falls over to Cursor"
        );
        let claude_only = EngineChoiceConfig::default();
        let used = engines_used_here(&claude_only, None, 2, Checked::default());
        assert!(
            !lane_may_start(&claude_only, None, 1, &used, &out, &out),
            "nothing else is used here"
        );
        assert!(may_start(Cursor, &out) && !may_start(Claude, &out));
    }

    #[test]
    fn pi_is_the_last_engine_anything_falls_over_to() {
        let pi = Checked {
            pi: true,
            ..Checked::default()
        };
        let claude_only = EngineChoiceConfig::default();
        let used = engines_used_here(&claude_only, None, 2, pi);
        assert_eq!(used, vec![Claude, Pi]);
        assert_eq!(engine_now(Claude, &used, &BTreeSet::from([Claude])), Pi);
        assert_eq!(
            engine_now(Claude, &used, &BTreeSet::new()),
            Claude,
            "only while Claude is out"
        );
        let mixed = EngineChoiceConfig {
            default: Some(Engine::Cursor),
            lanes: vec![LaneEngine::Claude],
            ..EngineChoiceConfig::default()
        };
        let used = engines_used_here(&mixed, None, 2, pi);
        assert_eq!(used, vec![Cursor, Claude, Pi]);
        assert_eq!(
            engine_now(Claude, &used, &BTreeSet::from([Claude])),
            Cursor,
            "another company first"
        );
        assert_eq!(engine_now(Claude, &used, &BTreeSet::from([Claude, Cursor])), Pi);
        assert_eq!(
            engines_used_here(&claude_only, None, 2, Checked::default()),
            vec![Claude],
            "pi not here"
        );
    }

    #[test]
    fn an_expert_picked_on_a_signed_out_claude_starts_on_pi() {
        let opus = || (Claude, Some("opus".to_string()));
        let both = Checked {
            claude_signed_out: true,
            pi: true,
        };
        assert_eq!(expert_pick(opus(), both), (Pi, None));
        assert_eq!(
            expert_pick(
                opus(),
                Checked {
                    claude_signed_out: false,
                    pi: true
                }
            ),
            opus()
        );
        assert_eq!(expert_pick(opus(), Checked { pi: false, ..both }), opus(), "no pi here");
        assert_eq!(expert_pick((Cursor, None), both), (Cursor, None));
    }

    #[test]
    fn claude_is_out_while_the_setup_checks_find_it_signed_out() {
        let now = Instant::now();
        let signed_out = Checked {
            claude_signed_out: true,
            ..Checked::default()
        };
        assert_eq!(
            engines_out(&EngineLimits::default(), None, signed_out, now),
            BTreeSet::from([Claude])
        );
        let checked = |signed_in: Option<bool>, pi: Option<bool>| {
            let mut c = SetupChecks::all_unknown();
            c.claude_signed_in.ok = signed_in;
            c.pi = pi.map(|ok| {
                let mut p = crate::setup_check::SetupCheck::unknown("", None);
                p.ok = Some(ok);
                p
            });
            Checked::of(&std::sync::Mutex::new(Some(c)))
        };
        assert_eq!(
            checked(Some(false), Some(true)),
            Checked {
                claude_signed_out: true,
                pi: true
            }
        );
        assert_eq!(
            checked(None, Some(false)),
            Checked::default(),
            "an unknown sign-in isn't signed out"
        );
        assert_eq!(Checked::of(&std::sync::Mutex::new(None)), Checked::default());
    }

    #[test]
    fn the_weekly_cutoff_is_fall_over_only_never_a_start_gate() {
        let limits = EngineLimits::default();
        let now = Instant::now();
        let week = serde_json::json!({"unifiedWindows": {"seven_day": {
            "utilization": 0.99, "resetsAt": crate::telemetry::now_secs() + 3600}}});
        assert!(limits.cut_off_for_week(&week));
        assert!(engines_out(&limits, None, Checked::default(), now).is_empty());
        let fall = engines_out_for_fall_over(&limits, None, Checked::default(), now);
        assert_eq!(fall, BTreeSet::from([Claude]));
        let held = engines_out(&limits, None, Checked::default(), now);
        let mixed = EngineChoiceConfig {
            default: Some(Engine::Cursor),
            lanes: vec![LaneEngine::Claude, LaneEngine::Cursor],
            ..EngineChoiceConfig::default()
        };
        let used = engines_used_here(&mixed, None, 2, Checked::default());
        assert_eq!(engine_now(Claude, &used, &fall), Cursor, "Claude's lane falls over");
        let claude_only = EngineChoiceConfig::default();
        let used = engines_used_here(&claude_only, None, 1, Checked::default());
        assert!(
            lane_may_start(&claude_only, None, 1, &used, &fall, &held),
            "with nothing to fall over to, the store's wait decides"
        );
    }
}
