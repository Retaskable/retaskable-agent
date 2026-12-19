//! Fills `prompts/drafter.md` (spec 06.5 step 2; `prompt("drafter", …)` and `titlesText` in
//! Retaskable.com's `agent/src/drafts.ts`).
use anyhow::Result;

use crate::prompt::render_prompt;

/// `titlesText` (drafts.ts): one parsed title per line with its theme beside it, or, with none
/// (**Add spec**, a specs chore), a line telling the drafter to make the cut and
/// the themes itself. `themes` is used only when there's one per title.
pub fn titles_text(titles: &[String], themes: &[String]) -> String {
    if titles.is_empty() {
        return "None were given: split the request yourself (step 2), classify each piece (step 3), title each entry from its piece, and give each piece its theme (step 4).".to_string();
    }
    let n = if titles.len() == 1 {
        "one piece".to_string()
    } else {
        format!("{} pieces", titles.len())
    };
    let themed = themes.len() == titles.len();
    let lines: Vec<String> = titles
        .iter()
        .enumerate()
        .map(|(i, t)| {
            if themed {
                format!("- {t} (theme: {})", themes[i])
            } else {
                format!("- {t}")
            }
        })
        .collect();
    format!(
        "The chat parsed this request into {n}{}. Write one backlog entry per title, in this order, with that title, and {}:\n{}",
        if themed { ", each with its theme" } else { "" },
        if themed {
            "use the theme beside it"
        } else {
            "give each piece its theme (step 4)"
        },
        lines.join("\n")
    )
}

/// Fills the drafter's template for a fresh session. `titles` is [`titles_text`]'s output.
pub fn build_prompt(template: &str, request: &str, titles: &str, branch: &str, base_branch: &str) -> Result<String> {
    render_prompt(
        template,
        &[
            ("request", request.to_string()),
            ("titles", titles.to_string()),
            ("branch", branch.to_string()),
            ("baseBranch", base_branch.to_string()),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn titles_text_lists_each_title_with_its_theme() {
        let t = titles_text(&s(&["Dark mode", "Export"]), &s(&["Look", "Data"]));
        assert!(t.contains("2 pieces, each with its theme"));
        assert!(t.contains("- Dark mode (theme: Look)\n- Export (theme: Data)"));
        let plain = titles_text(&s(&["Dark mode"]), &[]);
        assert!(plain.contains("one piece") && plain.contains("- Dark mode") && !plain.contains("theme:"));
    }

    #[test]
    fn titles_text_with_none_tells_the_drafter_to_make_the_cut() {
        let t = titles_text(&[], &[]);
        assert!(t.starts_with("None were given: split the request yourself"));
    }

    #[test]
    fn the_filled_prompt_has_the_request_titles_and_base_branch_and_no_placeholders() {
        let template = include_str!("../../prompts/drafter.md");
        let titles = titles_text(&s(&["Dark mode"]), &s(&["Look"]));
        let out = build_prompt(template, "Add dark mode please", &titles, "retaskable/spec-1-x", "main").unwrap();
        assert!(out.contains("Add dark mode please"));
        assert!(out.contains("- Dark mode (theme: Look)"));
        assert!(out.contains("`origin/main`"));
        assert!(out.contains("retaskable/spec-1-x"));
        assert!(!out.contains("{{"));
    }

    /// The drafter plans for the project's phase and follows its planning notes without being asked, and the plan needs
    /// no person once approved (06.5, "The project's phase and planning notes").
    #[test]
    fn the_prompt_says_what_each_phase_adds_and_to_follow_the_planning_notes() {
        let template = include_str!("../../prompts/drafter.md");
        for words in [
            "**Plan for the project's phase, and follow its planning notes.**",
            "- **New** (nothing released, nobody uses it)",
            "- **Early** (released, a few users)",
            "- **Live** (many users)",
            "each with the level that turns the change off",
            "**Once approved, the plan needs no person.**",
            "Treat each as a rule for this plan wherever it applies",
            "Never ask the person whether to add them.",
        ] {
            assert!(template.contains(words), "{words}");
        }
        // The block the store's `planning` makes lands with the pieces, and a draft without one leaves the prompt as it was.
        let planning = crate::drafts::planning::planning_text(
            serde_json::json!({ "planning": { "phaseName": "Live", "requires": ["Roll it out in stages."], "notes": ["Say what happens offline."] } })
                .as_object()
                .unwrap(),
        );
        let out = build_prompt(template, "Add search", &format!("- Search\n\n{planning}"), "b", "main").unwrap();
        assert!(out.contains("The project's phase: Live. Every plan for this project includes these steps"));
        assert!(out.contains("- Roll it out in stages.") && out.contains("- Say what happens offline."));
    }

    /// The drafter proposes a size budget and the implementers are told the rule (spec 06.11).
    #[test]
    fn the_prompts_carry_the_budget_step_and_the_trim_rule() {
        let drafter = include_str!("../../prompts/drafter.md");
        for words in [
            "10. **Give the plan a size budget** (`budget`)",
            "A plan that builds code always gets `lines` and `deps`.",
            "only when \"The project's envelope\" is given above",
            "`budget` (step 10)",
        ] {
            assert!(drafter.contains(words), "{words}");
        }
        for template in [
            include_str!("../../prompts/implementer.md"),
            include_str!("../../prompts/implementer-piece.md"),
        ] {
            assert!(template.contains(crate::budget::text::RULE));
        }
        let schema = serde_json::to_string(&crate::drafts::drafter_result_schema()).unwrap();
        assert!(schema.contains("\"budget\"") && schema.contains("\"linesChanged\""));
    }

    /// Ask-simple-first: the question is plain and the reasoning goes in the summary, in both prompts that ask a person.
    #[test]
    fn both_prompts_that_ask_a_person_say_to_ask_simple_first() {
        for template in [
            include_str!("../../prompts/drafter.md"),
            include_str!("../../prompts/implementer.md"),
        ] {
            assert!(template.contains("The ask itself is simple first"));
            assert!(template.contains("the reasoning, trade-offs and technical terms go in the `summary`"));
        }
    }
}
