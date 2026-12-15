//! The project's phase and planning notes, for the drafter's prompt (docs/specs/agent/06.5-spec-drafts.md, "The
//! project's phase and planning notes"; Retaskable.com's idea-plan-done.md sections 5 to 7). The store hands them over
//! with the draft as `planning`: `{ phaseName, why, requires[], notes[] }`. A store from before it sends none, and
//! the prompt then gains nothing.
use serde_json::{Map, Value};

use crate::text::truncate;

/// The most lines of either list that reach the prompt, and the longest line.
const LINES_MAX: usize = 20;
const LINE_MAX: usize = 400;

/// The list at `key` as one-line strings: anything that isn't text is dropped, as is an empty line.
fn lines(planning: &Value, key: &str) -> Vec<String> {
    planning[key]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(one_line)
                .filter(|l| !l.is_empty())
                .take(LINES_MAX)
                .collect()
        })
        .unwrap_or_default()
}

fn one_line(s: &str) -> String {
    truncate(&s.split_whitespace().collect::<Vec<_>>().join(" "), LINE_MAX)
}

/// The block that goes after the pieces in the drafter's prompt: the project's phase with what every plan in it
/// includes, then the planning notes. Empty when the draft carries neither.
pub fn planning_text(other: &Map<String, Value>) -> String {
    let Some(planning) = other.get("planning").filter(|p| p.is_object()) else {
        return String::new();
    };
    let mut blocks: Vec<String> = Vec::new();
    let name = planning["phaseName"].as_str().map(one_line).unwrap_or_default();
    let requires = lines(planning, "requires");
    if !name.is_empty() && !requires.is_empty() {
        let why = planning["why"].as_str().map(one_line).unwrap_or_default();
        let why = if why.is_empty() {
            String::new()
        } else {
            format!(" ({why})")
        };
        blocks.push(format!(
            "The project's phase: {name}{why}. Every plan for this project includes these steps, whether or not the request asks for them (step 9):\n{}",
            bullets(&requires)
        ));
    }
    let notes = lines(planning, "notes");
    if !notes.is_empty() {
        blocks.push(format!(
            "Planning notes. Each is what an earlier plan for this project was sent back for, newest first. Follow every one that applies to this plan (step 9):\n{}",
            bullets(&notes)
        ));
    }
    blocks.join("\n\n")
}

fn bullets(lines: &[String]) -> String {
    lines.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn other(planning: Value) -> Map<String, Value> {
        json!({ "planning": planning }).as_object().unwrap().clone()
    }

    #[test]
    fn an_older_store_that_sends_no_planning_adds_nothing() {
        assert_eq!(planning_text(&Map::new()), "");
        assert_eq!(planning_text(&other(json!(null))), "");
        assert_eq!(planning_text(&other(json!("live"))), "");
        assert_eq!(planning_text(&other(json!({ "phase": "live" }))), "");
        assert_eq!(
            planning_text(&other(
                json!({ "phaseName": "Live", "requires": "all of it", "notes": 3 })
            )),
            ""
        );
    }

    #[test]
    fn the_phase_is_named_with_its_steps_and_the_notes_follow() {
        let text = planning_text(&other(json!({
            "phase": "live", "phaseName": "Live", "why": "Live: it has many users, so plans include a staged rollout.",
            "requires": ["Build it.", "Roll it out\nin stages.", 7, " "],
            "notes": ["It left out the phone layout. (from the plan \"Dark mode\")"]
        })));
        assert!(text.starts_with(
            "The project's phase: Live (Live: it has many users, so plans include a staged rollout.). Every plan"
        ));
        assert!(text.contains("\n- Build it.\n- Roll it out in stages.\n\nPlanning notes."));
        assert!(text.ends_with("- It left out the phone layout. (from the plan \"Dark mode\")"));
    }

    #[test]
    fn notes_alone_are_given_and_long_lists_and_lines_are_cut() {
        let notes: Vec<String> = (0..40).map(|i| format!("{i} {}", "x".repeat(900))).collect();
        let text = planning_text(&other(json!({ "notes": notes })));
        assert!(text.starts_with("Planning notes."));
        assert_eq!(text.lines().filter(|l| l.starts_with("- ")).count(), LINES_MAX);
        assert!(text.lines().skip(1).all(|l| l.chars().count() <= LINE_MAX + 2));
    }
}
