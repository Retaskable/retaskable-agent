use super::*;
use crate::implementer::{CursorTimeKilled, Question};
use anyhow::anyhow;
use chrono::{TimeZone, Utc};
use std::time::Duration;

fn answer(status: &str) -> ImplementerResult {
    serde_json::from_value(json!({ "status": status, "summary": "why" })).unwrap()
}

fn pushed() -> Pushed {
    Pushed {
        branch: "b".into(),
        change: Published {
            url: "u".into(),
            number: 7,
            created: true,
        },
    }
}

fn q(text: &str) -> Question {
    Question {
        header: "H".into(),
        question: text.into(),
        options: vec!["a".into(), "b".into()],
        ..Default::default()
    }
}

fn decided(text: &str) -> Decision {
    Decision {
        question: text.into(),
        answer: "yes".into(),
        at: "t".into(),
    }
}

fn end(r: ImplementerResult, p: Option<&Pushed>, d: &[Decision]) -> (RunOutcome, Value) {
    end_from_answer(Ok(r), p, d, "claude", Utc::now())
}

#[test]
fn pr_opened_carries_branch_pr_url_and_pr_number() {
    // The names the store's `run_done` reads; any other and it answers 400 "prUrl is missing or too long".
    let (o, v) = end(answer("pr_opened"), Some(&pushed()), &[]);
    assert_eq!(o, RunOutcome::PrOpened);
    assert_eq!(v, json!({ "branch": "b", "prUrl": "u", "prNumber": 7 }));
}

#[test]
fn pr_opened_without_a_push_fails() {
    assert!(matches!(end(answer("pr_opened"), None, &[]).0, RunOutcome::Failed(_)));
}

#[test]
fn questions_without_a_push() {
    let mut r = answer("needs_clarification");
    r.questions = vec![q("Which?")];
    let (o, v) = end(r, None, &[]);
    assert_eq!(o, RunOutcome::Questions);
    assert_eq!(
        v,
        json!({ "what": "Which?", "questions": [{ "question": "Which?", "options": [{ "label": "a" }, { "label": "b" }] }] })
    );
}

#[test]
fn questions_after_a_pushed_slice_carry_the_change() {
    let mut r = answer("needs_clarification");
    r.questions = vec![Question {
        header: String::new(),
        question: "Which?".into(),
        options: vec![],
        ..Default::default()
    }];
    let (o, v) = end(r, Some(&pushed()), &[]);
    assert_eq!(o, RunOutcome::Questions);
    assert_eq!(
        v,
        json!({ "branch": "b", "prUrl": "u", "prNumber": 7, "what": "Which?", "questions": [{ "question": "Which?", "options": [{ "label": "Follow the brief" }] }] })
    );
}

#[test]
fn an_already_answered_question_fails() {
    let mut r = answer("needs_clarification");
    r.questions = vec![q("  which?  ")];
    let (o, v) = end(r, None, &[decided("Which?")]);
    assert!(matches!(o, RunOutcome::Failed(w) if w.contains("already answered") && w.contains("Which?")));
    assert_eq!(v, json!({}));
}

#[test]
fn person_steps_with_and_without_steps() {
    let mut r = answer("person_steps");
    r.person_steps = vec!["Add the secret.".into()];
    assert_eq!(
        end(r, None, &[]),
        (RunOutcome::PersonSteps, json!({ "steps": ["Add the secret."] }))
    );
    assert_eq!(
        end(answer("person_steps"), None, &[]).0,
        RunOutcome::Failed("Implementer gave up: why".into())
    );
}

#[test]
fn nothing_left_failed_waits_on_and_unknown() {
    assert_eq!(
        end(answer("nothing_left"), None, &[]),
        (RunOutcome::NothingLeft, json!({ "why": "why" }))
    );
    assert_eq!(
        end(answer("failed"), None, &[]),
        (RunOutcome::Failed("why".into()), json!({}))
    );
    let mut r = answer("waits_on");
    r.waits_on = vec!["a".into(), "b".into()];
    assert_eq!(
        end(r, None, &[]).0,
        RunOutcome::Failed("Needs a, b built first: why".into())
    );
    assert_eq!(
        end(answer("waits_on"), None, &[]).0,
        RunOutcome::Failed("Needs another item built first: why".into())
    );
    assert_eq!(
        end(answer("zzz"), None, &[]).0,
        RunOutcome::Failed("The session answered with zzz: why".into())
    );
}

#[test]
fn session_errors() {
    let e = |err: Error| end_from_answer(Err(err), None, &[], "claude", Utc::now());
    assert_eq!(
        e(Interrupted("cut".into()).into()),
        (RunOutcome::Interrupted, json!({}))
    );
    assert_eq!(
        e(SilenceKilled("quiet".into()).into()).0,
        RunOutcome::Failed("went quiet and was killed: quiet".into())
    );
    assert_eq!(
        e(CursorTimeKilled("slow".into()).into()).0,
        RunOutcome::Failed("ran past its time limit and was killed: slow".into())
    );
    assert_eq!(
        e(MaxTurns("turns".into()).into()).0,
        RunOutcome::Failed("ran out of turns: turns".into())
    );
    assert_eq!(
        e(anyhow!("boom")).0,
        RunOutcome::Failed("The session ended without answering: boom".into())
    );
}

#[test]
fn pushes_for_pr_opened_and_for_questions_with_commits() {
    assert!(needs_push("pr_opened", 0));
    assert!(needs_push("needs_clarification", 2));
    assert!(!needs_push("needs_clarification", 0));
    assert!(!needs_push("person_steps", 3));
    assert!(!needs_push("failed", 3));
}

#[test]
fn a_usage_limit_ends_limited_with_when_it_lifts() {
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let hit = |resets_in| {
        Error::new(LimitHit {
            why: "limit".into(),
            resets_in,
        })
    };
    let (o, r) = end_from_answer(Err(hit(Some(Duration::from_secs(3600)))), None, &[], "claude", now);
    let until = Utc.with_ymd_and_hms(2026, 1, 1, 1, 0, 0).unwrap();
    assert_eq!(
        (o, r),
        (
            RunOutcome::Limited {
                engine: "claude".into(),
                until: Some(until)
            },
            json!({})
        )
    );
    let (o, _) = end_from_answer(Err(hit(None)), None, &[], "claude", now);
    assert_eq!(
        o,
        RunOutcome::Limited {
            engine: "claude".into(),
            until: None
        }
    );
    assert!(limited_end(&anyhow!("boom"), "claude", now).is_none());
}

#[test]
fn person_steps_end_failed_with_the_steps_as_the_why_as_the_typescript_agent_does() {
    // `waitForSteps` then `failed(needsHumanReason)`: the store has no `person_steps` outcome for a build or fix.
    let (o, v) = person_steps_end(
        RunOutcome::PersonSteps,
        json!({ "steps": ["Add  the secret.", "Set it."] }),
    );
    assert_eq!(
        o,
        RunOutcome::Failed(
            "Only a person can finish this. The code is all built; these steps are left:\n1. Add the secret.\n2. Set it."
                .into()
        )
    );
    assert_eq!(v, json!({}));
    assert_eq!(
        person_steps_end(RunOutcome::NothingLeft, json!({})),
        (RunOutcome::NothingLeft, json!({}))
    );
}

#[test]
fn what_asked_stays_within_the_stores_4000_units_when_the_questions_hold_emoji() {
    // Each emoji is two UTF-16 units, so 3000 of them are 6000 units though only 3000 characters.
    let what = what_asked(&[q(&"😀".repeat(3000))]);
    assert_eq!(what.chars().count(), 2000);
    assert_eq!(what.encode_utf16().count(), 4000);
}

#[test]
fn a_question_is_cut_in_utf16_units_as_the_store_counts_it() {
    let mut question = q(&"😀".repeat(600));
    question.options = vec!["😀".repeat(150)];
    question.why = "😀".repeat(300);
    let out = questions_json(&[question]);
    let units = |v: &Value| v.as_str().unwrap().encode_utf16().count();
    assert_eq!(units(&out[0]["question"]), 1000);
    assert_eq!(units(&out[0]["options"][0]["label"]), 200);
    assert_eq!(units(&out[0]["why"]), 500);
}
