//! Why a follow-up starts a fresh session on the item's branch instead of resuming, the line the item's
//! history gets for it, and the prompt the fresh session opens with (06.2-implementer.md "Fresh-start
//! rules on resume" and "A session that's grown starts fresh").
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::engines::EngineId;

/// Whether a session that started on `started_on` can't resume now (engines/03-choosing-the-engine.md section
/// 3.3): pi, Codex, OpenCode and smart-coder never resume (engines.md sections 13 to 16), and a lane that now has an engine of its
/// own, which differs, starts fresh on it. `takeover` is the engine that can take the work while `started_on`
/// is at its usage limit ([`EngineLimits::takeover`], section 3.5): the session starts fresh on it. `None`
/// resumes.
pub fn fresh_for_engine(
    started_on: EngineId,
    lane_engine: Option<EngineId>,
    takeover: Option<EngineId>,
) -> Option<FreshStart> {
    match (started_on, lane_engine, takeover) {
        (e, ..) if e.starts_fresh() => Some(FreshStart::CantResume(started_on)),
        (from, Some(to), _) if from != to => Some(FreshStart::LaneEngine { from, to }),
        (from, _, Some(to)) => Some(FreshStart::EngineLimited { from, to }),
        _ => None,
    }
}

/// Which engines are at their usage limit on this computer and until when. In memory only. A cloneable handle:
/// every clone shares the same record, so the driver and the sessions that end in their own tasks write to one.
#[derive(Debug, Clone)]
pub struct EngineLimits {
    until: Arc<Mutex<HashMap<EngineId, Instant>>>,
    /// Until when Claude is held at the weekly cutoff ([`Self::cut_off_for_week`]).
    week_until: Arc<Mutex<Option<Instant>>>,
    /// The store's numbers for limits ([`Self::take_numbers`]): the wait after a limit that gave no reset time
    /// (`cursorLimitWaitMinutes`, section 3.3) and the weekly cutoff (`weekCutoffPct`). The agent holds none of its own.
    numbers: Arc<Mutex<Option<(Duration, u32)>>>,
}

impl Default for EngineLimits {
    fn default() -> Self {
        Self {
            until: Arc::default(),
            week_until: Arc::default(),
            // The tests stand for a computer whose store has answered (the defaults of `shared/tuning.ts`).
            numbers: Arc::new(Mutex::new(if cfg!(test) {
                Some((Duration::from_secs(30 * 60), 95))
            } else {
                None
            })),
        }
    }
}

impl EngineLimits {
    /// `engine` hit its limit; it counts as limited until `until`, or until a later time already recorded.
    pub fn hit(&self, engine: EngineId, until: Instant) {
        let mut map = self.until.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = map.entry(engine).or_insert(until);
        *slot = (*slot).max(until);
    }

    /// Whether `engine` is limited at `now`.
    pub fn is_limited(&self, engine: EngineId, now: Instant) -> bool {
        let map = self.until.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(&engine).is_some_and(|until| *until > now)
    }

    /// Whether Claude is limited on this computer at `now`, by its usage limit or at the weekly cutoff. The local
    /// model's floor and the usage recheck read this (fall-over); the start gate reads [`Self::is_limited`], which
    /// the cutoff doesn't set (the store's `wait` decides whether work starts).
    pub fn claude_at_limit(&self, now: Instant) -> bool {
        self.is_limited(EngineId::Claude, now) || self.week_cut_off(now)
    }

    /// When Claude has time again, if it is limited at `now` (its usage limit, or the weekly cutoff: the later of the two).
    pub fn claude_until(&self, now: Instant) -> Option<Instant> {
        let week = (*self.week_until.lock().unwrap_or_else(PoisonError::into_inner)).filter(|until| *until > now);
        self.limited_until(EngineId::Claude, now).max(week)
    }

    /// When `engine`'s limit lifts, if it is limited at `now`.
    pub fn limited_until(&self, engine: EngineId, now: Instant) -> Option<Instant> {
        let map = self.until.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(&engine).copied().filter(|until| *until > now)
    }

    /// The store's numbers, from the last `health` answer (`None`: it carried none, so they are unknown again).
    pub fn take_numbers(&self, tuning: Option<&crate::store_tuning::StoreTuning>) {
        *self.numbers.lock().unwrap_or_else(PoisonError::into_inner) =
            tuning.map(|t| (t.limit_wait(), t.week_cutoff_pct));
    }

    /// How long a limit with no reset time holds an engine: the store's `cursorLimitWaitMinutes`, `None` while unknown.
    pub fn limit_wait(&self) -> Option<Duration> {
        self.numbers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map(|(wait, _)| wait)
    }

    /// The store's `weekCutoffPct`, `None` while unknown.
    pub fn week_cutoff_pct(&self) -> Option<u32> {
        self.numbers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map(|(_, pct)| pct)
    }

    /// At the weekly cutoff (`tiers::week_cutoff_until`) Claude is out for engine fall-over until the week's reset:
    /// another engine, or the local model, takes the session ([`Self::week_cut_off`]). It holds nothing back: the
    /// store's `wait` decides whether work starts. A weekly `rejected` window is the host's own limit, so it also
    /// limits Claude ([`Self::hit`]). Whether `usage` is at the cutoff.
    pub fn cut_off_for_week(&self, usage: &serde_json::Value) -> bool {
        let now = crate::telemetry::now_secs();
        let Some(resets_at) = crate::tiers::week_cutoff_until(Some(usage), now, self.week_cutoff_pct()) else {
            return false;
        };
        let until = Instant::now() + Duration::from_secs((resets_at - now) as u64);
        if crate::tiers::week_cutoff_until(Some(usage), now, None).is_some() {
            self.hit(EngineId::Claude, until);
        }
        let mut week = self.week_until.lock().unwrap_or_else(PoisonError::into_inner);
        *week = (*week).max(Some(until));
        true
    }

    /// A reading says Claude has room: the hold on it ends (the usage recheck).
    pub fn clear_claude(&self) {
        self.until
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&EngineId::Claude);
        *self.week_until.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Whether Claude is held at the weekly cutoff at `now`.
    pub fn week_cut_off(&self, now: Instant) -> bool {
        let week = self.week_until.lock().unwrap_or_else(PoisonError::into_inner);
        week.is_some_and(|until| until > now)
    }

    /// The first of `candidates` (the engines the implementer role may use here) that can take over from
    /// `started_on`: only when `started_on` is itself limited, and never one that is limited too.
    pub fn takeover(&self, started_on: EngineId, candidates: &[EngineId], now: Instant) -> Option<EngineId> {
        self.is_limited(started_on, now)
            .then(|| {
                candidates
                    .iter()
                    .copied()
                    .find(|e| *e != started_on && !self.is_limited(*e, now))
            })
            .flatten()
    }
}

/// The follow-up a restarted session is given after its predecessor ran out of turns
/// (06.2-implementer.md "at most maxTurns turns").
pub const MAX_TURNS_FOLLOW_UP: &str = "An earlier session ran out of turns before it finished. Check \
    `git status` and `git diff --stat` for its uncommitted work, then carry on with the slice.";

/// A reason a resume can't carry on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreshStart {
    /// The session's transcript had grown to this many tokens.
    Grown(u64),
    /// An earlier session ran out of turns.
    OutOfTurns,
    /// The item moved to a lane on another engine.
    LaneEngine { from: EngineId, to: EngineId },
    /// The engine is at its usage limit, so another takes over.
    EngineLimited { from: EngineId, to: EngineId },
    /// The engine can't resume a session at all.
    CantResume(EngineId),
}

impl FreshStart {
    /// The line the item's timeline gets.
    pub fn history_line(&self) -> String {
        match self {
            FreshStart::Grown(tokens) => format!("Its session had grown to {tokens} tokens; starting a fresh one"),
            FreshStart::OutOfTurns => "An earlier session ran out of turns; starting a fresh one".to_string(),
            FreshStart::LaneEngine { to, .. } => {
                format!("Moved to a lane on {to}, so this carries on in a fresh {to} session on the branch")
            }
            FreshStart::EngineLimited { from, to } => {
                format!("{from} is at its usage limit, so this carries on in a fresh {to} session on the branch")
            }
            FreshStart::CantResume(engine) => {
                format!("{engine} can't resume a session, so this starts a fresh one on the branch")
            }
        }
    }
}

/// The prompt a fresh session on an existing branch opens with: where the work stands, then the follow-up.
pub fn picking_up_prompt(has_pr: bool, base_branch: &str, follow_up: &str) -> String {
    let opening = if has_pr {
        "You're picking up an existing PR"
    } else {
        "You're picking up earlier work"
    };
    format!(
        "{opening}. The branch already has commits, so read `git diff --stat origin/{base_branch}...HEAD` \
         first (and `git status` for uncommitted work), then only the files that matter.\n\n{follow_up}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_claude_ends_its_hold_and_the_weeks() {
        let limits = EngineLimits::default();
        let later = Instant::now() + Duration::from_secs(3600);
        limits.hit(EngineId::Claude, later);
        limits.hit(EngineId::Codex, later);
        *limits.week_until.lock().unwrap() = Some(later);
        limits.clear_claude();
        let now = Instant::now();
        assert!(!limits.claude_at_limit(now) && !limits.week_cut_off(now));
        assert!(limits.is_limited(EngineId::Codex, now));
    }

    #[test]
    fn each_reason_has_its_history_line() {
        use EngineId::*;
        assert_eq!(
            FreshStart::Grown(150_001).history_line(),
            "Its session had grown to 150001 tokens; starting a fresh one"
        );
        assert_eq!(
            FreshStart::OutOfTurns.history_line(),
            "An earlier session ran out of turns; starting a fresh one"
        );
        assert_eq!(
            FreshStart::LaneEngine {
                from: Claude,
                to: Codex
            }
            .history_line(),
            "Moved to a lane on codex, so this carries on in a fresh codex session on the branch"
        );
        assert_eq!(
            FreshStart::EngineLimited { from: Claude, to: Pi }.history_line(),
            "claude is at its usage limit, so this carries on in a fresh pi session on the branch"
        );
        assert_eq!(
            FreshStart::CantResume(Cursor).history_line(),
            "cursor can't resume a session, so this starts a fresh one on the branch"
        );
    }

    #[test]
    fn a_session_resumes_only_on_the_engine_it_started_on() {
        use EngineId::*;
        assert_eq!(fresh_for_engine(Claude, None, None), None);
        assert_eq!(fresh_for_engine(Claude, Some(Claude), None), None);
        assert_eq!(fresh_for_engine(Cursor, Some(Cursor), None), None);
        assert_eq!(
            fresh_for_engine(Claude, Some(Cursor), None),
            Some(FreshStart::LaneEngine {
                from: Claude,
                to: Cursor
            })
        );
        for engine in [Pi, Codex] {
            assert_eq!(
                fresh_for_engine(engine, None, None),
                Some(FreshStart::CantResume(engine))
            );
            assert_eq!(
                fresh_for_engine(engine, Some(engine), None),
                Some(FreshStart::CantResume(engine))
            );
        }
    }

    #[test]
    fn a_limited_engine_with_another_available_starts_fresh_on_it() {
        use EngineId::*;
        let now = Instant::now();
        let limits = EngineLimits::default();
        limits.hit(Claude, now + Duration::from_secs(60));
        let takeover = limits.takeover(Claude, &[Claude, Cursor], now);
        assert_eq!(takeover, Some(Cursor));
        assert_eq!(
            fresh_for_engine(Claude, None, takeover),
            Some(FreshStart::EngineLimited {
                from: Claude,
                to: Cursor
            })
        );
    }

    #[test]
    fn a_limited_engine_with_none_available_does_not_start_fresh() {
        use EngineId::*;
        let now = Instant::now();
        let limits = EngineLimits::default();
        limits.hit(Claude, now + Duration::from_secs(60));
        assert_eq!(limits.takeover(Claude, &[Claude], now), None);
        limits.hit(Cursor, now + Duration::from_secs(60));
        assert_eq!(limits.takeover(Claude, &[Claude, Cursor], now), None);
        assert_eq!(fresh_for_engine(Claude, None, None), None);
        // An engine that isn't limited keeps its session.
        assert_eq!(EngineLimits::default().takeover(Claude, &[Claude, Cursor], now), None);
    }

    #[test]
    fn a_limit_past_its_reset_time_no_longer_counts() {
        use EngineId::*;
        let now = Instant::now();
        let limits = EngineLimits::default();
        limits.hit(Claude, now + Duration::from_secs(60));
        assert!(limits.is_limited(Claude, now));
        let later = now + Duration::from_secs(61);
        assert!(!limits.is_limited(Claude, later));
        assert_eq!(limits.takeover(Claude, &[Claude, Cursor], later), None);
    }

    #[test]
    fn the_wait_after_a_limit_and_the_weekly_cutoff_are_the_stores_numbers_and_unknown_until_they_come() {
        let mut numbers = crate::store_tuning::StoreTuning::test();
        numbers.cursor_limit_wait_minutes = 7;
        numbers.week_cutoff_pct = 80;
        let limits = EngineLimits::default();
        limits.take_numbers(Some(&numbers));
        assert_eq!(limits.limit_wait(), Some(Duration::from_secs(7 * 60)));
        let now = crate::telemetry::now_secs();
        let week = |used: f64| serde_json::json!({"unifiedWindows": {"seven_day": {"utilization": used, "resetsAt": now + 3600}}});
        assert!(!limits.cut_off_for_week(&week(0.79)));
        assert!(limits.cut_off_for_week(&week(0.8)), "the store's 80, not an agent's 95");
        // An answer with no numbers: unknown again, and only the host's own rejection cuts Claude off.
        let limits = EngineLimits::default();
        limits.take_numbers(None);
        assert_eq!((limits.limit_wait(), limits.week_cutoff_pct()), (None, None));
        assert!(!limits.cut_off_for_week(&week(0.99)));
    }

    #[test]
    fn a_later_hit_never_shortens_a_limit_and_clones_share_it() {
        use EngineId::*;
        let now = Instant::now();
        let limits = EngineLimits::default();
        let clone = limits.clone();
        limits.hit(Claude, now + Duration::from_secs(600));
        clone.hit(Claude, now + Duration::from_secs(60));
        assert_eq!(limits.limited_until(Claude, now), Some(now + Duration::from_secs(600)));
        clone.hit(Claude, now + Duration::from_secs(900));
        assert_eq!(limits.limited_until(Claude, now), Some(now + Duration::from_secs(900)));
        assert!(limits.claude_at_limit(now));
        assert!(!limits.is_limited(Cursor, now));
        assert_eq!(limits.limited_until(Cursor, now), None);
        assert_eq!(limits.limited_until(Claude, now + Duration::from_secs(900)), None);
    }

    #[test]
    fn takeover_skips_the_engine_it_started_on_and_limited_candidates() {
        use EngineId::*;
        let now = Instant::now();
        let limits = EngineLimits::default();
        limits.hit(Claude, now + Duration::from_secs(60));
        limits.hit(Cursor, now + Duration::from_secs(60));
        assert_eq!(limits.takeover(Claude, &[Claude, Cursor, Codex], now), Some(Codex));
        assert_eq!(limits.takeover(Claude, &[Cursor, Codex], now), Some(Codex));
    }

    #[test]
    fn the_weekly_cutoff_takes_claude_out_for_fall_over_until_the_reset() {
        let now_epoch = crate::telemetry::now_secs();
        let limits = EngineLimits::default();
        let now = Instant::now();
        let below =
            serde_json::json!({"unifiedWindows": {"seven_day": {"utilization": 0.10, "resetsAt": now_epoch + 3600}}});
        assert!(!limits.cut_off_for_week(&below));
        assert!(!limits.claude_at_limit(now));
        assert!(!limits.week_cut_off(now));
        let over =
            serde_json::json!({"unifiedWindows": {"seven_day": {"utilization": 0.99, "resetsAt": now_epoch + 3600}}});
        assert!(limits.cut_off_for_week(&over));
        assert!(limits.claude_at_limit(now));
        assert!(
            !limits.is_limited(EngineId::Claude, now),
            "the cutoff is fall-over only, no start gate"
        );
        assert!(limits.week_cut_off(now));
        assert!(!limits.week_cut_off(now + Duration::from_secs(3700)));
        assert!(!limits.claude_at_limit(now + Duration::from_secs(3700)));
        // A shorter reset later doesn't pull the week's hold in.
        let sooner =
            serde_json::json!({"unifiedWindows": {"seven_day": {"utilization": 0.99, "resetsAt": now_epoch + 60}}});
        assert!(limits.cut_off_for_week(&sooner));
        assert!(limits.week_cut_off(now + Duration::from_secs(600)));
    }

    #[test]
    fn the_prompt_opens_by_whether_there_is_a_pr_and_ends_with_the_follow_up() {
        for (has_pr, opening) in [
            (true, "You're picking up an existing PR"),
            (false, "You're picking up earlier work"),
        ] {
            let prompt = picking_up_prompt(has_pr, "main", "Do the thing.");
            assert!(prompt.starts_with(opening), "{prompt}");
            assert!(prompt.contains("`git diff --stat origin/main...HEAD`"));
            assert!(prompt.contains("`git status`"));
            assert!(prompt.ends_with("Do the thing."));
        }
    }
}
