//! The measurement events (agent-telemetry.md section 3.4): what a trial is read from, written by the project's loop
//! at the point each thing happens. Each is a one-line call from where it happens; the work of building the event is here.
//! `session_end` for every role, `merged`, `draft_landed`, `chore_start`/`chore_end`, `run_start`/`run_end` and `needs_person`.
use std::collections::{BTreeSet, HashMap};

use super::project::ProjectLoop;
use crate::backlog::runs::{RunKind, RunOutcome, RunPiece};
use crate::item_lifecycle::ItemState;
use crate::telemetry::measure::{clip, reason_code, run_ref};
use crate::telemetry::{Event, event, now_ms};

/// What the loop remembers between the two ends of a measured thing.
#[derive(Debug, Default)]
pub(super) struct Measure {
    /// Items whose change was found merged when the agent came back to them, until their `merged` is written.
    away: BTreeSet<String>,
    /// Items completed because nothing was left to build, until their chore (if one) ends.
    nothing_left: BTreeSet<String>,
    /// Chores that began here, with when and which kind.
    chores: HashMap<String, (i64, String)>,
    /// Runs that began, by token: the kind, the piece, when, and the chore's kind.
    runs: HashMap<String, Seen>,
}

#[derive(Debug)]
struct Seen {
    kind: RunKind,
    piece: String,
    at: i64,
    chore: Option<String>,
    change: Change,
}

/// The change (pull request) a run is for, as far as is known: its number and its URL.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Change {
    pub(super) pr: Option<u64>,
    pub(super) url: Option<String>,
}

impl Change {
    /// The piece's change as the store holds it: a number, a URL, or a record with either.
    pub(super) fn of_piece(piece: &RunPiece) -> Self {
        piece.recorded_change().as_ref().map(Self::of_value).unwrap_or_default()
    }

    fn of_value(change: &serde_json::Value) -> Self {
        let Some(text) = crate::orchestrator::watch_run::change_ref(change) else {
            return Self::default();
        };
        let pr = text
            .trim_end_matches('/')
            .rsplit(['/', '#'])
            .next()
            .and_then(|n| n.parse::<u64>().ok());
        let url = text.contains("://").then_some(text);
        Self { pr, url }
    }

    /// What a run's result says it opened (`prNumber`, `prUrl`), over what was known at its start.
    fn with_result(mut self, result: &serde_json::Value) -> Self {
        if let Some(n) = result.get("prNumber").and_then(serde_json::Value::as_u64) {
            self.pr = Some(n);
        }
        if let Some(u) = result
            .get("prUrl")
            .and_then(serde_json::Value::as_str)
            .filter(|u| !u.is_empty())
        {
            self.url = Some(clip(u));
        }
        self
    }
}

/// A run's kind as the store names it.
fn kind_name(kind: RunKind) -> &'static str {
    match kind {
        RunKind::Plan => "plan",
        RunKind::Build => "build",
        RunKind::Fix => "fix",
        RunKind::Watch => "watch",
        RunKind::Merge => "merge",
        RunKind::Look => "look",
    }
}

/// The kind of chore a piece is, when it is one.
pub(super) fn chore_kind(piece: &RunPiece) -> Option<String> {
    piece.other.get("chore")?.get("kind")?.as_str().map(String::from)
}

/// Seen runs older than this are forgotten (a run cut by the store's `stop` may never report its end).
const FORGET_MS: i64 = 24 * 60 * 60_000;

impl ProjectLoop {
    /// Writes the `session_end` of every engine session that ended since the last pass, whatever its role.
    pub(super) fn write_session_events(&mut self) {
        for ended in self.live.sessions().take_ended_events(&self.id) {
            self.events.add_in(&self.id, Event::SessionEnd(ended));
        }
    }

    /// An item or run needs a person: one event, with a short code to group by and the words.
    pub(super) fn measure_needs_person(&mut self, item: &str, from: &str, text: &str, run: Option<&str>) {
        self.events.add_in(
            &self.id,
            Event::NeedsPerson(event::NeedsPerson {
                item: Some(item.to_string()),
                reason: Some(reason_code(text).to_string()),
                text: Some(clip(text)),
                from: Some(from.to_string()).filter(|f| !f.is_empty()),
                run: run.map(String::from),
                ..Default::default()
            }),
        );
    }

    /// `item`'s change merged while the agent was away from it: its `merged` says so.
    pub(super) fn measure_away(&mut self, item: &str) {
        self.run_loop.measure.away.insert(item.to_string());
    }

    /// `item` was completed with nothing left to build.
    pub(super) fn measure_nothing_left(&mut self, item: &str) {
        self.run_loop.measure.nothing_left.insert(item.to_string());
    }

    /// A claimed item's slice merged (the PR number and merge commit as the record has them).
    pub(super) fn measure_item_merged(&mut self, item: &str, commit: Option<&str>) {
        let record = self.records.get(item);
        let pr = record.and_then(|r| r.flow.pr_number);
        let how = if self.run_loop.measure.away.remove(item) {
            "away"
        } else if record
            .and_then(|r| r.flow.land.as_deref())
            .is_some_and(|l| l == "auto_merge" || l == "queue")
        {
            "auto_merge"
        } else {
            "merge"
        };
        let Some(pr) = pr else { return };
        self.events.add_in(
            &self.id,
            Event::Merged(event::Merged {
                item: Some(item.to_string()),
                pr: Some(pr),
                chore: Some(self.chores.contains_key(item)),
                commit: commit.map(String::from),
                how: Some(how.into()),
                ..Default::default()
            }),
        );
    }

    /// A merge run's `merged`, with the merge commit its end read (`result.commit`) and how the project lands changes.
    pub(super) fn measure_piece_merged(&self, mut merged: event::Merged, result: &serde_json::Value) -> event::Merged {
        merged.commit = result.get("commit").and_then(|c| c.as_str()).map(String::from);
        let auto = matches!(
            crate::drafts::land::workflow(&self.project).land.as_str(),
            "auto_merge" | "queue"
        );
        merged.how = Some(if auto { "auto_merge" } else { "merge" }.into());
        merged
    }

    /// A plan's pull request merged here and its items are on their way to the store.
    pub(super) fn measure_draft_landed(&mut self, draft: &str, pr: Option<u64>, items: u64) {
        self.events.add_in(
            &self.id,
            Event::DraftLanded(event::DraftLanded {
                draft: Some(draft.to_string()),
                pr,
                items: Some(items),
                ..Default::default()
            }),
        );
    }

    /// A claim-mode chore item was taken.
    pub(super) fn measure_chore_start(&mut self, id: &str, kind: &str) {
        self.run_loop
            .measure
            .chores
            .insert(id.to_string(), (now_ms(), kind.to_string()));
        self.write_chore_start(id, kind, "claim");
    }

    fn write_chore_start(&mut self, id: &str, kind: &str, mode: &str) {
        self.events.add_in(
            &self.id,
            Event::ChoreStart(event::ChoreStart {
                item: Some(id.to_string()),
                chore: Some(kind.to_string()),
                mode: Some(mode.into()),
                ..Default::default()
            }),
        );
    }

    /// A claim-mode chore item is let go of: it merged, found nothing left, stopped for a person, or failed.
    pub(super) fn measure_chore_end(&mut self, id: &str) {
        let outcome = match self.runs.get(id).map(|r| r.state) {
            Some(ItemState::Merged | ItemState::Done) if self.run_loop.measure.nothing_left.remove(id) => {
                "nothing_left"
            }
            Some(ItemState::Merged | ItemState::Done) => "merged",
            Some(ItemState::NeedsHuman | ItemState::NeedsClarification) => "stopped",
            _ => "failed",
        };
        let kind = self.chores.get(id).map(|c| c.kind.clone());
        self.write_chore_end(id, kind, "claim", outcome);
    }

    fn write_chore_end(&mut self, id: &str, kind: Option<String>, mode: &str, outcome: &str) {
        let started = self.run_loop.measure.chores.remove(id);
        let kind = started.as_ref().map(|(_, k)| k.clone()).or(kind);
        self.events.add_in(
            &self.id,
            Event::ChoreEnd(event::ChoreEnd {
                item: Some(id.to_string()),
                chore: kind,
                mode: Some(mode.into()),
                outcome: Some(outcome.into()),
                ms: started.map(|(at, _)| (now_ms() - at).max(0) as f64),
                ..Default::default()
            }),
        );
    }

    /// A run began on `piece` (a chore's kind when the piece is one).
    pub(super) fn measure_run_started(
        &mut self,
        token: &str,
        kind: RunKind,
        piece: &str,
        chore: Option<String>,
        change: Change,
    ) {
        let now = now_ms();
        let seen = &mut self.run_loop.measure.runs;
        seen.retain(|_, s| now - s.at < FORGET_MS);
        seen.insert(
            token.to_string(),
            Seen {
                kind,
                piece: piece.to_string(),
                at: now,
                chore: chore.clone(),
                change: change.clone(),
            },
        );
        self.events.add_in(
            &self.id,
            Event::RunStart(event::RunStart {
                run: Some(run_ref(token)),
                run_kind: Some(kind_name(kind).into()),
                piece: Some(piece.to_string()),
                pr: change.pr,
                url: change.url,
                ..Default::default()
            }),
        );
        if let (Some(chore), RunKind::Build) = (chore, kind) {
            self.measure_run_chore_start(piece, &chore);
        }
    }

    fn measure_run_chore_start(&mut self, piece: &str, chore: &str) {
        let known = self.run_loop.measure.chores.contains_key(piece);
        if !known {
            self.run_loop
                .measure
                .chores
                .insert(piece.to_string(), (now_ms(), chore.to_string()));
            self.write_chore_start(piece, chore, "runs");
        }
    }

    /// A run ended with `outcome`: its `run_end`, a `needs_person` when it asks for one, and the chore's end when it was
    /// the chore's last run.
    pub(super) fn measure_run_ended(&mut self, token: &str, outcome: &RunOutcome, result: &serde_json::Value) {
        let Some(seen) = self.run_loop.measure.runs.remove(token) else {
            return;
        };
        let why = match outcome {
            RunOutcome::Failed(why) => Some(clip(why)),
            _ => None,
        };
        let name = outcome_name(outcome);
        // A build's change is known only at its end (`pr_opened` carries it); the others had it at the start.
        let change = seen.change.clone().with_result(result);
        self.events.add_in(
            &self.id,
            Event::RunEnd(event::RunEnd {
                run: Some(run_ref(token)),
                run_kind: Some(kind_name(seen.kind).into()),
                piece: Some(seen.piece.clone()),
                outcome: Some(name.into()),
                ms: Some((now_ms() - seen.at).max(0) as f64),
                why: why.filter(|w| !w.is_empty()),
                pr: change.pr,
                url: change.url,
                ..Default::default()
            }),
        );
        let text = match outcome {
            RunOutcome::Failed(why) => Some(why.as_str()),
            RunOutcome::Questions => Some("the run ended with questions for a person"),
            RunOutcome::PersonSteps => Some("only steps a person can do are left"),
            _ => None,
        };
        if let Some(text) = text {
            let run = run_ref(token);
            self.measure_needs_person(&seen.piece, kind_name(seen.kind), text, Some(&run));
        }
        if seen.chore.is_some() {
            let ended = match (outcome, seen.kind) {
                (RunOutcome::Merged, RunKind::Merge) => Some("merged"),
                (RunOutcome::NothingLeft, _) => Some("nothing_left"),
                (RunOutcome::Failed(_), _) => Some("failed"),
                (RunOutcome::Questions | RunOutcome::PersonSteps | RunOutcome::Conflict, _) => Some("stopped"),
                _ => None,
            };
            if let Some(ended) = ended {
                self.write_chore_end(&seen.piece, seen.chore.clone(), "runs", ended);
            }
        }
    }
}

/// An outcome as the store names it.
fn outcome_name(outcome: &RunOutcome) -> &'static str {
    match outcome {
        RunOutcome::Interrupted => "interrupted",
        RunOutcome::Failed(_) => "failed",
        RunOutcome::Planned => "planned",
        RunOutcome::PrOpened => "pr_opened",
        RunOutcome::Questions => "questions",
        RunOutcome::PersonSteps => "person_steps",
        RunOutcome::NothingLeft => "nothing_left",
        RunOutcome::Green => "green",
        RunOutcome::Red => "red",
        RunOutcome::Merged => "merged",
        RunOutcome::Updated => "updated",
        RunOutcome::Conflict => "conflict",
        RunOutcome::Looked => "looked",
        RunOutcome::Limited { .. } => "limited",
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;
    use serde_json::json;

    const URL: &str = "https://github.com/o/r/pull/42";

    fn piece(value: serde_json::Value) -> RunPiece {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_change_is_read_from_a_url_a_number_or_a_record() {
        let by_url = Change::of_value(&json!(URL));
        assert_eq!((by_url.pr, by_url.url.as_deref()), (Some(42), Some(URL)));
        let trailing = Change::of_value(&json!(format!("{URL}/")));
        assert_eq!(trailing.pr, Some(42));
        let by_number = Change::of_value(&json!(7));
        assert_eq!((by_number.pr, by_number.url), (Some(7), None));
        let by_text = Change::of_value(&json!(" 8 "));
        assert_eq!((by_text.pr, by_text.url), (Some(8), None));
        let record = Change::of_value(&json!({ "number": 9, "url": URL }));
        assert_eq!((record.pr, record.url), (Some(9), None));
        let record_url = Change::of_value(&json!({ "url": URL }));
        assert_eq!((record_url.pr, record_url.url.as_deref()), (Some(42), Some(URL)));
    }

    #[test]
    fn a_change_with_nothing_usable_is_empty() {
        for v in [json!(null), json!(""), json!("  "), json!({}), json!(true), json!([1])] {
            assert_eq!(Change::of_value(&v), Change::default(), "{v}");
        }
        let words = Change::of_value(&json!("not-a-number"));
        assert_eq!(words.pr, None);
    }

    #[test]
    fn a_piece_gives_its_recorded_change_or_the_pr_fields_it_carries() {
        assert_eq!(Change::of_piece(&piece(json!({ "change": URL }))).pr, Some(42));
        assert_eq!(Change::of_piece(&piece(json!({ "prNumber": 5 }))).pr, Some(5));
        assert_eq!(
            Change::of_piece(&piece(json!({ "change": "", "prUrl": URL }))).pr,
            Some(42)
        );
        assert_eq!(Change::of_piece(&piece(json!({}))), Change::default());
    }

    #[test]
    fn a_result_overrides_what_was_known_but_never_with_nothing() {
        let known = Change {
            pr: Some(1),
            url: Some("https://x/pull/1".into()),
        };
        let kept = known.clone().with_result(&json!({ "prUrl": "", "prNumber": "x" }));
        assert_eq!(kept, known);
        let none = known.clone().with_result(&json!({}));
        assert_eq!(none, known);
        let over = known.with_result(&json!({ "prNumber": 2, "prUrl": "https://x/pull/2" }));
        assert_eq!((over.pr, over.url.as_deref()), (Some(2), Some("https://x/pull/2")));
        let fresh = Change::default().with_result(&json!({ "prNumber": 3 }));
        assert_eq!((fresh.pr, fresh.url), (Some(3), None));
    }

    #[test]
    fn a_chore_kind_is_named_only_by_a_string_kind() {
        assert_eq!(
            chore_kind(&piece(json!({ "chore": { "kind": "tests" } }))).as_deref(),
            Some("tests")
        );
        assert_eq!(chore_kind(&piece(json!({ "chore": { "kind": 3 } }))), None);
        assert_eq!(chore_kind(&piece(json!({ "chore": {} }))), None);
        assert_eq!(chore_kind(&piece(json!({}))), None);
    }
}
