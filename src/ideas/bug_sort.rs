//! Understanding what the plus box sent (docs/specs/idea-sort.md section 1; it replaces the bug classifier of
//! questions-and-triage.md). The read runs on the idea itself: on the agent's normal pass it looks at the store's idea list, and
//! each raw idea (`raw: true`, not yet understood) is read once ([`super::sort_idea`]: the cheap check, then one read-only
//! session) and answered with `idea_split`, one or many understood ideas. A read that is unsure writes `idea_sort` `unsure` (the
//! raw row stays, "Needs a quick look"); a computer that can't answer writes `later` ("Sorting later") and [`sort_raw`] tries
//! again no oftener than every ten minutes. Never changes the person's own words, and needs no plan claimed first.
use std::collections::HashMap;
use std::future::Future;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::design_board::DesignError;

use super::sort_idea::{Read, SortKind, pictured, read_text};
use super::store::{IdeaState, Ideas, StoreIdea};

/// A raw idea waiting to be read: still as typed, and not sorted by anyone (or only as `later`). An `unsure` one is left for a
/// person, and one a person sorted is theirs.
pub fn readable(idea: &StoreIdea) -> bool {
    idea.state == IdeaState::Waiting && idea.raw && idea.sort.as_ref().is_none_or(|s| s.kind == "later")
}

/// The text a read uses: the title and, when it adds to it, what they'd see.
fn text_of(idea: &StoreIdea) -> String {
    let experience = idea.idea.as_ref().map_or("", |b| b.experience.as_str());
    if experience.is_empty() || experience == idea.title {
        idea.title.trim().to_string()
    } else {
        format!("{}\n\n{experience}", idea.title).trim().to_string()
    }
}

/// How often a project's ideas are listed for raw ones, and how often one idea is tried again.
pub const LIST_EVERY: Duration = Duration::from_secs(15);
pub const RESORT_AFTER: Duration = Duration::from_secs(10 * 60);
/// At most this many are read in a pass.
const AT_A_TIME: usize = 3;

/// When the project's ideas were last listed and each idea last tried, so a computer that still can't answer is not asked again
/// at once. Held in memory only, one per project.
#[derive(Default)]
pub struct Tries {
    listed: Option<Instant>,
    tried: HashMap<String, Instant>,
}

impl Tries {
    /// Whether the ideas may be listed now; when they may, it is noted.
    fn listing_due(&mut self, now: Instant) -> bool {
        if self.listed.is_some_and(|at| now.duration_since(at) < LIST_EVERY) {
            return false;
        }
        self.listed = Some(now);
        true
    }

    /// The readable ideas not tried in the last ten minutes, at most three, noted as tried.
    fn due<'a>(&mut self, ideas: &'a [StoreIdea], now: Instant) -> Vec<&'a StoreIdea> {
        let mut out = Vec::new();
        for i in ideas {
            let fresh = self
                .tried
                .get(&i.id)
                .is_none_or(|at| now.duration_since(*at) >= RESORT_AFTER);
            if readable(i) && fresh && out.len() < AT_A_TIME {
                self.tried.insert(i.id.clone(), now);
                out.push(i);
            }
        }
        out
    }
}

/// The agent's normal pass: each raw idea in the store's list is read and answered, a few at a time. Lists the project's ideas at
/// most every fifteen seconds; answers how many were written (a split, an unsure, or a first `later`).
pub async fn sort_raw<F, Fut>(ideas: &Ideas<'_>, tries: &mut Tries, mut ask: F) -> usize
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Value, DesignError>>,
{
    let now = Instant::now();
    if !tries.listing_due(now) {
        return 0;
    }
    let Ok(list) = ideas.list().await else { return 0 };
    let mut done = 0;
    for idea in tries.due(&list.ideas, now) {
        let read = if idea.pictures.is_empty() {
            read_text(&text_of(idea), &mut ask).await
        } else {
            Read::Sort(pictured(&idea.title))
        };
        let sent = match &read {
            Read::Split(understood) => ideas.split(&idea.id, understood).await,
            // An idea already marked "Sorting later" is not marked again.
            Read::Sort(s) if s.kind == SortKind::Later && idea.sort.is_some() => continue,
            Read::Sort(s) => ideas.sort(&idea.id, s).await,
        };
        match sent {
            Ok(_) => {
                done += 1;
                tracing::info!("ideas: {} read: {}", idea.id, describe(&read));
            }
            // A person got there first (`conflict`), or the store is out of reach: left as it is, tried again later.
            Err(e) => tracing::info!("ideas: {} left unread: {e}", idea.id),
        }
    }
    done
}

fn describe(read: &Read) -> String {
    match read {
        Read::Split(u) => format!("{} idea(s)", u.ideas.len()),
        Read::Sort(s) => s.kind.name().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use serde_json::json;

    use super::*;

    type Sent = Arc<StdMutex<Vec<(String, Value)>>>;

    fn row(id: &str, extra: Value) -> Value {
        let mut r = json!({
            "id": id, "title": "The save thing", "state": "waiting", "at": 0, "raw": true,
            "idea": { "experience": "" }, "addedBy": { "login": "ann", "at": 1 }
        });
        r.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        r
    }

    fn idea(v: Value) -> StoreIdea {
        serde_json::from_value(v).unwrap()
    }

    /// A store answering `ideas_list` with `list` and recording every `idea_split` and `idea_sort`; `refuse` makes it say `conflict`.
    async fn store(sent: Sent, list: Value, refuse: bool) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/v1/repos/{id}/ops",
            axum::routing::post(move |axum::Json(req): axum::Json<Value>| {
                let (sent, list) = (sent.clone(), list.clone());
                async move {
                    let op = req["op"].as_str().unwrap_or("").to_string();
                    if op == "idea_sort" || op == "idea_split" {
                        sent.lock().unwrap().push((op, req["args"].clone()));
                        if refuse {
                            return (
                                axum::http::StatusCode::CONFLICT,
                                axum::Json(json!({ "error": "conflict" })),
                            );
                        }
                        return (
                            axum::http::StatusCode::OK,
                            axum::Json(json!({ "value": { "id": "i1" } })),
                        );
                    }
                    (
                        axum::http::StatusCode::OK,
                        axum::Json(json!({ "value": { "round": null, "ideas": list } })),
                    )
                }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    fn many() -> Result<Value, DesignError> {
        Ok(json!({ "reason": "two asks", "ideas": [
            { "title": "Save works again", "experience": "Pressing save does nothing", "kind": "bug" },
            { "title": "A dark mode", "experience": "I want it dark at night", "kind": "idea" } ] }))
    }

    fn one() -> Result<Value, DesignError> {
        Ok(json!({ "reason": "one ask", "ideas": [
            { "title": "Save works again", "experience": "Pressing save does nothing", "kind": "bug" } ] }))
    }

    /// Reads the list with one pass of [`sort_raw`], answering every ask with `ask`; returns what was written.
    async fn run(list: Value, ask: Result<Value, DesignError>, refuse: bool) -> (usize, Vec<(String, Value)>) {
        let sent: Sent = Default::default();
        let base = store(sent.clone(), list, refuse).await;
        let client = crate::backlog::Client::new(&base);
        let ideas = Ideas {
            client: &client,
            repo_id: 1,
            token: None,
        };
        let done = sort_raw(&ideas, &mut Tries::default(), |_| {
            let ask = ask.clone();
            async move { ask }
        })
        .await;
        let sent = sent.lock().unwrap().clone();
        (done, sent)
    }

    #[test]
    fn a_raw_idea_is_readable_with_no_plan_and_a_sorted_one_is_not() {
        // No `planId` anywhere: the read does not wait for a plan to be claimed.
        assert!(readable(&idea(row("a", json!({})))));
        assert!(readable(&idea(row("a", json!({ "sort": { "kind": "later" } })))));
        assert!(
            !readable(&idea(row("a", json!({ "sort": { "kind": "unsure" } })))),
            "unsure waits for a person"
        );
        assert!(!readable(&idea(row(
            "a",
            json!({ "sort": { "kind": "idea", "by": "person" } })
        ))));
        assert!(
            !readable(&idea(row("a", json!({ "raw": false })))),
            "already understood"
        );
        assert!(!readable(&idea(row("a", json!({ "state": "accepted" })))));
        let bare: StoreIdea =
            serde_json::from_value(json!({ "id": "a", "title": "T", "state": "waiting", "at": 0 })).unwrap();
        assert!(!readable(&bare), "an old row with no raw mark is left alone");
    }

    #[tokio::test]
    async fn a_raw_idea_is_picked_up_from_the_list_with_no_plan_claimed_and_split_into_many() {
        let (done, sent) = run(json!([row("i1", json!({}))]), many(), false).await;
        assert_eq!(done, 1);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "idea_split");
        assert_eq!(
            sent[0].1,
            json!({ "id": "i1", "reason": "two asks", "ideas": [
                { "title": "Save works again", "experience": "Pressing save does nothing", "kind": "bug" },
                { "title": "A dark mode", "experience": "I want it dark at night", "kind": "idea" } ] })
        );
    }

    #[tokio::test]
    async fn one_ask_is_one_idea_and_the_rule_settles_the_obvious_without_a_session() {
        let (_, sent) = run(json!([row("i1", json!({}))]), one(), false).await;
        assert_eq!(
            (sent[0].0.as_str(), sent[0].1["ideas"].as_array().unwrap().len()),
            ("idea_split", 1)
        );
        let list = json!([row("i1", json!({ "title": "Add a dark mode" }))]);
        let (done, sent) = run(list, Err(DesignError::conflict("not asked")), false).await;
        assert_eq!(done, 1);
        assert_eq!(
            sent[0].1,
            json!({ "id": "i1", "reason": "it asks for something new",
                "ideas": [{ "title": "Add a dark mode", "experience": "Add a dark mode", "kind": "idea" }] })
        );
    }

    #[tokio::test]
    async fn an_unsure_read_and_a_picture_keep_the_row_as_an_unsure_sort() {
        let unsure = Ok(json!({ "reason": "could be either", "unsure": true }));
        let (_, sent) = run(json!([row("i1", json!({}))]), unsure, false).await;
        assert_eq!(sent[0].0, "idea_sort");
        assert_eq!(
            (&sent[0].1["kind"], &sent[0].1["by"]),
            (&json!("unsure"), &json!("agent"))
        );
        let pic = row("i1", json!({ "pictures": ["a.png"] }));
        let (_, sent) = run(json!([pic]), many(), false).await;
        assert_eq!(sent[0].0, "idea_sort");
        assert_eq!(
            (&sent[0].1["kind"], &sent[0].1["by"]),
            (&json!("unsure"), &json!("rule"))
        );
    }

    #[tokio::test]
    async fn a_failed_read_marks_it_later_once_and_a_retry_that_fails_again_writes_nothing() {
        let (done, sent) = run(
            json!([row("i1", json!({}))]),
            Err(DesignError::conflict("offline")),
            false,
        )
        .await;
        assert_eq!(done, 1);
        assert_eq!(
            sent,
            [(
                "idea_sort".to_string(),
                json!({ "id": "i1", "kind": "later", "by": "rule" })
            )]
        );
        let marked = row("i1", json!({ "sort": { "kind": "later" } }));
        let (done, sent) = run(json!([marked.clone()]), Err(DesignError::conflict("offline")), false).await;
        assert_eq!((done, sent.len()), (0, 0));
        // And when the computer is back, the later one is understood.
        let (done, sent) = run(json!([marked]), one(), false).await;
        assert_eq!((done, sent[0].0.as_str()), (1, "idea_split"));
    }

    #[tokio::test]
    async fn a_refused_write_is_left_and_not_counted() {
        let (done, sent) = run(json!([row("i1", json!({}))]), many(), true).await;
        assert_eq!((done, sent.len()), (0, 1));
    }

    #[test]
    fn ideas_are_due_three_at_a_time_and_not_again_for_ten_minutes() {
        let list: Vec<StoreIdea> = ["a", "b", "c", "d"]
            .iter()
            .map(|id| idea(row(id, json!({}))))
            .chain([idea(row("x", json!({ "raw": false })))])
            .collect();
        let mut t = Tries::default();
        let now = Instant::now();
        let ids = |v: Vec<&StoreIdea>| v.iter().map(|i| i.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(t.due(&list, now)), ["a", "b", "c"]);
        assert_eq!(ids(t.due(&list, now + Duration::from_secs(60))), ["d"]);
        assert_eq!(
            ids(t.due(&list, now + RESORT_AFTER + Duration::from_secs(1))),
            ["a", "b", "c"]
        );
        assert!(t.listing_due(now));
        assert!(!t.listing_due(now + Duration::from_secs(5)));
        assert!(t.listing_due(now + LIST_EVERY));
    }
}
