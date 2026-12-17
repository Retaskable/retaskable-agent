//! Understanding what the plus box sent (docs/specs/idea-sort.md): the cheap check that settles the obvious ([`rule_read`], a
//! one-idea answer), the closed answer one read-only session gives for the rest ([`read_answer`], checked again in plain code:
//! one to six understood ideas, or unsure), and the fallback for a computer that cannot answer ([`later`]). The model decides
//! nothing but the answer's fields, and `unsure` is never guessed into a side. The person's own words are never changed.
use std::future::Future;
use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::design_board::DesignError;
use crate::engines::engine::{EngineId, LocalTarget, SessionSpec, ephemeral_readonly_spec};
use crate::prompt::render_prompt;
use crate::text::truncate_utf16;

const TEMPLATE: &str = include_str!("../../prompts/sort-idea.md");

/// The most ideas one message may become, and the longest title and experience.
pub const IDEAS_MAX: usize = 6;
const TITLE_MAX: usize = 80;
const EXPERIENCE_MAX: usize = 400;
const REASON_MAX: usize = 120;

/// The side an idea is sorted to; `Later` is an idea no computer could read yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKind {
    Idea,
    Bug,
    Unsure,
    Later,
}

impl SortKind {
    pub fn name(self) -> &'static str {
        match self {
            SortKind::Idea => "idea",
            SortKind::Bug => "bug",
            SortKind::Unsure => "unsure",
            SortKind::Later => "later",
        }
    }
}

/// What `idea_sort` carries now that `idea_split` is the normal answer: only `unsure` (the person sees "Needs a quick look") and
/// `later` ("Sorting later"), with who decided (`rule` or `agent`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeaSort {
    pub kind: SortKind,
    pub by_rule: bool,
    pub reason: Option<String>,
    pub title: Option<String>,
}

impl IdeaSort {
    /// The op's args (`idea_sort { id, kind, by, reason?, title? }`).
    pub fn args(&self, id: &str) -> Value {
        let mut a = Map::new();
        a.insert("id".into(), json!(id));
        a.insert("kind".into(), json!(self.kind.name()));
        a.insert("by".into(), json!(if self.by_rule { "rule" } else { "agent" }));
        if let Some(r) = &self.reason {
            a.insert("reason".into(), json!(r));
        }
        if let Some(t) = &self.title {
            a.insert("title".into(), json!(t));
        }
        Value::Object(a)
    }
}

/// One understood idea (or bug): a title, the person's ask in plain words, and which list it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Understanding {
    pub title: String,
    pub experience: String,
    pub bug: bool,
}

/// What a read understood: one or many ideas, and why. Sent as `idea_split`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Understood {
    pub ideas: Vec<Understanding>,
    pub reason: Option<String>,
}

impl Understood {
    /// The op's args: `idea_split { id, ideas: [{ title, experience, kind }], reason? }` (agents only; the store answers).
    pub fn args(&self, id: &str) -> Value {
        let ideas: Vec<Value> = self
            .ideas
            .iter()
            .map(
                |i| json!({ "title": i.title, "experience": i.experience, "kind": if i.bug { "bug" } else { "idea" } }),
            )
            .collect();
        let mut a = json!({ "id": id, "ideas": ideas });
        if let Some(r) = &self.reason {
            a["reason"] = json!(r);
        }
        a
    }
}

/// What a read of a raw idea came to: understood ideas, or an `idea_sort` (unsure, or later).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    Split(Understood),
    Sort(IdeaSort),
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap()
}

static BROKEN: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(crash(?:es|ed|ing)?|doesn['’]?t work|does not work|isn['’]?t working|not working|stopped working|broken|breaks|keeps? (?:failing|freezing)|freez(?:es|ing)|won['’]?t (?:load|open|save|start|send)|can['’]?t (?:open|save|log ?in|sign ?in|tap|press|click)|nothing happens|does nothing|error|bug|wrong)\b",
    )
});
static WISH: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[.!?,;:]\s+|\s[-–—]\s+|\b(?:and|but|so)\s+)(?:please\s+)?(?:add|what if|i wish|wish|it would be (?:nice|great|cool)|could we|can we|let me|allow|make it possible|support|new)\b|\bwhat if\b|\bi wish\b",
    )
});
/// More than one thing: a new line, a list, "also", or several sentences, which the session reads for a split.
static SEVERAL: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\n\s*(?:[-*•]|\d+[.)])\s|\b(?:also|and another thing|another thing|plus)\b|[.!?]\s+\S[^.!?]*[.!?]\s+\S")
});

/// The sides the cheap check settles by itself: a clear break or a clear wish, and only one of them, in one thing. Else `None`.
pub fn pre_sort(text: &str) -> Option<(SortKind, &'static str)> {
    let t = text.trim();
    if t.is_empty() || SEVERAL.is_match(t) {
        return None;
    }
    match (BROKEN.is_match(t), WISH.is_match(t)) {
        (true, false) => Some((SortKind::Bug, "it says something is broken")),
        (false, true) => Some((SortKind::Idea, "it asks for something new")),
        _ => None,
    }
}

/// A short label from the person's own words: the first line, cut at a word, 80 UTF-16 units at most.
pub fn label_of(text: &str) -> String {
    let first = text.trim().lines().next().unwrap_or("");
    let first = first.split_whitespace().collect::<Vec<_>>().join(" ");
    if first.encode_utf16().count() <= TITLE_MAX {
        return first;
    }
    // The ellipsis is one unit, so the words get one fewer than the limit.
    let head = truncate_utf16(&first, TITLE_MAX - 1);
    let cut = match head.rfind(' ') {
        Some(at) if head[..at].encode_utf16().count() > 20 => &head[..at],
        _ => head.as_str(),
    };
    format!("{}…", cut.trim())
}

/// The person's own words as an experience: one line, at most 400 UTF-16 units.
fn experience_of(text: &str) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_utf16(&one, EXPERIENCE_MAX)
}

/// What the cheap check settles, as a one-idea answer: the label as its title, the person's words as its experience.
pub fn rule_read(text: &str) -> Option<Understood> {
    pre_sort(text).map(|(kind, reason)| Understood {
        ideas: vec![Understanding {
            title: label_of(text),
            experience: experience_of(text),
            bug: kind == SortKind::Bug,
        }],
        reason: Some(reason.into()),
    })
}

/// A computer that cannot answer: an idea, sorted later. Never a guess at a bug.
pub fn later() -> IdeaSort {
    IdeaSort {
        kind: SortKind::Later,
        by_rule: true,
        reason: None,
        title: None,
    }
}

/// An idea with a picture is read by its words alone, which may say "see the picture": a person says which it is.
pub fn pictured(title: &str) -> IdeaSort {
    IdeaSort {
        kind: SortKind::Unsure,
        by_rule: true,
        reason: Some("it has a picture to look at".into()),
        title: Some(label_of(title)),
    }
}

/// One line of words: no line breaks, trimmed, 1 to `max` UTF-16 units (as the store counts).
fn line(v: &Value, max: usize) -> Option<String> {
    let s = v.as_str()?.trim();
    (!s.is_empty() && s.encode_utf16().count() <= max && !s.contains(['\r', '\n'])).then(|| s.to_string())
}

/// The session's answer, checked: `{ ideas: [{ title, experience, kind }] (1 to 6), reason }`, or `unsure: true` with no ideas.
/// A failed check is `None`, so the caller sorts later. `text` is the person's words, which label an unsure row.
pub fn read_answer(raw: &Value, text: &str) -> Option<Read> {
    let o = raw.as_object()?;
    if o.keys().any(|k| !matches!(k.as_str(), "ideas" | "reason" | "unsure")) {
        return None;
    }
    let reason = line(o.get("reason")?, REASON_MAX)?;
    let ideas = match o.get("ideas") {
        None | Some(Value::Null) => &[][..],
        Some(v) => v.as_array()?.as_slice(),
    };
    let unsure = match o.get("unsure") {
        None | Some(Value::Null) => false,
        Some(v) => v.as_bool()?,
    };
    if unsure {
        if !ideas.is_empty() {
            return None;
        }
        return Some(Read::Sort(IdeaSort {
            kind: SortKind::Unsure,
            by_rule: false,
            reason: Some(reason),
            title: Some(label_of(text)),
        }));
    }
    if ideas.is_empty() || ideas.len() > IDEAS_MAX {
        return None;
    }
    let ideas = ideas
        .iter()
        .map(|i| {
            let i = i.as_object()?;
            if i.keys().any(|k| !matches!(k.as_str(), "title" | "experience" | "kind")) {
                return None;
            }
            let bug = match i.get("kind")?.as_str()? {
                "idea" => false,
                "bug" => true,
                _ => return None,
            };
            let title = line(i.get("title")?, TITLE_MAX)?;
            let experience = i
                .get("experience")?
                .as_str()?
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if experience.is_empty() || experience.encode_utf16().count() > EXPERIENCE_MAX {
                return None;
            }
            Some(Understanding { title, experience, bug })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Read::Split(Understood {
        ideas,
        reason: Some(reason),
    }))
}

/// The structure the session answers in.
pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ideas": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "experience": { "type": "string" },
                        "kind": { "type": "string", "enum": ["idea", "bug"] }
                    },
                    "required": ["title", "experience", "kind"]
                }
            },
            "reason": { "type": "string" },
            "unsure": { "type": "boolean" }
        },
        "required": ["reason"]
    })
}

/// The prompt: the person's words, cut at 4000 characters.
pub fn prompt(text: &str) -> anyhow::Result<String> {
    render_prompt(TEMPLATE, &[("text", crate::text::truncate(text, 4000))])
}

/// The session's `SessionSpec`: the design board's kind (read-only, fresh, no shell, a scratch directory), answering [`schema`].
pub fn spec(prompt: String, model: &str, budget_usd: f64, cwd: PathBuf, local: Option<LocalTarget>) -> SessionSpec {
    ephemeral_readonly_spec(
        Some(EngineId::Claude),
        model.to_string(),
        prompt,
        schema(),
        cwd,
        budget_usd,
        None,
        local,
        false,
        false,
    )
}

/// Reads `text`: by rule when it is obvious (a one-idea answer), else by the session `ask` (its prompt in, its structured answer
/// out); [`later`] when no answer could be had.
pub async fn read_text<F, Fut>(text: &str, ask: F) -> Read
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<Value, DesignError>>,
{
    if let Some(understood) = rule_read(text) {
        return Read::Split(understood);
    }
    let Ok(prompt) = prompt(text) else {
        return Read::Sort(later());
    };
    match ask(prompt).await {
        Ok(raw) => read_answer(&raw, text).unwrap_or_else(|| Read::Sort(later())),
        Err(_) => Read::Sort(later()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(text: &str) -> Option<SortKind> {
        pre_sort(text).map(|(k, _)| k)
    }

    #[test]
    fn broken_words_alone_are_a_bug_and_wish_words_alone_an_idea() {
        assert_eq!(kind("The save button doesn't work"), Some(SortKind::Bug));
        assert_eq!(kind("App crashes when I open it"), Some(SortKind::Bug));
        assert_eq!(kind("Add a dark mode"), Some(SortKind::Idea));
        assert_eq!(kind("What if it could snooze"), Some(SortKind::Idea));
        assert_eq!(kind("it would be nice to have tabs"), Some(SortKind::Idea));
    }

    #[test]
    fn both_neither_a_list_also_or_several_sentences_go_to_the_session() {
        assert_eq!(kind("Add a snooze button, the old one is broken"), None);
        assert_eq!(kind("The header looks nice"), None);
        assert_eq!(kind("Fix the logo\n- and the colours"), None);
        assert_eq!(kind("It crashes. Also the menu is slow"), None);
        assert_eq!(kind("It crashes. It is bad. Very bad."), None);
        assert_eq!(kind("   "), None);
    }

    #[test]
    fn a_rule_read_is_a_one_idea_answer_with_a_label_and_the_words_as_the_experience() {
        let u = rule_read("Add a dark mode").unwrap();
        assert_eq!(
            u.args("i1"),
            json!({ "id": "i1", "reason": "it asks for something new",
                "ideas": [{ "title": "Add a dark mode", "experience": "Add a dark mode", "kind": "idea" }] })
        );
        let b = rule_read("The save button\ndoesn't work").unwrap();
        assert_eq!(b.ideas.len(), 1);
        assert!(b.ideas[0].bug && b.ideas[0].experience == "The save button doesn't work");
        assert!(rule_read("The header looks nice").is_none());
    }

    fn units(s: &str) -> usize {
        s.encode_utf16().count()
    }

    #[test]
    fn emoji_text_is_cut_to_the_stores_utf16_limits_and_checked_against_them() {
        // 200 emoji = 400 units: exactly the experience limit; 201 is cut back to 200.
        let at = "😀".repeat(200);
        assert_eq!(units(&at), EXPERIENCE_MAX);
        assert_eq!(experience_of(&at), at);
        let over = "😀".repeat(201);
        assert_eq!(experience_of(&over), at);
        // An emoji the limit falls inside is dropped, so odd limits never split one.
        let odd = format!("a{}", "😀".repeat(200));
        assert_eq!(units(&experience_of(&odd)), 399);
        // A label of 40 emoji is exactly 80 units and kept whole; 41 is cut with an ellipsis, in 80 units or less.
        let forty = "😀".repeat(40);
        assert_eq!(label_of(&forty), forty);
        let l = label_of(&"😀".repeat(41));
        assert!(units(&l) <= TITLE_MAX && l.ends_with('…'), "{l}");
        // Words of emoji: cut at a word within the limit.
        let l = label_of(&"😀😀😀😀 ".repeat(20));
        assert!(units(&l) <= TITLE_MAX && l.ends_with('…'), "{l}");
        // A rule read of such a message is within the limits the store checks.
        let u = rule_read(&format!("It is broken {}", "😀".repeat(300))).unwrap();
        assert!(units(&u.ideas[0].title) <= TITLE_MAX && units(&u.ideas[0].experience) <= EXPERIENCE_MAX);
        // The model's answer is held to the same units: 40 emoji title and 200 emoji experience pass, one more does not.
        let answer = |t: &str, e: &str, r: &str| json!({ "reason": r, "ideas": [{ "title": t, "experience": e, "kind": "idea" }] });
        let reason = "😀".repeat(60);
        assert!(read_answer(&answer(&forty, &at, &reason), "x").is_some());
        assert!(read_answer(&answer(&"😀".repeat(41), &at, &reason), "x").is_none());
        assert!(read_answer(&answer(&forty, &over, &reason), "x").is_none());
        assert!(read_answer(&answer(&forty, &at, &"😀".repeat(61)), "x").is_none());
        // 80 emoji is 80 characters but 160 units: refused, as the store would.
        assert!(read_answer(&answer(&"😀".repeat(80), "e", "r"), "x").is_none());
    }

    #[test]
    fn the_label_is_the_first_line_cut_at_a_word() {
        assert_eq!(label_of("  one\ntwo "), "one");
        let long = "word ".repeat(30);
        let l = label_of(&long);
        assert!(
            l.encode_utf16().count() <= 80 && l.ends_with('…') && !l.contains("wor…"),
            "{l}"
        );
    }

    fn good() -> Value {
        json!({ "reason": "two asks", "ideas": [
            { "title": "Save works again", "experience": "Pressing save does nothing for me", "kind": "bug" },
            { "title": "A dark mode", "experience": "I want the app to be dark at night", "kind": "idea" } ] })
    }

    fn split(r: Option<Read>) -> Understood {
        match r {
            Some(Read::Split(u)) => u,
            other => panic!("not a split: {other:?}"),
        }
    }

    #[test]
    fn one_ask_stays_one_idea_and_many_asks_become_many() {
        let u = split(read_answer(&good(), "x"));
        assert_eq!(u.ideas.len(), 2);
        assert_eq!(
            u.args("i")["ideas"][1],
            json!({ "title": "A dark mode", "experience": "I want the app to be dark at night", "kind": "idea" })
        );
        assert_eq!(u.args("i")["reason"], "two asks");
        let one =
            json!({ "reason": "one ask", "ideas": [{ "title": "T", "experience": "E\n  more", "kind": "idea" }] });
        let u = split(read_answer(&one, "x"));
        assert_eq!((u.ideas.len(), u.ideas[0].experience.as_str()), (1, "E more"));
    }

    #[test]
    fn unsure_keeps_the_row_as_an_unsure_sort_labelled_from_the_words() {
        let a = json!({ "reason": "could be either", "unsure": true });
        let Some(Read::Sort(s)) = read_answer(&a, "The header is odd") else {
            panic!("not a sort")
        };
        assert_eq!(
            s.args("i"),
            json!({ "id": "i", "kind": "unsure", "by": "agent", "reason": "could be either", "title": "The header is odd" })
        );
        let mixed = json!({ "reason": "r", "unsure": true, "ideas": good()["ideas"] });
        assert!(read_answer(&mixed, "x").is_none());
    }

    #[test]
    fn an_answer_that_fails_its_check_is_no_answer() {
        let with = |k: &str, v: Value| {
            let mut a = good();
            a[k] = v;
            read_answer(&a, "x")
        };
        let idea = |k: &str, v: Value| {
            let mut a = good();
            a["ideas"][0][k] = v;
            read_answer(&a, "x")
        };
        assert!(with("reason", json!("two\nlines")).is_none());
        assert!(with("reason", json!("x".repeat(121))).is_none());
        assert!(with("ideas", json!([])).is_none());
        assert!(with("ideas", json!(vec![good()["ideas"][0].clone(); 7])).is_none());
        assert!(with("extra", json!(1)).is_none());
        assert!(idea("title", json!("")).is_none());
        assert!(idea("title", json!("x".repeat(81))).is_none());
        assert!(idea("experience", json!("x".repeat(401))).is_none());
        assert!(idea("experience", json!("  ")).is_none());
        assert!(idea("kind", json!("later")).is_none());
        assert!(idea("kind", json!("unsure")).is_none());
        assert!(idea("extra", json!(1)).is_none());
        let mut missing = good();
        missing.as_object_mut().unwrap().remove("reason");
        assert!(read_answer(&missing, "x").is_none());
        assert!(read_answer(&json!({ "reason": "r" }), "x").is_none());
        assert!(with("ideas", json!(vec![good()["ideas"][0].clone(); 6])).is_some());
    }

    #[tokio::test]
    async fn the_session_is_asked_only_for_what_the_rule_cannot_settle_and_a_failure_reads_later() {
        let asked = std::cell::Cell::new(0);
        let r = read_text("Add a dark mode", |_| {
            asked.set(asked.get() + 1);
            async { Ok(good()) }
        })
        .await;
        assert_eq!((split(Some(r)).ideas.len(), asked.get()), (1, 0));
        let r = read_text("The header is odd", |p| async move {
            assert!(p.contains("The header is odd") && !p.contains("{{"));
            Ok(good())
        })
        .await;
        assert_eq!(split(Some(r)).ideas.len(), 2);
        let r = read_text("The header is odd", |_| async { Err(DesignError::conflict("no")) }).await;
        assert_eq!(r, Read::Sort(later()));
        let r = read_text("The header is odd", |_| async { Ok(json!({ "kind": "bug" })) }).await;
        assert_eq!(r, Read::Sort(later()));
        assert_eq!(later().args("i"), json!({ "id": "i", "kind": "later", "by": "rule" }));
    }

    #[test]
    fn the_session_is_read_only_with_no_shell_and_asks_for_the_closed_answer() {
        let s = spec("p".into(), "haiku", 1.0, std::env::temp_dir(), None);
        assert!(s.readonly && !s.shell);
        assert_eq!(s.schema["required"], json!(["reason"]));
        assert!(pictured("A long\nthing").reason.is_some());
    }
}
