use serde_json::json;

use super::*;

const NOW: i64 = 1_700_000_000;

#[test]
fn the_week_is_the_first_reading_with_a_figure_and_a_reset_ahead() {
    let status_only = json!({ "rateLimitType": "seven_day", "status": "allowed" });
    let week = json!({ "rateLimitType": "seven_day", "utilization": 0.4567, "resetsAt": NOW + 3600 });
    let w = WeekUse::of([&status_only, &week], NOW).unwrap();
    assert_eq!((w.used, w.resets_at), (0.46, (NOW + 3600) * 1000));
}

#[test]
fn no_week_when_none_is_read_the_week_has_reset_or_the_figure_is_negative() {
    assert_eq!(WeekUse::of([], NOW), None);
    let reset = json!({ "rateLimitType": "seven_day", "utilization": 0.4, "resetsAt": NOW - 1 });
    assert_eq!(WeekUse::of([&reset], NOW), None);
    let over = json!({ "rateLimitType": "seven_day", "utilization": -0.5, "resetsAt": NOW + 1 });
    assert_eq!(WeekUse::of([&over], NOW), None);
}

#[test]
fn week_serializes_as_used_and_resets_at() {
    let w = WeekUse {
        used: 0.5,
        resets_at: 9,
    };
    assert_eq!(serde_json::to_value(w).unwrap(), json!({ "used": 0.5, "resetsAt": 9 }));
}

#[test]
fn a_passed_answer_names_the_computer_and_the_retry() {
    let a = json!({ "passed": { "to": "box-2", "retryMs": 60000 } });
    let p = Passed::of(a.as_object().unwrap()).unwrap();
    assert_eq!((p.to.as_str(), p.retry_ms), ("box-2", 60_000));
    assert_eq!(Passed::of(json!({}).as_object().unwrap()), None);
}

#[test]
fn week_accepts_a_full_week_and_a_percentage_figure_but_not_over_100() {
    let full = json!({ "rateLimitType": "seven_day", "utilization": 1.0, "resetsAt": NOW + 1 });
    assert_eq!(WeekUse::of([&full], NOW).unwrap().used, 1.0);
    let pct = json!({ "rateLimitType": "seven_day", "utilization": 46.0, "resetsAt": NOW + 1 });
    assert_eq!(WeekUse::of([&pct], NOW).unwrap().used, 0.46);
    let over = json!({ "rateLimitType": "seven_day", "utilization": 101.0, "resetsAt": NOW + 1 });
    assert_eq!(WeekUse::of([&over], NOW), None);
    // A reset exactly now has already reset: the figure is not ahead of `now_secs`.
    let at_now = json!({ "rateLimitType": "seven_day", "utilization": 0.5, "resetsAt": NOW });
    assert_eq!(WeekUse::of([&at_now], NOW), None);
}

#[test]
fn week_skips_an_expired_reading_for_the_first_one_still_ahead() {
    let expired = json!({ "rateLimitType": "seven_day", "utilization": 0.9, "resetsAt": NOW });
    let live = json!({ "rateLimitType": "seven_day", "utilization": 0.2, "resetsAt": NOW + 60 });
    assert_eq!(WeekUse::of([&expired, &live], NOW).unwrap().used, 0.2);
}

#[test]
fn passed_defaults_when_its_fields_are_missing_or_the_wrong_type() {
    let p = Passed::of(json!({ "passed": {} }).as_object().unwrap()).unwrap();
    assert_eq!((p.to.as_str(), p.retry_ms), ("another computer", 60_000));
    let p = Passed::of(json!({ "passed": { "to": 3, "retryMs": "soon" } }).as_object().unwrap()).unwrap();
    assert_eq!((p.to.as_str(), p.retry_ms), ("another computer", 60_000));
    // A `passed` that is not an object is not a pass-over answer at all.
    assert_eq!(Passed::of(json!({ "passed": null }).as_object().unwrap()), None);
    assert_eq!(Passed::of(json!({ "passed": "box-2" }).as_object().unwrap()), None);
}
