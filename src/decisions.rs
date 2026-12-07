//! What a person has answered for an item (docs/specs/agent/05-item-lifecycle.md, the
//! `needs_clarification` row): the store keeps them on the item for good and sends them with it;
//! this agent keeps none of its own. Every implementer session is told about them, and a question asked again goes back
//! to the session with its answer instead of to the person (2026-10-07: github-workflow asked the
//! same three questions three times; each answer reached one session once, and the next asked
//! again). Pure; `item_lifecycle.rs`'s `reasks` counter is what caps how many
//! times that can happen before the item needs a human after all.

/// One question a person has answered for an item, kept for good.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub question: String,
    pub answer: String,
    pub at: String,
}

/// A question's text, loosely: case and run-of-whitespace insensitive, so the same question
/// asked again in slightly different words still matches.
fn same(s: &str) -> String {
    crate::text::squish(&s.to_lowercase())
}

/// The asked `questions` split into those already answered (with the answer) and those still open.
pub fn split_asked(questions: &[String], decisions: &[Decision]) -> (Vec<Decision>, Vec<String>) {
    let mut answered = Vec::new();
    let mut open = Vec::new();
    for question in questions {
        match decisions.iter().find(|d| same(&d.question) == same(question)) {
            Some(d) => answered.push(d.clone()),
            None => open.push(question.clone()),
        }
    }
    (answered, open)
}

/// The decisions as a prompt section: "Already decided by a person", or nothing without any.
pub fn decisions_text(decisions: &[Decision]) -> String {
    if decisions.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = decisions
        .iter()
        .map(|d| format!("- Q: {}\n  A: {}", d.question, d.answer))
        .collect();
    format!(
        "\n\n## Already decided by a person\n\nThese questions were answered for this item. Treat them as decided, act on them, and don't ask them again:\n\n{}",
        lines.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(s: &str) -> String {
        s.to_string()
    }

    fn decided(question: &str, answer: &str) -> Decision {
        Decision {
            question: q(question),
            answer: q(answer),
            at: q("t"),
        }
    }

    #[test]
    fn asked_questions_split_into_those_answered_and_those_still_open() {
        let decisions = [decided("Squash or merge?", "Squash")];
        let (answered, open) = split_asked(&[q("Squash or merge?"), q("Which branch?")], &decisions);
        assert_eq!(
            answered.iter().map(|d| d.answer.as_str()).collect::<Vec<_>>(),
            vec!["Squash"]
        );
        assert_eq!(open, vec!["Which branch?"]);
    }

    #[test]
    fn the_prompt_section_lists_them_and_is_empty_without_any() {
        assert_eq!(decisions_text(&[]), "");
        let decisions = [decided("Squash or merge?", "Squash")];
        let text = decisions_text(&decisions);
        assert!(text.contains("Already decided by a person"));
        assert!(text.contains("Q: Squash or merge?\n  A: Squash"));
    }

    #[test]
    fn a_question_asked_again_matches_ignoring_case_and_whitespace() {
        let decisions = [decided("Squash or merge?", "Squash")];
        let (answered, open) = split_asked(&[q("  squash   OR\nmerge? ")], &decisions);
        assert_eq!(answered.len(), 1);
        assert_eq!(answered[0].answer, "Squash");
        assert!(open.is_empty());
    }

    #[test]
    fn a_differently_worded_question_stays_open() {
        let decisions = [decided("Squash or merge?", "Squash")];
        let (answered, open) = split_asked(&[q("Squash or rebase?")], &decisions);
        assert!(answered.is_empty());
        assert_eq!(open, vec!["Squash or rebase?"]);
    }

    #[test]
    fn the_first_matching_decision_answers_and_order_is_kept() {
        let decisions = [decided("A?", "first"), decided("a?", "second"), decided("B?", "b")];
        let (answered, open) = split_asked(&[q("B?"), q("C?"), q("A?")], &decisions);
        assert_eq!(
            answered.iter().map(|d| d.answer.as_str()).collect::<Vec<_>>(),
            vec!["b", "first"]
        );
        assert_eq!(open, vec!["C?"]);
    }

    #[test]
    fn nothing_decided_leaves_every_question_open() {
        let (answered, open) = split_asked(&[q("A?"), q("B?")], &[]);
        assert!(answered.is_empty());
        assert_eq!(open, vec!["A?", "B?"]);
    }

    #[test]
    fn every_decision_is_listed_in_order() {
        let text = decisions_text(&[decided("A?", "1"), decided("B?", "2")]);
        assert!(text.find("Q: A?\n  A: 1").unwrap() < text.find("Q: B?\n  A: 2").unwrap());
    }
}
