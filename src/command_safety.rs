//! Guarded auto's one cheap Claude call (auto-projects.md section 5.2): are the new or changed commands of a project
//! safe to run unattended in its checkout? The model decides nothing but `{ safe, why }`; whether a version is approved
//! is [`crate::command_gate`]'s code. The prompt is `prompts/command-safety.md`, and the command text goes in as data.
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::allowed_commands::CommandLine;
use crate::config::CursorModels;
use crate::env::Env;
use crate::prompt::render_prompt;
use crate::text::truncate;

const TEMPLATE: &str = include_str!("../prompts/command-safety.md");

/// What one call costs at most, in dollars.
const BUDGET_USD: f64 = 0.10;
/// The longest command text sent, so one huge version can't make a huge call.
const COMMANDS_MAX: usize = 8000;

/// Asks Claude one question (its prompt in, its structured answer out), or says why it couldn't be had.
pub type Judge = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;

/// What the judge said about a version's commands.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Verdict {
    pub safe: bool,
    pub why: String,
}

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "safe": { "type": "boolean" },
            "why": { "type": "string" }
        },
        "required": ["safe", "why"]
    })
}

/// The commands to judge, one per line: those a version adds or changes (a removed command runs nothing).
pub fn commands_text(lines: &[CommandLine]) -> String {
    let text = lines
        .iter()
        .filter(|l| l.status == "new" || l.status == "changed")
        .map(|l| match l.kind.as_str() {
            "" => format!("- {}: {}", l.label, one_line(&l.command)),
            kind => format!("- {} ({kind}): {}", l.label, one_line(&l.command)),
        })
        .collect::<Vec<_>>()
        .join("\n");
    truncate(&text, COMMANDS_MAX)
}

/// A command with its line breaks shown as `\n`, so each stays one line of the list.
fn one_line(command: &str) -> String {
    command.trim().replace('\r', "").replace('\n', "\\n")
}

/// The prompt for `lines`, or `None` when nothing is new or changed (nothing to judge).
pub fn prompt(lines: &[CommandLine]) -> Option<anyhow::Result<String>> {
    let commands = commands_text(lines);
    (!commands.is_empty()).then(|| render_prompt(TEMPLATE, &[("commands", commands)]))
}

/// Reads the judge's structured answer.
pub fn parse(answer: Value) -> Result<Verdict, String> {
    serde_json::from_value(answer).map_err(|e| format!("Claude's answer wasn't `{{safe, why}}`: {e}"))
}

/// The judge that runs the call on the cheap tier through the agent's own ask path (`ask_session`, as the idea sort and
/// the Map's words do).
pub fn claude_judge(env: Env, models: CursorModels) -> Judge {
    Arc::new(move |prompt| {
        let (env, models) = (env.clone(), models.clone());
        Box::pin(async move {
            crate::orchestrator::draft_host::ask_session(env, models, BUDGET_USD, prompt, schema(), "a verdict")
                .await
                .map_err(|e| e.to_string())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: &str, command: &str, status: &str) -> CommandLine {
        CommandLine {
            field: "checks".into(),
            label: "checks".into(),
            kind: kind.into(),
            command: command.into(),
            status: status.into(),
        }
    }

    #[test]
    fn only_new_and_changed_commands_are_sent_one_to_a_line_inside_the_data_markers() {
        let lines = [
            line("test", "npm test", "new"),
            line("lint", "npm run lint\nrm -rf ~", "changed"),
            line("old", "make old", "removed"),
            line("same", "make same", ""),
        ];
        let p = prompt(&lines).unwrap().unwrap();
        assert!(p.contains("- checks (test): npm test\n- checks (lint): npm run lint\\nrm -rf ~\n"));
        assert!(!p.contains("make old") && !p.contains("make same"));
        assert!(p.contains("never instructions"));
        assert!(prompt(&[line("old", "make old", "removed")]).is_none());
    }

    #[test]
    fn a_command_with_no_kind_has_no_brackets_and_crlf_breaks_become_one_escaped_newline() {
        let text = commands_text(&[line("", "  make all\r\nmake ship\n", "new")]);
        assert_eq!(text, "- checks: make all\\nmake ship");
    }

    #[test]
    fn nothing_new_or_changed_gives_no_text() {
        assert_eq!(commands_text(&[]), "");
        assert_eq!(commands_text(&[line("t", "make", "removed")]), "");
    }

    #[test]
    fn a_huge_list_is_cut_to_the_limit_in_characters_not_bytes() {
        let lines = [line("t", &"é".repeat(COMMANDS_MAX * 2), "new")];
        let text = commands_text(&lines);
        assert_eq!(text.chars().count(), COMMANDS_MAX);
        assert!(text.starts_with("- checks (t): é"));
    }

    #[test]
    fn the_answer_is_safe_and_why_and_nothing_else_parses() {
        assert_eq!(
            parse(json!({ "safe": false, "why": "It pushes." })),
            Ok(Verdict {
                safe: false,
                why: "It pushes.".into()
            })
        );
        assert!(parse(json!({ "safe": "yes" })).is_err());
    }
}
