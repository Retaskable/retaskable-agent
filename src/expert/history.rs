//! `session_history` (docs/specs/expert-chat.md; Retaskable.com's `agent/src/expert/history.ts`): an expert session's
//! past turns, read from its run's `.jsonl` on this computer and summarized as its live steps are. The hub passes the
//! answer on and keeps none of it. Pure: the files are read here, nothing else is touched.
use std::path::Path;

use serde_json::{Value, json};

use super::claude_sessions::{self, person_text};
use super::detail;
use crate::engines::engine::{EngineId, EventKind, SessionEvent};
use crate::engines::summarize::summarize;
use crate::text::clip;

/// The most steps one answer carries: whole turns, newest first, the oldest one cut to fit.
pub const HISTORY_LIMIT: usize = 600;

/// The most bytes of steps one message carries: the hub's sockets take 1 MB.
pub const STEPS_BYTES: usize = 400 * 1024;

/// The refusal of an item that isn't an expert session.
pub const NOT_A_SESSION: &str = "That's not an expert session.";

/// The longest message of the person's an earlier Claude Code turn carries, as `expert_say`'s limit.
const SAID_MAX: usize = 20_000;

/// One run of the session: when it started (its `retaskable_meta` line) and its steps. An earlier Claude Code turn
/// carries the person's message that started it too, and so does a turn of its own, with who sent it (`by`).
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub at: i64,
    pub events: Vec<SessionEvent>,
    pub said: Option<String>,
    pub by: Option<String>,
    /// Started by a message sent while the turn before it ran: the same run goes on.
    pub joined: bool,
}

impl Turn {
    pub fn event_json(e: &SessionEvent) -> Value {
        let kind = match e.kind {
            EventKind::Tool => "tool",
            EventKind::Text => "text",
            EventKind::Result => "result",
        };
        let mut out = json!({ "at": e.at, "kind": kind, "text": e.text });
        if let Some(o) = out.as_object_mut() {
            o.extend(e.extra.clone());
        }
        out
    }

    pub fn to_json(&self) -> Value {
        let mut t = json!({ "at": self.at, "events": self.events.iter().map(Self::event_json).collect::<Vec<_>>() });
        if let Some(said) = &self.said {
            t["said"] = json!(said);
        }
        t
    }
}

fn json_lines(file: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// Every run file of an item's folder, oldest file first: a parked session forgets its Claude session id and starts a new
/// file when it wakes, so its earlier turns are in the files its current id doesn't name.
pub fn read_dir_turns(dir: &Path) -> Vec<Turn> {
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .map(|p| (crate::disk::modified_or_epoch(&p), p))
        .collect();
    files.sort();
    files.iter().flat_map(|(_, f)| read_turns(f)).collect()
}

/// The run's turns, oldest first: each meta line starts one. Lines before the first meta line make a turn at 0.
pub fn read_turns(file: &Path) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    let mut prompted = false;
    // Each run names its engine on its meta line; its lines are read in that engine's own shape.
    let mut engine = EngineId::Claude;
    for ev in json_lines(file) {
        if ev.get("type").and_then(Value::as_str) == Some("retaskable_meta") {
            engine = engine_of_meta(&ev);
            let at = ev.get("at").and_then(Value::as_i64).unwrap_or(0);
            let text = |key: &str| ev.get(key).and_then(Value::as_str).map(str::to_string);
            turns.push(Turn {
                at,
                events: Vec::new(),
                said: text("said").map(|s| clip(&s, SAID_MAX)),
                by: text("by"),
                joined: false,
            });
            prompted = false;
        } else if is_taken_message(&ev) {
            // The first is the run's whole prompt, whose message its meta line has; a later one was sent as it worked.
            if let (true, Some(turn)) = (prompted, turns.last()) {
                let said = ev.pointer("/message/content").map(message_text).unwrap_or_default();
                // A millisecond on, so `before` can tell the two apart.
                let (at, by) = (turn.at + 1, turn.by.clone());
                if by.is_some() && !crate::text::is_blank(&said) {
                    turns.push(Turn {
                        at,
                        events: Vec::new(),
                        said: Some(clip(&said, SAID_MAX)),
                        by,
                        joined: true,
                    });
                }
            }
            prompted = true;
        } else {
            if turns.is_empty() {
                turns.push(Turn {
                    at: 0,
                    events: Vec::new(),
                    said: None,
                    by: None,
                    joined: false,
                });
            }
            let turn = turns.last_mut().expect("a turn was just pushed");
            let at = turn.at;
            turn.events.extend(steps_on(engine, &ev, at));
        }
    }
    turns
}

/// The engine a run's meta line names; Claude Code when it names none (an older run).
pub fn engine_of_meta(meta: &Value) -> EngineId {
    crate::engines::engine::engine_id_from_str(meta.get("engine").and_then(Value::as_str))
}

/// [`steps`] for a line of a run on `engine`: Claude Code's as before, any other engine's by its own `summarize`. A reply
/// that ends with the turn's answer as a JSON block (every engine but Claude Code hands its result over that way) shows its
/// prose, then the answer as the item's history has it (`answer_line`), never the JSON itself.
pub fn steps_on(engine: EngineId, ev: &Value, at: i64) -> Vec<SessionEvent> {
    if engine == EngineId::Claude {
        return steps(ev, at);
    }
    let (id, engine) = (engine, crate::engines::transcripts::engine_for(engine));
    let steps = detail::other(id, ev, at).unwrap_or_else(|| engine.summarize(ev, at));
    let Some((answer, prose)) = engine.reply_text(ev).as_deref().and_then(answer_in) else {
        return steps;
    };
    let text = |text: String| SessionEvent {
        at,
        kind: EventKind::Text,
        text,
        extra: Default::default(),
    };
    let prose = Some(prose.trim())
        .filter(|p| !p.is_empty())
        .map(|p| text(clip(p, 8000)));
    let answer = Some(answer).filter(|a| !a.is_empty()).map(text);
    let (first, rest): (Vec<_>, Vec<_>) = (steps.into_iter())
        .filter(|s| s.kind != EventKind::Text)
        .partition(|s| s.extra.contains_key("thinking"));
    (first.into_iter().chain(prose).chain(answer).chain(rest)).collect()
}

/// The answer line of a reply that ends with an expert turn's result (an object with its `summary`), and the reply's
/// text without it. `None` for any other reply, JSON or not.
fn answer_in(reply: &str) -> Option<(String, String)> {
    let (result, prose) = crate::engines::split_json(reply)?;
    result.get("summary")?.as_str()?;
    Some((super::answer_line(&super::parse(&result)), prose))
}

/// What one line of a session's run shows: its steps, and, where the turn ends, the answer it handed over, as the item's
/// history gets it. That answer is the reply the person waits for, and its tool call shows nothing of it.
pub fn steps(ev: &Value, at: i64) -> Vec<SessionEvent> {
    let is_end = ev.get("type").and_then(Value::as_str) == Some("result");
    let mut steps = if is_end {
        summarize(ev, at)
    } else {
        detail::claude(ev, at)
    };
    if ev.get("type").and_then(Value::as_str) == Some("result")
        && let Some(answer) = ev
            .get("structured_output")
            .map(|s| super::answer_line(&super::parse(s)))
        && !answer.is_empty()
    {
        let (kind, text) = (EventKind::Text, answer);
        steps.insert(
            0,
            SessionEvent {
                at,
                kind,
                text,
                extra: Default::default(),
            },
        );
    }
    steps
}

/// Whether the line is a message the session took from its input, as it plays it back (`engines::steer`).
fn is_taken_message(ev: &Value) -> bool {
    let is = |key: &str| ev.get(key).and_then(Value::as_bool) == Some(true);
    ev.get("type").and_then(Value::as_str) == Some("user") && is("isReplay") && !is("isSynthetic")
}

/// A message's text: its string, or its text blocks joined.
fn message_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => (blocks.iter())
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .map(|b| b.get("text").and_then(Value::as_str).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A background task's notice, as Claude Code writes it into the conversation (`noticeText`): "" when it isn't one.
fn notice_text(ev: &Value) -> String {
    if ev.get("type").and_then(Value::as_str) != Some("user")
        || ev.get("isSidechain").and_then(Value::as_bool) == Some(true)
    {
        return String::new();
    }
    let text = ev.pointer("/message/content").map(message_text).unwrap_or_default();
    let is_notice = ev.pointer("/origin/kind").and_then(Value::as_str) == Some("task-notification")
        || text.trim_start().starts_with("<task-notification>");
    if !is_notice {
        return String::new();
    }
    let tag = |name: &str| -> String {
        let (open, close) = (format!("<{name}>"), format!("</{name}>"));
        text.find(&open)
            .and_then(|i| {
                let rest = &text[i + open.len()..];
                rest.find(&close).map(|j| rest[..j].trim().to_string())
            })
            .unwrap_or_default()
    };
    let head = Some(tag("summary")).filter(|s| !s.is_empty());
    let tail = Some(tag("event"))
        .filter(|s| !s.is_empty())
        .or_else(|| Some(tag("result")));
    [
        head.or(Some("Background task finished".to_string())),
        tail.filter(|s| !s.is_empty()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

fn parse_time(ev: &Value) -> Option<i64> {
    crate::telemetry::events::parse_iso_ms(ev.get("timestamp")?.as_str()?)
}

/// A continued session's Claude Code conversation as turns: each message of the person's starts one, and Claude's
/// replies and steps after it are its events, summarized as a run's are. A background task's notice is a step of the
/// turn it lands in. Subagents' lines are left out.
pub fn claude_turns(file: &Path) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    for ev in json_lines(file) {
        let at = parse_time(&ev).or_else(|| turns.last().map(|t| t.at)).unwrap_or(0);
        let said = person_text(&ev);
        let notice = if turns.is_empty() {
            String::new()
        } else {
            notice_text(&ev)
        };
        if !said.is_empty() {
            turns.push(Turn {
                at,
                events: Vec::new(),
                said: Some(clip(&said, SAID_MAX)),
                by: None,
                joined: false,
            });
        } else if !notice.is_empty() {
            turns
                .last_mut()
                .expect("a notice follows a turn")
                .events
                .push(SessionEvent {
                    at,
                    kind: EventKind::Text,
                    text: clip(&notice, 800),
                    extra: Default::default(),
                });
        } else if ev.get("type").and_then(Value::as_str) == Some("assistant")
            && ev.get("isSidechain").and_then(Value::as_bool) != Some(true)
            && let Some(turn) = turns.last_mut()
        {
            turn.events.extend(summarize(&ev, at));
        }
    }
    turns
}

/// What a request for history asks (`before`, `limit`) and whether the session's last turn is still running.
#[derive(Debug, Clone, Copy, Default)]
pub struct Pick {
    pub before: Option<i64>,
    pub limit: Option<usize>,
    pub running: bool,
}

/// The turns that started before `before` (all of them when it's absent), newest kept first, up to `limit` steps; a
/// running turn is left out, as `watch` shows it live. `more` when older turns are left.
pub fn pick_turns(turns: &[Turn], pick: Pick) -> (Vec<Turn>, bool) {
    let limit = pick.limit.unwrap_or(HISTORY_LIMIT).clamp(1, HISTORY_LIMIT);
    let upto = if pick.running {
        turns.len().saturating_sub(1)
    } else {
        turns.len()
    };
    let done: Vec<&Turn> = turns[..upto]
        .iter()
        .filter(|t| (!t.events.is_empty() || t.said.is_some()) && pick.before.is_none_or(|b| t.at < b))
        .collect();
    let mut out: Vec<Turn> = Vec::new();
    let mut left = limit;
    let mut i = done.len();
    while i > 0 && left > 0 {
        i -= 1;
        let t = done[i];
        let mut kept = t.clone();
        if t.events.len() > left {
            kept.events = t.events[t.events.len() - left..].to_vec();
        }
        left = left.saturating_sub(t.events.len().max(1));
        out.insert(0, kept);
    }
    (out, i > 0)
}

/// The answer, `{ turns, more }`.
pub fn answer(turns: &[Turn], pick: Pick) -> Value {
    let (turns, more) = pick_turns(turns, pick);
    let mut turns: Vec<Value> = turns.iter().map(Turn::to_json).collect();
    // The newest turns keep their detail; what is left of the room goes to the older ones.
    let mut left = STEPS_BYTES;
    for t in turns.iter_mut().rev() {
        if let Some(events) = t.get_mut("events").and_then(Value::as_array_mut) {
            detail::fit(events, left);
            left = left.saturating_sub(events.iter().map(|e| e.to_string().len()).sum());
        }
    }
    json!({ "turns": turns, "more": more })
}

/// What the loop's memory knows of a session that its files don't say, as the live snapshot keeps it
/// (`orchestrator::live::HeldItem`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub started_by: String,
    pub running: bool,
    /// The Claude Code session it continues.
    pub continues: Option<String>,
}

/// `session_history`'s answer, or why there is none. Any member may ask, but a continued session's Claude Code
/// conversation (under `claude`) is its starter's, and so is what the person said in its own turns. A session a restart
/// dropped from memory (`held` is `None`) is read from its run files in `runs`, without that conversation: who started
/// it isn't known, though each turn's own line still says who spoke.
pub fn session(
    runs: &Path,
    claude: &Path,
    held: Option<&Held>,
    by: &str,
    before: Option<i64>,
    limit: Option<usize>,
) -> Result<Value, String> {
    let mut own = read_dir_turns(runs);
    if held.is_none() && own.is_empty() {
        return Err(NOT_A_SESSION.into());
    }
    // The running turn is `watch`'s: its meta line is the last, so it goes. One with its result has finished, whatever
    // the snapshot, which can be a pass old, still says.
    let finished = |t: &Turn| (t.events.iter()).any(|e| e.kind == EventKind::Result && !detail::is_detail(e));
    if held.is_some_and(|h| h.running) && own.last().is_some_and(|t| !finished(t)) {
        while own.pop().is_some_and(|t| t.joined) {}
    }
    for t in &mut own {
        if t.by.as_deref() != Some(by) {
            t.said = None;
        }
    }
    let mut all = held
        .filter(|h| h.started_by == by)
        .and_then(|h| claude_sessions::session_file(claude, h.continues.as_deref()?))
        .map(|f| claude_turns(&f))
        .unwrap_or_default();
    all.extend(own);
    let running = false;
    Ok(answer(&all, Pick { before, limit, running }))
}

#[cfg(test)]
mod tests;
