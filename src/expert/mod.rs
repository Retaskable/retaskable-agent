//! An expert session's own rules, with nothing of the store, the lanes or the engine in them
//! (docs/specs/expert-chat.md; Retaskable.com's `agent/src/expert/session.ts` and `turns.ts`): who may drive it, how
//! a session is titled, named and branched, the prompt a fresh session starts from, the schema each turn ends with and
//! how that result is read back. The session itself runs in `orchestrator::driver::experts`.
use crate::text::truncate;

pub mod claude_sessions;
pub mod detail;
pub mod engines;
pub mod helpers;
pub mod history;
pub mod specs;
pub mod viewer;
pub mod work;
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};

use crate::draft_worktree::slug;
use crate::prompt::render_prompt;

/// `prompts/expert.md`.
const TEMPLATE: &str = include_str!("../../prompts/expert.md");
/// `prompts/drive.md` and `prompts/drive-review.md`: a Direct Drive ticket's session, and its review of its own change.
const DRIVE_TEMPLATE: &str = include_str!("../../prompts/drive.md");
/// `prompts/drive-source-root.md`: a Direct Drive session in the person's own folder.
const SOURCE_ROOT_TEMPLATE: &str = include_str!("../../prompts/drive-source-root.md");
const REVIEW_TEMPLATE: &str = include_str!("../../prompts/drive-review.md");

/// How a Direct Drive ticket's id begins.
pub const DRIVE_PREFIX: &str = "drive-";

/// What a turn is told and how it answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Expert,
    Drive,
    /// The session's review of its own change before it goes on.
    Review,
    /// A Direct Drive session in the project's source root ("No session"): it only answers, and nothing follows its turns.
    SourceRoot,
}

/// What a Direct Drive session's review of its change says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Approve,
    /// What to put right first.
    Fix(String),
}

/// The `detail` the store keeps on an expert session's item once its change is open: the item then goes on as any
/// item does, and this computer, which still holds its lease, finds it again after a restart.
pub const SHIPPED: &str = "expert_shipped";
/// What the store reads a shipped item's status as (`reportStatus` of a checking item).
pub const SHIPPED_STATUS: &str = "in_review";

/// How long an idle session keeps its lane when the computer's config sets no `expertIdleMinutes`
/// ([`crate::config::MachineConfig::expert_idle`]).
pub const IDLE: Duration = Duration::from_secs(crate::config::DEFAULT_EXPERT_IDLE_MINUTES as u64 * 60);
/// How many ids `expert-<slug>`, `expert-<slug>-2`, ... a new session tries before giving up.
pub const ID_TRIES: u32 = 20;
/// What a turn's answer is cut to.
const ANSWER_MAX: usize = 20_000;
/// The most suggested answers a question shows.
const OPTIONS_MAX: usize = 4;
/// What a stopped turn's message begins with when the person's next one goes first.
pub const MID_STEP: &str = "The person stopped you mid-step, so your last step may not have finished. Their message:";

/// The most UTF-16 units a plan's request holds (the store's `DRAFT_REQUEST_MAX`).
pub const DRAFT_REQUEST_MAX: usize = 20_000;

/// What the session is doing, as the item's `expert.detail` says it (`expert_working` and the others).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    Working,
    Asking,
    Idle,
    Parked,
    /// Handed to the backlog: its plan revises the item, and the session takes no message until it is parked.
    Handed,
}

impl Detail {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "expert_working",
            Self::Asking => "expert_asking",
            Self::Idle => "expert_idle",
            Self::Parked => "expert_parked",
            Self::Handed => "expert_handed",
        }
    }
}

/// Why `by` may not drive a session `started_by` started, or `None` when they may (`driverRefusal`).
pub fn driver_refusal(started_by: &str, by: &str) -> Option<String> {
    (started_by != by).then(|| format!("Only {started_by}, who started this session, can drive it."))
}

/// A session's title: its request's first line, cut at a word to 80 characters.
pub fn title(request: &str) -> String {
    let line = request.trim().lines().next().unwrap_or("").trim();
    if line.chars().count() <= 80 {
        return line.to_string();
    }
    let cut = crate::text::truncate(line, 80);
    let at = match cut.rfind(' ') {
        Some(i) if cut[..i].chars().count() > 40 => i,
        _ => cut.len(),
    };
    format!("{}…", cut[..at].trim_end())
}

/// The id a session of `title` tries on its `n`th attempt: `expert-<slug>`, then `expert-<slug>-2` and on.
pub fn id_for(title: &str, n: u32) -> String {
    let base = format!("expert-{}", slug(title));
    if n <= 1 { base } else { format!("{base}-{n}") }
}

/// The id a Direct Drive ticket of `title` tries on its `n`th attempt.
pub fn drive_id_for(title: &str, n: u32) -> String {
    let base = format!("{DRIVE_PREFIX}{}", slug(title));
    if n <= 1 { base } else { format!("{base}-{n}") }
}

/// Whether an item of the store is an expert session: the loop leaves those to this module.
pub fn is_expert(id: &str, kind: Option<&str>) -> bool {
    kind == Some("expert") || id.starts_with("expert-")
}

/// Whether `id` has the shape `id_for` gives: safe as a folder name, so a person's `itemId` never reaches another path.
pub fn is_session_id(id: &str) -> bool {
    (id.strip_prefix("expert-").or_else(|| id.strip_prefix(DRIVE_PREFIX))).is_some_and(|s| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

/// Whether the experts module still holds an item, which the item loop then leaves out of what it plans: an expert
/// session, until its change is open (`detail` `expert_shipped`), when it goes on as any item does.
pub fn held_by_experts(id: &str, kind: Option<&str>, detail: Option<&str>) -> bool {
    is_expert(id, kind) && detail != Some(SHIPPED)
}

/// Its branch: `retaskable/<id>-<slug>`, one per session.
pub fn branch(id: &str, title: &str) -> String {
    format!("retaskable/{id}-{}", slug(title))
}

/// What a fresh session is told before the person's first message. A child's (`viewer_age`, direct-drive.md section 8)
/// hears who it's for ahead of the rest.
pub fn first_prompt(
    mode: Mode,
    branch: &str,
    base_branch: &str,
    message: &str,
    viewer_age: Option<u8>,
) -> Result<String> {
    let answers = (
        "answers",
        "always with 2–4 suggested answers, the one you recommend first and the safe, sensible choice".to_string(),
    );
    let on = [
        ("branch", branch.to_string()),
        ("baseBranch", base_branch.to_string()),
        answers.clone(),
    ];
    let head = match mode {
        Mode::Expert => render_prompt(TEMPLATE, &on)?,
        Mode::Drive | Mode::Review => render_prompt(DRIVE_TEMPLATE, &on)?,
        Mode::SourceRoot => render_prompt(SOURCE_ROOT_TEMPLATE, &[answers])?,
    };
    let head = match viewer_age {
        Some(age) => format!("{}\n\n{head}", viewer::child_head(age)?),
        None => head,
    };
    Ok(format!("{head}\n\n{message}"))
}

/// The longest diff a review is shown; a longer one it reads itself. Shown because an engine may not be allowed to run git
/// (smart-coder asks before a command, and nobody is there to answer).
const REVIEW_DIFF_MAX: usize = 30_000;

/// What a Direct Drive session is told to review its change by: the first `request` (an engine that keeps no session has lost
/// it after a restart), the diff's range from `base`, its size, the checks' results
/// and what the scouts of a ticket's review look for (`prompts/scouts.json`), so both reviews share one list.
pub fn review_prompt(request: &str, base: &str, stat: &str, diff: &str, checks: &str) -> Result<String> {
    let concerns = (crate::scouts::concerns()?.into_iter())
        .map(|(focus, instructions)| format!("- **{focus}**: {instructions}"))
        .collect::<Vec<_>>()
        .join("\n");
    let or_none = |s: &str| {
        if crate::text::is_blank(s) {
            "None.".to_string()
        } else {
            s.trim().to_string()
        }
    };
    render_prompt(
        REVIEW_TEMPLATE,
        &[
            ("request", request.trim().to_string()),
            ("range", format!("{base}...HEAD")),
            ("diffStat", or_none(stat)),
            (
                "diff",
                if diff.chars().count() > REVIEW_DIFF_MAX {
                    "It is too long to show here: read it with the command above.".to_string()
                } else {
                    format!("The whole diff:\n\n````diff\n{}\n````", diff.trim_end())
                },
            ),
            ("checks", or_none(checks)),
            ("concerns", concerns),
        ],
    )
}

/// How a person's message starts in the session's conversation (`talk`); every other line there is an answer.
pub const PERSON: &str = "The person: ";
/// What a fresh turn's prompt calls the message after the conversation, when the person wrote it.
pub const THEIR_MESSAGE: &str = "The person's message now";
/// The most characters of the conversation a fresh turn on an engine other than Claude Code carries, newest kept.
pub const CONVERSATION_MAX: usize = 40_000;

/// A turn's message on an engine that doesn't resume (anything but Claude Code, expert-chat.md "Every turn on it"):
/// every turn is a fresh session, so the conversation so far (`earlier`, oldest first: the person's lines and the
/// answers) goes ahead of `message`, cut from the oldest end at [`CONVERSATION_MAX`]. Nothing earlier: the message as
/// it is. The caller puts [`first_prompt`] around it.
pub fn with_conversation(earlier: &[String], now: &str, message: &str) -> String {
    if earlier.is_empty() {
        return message.to_string();
    }
    let talk = (earlier.iter())
        .map(|t| {
            if t.starts_with(PERSON) {
                t.clone()
            } else {
                format!("You: {t}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let len = talk.chars().count();
    let talk = if len <= CONVERSATION_MAX {
        talk
    } else {
        let kept: String = talk.chars().skip(len - (CONVERSATION_MAX - 1)).collect();
        format!("…{kept}")
    };
    format!(
        "Each turn of this session starts afresh, so here is the conversation so far, oldest first. Your earlier \
         turns' work is in this folder and on this branch.\n\n{talk}\n\n{now}:\n\n{message}"
    )
}

/// The message with its pictures' block after it (`attachments.withImages`): no block, the message as it is.
pub fn with_images(text: &str, block: &str) -> String {
    if block.is_empty() {
        return text.to_string();
    }
    let sep = if crate::text::is_blank(text) { "" } else { "\n\n" };
    format!("{}{sep}{block}", text.trim_end())
}

/// What a message to a handed-off session is refused with (`sayExpert`).
pub fn handed_refusal(plan: &str) -> String {
    format!("It's handed to the backlog: plan {plan} revises it. Park it from Finish to drive it again.")
}

/// The plan's request when a session is handed to the backlog (`handoffRequest`, section 3.8): what it's for, the branch
/// its work is on, and the conversation, oldest first, cut from the oldest end when it's long. Handing it over is the
/// person's choice to share the conversation.
pub fn handoff_request(title: &str, started_by: &str, branch: &str, talk: &[String]) -> String {
    let head = format!(
        "{title}\n\nThis comes from an expert session {started_by} drove; plan what's left of it as a change to this item. Its work so far is pushed on `{branch}`: build on that branch rather than start again.\n\nThe conversation, oldest first:\n\n"
    );
    let talk = talk.join("\n\n");
    // The store counts a request in UTF-16 units, so an emoji is two.
    let room = DRAFT_REQUEST_MAX.saturating_sub(head.encode_utf16().count());
    if talk.encode_utf16().count() <= room {
        return head + &talk;
    }
    let kept = crate::text::tail_utf16(&talk, room.saturating_sub(1));
    format!("{head}…{kept}")
}

/// The structured result each turn ends with.
pub fn schema(mode: Mode) -> Value {
    let mut schema = expert_schema();
    if mode == Mode::Expert {
        return schema;
    }
    let props = schema["properties"].as_object_mut().expect("the schema has properties");
    props.remove("helpers");
    props.remove("specs");
    if mode != Mode::Review {
        props.insert("stuck".into(), json!({ "type": "string", "description": "Only when you can't go on without help: what you tried, and what you need." }));
        if mode == Mode::SourceRoot {
            return schema;
        }
        props.insert("sendOn".into(), json!({ "type": "boolean", "description": "true only when the person asks for your open change to go on (merge) and you changed nothing this turn." }));
        return schema;
    }
    props.insert("verdict".into(), json!({ "type": "string", "enum": ["approve", "fix", "question"], "description": "approve: it can go live now. fix: something must change first. question: only the person can settle it." }));
    props.insert("problems".into(), json!({
        "type": "array",
        "description": "For fix: each thing to put right.",
        "items": {
            "type": "object",
            "properties": { "file": { "type": "string" }, "line": { "type": "integer" }, "problem": { "type": "string" } },
            "required": ["problem"],
            "additionalProperties": false
        }
    }));
    schema["required"] = json!(["summary", "verdict"]);
    schema
}

/// A review's verdict: a `fix` names its problems, or its summary when it listed none.
fn verdict(structured: &Value, summary: &str) -> Option<Verdict> {
    match structured.get("verdict")?.as_str()? {
        "approve" => Some(Verdict::Approve),
        "fix" => {
            let problems: Vec<String> = (structured
                .get("problems")
                .and_then(Value::as_array)
                .into_iter()
                .flatten())
            .filter_map(|p| {
                let what = p.get("problem")?.as_str()?.trim();
                let at = match (
                    p.get("file").and_then(Value::as_str),
                    p.get("line").and_then(Value::as_u64),
                ) {
                    (Some(f), Some(l)) => format!("`{f}:{l}`: "),
                    (Some(f), None) => format!("`{f}`: "),
                    _ => String::new(),
                };
                (!what.is_empty()).then(|| format!("- {at}{what}"))
            })
            .collect();
            Some(Verdict::Fix(if problems.is_empty() {
                summary.to_string()
            } else {
                problems.join("\n")
            }))
        }
        _ => None,
    }
}

fn expert_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "summary": { "type": "string", "description": "Your reply to the person for this turn, in Markdown: what you did and what they need to know. Short when that says it." },
            "question": {
                "type": "object",
                "description": "Only when you need a decision from the person before going on: what to ask them. Their answer is the next message.",
                "properties": {
                    "question": { "type": "string" },
                    "options": {
                        "type": "array",
                        "description": "The answers you'd suggest, up to four, the one you recommend first. Empty when only their own words will do.",
                        "items": {
                            "type": "object",
                            "properties": { "label": { "type": "string" }, "detail": { "type": "string" } },
                            "required": ["label"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["question", "options"],
                "additionalProperties": false
            },
            "helpers": {
                "type": "array",
                "description": "Only for work that can run beside the person's next steps: each a task for a helper Retaskable starts as your turn ends. Its result comes back to you as a message.",
                "items": {
                    "type": "object",
                    "properties": {
                        "task": { "type": "string" },
                        "lane": { "type": "boolean", "description": "True to give it a lane of its own, on a branch from your last commit, where it changes files and commits; you merge its branch in if you want it. Otherwise it only reads, in your lane." }
                    },
                    "required": ["task"],
                    "additionalProperties": false
                }
            },
            "specs": specs::property()
        },
        "required": ["summary"],
        "additionalProperties": false
    })
}

/// A question a turn ended with.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Question {
    pub question: String,
    pub options: Vec<(String, Option<String>)>,
}

impl Question {
    pub fn to_json(&self) -> Value {
        let options: Vec<Value> = (self.options.iter())
            .map(|(label, detail)| match detail {
                Some(d) => json!({ "label": label, "detail": d }),
                None => json!({ "label": label }),
            })
            .collect();
        json!({ "question": self.question, "options": options })
    }
}

/// What a finished turn said.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reply {
    pub summary: String,
    pub ask: Option<Question>,
    /// The helpers it asked for, to start as its turn ends.
    pub helpers: Vec<helpers::Asked>,
    /// The draft specs it asked to file (section 5a), each a request.
    pub specs: Vec<String>,
    /// A Direct Drive turn that can't go on: what it tried and needs.
    pub stuck: Option<String>,
    /// The person asked for the open change to go on as it is.
    pub send_on: bool,
    /// What a Direct Drive session's review of its change says.
    pub verdict: Option<Verdict>,
}

/// Reads a turn's structured result (`askOf` and the summary of `settle`): the summary cut to size, and a question
/// only when it has words, with at most four options that have a label.
pub fn parse(structured: &Value) -> Reply {
    let summary =
        (structured.get("summary").and_then(Value::as_str)).map_or(String::new(), |s| truncate(s.trim(), ANSWER_MAX));
    let ask = structured.get("question").and_then(|q| {
        let text = q.get("question")?.as_str()?.trim();
        if text.is_empty() {
            return None;
        }
        let options = (q.get("options").and_then(Value::as_array).into_iter().flatten())
            .filter_map(|o| {
                let label = o.get("label")?.as_str()?.trim();
                let detail = o
                    .get("detail")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|d| !d.is_empty());
                (!label.is_empty()).then(|| (truncate(label, 120), detail.map(|d| truncate(d, 300))))
            })
            .take(OPTIONS_MAX)
            .collect();
        Some(Question {
            question: truncate(text, 2000),
            options,
        })
    });
    let stuck = (structured.get("stuck").and_then(Value::as_str))
        .map(|w| truncate(w.trim(), ANSWER_MAX))
        .filter(|w| !w.is_empty());
    Reply {
        verdict: verdict(structured, &summary),
        send_on: structured.get("sendOn").and_then(Value::as_bool).unwrap_or(false),
        stuck,
        summary,
        ask,
        helpers: helpers::asked(structured),
        specs: specs::asked(structured),
    }
}

/// The line the item's history gets for a turn's answer (`settle`): the summary, then what it asks.
pub fn answer_line(reply: &Reply) -> String {
    let asks = reply
        .ask
        .as_ref()
        .map(|q| format!("Asks: {}", truncate(&q.question, 300)));
    [Some(reply.summary.clone()).filter(|s| !s.is_empty()), asks]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests;
