//! Plain rules checked once a minute against a project's state (docs/specs/agent-telemetry.md section 4).
//! Pure: a rule only looks at [`Input`] and names what it finds. Nothing here decides anything or times
//! how long a condition has held — that debounce (and turning a finding into a started or ended `anomaly`
//! event) is [`super::telemetry::Telemetry`]'s job, since a rule is re-run fresh every minute.
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::item_lifecycle::ItemState;
use crate::lane_pool::{Holder, LanePool};
use crate::orchestrator::Action;
use crate::orchestrator::steps::{Running, needs_lane, state_name};
use crate::store::RunRecord;
use crate::telemetry::event::Event;

/// `LEASE_IDLE_MS` default (minutes); a project's `tuning.leaseIdleMinutes` overrides it.
pub const LEASE_IDLE_MINUTES: u32 = 10;
/// `IDLE_LANES_MS` default (minutes); a project's `tuning.idleLanesMinutes` overrides it.
pub const IDLE_LANES_MINUTES: u32 = 5;
/// `NO_PROGRESS_MS` default (minutes); a project's `tuning.noProgressMinutes` overrides it.
pub const NO_PROGRESS_MINUTES: u32 = 20;
/// `LANE_MISMATCH_MS`: a lane the pool holds disagreeing with an item's own record must hold this long
/// before it counts (a start fills the pool before the record catches up).
pub const LANE_MISMATCH_MINUTES: u32 = 2;
/// `RESTART_WAIT_MS`: a restart pending this long is an anomaly.
pub const RESTART_WAIT_MS: i64 = 15 * 60_000;
/// `DUPLICATE_SHOWN_MS`: a duplicate step start is shown this long after its second start.
pub const DUPLICATE_SHOWN_MINUTES: i64 = 30;
/// `REPEAT_ERRORS` in `REPEAT_WINDOW_MS`.
pub const REPEAT_ERRORS: usize = 3;
pub const REPEAT_WINDOW_MINUTES: i64 = 30;
/// `SYNC_FAILURES` in `SYNC_WINDOW_MS`.
pub const SYNC_FAILURES: usize = 3;
pub const SYNC_WINDOW_MINUTES: i64 = 10;

/// One rule's finding this minute: an anomaly it sees right now, named so the same condition keeps the
/// same id tick to tick. `threshold_minutes` is how long it must hold, continuously, before it is reported
/// (0 for a condition that is already the whole threshold, e.g. 3 errors in 30 minutes).
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub id: String,
    pub rule: &'static str,
    pub item: Option<String>,
    pub text: String,
    pub details: Value,
    pub threshold_minutes: u32,
}

/// A recent log line, as the rules that scan the event log need it: when (epoch ms) and what.
#[derive(Debug, Clone, Copy)]
pub struct RecentEvent<'a> {
    pub at_ms: i64,
    pub event: &'a Event,
}

/// A pending restart, as the rules need it: when it was asked (epoch ms, `restart::Why::at`) and what it is
/// still finishing first (`restart::Step::Waiting`'s list; empty once it is past waiting).
#[derive(Debug, Clone, PartialEq)]
pub struct RestartView {
    pub at_ms: i64,
    pub waiting_on: Vec<String>,
}

impl RestartView {
    /// The pending restart of `state`, `None` when there isn't one.
    pub fn of(state: &crate::restart::RestartState) -> Option<Self> {
        let why = state.why()?;
        let waiting_on = match state.step()? {
            crate::restart::Step::Waiting(on) => on,
            crate::restart::Step::Now => Vec::new(),
        };
        Some(Self {
            at_ms: why.at,
            waiting_on,
        })
    }

    fn finishing(&self) -> String {
        if self.waiting_on.is_empty() {
            "nothing listed".to_string()
        } else {
            self.waiting_on.join(", ")
        }
    }
}

/// What a minute's check is given: this project's in-memory state, nothing else (section 4: "No other I/O").
pub struct Input<'a> {
    pub project: &'a str,
    pub paused: bool,
    /// Why new work can't start besides a pause (a claim pause, Claude signed out, every engine at its limit);
    /// `idle_lanes` and `no_progress` say nothing while it's set.
    pub cant_start: Option<&'a str>,
    pub runs: &'a BTreeMap<String, crate::item_lifecycle::ItemRun>,
    pub leases: &'a BTreeMap<String, String>,
    pub records: &'a BTreeMap<String, RunRecord>,
    pub running: &'a Running,
    pub pool: &'a LanePool,
    pub actions: &'a [Action],
    pub recent: &'a [RecentEvent<'a>],
    pub now_ms: i64,
    /// When this run of the agent began (epoch ms); `duplicate_step` ignores a `step_start` older than it.
    pub run_started_ms: i64,
    pub restart: Option<RestartView>,
    pub lease_idle_minutes: u32,
    pub idle_lanes_minutes: u32,
    pub no_progress_minutes: u32,
}

/// Every rule's findings this minute.
pub fn check(input: &Input) -> Vec<Found> {
    let mut found = Vec::new();
    lease_idle(input, &mut found);
    double_lane(input, &mut found);
    idle_lanes(input, &mut found);
    repeat_error(input, &mut found);
    no_progress(input, &mut found);
    sync_failing(input, &mut found);
    restart_wait(input, &mut found);
    duplicate_step(input, &mut found);
    found
}

/// This agent holds a lease on an item stuck at `needs_human` (the stale "needs a person" stop of
/// docs/specs/agent-telemetry.md section 1's first example). The other states a lease can idle in
/// (`implementing`'s session, a running step, or simply waiting for a lane) aren't flagged: a session's own
/// staleness is the separate `tuning.sessionQuietMinutes` watchdog's job, and a queued item waiting for a
/// free lane is normal, not an anomaly.
fn lease_idle(input: &Input, out: &mut Vec<Found>) {
    for item_id in input.leases.keys() {
        let Some(run) = input.runs.get(item_id) else { continue };
        if run.state != ItemState::NeedsHuman {
            continue;
        }
        out.push(Found {
            id: format!("lease_idle:{item_id}"),
            rule: "lease_idle",
            item: Some(item_id.clone()),
            text: format!("{item_id} has held its lease at needs_human with nothing running"),
            details: json!({ "state": state_name(run.state) }),
            threshold_minutes: input.lease_idle_minutes,
        });
    }
}

/// An item held in more than one lane at once, or whose own record names a lane the pool doesn't agree it
/// holds (a start fills the pool before the record is written, so a brief mismatch is normal).
fn double_lane(input: &Input, out: &mut Vec<Found>) {
    let mut lanes_by_item: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    for lane in input.pool.held_lanes() {
        if let Some(Holder::Item { project, item }) = input.pool.holder(lane)
            && project == input.project
        {
            lanes_by_item.entry(item.as_str()).or_default().push(lane);
        }
    }
    let mut items: BTreeSet<&str> = lanes_by_item.keys().copied().collect();
    items.extend(input.records.keys().map(String::as_str));
    for item_id in items {
        let lanes = lanes_by_item.get(item_id).cloned().unwrap_or_default();
        let recorded = input.records.get(item_id).and_then(|r| r.lane);
        let doubled = lanes.len() > 1;
        let mismatched = recorded.is_some_and(|l| !lanes.contains(&l));
        if !doubled && !mismatched {
            continue;
        }
        let (threshold_minutes, text) = if doubled {
            (0, format!("{item_id} is in lanes {lanes:?} at once"))
        } else {
            (
                LANE_MISMATCH_MINUTES,
                format!("{item_id}'s record names lane {recorded:?}, but the pool holds {lanes:?} for it"),
            )
        };
        out.push(Found {
            id: format!("double_lane:{item_id}"),
            rule: "double_lane",
            item: Some(item_id.to_string()),
            text,
            details: json!({ "lanes": lanes, "recorded_lane": recorded }),
            threshold_minutes,
        });
    }
}

/// Lanes sit free while this project has work a tick would start. Asking the store for work is not ready work.
fn idle_lanes(input: &Input, out: &mut Vec<Found>) {
    if input.paused || input.cant_start.is_some() {
        return;
    }
    // An expert session's added lane is none of the computer's own, so it leaves as many of those free.
    let lanes = input.pool.rules().lanes;
    let held = input.pool.held_lanes().filter(|&k| k <= lanes).count() as u32;
    let limit = input.pool.limit();
    let free = limit.saturating_sub(held);
    let work_ready = input
        .actions
        .iter()
        .any(|a| matches!(a, Action::StartImplementer { .. }));
    if free == 0 || !(work_ready || input.restart.is_some()) {
        return;
    }
    let text = match &input.restart {
        Some(restart) => format!(
            "{free} of {limit} lanes free while a restart is pending, finishing first: {}",
            restart.finishing()
        ),
        None => format!("{free} of {limit} lanes free while work is ready to start"),
    };
    out.push(Found {
        id: "idle_lanes".to_string(),
        rule: "idle_lanes",
        item: None,
        text,
        details: json!({ "free": free, "limit": limit }),
        threshold_minutes: input.idle_lanes_minutes,
    });
}

/// The same error, numbers stripped, for the same item 3 or more times in the last 30 minutes; or any
/// `host_call_undefined` in that window, at once (a programming error, never worth waiting on).
fn repeat_error(input: &Input, out: &mut Vec<Found>) {
    let since = input.now_ms - REPEAT_WINDOW_MINUTES * 60_000;
    let mut by_item: BTreeMap<&str, BTreeMap<String, usize>> = BTreeMap::new();
    let mut host_call_undefined = false;
    for e in input.recent.iter().filter(|e| e.at_ms >= since) {
        match e.event {
            Event::Error(err) if err.item.is_some() => {
                let item = err.item.as_deref().unwrap_or_default();
                let text = normalize(err.error.as_deref().unwrap_or_default());
                *by_item.entry(item).or_default().entry(text).or_default() += 1;
            }
            Event::HostCallUndefined(_) => host_call_undefined = true,
            _ => {}
        }
    }
    for (item_id, errors) in by_item {
        for (text, count) in errors {
            if count >= REPEAT_ERRORS {
                out.push(Found {
                    id: format!("repeat_error:{item_id}"),
                    rule: "repeat_error",
                    item: Some(item_id.to_string()),
                    text: format!("{item_id} has failed {count} times in {REPEAT_WINDOW_MINUTES} min: {text}"),
                    details: json!({ "count": count, "error": text }),
                    threshold_minutes: 0,
                });
            }
        }
    }
    if host_call_undefined {
        out.push(Found {
            id: "repeat_error:host_call_undefined".to_string(),
            rule: "repeat_error",
            item: None,
            text: "a gh or glab call ran with an undefined argument".to_string(),
            details: Value::Null,
            threshold_minutes: 0,
        });
    }
}

/// 3 or more failed writes of details, drafts, settings or chat to the store (`store_error` events whose
/// `op` starts `details_`, `draft_`, `settings_` or `ask_`) in the last 10 minutes. Project-wide.
fn sync_failing(input: &Input, out: &mut Vec<Found>) {
    let since = input.now_ms - SYNC_WINDOW_MINUTES * 60_000;
    let mut ops = BTreeSet::new();
    let mut count = 0;
    for e in input.recent.iter().filter(|e| e.at_ms >= since) {
        if let Event::StoreError(err) = e.event
            && let Some(op) = err.op.as_deref()
            && ["details_", "draft_", "settings_", "ask_"]
                .iter()
                .any(|p| op.starts_with(p))
        {
            count += 1;
            ops.insert(op);
        }
    }
    if count >= SYNC_FAILURES {
        out.push(Found {
            id: "sync_failing".to_string(),
            rule: "sync_failing",
            item: None,
            text: format!("{count} writes to the store failed in {SYNC_WINDOW_MINUTES} min"),
            details: json!({ "count": count, "ops": ops }),
            threshold_minutes: 0,
        });
    }
}

/// An item in `checking`, `reviewing` or `merging` with nothing running for it and, for the two that need a
/// lane, holding one (so it isn't simply waiting its turn for a free one).
fn no_progress(input: &Input, out: &mut Vec<Found>) {
    if input.paused || input.cant_start.is_some() {
        return;
    }
    for (item_id, run) in input.runs {
        if !matches!(
            run.state,
            ItemState::Checking | ItemState::Reviewing | ItemState::Merging
        ) {
            continue;
        }
        if input.running.busy(item_id) {
            continue;
        }
        if needs_lane(run.state) && input.pool.lane_of(input.project, item_id).is_none() {
            continue;
        }
        out.push(Found {
            id: format!("no_progress:{item_id}"),
            rule: "no_progress",
            item: Some(item_id.clone()),
            text: format!("{item_id} is {} with nothing running", state_name(run.state)),
            details: json!({ "state": state_name(run.state) }),
            threshold_minutes: input.no_progress_minutes,
        });
    }
}

/// A restart pending for `RESTART_WAIT_MS`. It has no item; it says what the restart is still finishing first.
fn restart_wait(input: &Input, out: &mut Vec<Found>) {
    let Some(restart) = &input.restart else { return };
    let pending_ms = input.now_ms - restart.at_ms;
    if pending_ms < RESTART_WAIT_MS {
        return;
    }
    out.push(Found {
        id: "restart_wait".to_string(),
        rule: "restart_wait",
        item: None,
        text: format!(
            "a restart has been pending {} min, still finishing first: {}",
            pending_ms / 60_000,
            restart.finishing()
        ),
        details: json!({ "waitingOn": restart.waiting_on }),
        threshold_minutes: 0,
    });
}

/// A `step_start` with a `key` for an item and step that already has one open (no `step_end` with that key
/// in between), both written in this run of the agent (a start from before a restart is the run before's,
/// and a resumed step isn't a repeat). Shown at once, for `DUPLICATE_SHOWN_MINUTES` after the latest repeated start. A start with
/// no key never counts.
fn duplicate_step(input: &Input, out: &mut Vec<Found>) {
    let mut open: BTreeSet<(&str, &str, &str)> = BTreeSet::new();
    let mut duplicated: BTreeMap<(&str, &str, &str), i64> = BTreeMap::new();
    for e in input.recent.iter().filter(|e| e.at_ms >= input.run_started_ms) {
        match e.event {
            Event::StepStart(s) => {
                let Some(key) = s.key.as_deref().filter(|k| !k.is_empty()) else {
                    continue;
                };
                let id = (
                    s.item.as_deref().unwrap_or_default(),
                    s.step.as_deref().unwrap_or_default(),
                    key,
                );
                if !open.insert(id) {
                    duplicated.insert(id, e.at_ms);
                }
            }
            Event::StepEnd(s) => {
                let key = s.key.as_deref().unwrap_or_default();
                open.remove(&(
                    s.item.as_deref().unwrap_or_default(),
                    s.step.as_deref().unwrap_or_default(),
                    key,
                ));
            }
            _ => {}
        }
    }
    for ((item, step, key), at_ms) in duplicated {
        if input.now_ms - at_ms >= DUPLICATE_SHOWN_MINUTES * 60_000 {
            continue;
        }
        out.push(Found {
            id: format!("duplicate_step:{item}:{step}:{key}"),
            rule: "duplicate_step",
            item: Some(item.to_string()),
            text: format!("{item} started {step} {key} twice"),
            details: json!({ "step": step, "key": key }),
            threshold_minutes: 0,
        });
    }
}

/// Strips digits and hex hashes (7 or more hex characters with at least one digit, e.g. a git SHA) so the
/// same error at different counts, ids or commits still groups together.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if word.len() >= 7 && word.chars().any(|c| c.is_ascii_digit()) {
            out.push('#');
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for ch in text.chars() {
        if ch.is_ascii_hexdigit() {
            word.push(ch);
        } else {
            flush(&mut word, &mut out);
            out.push(ch);
        }
    }
    flush(&mut word, &mut out);
    // Then digit runs collapse to one `#`.
    let mut collapsed = String::with_capacity(out.len());
    let mut last_was_digit = false;
    for ch in out.chars() {
        if ch.is_ascii_digit() {
            if !last_was_digit {
                collapsed.push('#');
            }
            last_was_digit = true;
        } else {
            collapsed.push(ch);
            last_was_digit = false;
        }
    }
    collapsed
}

#[cfg(test)]
mod tests;
