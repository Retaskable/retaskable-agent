//! One tap, or no stop at all (docs/specs/one-tap-or-none.md; this repo's docs/specs/agent/06.2-implementer.md "One tap, or
//! none"): what a session's questions must look like before a person sees them, and when the agent answers them itself.
//! Pure, so each rule has a test.
//!
//! - **Every question has options.** 2 to 4, the recommended first. A result whose question has fewer is sent back to its
//!   session once ([`SEND_BACK`]); if it still has none, the question is asked with the one option [`FOLLOW_THE_BRIEF`]
//!   ([`fill_options`]), so a person is never shown a blank box.
//! - **The recommended answer is taken** (2026-12-14, the owner). When every open question has 2 or more options and none is
//!   marked `person` (only a person can give it: access, credentials, a payment), the first options are the answers
//!   ([`answers`]), recorded as "Go with the recommended" records them, up to [`AUTO_TRIES`] times for a piece. `obvious`
//!   and `why` are still read: `why` is the reason on the timeline.
use crate::implementer::Question;

/// What a session is told when a question had no options (one-tap-or-none.md, piece 5).
pub const SEND_BACK: &str = "Every question needs 2–4 options with the recommended first; if the brief or spec already answers it, follow that and don't ask.";

/// The one option a question still without options is asked with, marked recommended by being first.
pub const FOLLOW_THE_BRIEF: &str = "Follow the brief";

/// The most options a question keeps.
const MAX_OPTIONS: usize = 4;

fn options_of(q: &Question) -> Vec<String> {
    q.options
        .iter()
        .map(|o| o.trim().to_string())
        .filter(|o| !o.is_empty())
        .collect()
}

/// Whether any of the questions has fewer than 2 options (blank ones don't count): it goes back to its session once.
pub fn lacks_options(questions: &[Question]) -> bool {
    questions.iter().any(|q| options_of(q).len() < 2)
}

/// The questions as a person is shown them: options trimmed and cut to 4, and a question with none given the one option
/// [`FOLLOW_THE_BRIEF`]. A question with one option keeps it. Call it after the send-back, never before.
pub fn fill_options(questions: &mut [Question]) {
    for q in questions {
        let mut options = options_of(q);
        options.truncate(MAX_OPTIONS);
        if options.is_empty() {
            options.push(FOLLOW_THE_BRIEF.to_string());
        }
        q.options = options;
    }
}

/// How many times a piece's questions are answered for it before a person is asked (2026-12-14, the owner: "3 tries, then
/// ask me").
pub const AUTO_TRIES: usize = 3;

/// The first (recommended) options as the answers, whether or not the asker marked them `obvious` (2026-12-14, the owner:
/// "take every recommendation"): every question has 2 or more options and none says only a `person` can answer. A repeat
/// of a question already asked is answered again; the caller's [`AUTO_TRIES`] is what ends that. Never for an empty set.
pub fn answers(questions: &[Question]) -> Option<Vec<String>> {
    if questions.is_empty() {
        return None;
    }
    let all = questions.iter().all(|q| !q.person && options_of(q).len() >= 2);
    all.then(|| questions.iter().map(|q| options_of(q)[0].clone()).collect())
}

/// "Claude went with <answer>: <why>" (the timeline's words, one-tap-or-none.md section 3 step 4).
pub fn went_with(question: &Question, answer: &str) -> String {
    let answer = crate::text::squish(answer);
    match crate::text::squish(&question.why).as_str() {
        "" => format!("Claude went with {answer}"),
        why => format!("Claude went with {answer}: {why}"),
    }
}

/// The answers as `piece_answer` takes them: one per question, a line each, as the app's **Go with the recommended** joins
/// them. An option that runs over several lines is made one, or its lines would be read as answers to the questions after it.
pub fn answers_text(answers: &[String]) -> String {
    answers
        .iter()
        .map(|a| crate::text::squish(a))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(question: &str, options: &[&str], obvious: bool) -> Question {
        Question {
            question: question.into(),
            options: options.iter().map(|o| o.to_string()).collect(),
            obvious,
            why: "the spec names it".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_question_with_fewer_than_two_options_lacks_them() {
        assert!(lacks_options(&[q("A?", &[], false)]));
        assert!(lacks_options(&[
            q("A?", &["a", "b"], false),
            q("B?", &["only", " "], false)
        ]));
        assert!(!lacks_options(&[q("A?", &["a", "b"], false)]));
        assert!(!lacks_options(&[]));
    }

    #[test]
    fn a_question_still_without_options_is_asked_with_follow_the_brief() {
        let mut qs = [
            q("A?", &[], false),
            q("B?", &["a", "b", "c", "d", "e"], false),
            q("C?", &["x"], false),
        ];
        fill_options(&mut qs);
        assert_eq!(qs[0].options, [FOLLOW_THE_BRIEF]);
        assert_eq!(qs[1].options, ["a", "b", "c", "d"]);
        assert_eq!(qs[2].options, ["x"]);
    }

    #[test]
    fn the_recommended_options_are_the_answers_obvious_or_not() {
        let qs = [q("A?", &["first", "second"], true), q("B?", &["yes", "no"], false)];
        assert_eq!(answers(&qs), Some(vec!["first".into(), "yes".into()]));
        assert_eq!(answers_text(&["first".into(), "yes".into()]), "first\nyes");
    }

    #[test]
    fn the_timeline_line_is_one_line_when_the_option_or_the_why_runs_over_several() {
        let q = Question {
            why: "the spec\nnames it ".into(),
            ..Default::default()
        };
        assert_eq!(
            went_with(&q, "Rename it,\nkeep the old name"),
            "Claude went with Rename it, keep the old name: the spec names it"
        );
    }

    #[test]
    fn an_option_over_several_lines_is_still_one_line_of_the_answers() {
        let text = answers_text(&["Rename it,\nkeep the old name".into(), "yes".into()]);
        assert_eq!(text.lines().count(), 2);
        assert_eq!(text, "Rename it, keep the old name\nyes");
    }

    #[test]
    fn an_empty_set_a_question_short_of_options_and_one_only_a_person_can_answer_are_asked() {
        assert_eq!(answers(&[]), None);
        assert_eq!(answers(&[q("A?", &["only"], true)]), None);
        assert_eq!(answers(&[q("A?", &[], true)]), None);
        let mut needs = q("Which API key?", &["Add it", "Skip"], false);
        needs.person = true;
        assert_eq!(answers(&[q("A?", &["a", "b"], true), needs]), None);
    }

    #[test]
    fn the_timeline_says_what_claude_went_with_and_why() {
        let one = q("A?", &["a", "b"], true);
        assert_eq!(went_with(&one, "a"), "Claude went with a: the spec names it");
        let bare = Question { why: " ".into(), ..one };
        assert_eq!(went_with(&bare, "a"), "Claude went with a");
    }
}
