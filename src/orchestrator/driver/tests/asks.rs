//! The ask step (`driver/asks.rs`): a fake store that lists code-question rows and records every op, and a fake host
//! whose outcome is scripted.
use super::*;
use crate::engines::EngineId;
use crate::intents::Outcome;
use crate::orchestrator::driver::{AskHost, AskJob, AskStore};

pub(super) const PICTURE: &str = "0a1b2c3d-0000-4000-8000-0000000000a1.png";

/// What the host saw of one job.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Job {
    pub(super) id: String,
    pub(super) question: String,
    pub(super) images_block: String,
    /// Whether every picture the block lists was on disk while the session ran.
    pub(super) pictures_there: bool,
}

#[derive(Default)]
pub(super) struct Host {
    /// `blocked` answers: the project's pause or the daily budget.
    blocked: AtomicBool,
    /// The store can't be read.
    broken: AtomicBool,
    hold: AtomicBool,
    /// The session fails: the host answers that it couldn't.
    crashed: AtomicBool,
    /// The session was cut by a restart.
    cut: AtomicBool,
    pub(super) jobs: Mutex<Vec<Job>>,
    engines: Mutex<Vec<Option<EngineId>>>,
}

impl AskHost for Host {
    fn blocked(&self, _: &AskStore) -> BoxFuture<'static, Result<bool>> {
        let (blocked, broken) = (self.blocked.load(Ordering::SeqCst), self.broken.load(Ordering::SeqCst));
        async move {
            if broken {
                anyhow::bail!("the store is down");
            }
            Ok(blocked)
        }
        .boxed()
    }
    fn run(&self, job: AskJob) -> BoxFuture<'static, Outcome> {
        let pictures_there = job
            .images_block
            .lines()
            .filter_map(|l| l.strip_prefix("- "))
            .all(|p| std::path::Path::new(p).exists());
        self.jobs.lock().unwrap().push(Job {
            id: job.id.clone(),
            question: job.question.clone(),
            images_block: job.images_block.clone(),
            pictures_there,
        });
        self.engines.lock().unwrap().push(job.engine);
        let (hold, crashed, cut) = (
            self.hold.load(Ordering::SeqCst),
            self.crashed.load(Ordering::SeqCst),
            self.cut.load(Ordering::SeqCst),
        );
        async move {
            if hold {
                std::future::pending::<()>().await;
            }
            if cut {
                return Outcome::Abandoned;
            }
            if crashed {
                return Outcome::Failed("claude crashed".into());
            }
            Outcome::Done(json!({ "answer": format!("Answer to {}", job.question) }))
        }
        .boxed()
    }
}

/// The rows the fake store lists, and what it answers a claim.
#[derive(Default)]
pub(super) struct Rows {
    pub(super) rows: Mutex<Vec<Value>>,
    /// Claim answers in order; won once it is empty.
    pub(super) claims: Mutex<Vec<Value>>,
    /// What the store answers a person's `claim` of an item (status and body); nothing claimable when unset.
    pub(super) person_claim: Mutex<Option<(u16, Value)>>,
    /// What the store answers a `draft_take`; nothing when unset.
    pub(super) draft_take: Mutex<Option<Value>>,
    /// What `drafts` lists; a draft taken (`draft_take`) is no longer listed.
    pub(super) drafts: Mutex<Vec<Value>>,
    /// Who holds a lock the loop asks for (`lock_take` answers `held: false, by`); every lock is free when unset.
    pub(super) lock_held_by: Mutex<Option<String>>,
    /// What `merge_next` answers a ship (a turn when unset), and the `merge_beat` phase after which it says the turn is lost.
    pub(super) merge_next: Mutex<Option<Value>>,
    pub(super) beat_lost_at: Mutex<Option<String>>,
    /// What the store answers each `complete`, in order (status and body); ok once it is empty.
    pub(super) complete_answers: Mutex<Vec<(u16, Value)>>,
    /// The state file to look in when a `complete` arrives, and for each one whether it already listed the call.
    pub(super) state_file: Mutex<Option<std::path::PathBuf>>,
    pub(super) listed_on_disk: Mutex<Vec<bool>>,
    /// What `revise` answers each call, in order (status and body); an applied revision once it is empty.
    pub(super) revise_answers: Mutex<Vec<(u16, Value)>>,
    /// The drafts `draft_claim_next` hands out, one per ask, each with its lease `lease-d`.
    pub(super) draft_claims: Mutex<Vec<Value>>,
    /// The item `list { ids }` answers, for a plan that revises one; an empty list when unset.
    pub(super) item: Mutex<Option<Value>>,
    /// Whether `list { ids }` (the one item) is refused with a 500, the backlog read staying whole.
    pub(super) item_refused: AtomicBool,
    /// The rows `facts_get` answers, by kind (`{}` when unset), and the `fact_set` calls it took.
    pub(super) facts: Mutex<Option<Value>>,
    pub(super) fact_writes: Mutex<Vec<Value>>,
    /// What `reopen` answers (`{ reopened: true }` when unset).
    pub(super) reopen: Mutex<Option<Value>>,
    /// Ops the store is out of reach for: each call of the named op is refused with a 500 while its count is above zero.
    pub(super) down_for: Mutex<std::collections::HashMap<String, usize>>,
    /// Ops the store refuses with a coded 4xx (status and code), every call.
    pub(super) refused: Mutex<std::collections::HashMap<String, (u16, &'static str)>>,
}

pub(super) type Listed = Arc<Rows>;

/// A store that lists the rows, records every op and refuses the op `fail` with a 500. A row ended with
/// `intent_finish` is no longer listed open.
pub(super) async fn store_failing(fail: &'static str) -> (String, Asked, Listed) {
    let asked: Asked = Default::default();
    let listed: Listed = Default::default();
    let (seen, rows) = (asked.clone(), listed.clone());
    let app =
        Router::new()
            .route(
                "/v1/repos/{id}/ops",
                post(move |Json(body): Json<Value>| {
                    let (seen, rows) = (seen.clone(), rows.clone());
                    async move {
                        let op = body["op"].as_str().unwrap_or("").to_string();
                        seen.lock().unwrap().push((op.clone(), body["args"].clone()));
                        let down = {
                            let mut down = rows.down_for.lock().unwrap();
                            down.get_mut(&op).filter(|n| **n > 0).map(|n| *n -= 1).is_some()
                        };
                        let refused = rows.refused.lock().unwrap().get(&op).copied();
                        if let Some((status, code)) = refused {
                            let status = axum::http::StatusCode::from_u16(status).unwrap();
                            return (status, Json(json!({ "error": code })));
                        }
                        if op == fail || down {
                            return (
                                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                Json(json!({ "error": "boom" })),
                            );
                        }
                        if op == "complete" {
                            let file = rows.state_file.lock().unwrap().clone();
                            if let Some(file) = file {
                                let text = std::fs::read_to_string(file).unwrap_or_default();
                                rows.listed_on_disk
                                    .lock()
                                    .unwrap()
                                    .push(text.contains("complete_outbox"));
                            }
                            let mut answers = rows.complete_answers.lock().unwrap();
                            if !answers.is_empty() {
                                let (status, body) = answers.remove(0);
                                return (axum::http::StatusCode::from_u16(status).unwrap(), Json(body));
                            }
                        }
                        if op == "list" && body["args"]["ids"].is_array() && rows.item_refused.load(Ordering::SeqCst) {
                            return (
                                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                Json(json!({ "error": "boom" })),
                            );
                        }
                        if op == "revise" && !rows.revise_answers.lock().unwrap().is_empty() {
                            let (status, body) = rows.revise_answers.lock().unwrap().remove(0);
                            return (axum::http::StatusCode::from_u16(status).unwrap(), Json(body));
                        }
                        if op == "claim"
                            && let Some((status, body)) = rows.person_claim.lock().unwrap().clone()
                        {
                            return (axum::http::StatusCode::from_u16(status).unwrap(), Json(body));
                        }
                        let value = match op.as_str() {
                        "draft_take" if rows.draft_take.lock().unwrap().is_some() => {
                            (rows.drafts.lock().unwrap()).retain(|d| d["id"] != body["args"]["id"]);
                            rows.draft_take.lock().unwrap().clone().unwrap()
                        }
                        // A released draft is held by no one: its listed `heldBy` goes.
                        "draft_release" => {
                            for d in rows.drafts.lock().unwrap().iter_mut().filter(|d| d["id"] == body["args"]["id"]) {
                                d["heldBy"] = Value::Null;
                            }
                            Value::Null
                        }
                        "drafts" if !rows.drafts.lock().unwrap().is_empty() => {
                            Value::Array(rows.drafts.lock().unwrap().clone())
                        }
                        "lock_take" => match rows.lock_held_by.lock().unwrap().clone() {
                            Some(by) => json!({ "held": false, "by": by }),
                            None => json!({ "held": true, "token": "lock-1" }),
                        },
                        "merge_next" => rows.merge_next.lock().unwrap().clone().unwrap_or_else(
                            || json!({ "turn": { "token": "turn-1", "leaseMs": 1, "entry": { "item": "ship-dev" } } }),
                        ),
                        "merge_beat" => {
                            let lost = rows.beat_lost_at.lock().unwrap().clone();
                            json!({ "held": lost.is_none_or(|at| body["args"]["phase"] != at.as_str()) })
                        }
                        "merge_enqueue" => json!({}),
                        "merge_result" => json!({ "held": false }),
                        "list" if body["args"]["ids"].is_array() && rows.item.lock().unwrap().is_some() => {
                            json!([rows.item.lock().unwrap().clone().unwrap()])
                        }
                        "draft_claim_next" if !rows.draft_claims.lock().unwrap().is_empty() => {
                            json!({ "draft": rows.draft_claims.lock().unwrap().remove(0), "token": "lease-d" })
                        }
                        "revise" => json!({ "revised": "applied", "status": "todo" }),
                        "reopen" => rows
                            .reopen
                            .lock()
                            .unwrap()
                            .clone()
                            .unwrap_or_else(|| json!({ "reopened": true })),
                        "list" | "drafts" | "draft_list" => json!([]),
                        "pause_get" => json!({ "paused": null, "log": [] }),
                        "draft_queue" => json!({ "draft": { "id": "draft-new" } }),
                        "facts_get" => rows.facts.lock().unwrap().clone().unwrap_or_else(|| json!({})),
                        "fact_set" => {
                            rows.fact_writes.lock().unwrap().push(body["args"].clone());
                            json!({})
                        }
                        "details_report" => json!({ "version": 1, "details": body["args"]["patch"] }),
                        "intent_list" => Value::Array(rows.rows.lock().unwrap().clone()),
                        "intent_claim" => {
                            let mut claims = rows.claims.lock().unwrap();
                            if claims.is_empty() {
                                json!({ "won": true })
                            } else {
                                claims.remove(0)
                            }
                        }
                        "intent_beat" | "intent_seen" | "intent_release" => json!({ "ok": true }),
                        "leave" => json!({ "items": 2, "locks": 1, "drafts": 0 }),
                        "complete" => json!({ "built": true, "status": "merged" }),
                        "intent_finish" => {
                            let id = body["args"]["id"].clone();
                            for row in rows.rows.lock().unwrap().iter_mut().filter(|r| r["id"] == id) {
                                row["status"] = body["args"]["status"].clone();
                            }
                            json!({ "ok": true })
                        }
                        _ => Value::Null,
                    };
                        (axum::http::StatusCode::OK, Json(json!({ "value": value })))
                    }
                }),
            )
            .route(
                "/v1/repos/{id}/pictures/{picture}",
                axum::routing::get(
                    |axum::extract::Path((_, picture)): axum::extract::Path<(u64, String)>| async move {
                        if picture == PICTURE {
                            (axum::http::StatusCode::OK, picture.into_bytes())
                        } else {
                            (axum::http::StatusCode::NOT_FOUND, Vec::new())
                        }
                    },
                ),
            );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), asked, listed)
}

fn uuid_like() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!("{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst))
}

async fn rig_with_host() -> (Rig, Arc<Host>, Asked, Listed) {
    rig_failing("").await
}

async fn rig_failing(fail: &'static str) -> (Rig, Arc<Host>, Asked, Listed) {
    let (base, asked, listed) = store_failing(fail).await;
    let mut rig = rig(2, &[&base]);
    rig.go_live();
    rig.lp(0).asks.poll_every = Duration::ZERO;
    // A folder of its own: the shared one is written (and kept) by other tests under the same picture name.
    rig.lp(0).asks.pictures = std::env::temp_dir().join(format!("retaskable-ask-pictures-{}", uuid_like()));
    let host = Arc::new(Host::default());
    rig.machine.asks = Some(host.clone());
    (rig, host, asked, listed)
}

pub(super) fn code_question(id: &str, question: &str) -> Value {
    json!({ "id": id, "kind": "ask", "status": "requested", "issuedBy": "ana",
        "args": { "question": question, "codeQuestion": true } })
}

pub(super) fn push(listed: &Listed, row: Value) {
    listed.rows.lock().unwrap().push(row);
}

pub(super) fn ops_named(asked: &Asked, name: &str) -> Vec<Value> {
    (asked.lock().unwrap().iter())
        .filter(|(op, _)| op == name)
        .map(|(_, a)| a.clone())
        .collect()
}

/// The `intent_finish` calls the store has had.
pub(super) fn finishes(asked: &Asked) -> Vec<Value> {
    ops_named(asked, "intent_finish")
}

/// Passes until the store has `n` finishes.
pub(super) async fn until(rig: &mut Rig, asked: &Asked, n: usize) -> Vec<Value> {
    for _ in 0..200 {
        rig.machine.pass().await;
        let sent = finishes(asked);
        if sent.len() >= n {
            return sent;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the store never got {n} finishes: {:?}", finishes(asked));
}

pub(super) async fn quiet_passes(rig: &mut Rig) {
    for _ in 0..8 {
        rig.machine.pass().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_code_question_is_claimed_beaten_answered_and_finished_with_its_answer() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    push(&listed, code_question("in-1", "why is step 5 stuck?"));
    let sent = until(&mut rig, &asked, 1).await;
    assert_eq!(
        sent[0],
        json!({ "id": "in-1", "status": "done", "result": { "answer": "Answer to why is step 5 stuck?" } })
    );
    assert_eq!(host.jobs.lock().unwrap().len(), 1);
    assert_eq!(host.jobs.lock().unwrap()[0].id, "in-1");
    let claims = ops_named(&asked, "intent_claim");
    assert_eq!(claims[0]["id"], "in-1");
    assert_eq!(claims[0]["can"], true);
    assert!(
        !ops_named(&asked, "intent_beat").is_empty(),
        "the first beat goes at once: {:?}",
        asked.lock().unwrap()
    );
    let order: Vec<String> = asked.lock().unwrap().iter().map(|(op, _)| op.clone()).collect();
    let at = |name: &str| order.iter().position(|o| o == name).unwrap();
    assert!(at("intent_list") < at("intent_claim") && at("intent_claim") < at("intent_beat"));
    assert!(at("intent_beat") < at("intent_finish"));
    assert_eq!(ops_named(&asked, "intent_list")[0], json!({}), "every kind in one read");
}

#[tokio::test]
async fn a_question_is_answered_once_though_the_store_keeps_listing_the_row() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    push(&listed, code_question("in-1", "hello"));
    until(&mut rig, &asked, 1).await;
    // Even a store that hasn't recorded the finish lists the row open again.
    listed.rows.lock().unwrap()[0]["status"] = json!("running");
    quiet_passes(&mut rig).await;
    assert_eq!(host.jobs.lock().unwrap().len(), 1);
    assert_eq!(finishes(&asked).len(), 1);
}

// Paused time: the retry window is about 10 s, so the clock skips ahead while nothing else runs.
#[tokio::test(start_paused = true)]
async fn a_website_question_with_no_hub_connection_is_failed_not_abandoned() {
    // 2027-01-02: this used to return `Abandoned` the moment the hub wasn't connected, which writes nothing to the
    // store (`Outcome::Abandoned => return` in `intents::run_row`), so the row sat "claimed" until the store's own
    // stale-claim timeout, not the 5-minute unclaimed one: the hub cycles its connection for a fresh token every 15
    // minutes or so (routine, not a restart), and any row claimed in that window was stranded with no trace in
    // either computer's log. Now a hub that's down the whole retry window fails the row in words instead.
    let (mut rig, host, asked, listed) = rig_with_host().await;
    push(
        &listed,
        json!({ "id": "in-1", "kind": "ask", "status": "requested", "args": { "question": "hi" } }),
    );
    // The retry window outlasts `until`'s 2 s of passes, so pass for up to 30 s of (paused) time.
    let mut sent = Vec::new();
    for _ in 0..3000 {
        rig.machine.pass().await;
        sent = finishes(&asked);
        if !sent.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["status"], "failed");
    assert!(
        sent[0]["why"].as_str().unwrap_or_default().contains("retaskable.com"),
        "{sent:?}"
    );
    // No hub to say "thinking" on, so no session ever ran for it.
    assert!(host.jobs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_website_question_rides_out_a_brief_hub_reconnect() {
    // The hub isn't connected the moment the row is claimed (as it routinely isn't, mid the token refresh's
    // reconnect: connector/session.rs), but connects again well inside the retry window: the row must still be
    // answered, not given up on.
    let (mut rig, host, asked, listed) = rig_with_host().await;
    let hub = Arc::new(crate::connector::bug_link::BugLink::new(Duration::from_secs(5)));
    rig.machine.links.bugs.insert("p0".to_string(), hub.clone());
    push(
        &listed,
        json!({ "id": "in-1", "kind": "ask", "status": "requested", "issuedBy": "ana", "args": { "question": "hi" } }),
    );
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let _rx = rx; // kept alive so the hub's sends succeed for the rest of the test
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        hub.opened(tx);
    });
    let sent = until(&mut rig, &asked, 1).await;
    assert_eq!(sent[0]["status"], "done", "{sent:?}");
    assert_eq!(
        host.jobs.lock().unwrap().len(),
        1,
        "the session ran once the hub came back"
    );
}

#[tokio::test]
async fn the_rows_pictures_are_fetched_shown_to_the_session_and_removed_after() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    let mut row = code_question("in-1", "what is in this picture?");
    row["args"]["pictureIds"] = json!([PICTURE, "../escape.png"]);
    push(&listed, row);
    until(&mut rig, &asked, 1).await;
    let job = host.jobs.lock().unwrap()[0].clone();
    assert!(job.images_block.starts_with("Attached images"), "{job:?}");
    assert!(
        job.images_block.contains(PICTURE) && !job.images_block.contains("escape"),
        "{job:?}"
    );
    assert!(job.pictures_there, "the picture was on disk while the session ran");
    let path = job
        .images_block
        .lines()
        .last()
        .unwrap()
        .trim_start_matches("- ")
        .to_string();
    for _ in 0..1000 {
        if !std::path::Path::new(&path).exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!std::path::Path::new(&path).exists(), "removed after the run");
}

#[tokio::test]
async fn a_picture_the_store_cannot_give_fails_the_row_without_running_a_session() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    let mut row = code_question("in-1", "look");
    row["args"]["pictureIds"] = json!(["0a1b2c3d-0000-4000-8000-0000000000ff.png"]);
    push(&listed, row);
    let sent = until(&mut rig, &asked, 1).await;
    assert_eq!(sent[0]["status"], "failed");
    assert_eq!(sent[0]["why"], "Couldn't read the attached pictures.");
    assert!(host.jobs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_question_runs_with_every_slot_busy_and_counts_as_a_running_session() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    rig.machine.concurrency = 0;
    host.hold.store(true, Ordering::SeqCst);
    push(&listed, code_question("in-1", "hello"));
    for _ in 0..50 {
        rig.machine.pass().await;
        if !host.jobs.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(host.jobs.lock().unwrap().len(), 1);
    assert_eq!(rig.lp(0).asking(), 1);
    assert!(finishes(&asked).is_empty());
}

#[tokio::test]
async fn a_second_question_is_not_held_up_by_the_first() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    host.hold.store(true, Ordering::SeqCst);
    push(&listed, code_question("in-1", "one"));
    quiet_passes(&mut rig).await;
    host.hold.store(false, Ordering::SeqCst);
    push(&listed, code_question("in-2", "two"));
    let sent = until(&mut rig, &asked, 1).await;
    assert_eq!(sent[0]["id"], "in-2");
    assert_eq!(finishes(&asked).len(), 1, "the first is still thinking");
}

/// The gate holds the question: the store isn't even asked for rows. Lifting it gets the answer.
async fn waits_then_answers(rig: &mut Rig, asked: &Asked, listed: &Listed, lift: impl FnOnce(&mut Rig)) {
    push(listed, code_question("in-1", "hello"));
    quiet_passes(rig).await;
    assert!(ops_named(asked, "intent_list").is_empty(), "held: no look at the store");
    assert!(ops_named(asked, "intent_claim").is_empty());
    lift(rig);
    let sent = until(rig, asked, 1).await;
    assert_eq!(sent[0]["result"]["answer"], "Answer to hello");
    quiet_passes(rig).await;
    assert_eq!(finishes(asked).len(), 1, "answered once");
}

#[tokio::test]
async fn while_this_computer_is_paused_the_question_waits_and_is_answered_on_resume() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    rig.pause("p0", true);
    waits_then_answers(&mut rig, &asked, &listed, |rig| rig.pause("p0", false)).await;
    assert_eq!(host.jobs.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn while_the_project_is_paused_or_over_budget_the_question_waits_and_is_answered_after() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    host.blocked.store(true, Ordering::SeqCst);
    let lift = host.clone();
    waits_then_answers(&mut rig, &asked, &listed, move |_| {
        lift.blocked.store(false, Ordering::SeqCst)
    })
    .await;
}

#[tokio::test]
async fn at_the_usage_limit_the_question_waits_and_is_answered_when_it_passes() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    rig.machine
        .engine_limits
        .hit(EngineId::Claude, std::time::Instant::now() + Duration::from_secs(3600));
    waits_then_answers(&mut rig, &asked, &listed, |rig| {
        rig.machine.engine_limits = Default::default();
    })
    .await;
    assert_eq!(host.jobs.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_store_error_takes_nothing_until_the_store_is_back() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    host.broken.store(true, Ordering::SeqCst);
    push(&listed, code_question("in-1", "hello"));
    quiet_passes(&mut rig).await;
    assert!(finishes(&asked).is_empty() && host.jobs.lock().unwrap().is_empty());
    host.broken.store(false, Ordering::SeqCst);
    let sent = until(&mut rig, &asked, 1).await;
    assert_eq!(sent[0]["result"]["answer"], "Answer to hello");
}

#[tokio::test]
async fn a_claim_held_back_by_the_board_or_lost_runs_nothing_until_it_is_won() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    *listed.claims.lock().unwrap() = vec![json!({ "won": false, "blocked": true }), json!({ "won": false })];
    push(&listed, code_question("in-1", "hello"));
    quiet_passes(&mut rig).await;
    assert!(ops_named(&asked, "intent_claim").len() >= 3, "it asks again each pass");
    let sent = until(&mut rig, &asked, 1).await;
    assert_eq!(sent[0]["result"]["answer"], "Answer to hello");
    assert_eq!(
        host.jobs.lock().unwrap().len(),
        1,
        "blocked and lost claims ran nothing"
    );
}

#[tokio::test]
async fn a_session_that_fails_finishes_the_row_failed_once_and_is_not_run_again() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    host.crashed.store(true, Ordering::SeqCst);
    push(&listed, code_question("in-1", "hello"));
    let sent = until(&mut rig, &asked, 1).await;
    assert_eq!(
        sent[0],
        json!({ "id": "in-1", "status": "failed", "why": "claude crashed" })
    );
    quiet_passes(&mut rig).await;
    assert_eq!(host.jobs.lock().unwrap().len(), 1);
    assert_eq!(finishes(&asked).len(), 1);
}

#[tokio::test]
async fn a_session_cut_by_a_restart_says_nothing_so_the_row_opens_again() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    host.cut.store(true, Ordering::SeqCst);
    push(&listed, code_question("in-1", "hello"));
    quiet_passes(&mut rig).await;
    assert_eq!(host.jobs.lock().unwrap().len(), 1);
    assert!(finishes(&asked).is_empty());
}

fn out_for(secs: u64) -> std::time::Instant {
    std::time::Instant::now() + Duration::from_secs(secs)
}

/// The engines chosen as `choice`; with `claude_out` Claude is signed out, with `cursor_out`
/// Cursor is at its limit.
fn start_rules(rig: &mut Rig, choice: Value, claude_out: bool, cursor_out: bool) {
    rig.machine.links.engine_choice = serde_json::from_value(choice).unwrap();
    rig.machine.claude_signed_out_until = claude_out.then(|| out_for(600));
    if cursor_out {
        rig.machine
            .engine_limits
            .hit(crate::engines::EngineId::Cursor, out_for(600));
    }
}

#[tokio::test]
async fn with_claude_signed_out_a_question_on_cursor_is_answered() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    start_rules(&mut rig, json!({"roles": {"chat": "cursor"}}), true, false);
    push(&listed, code_question("in-1", "hello"));
    until(&mut rig, &asked, 1).await;
    assert_eq!(*host.engines.lock().unwrap(), vec![None]);
}

#[tokio::test]
async fn a_question_on_claude_with_claude_out_is_answered_on_cursor_used_here() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    start_rules(&mut rig, json!({"roles": {"planner": "cursor"}}), true, false);
    push(&listed, code_question("in-1", "hello"));
    until(&mut rig, &asked, 1).await;
    assert_eq!(*host.engines.lock().unwrap(), vec![Some(EngineId::Cursor)]);
}

#[tokio::test]
async fn a_question_waits_when_no_engine_may_start() {
    let (mut rig, host, asked, listed) = rig_with_host().await;
    start_rules(&mut rig, json!({"roles": {"planner": "cursor"}}), true, true);
    push(&listed, code_question("in-1", "hello"));
    quiet_passes(&mut rig).await;
    assert!(host.jobs.lock().unwrap().is_empty());
    assert!(ops_named(&asked, "intent_claim").is_empty());
}

#[tokio::test]
async fn a_finish_the_store_refuses_is_logged_as_a_store_error_for_the_row() {
    let (mut rig, _host, _asked, listed) = rig_failing("intent_finish").await;
    push(&listed, code_question("in-1", "hello"));
    for _ in 0..40 {
        rig.machine.pass().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let logged: Vec<Value> = (rig.lp(0).events().recent().iter())
        .map(|e| e.to_value())
        .filter(|v| v["kind"] == "store_error" && v["op"] == "intent_finish")
        .collect();
    assert!(!logged.is_empty(), "{:?}", rig.lp(0).events().recent());
    assert_eq!(logged[0]["item"], "in-1");
}

/// Claude at its usage limit holds a question.
#[tokio::test]
async fn at_the_limit_a_question_waits() {
    let (mut rig, host, _asked, listed) = rig_with_host().await;
    rig.machine
        .engine_limits
        .hit(EngineId::Claude, std::time::Instant::now() + Duration::from_secs(3600));
    push(&listed, code_question("in-1", "hello"));
    quiet_passes(&mut rig).await;
    assert!(host.jobs.lock().unwrap().is_empty());
}

/// Every silent hold says why, and says so once it is asked to stay quiet about it: the reason the gate picked is
/// read back from `ProjectLoop::ask_hold`, matching a real pass's `tracing` line (the bug this guards:
/// docs/specs/agent/06.6-ask-claude.md, "Why this pass takes no question").
#[tokio::test]
async fn a_held_ask_says_why_and_the_reason_clears_once_it_resumes() {
    let (mut rig, _host, _asked, _listed) = rig_with_host().await;
    assert_eq!(rig.lp(0).ask_hold(), None, "nothing held before the first pass");
    rig.pause("p0", true);
    quiet_passes(&mut rig).await;
    assert_eq!(rig.lp(0).ask_hold(), Some("paused"));
    rig.pause("p0", false);
    quiet_passes(&mut rig).await;
    assert_eq!(rig.lp(0).ask_hold(), None, "the hold clears once asks may run again");
}

/// The agent stopping holds every ask back, named as such.
#[tokio::test]
async fn an_agent_that_is_stopping_holds_the_ask_back_by_name() {
    let (mut rig, _host, _asked, _listed) = rig_with_host().await;
    rig.machine.stopping_override = Some(true);
    quiet_passes(&mut rig).await;
    assert_eq!(rig.lp(0).ask_hold(), Some("the agent is stopping"));
}

/// An engine at its usage limit names the engine in the hold reason.
#[tokio::test]
async fn a_usage_limit_hold_names_the_engine() {
    let (mut rig, _host, _asked, _listed) = rig_with_host().await;
    rig.machine.engine_limits.hit(EngineId::Claude, out_for(3600));
    quiet_passes(&mut rig).await;
    let why = rig.lp(0).ask_hold().expect("held on the limit").to_string();
    assert!(why.contains("Claude") && why.contains("usage limit"), "{why}");
}

/// Claude signed out on this computer is named, not just "at its usage limit".
#[tokio::test]
async fn claude_signed_out_is_named_in_the_hold_reason() {
    let (mut rig, _host, _asked, _listed) = rig_with_host().await;
    start_rules(&mut rig, json!({}), true, false);
    quiet_passes(&mut rig).await;
    assert_eq!(rig.lp(0).ask_hold(), Some("Claude Code is signed out on this computer"));
}
