//! The fake backlog store the expert tests share: a stateful stand-in for the add, queue, lease and ship ops of a real
//! one, recording each op it is asked.
use super::*;
use axum::http::StatusCode;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct St {
    pub(super) ops: Asked,
    pub(super) rows: Mutex<Vec<Value>>,
    /// The continuation notes `expert_continues_set` wrote, by item.
    pub(super) notes: Mutex<serde_json::Map<String, Value>>,
    /// Ids `add` refuses as taken.
    pub(super) taken_ids: Mutex<BTreeSet<String>>,
    pub(super) seq: AtomicU32,
    /// What `draft_queue` and `release` are refused with (a 4xx code), while set.
    pub(super) queue_refused: AtomicBool,
    pub(super) release_refused: Mutex<Option<&'static str>>,
    /// What `expert_ship` is refused with (a store code, or `down` for a 5xx), while set; and whether the next one is
    /// taken but its reply is lost.
    pub(super) ship_op_refused: Mutex<Option<&'static str>>,
    pub(super) ship_reply_lost: AtomicBool,
    /// The session items `list { ids }` finds, and whether another computer holds them.
    pub(super) saved: Mutex<Vec<Value>>,
    /// Direct Drive: what a fix that is due is to put right (taken once), why `drive_take` is refused while set, and whether
    /// `run_done` is down.
    pub(super) due: Mutex<Option<String>>,
    /// The state of every ticket's piece as the store lists it, and what `merge_next` hands out (once).
    pub(super) piece: Mutex<Option<Value>>,
    pub(super) turn: Mutex<Option<Value>>,
    pub(super) take_refused: Mutex<Option<&'static str>>,
    pub(super) done_down: AtomicBool,
    /// The runs `run_beat` says to stop.
    pub(super) stops: AtomicBool,
    pub(super) held_elsewhere: AtomicBool,
    /// Run once, when `health` is next asked: something that happens late in a lap.
    pub(super) on_health: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl St {
    pub(super) fn handle(&self, body: Value) -> (StatusCode, Json<Value>) {
        let op = body["op"].as_str().unwrap_or("").to_string();
        let args = body["args"].clone();
        self.ops.lock().unwrap().push((op.clone(), args.clone()));
        let ok = |v: Value| (StatusCode::OK, Json(json!({ "value": v })));
        let conflict = || {
            (
                StatusCode::CONFLICT,
                Json(json!({ "error": "conflict", "message": "taken" })),
            )
        };
        let item = args["itemId"].as_str().unwrap_or("").to_string();
        let mut rows = self.rows.lock().unwrap();
        match op.as_str() {
            "list" => {
                let saved = self.saved.lock().unwrap();
                let Some(ids) = args["ids"].as_array().cloned() else {
                    return ok(saved.iter().cloned().collect());
                };
                let mut found: Vec<Value> = saved.iter().filter(|i| ids.contains(&i["id"])).cloned().collect();
                let known = self.taken_ids.lock().unwrap();
                for id in ids.iter().filter_map(Value::as_str).filter(|id| known.contains(*id)) {
                    if !found.iter().any(|i| i["id"] == id) {
                        found.push(json!({ "id": id, "title": "Fix it", "status": "building", "rank": 1, "pieces": [{ "n": 1 }], "directDrive": { "startedBy": "ada" } }));
                    }
                }
                let next = if self.due.lock().unwrap().is_some() {
                    Some(json!({ "n": 1, "state": "ready", "next": { "kind": "fix", "what": "x" } }))
                } else {
                    self.piece.lock().unwrap().clone()
                };
                if let Some(next) = next {
                    for i in &mut found {
                        for (k, v) in next.as_object().unwrap() {
                            i["pieces"][0][k] = v.clone();
                        }
                    }
                }
                ok(Value::Array(found))
            }
            "claim" if self.held_elsewhere.load(Ordering::SeqCst) => conflict(),
            "claim" => {
                let found = self
                    .saved
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|i| i["id"] == args["id"])
                    .cloned();
                ok(json!({ "item": found, "token": "lease-again" }))
            }
            "run_take" => {
                *self.piece.lock().unwrap() = None;
                ok(
                    json!({ "token": "watch-1", "kind": "watch", "item": { "id": "drive-fix-it", "title": "Fix it" }, "piece": { "id": "drive-fix-it-piece-1", "n": 1, "title": "Fix it", "prNumber": 9 } }),
                )
            }
            "merge_next" => ok(self.turn.lock().unwrap().take().unwrap_or(Value::Null)),
            "drive_start" => {
                let id = args["item"]["id"].as_str().unwrap_or("").to_string();
                if !self.taken_ids.lock().unwrap().insert(id.clone()) {
                    return conflict();
                }
                ok(json!({ "token": "run-0", "kind": "build", "piece": { "n": 1, "next": { "kind": "build" } } }))
            }
            "drive_take" => {
                if let Some(why) = *self.take_refused.lock().unwrap() {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({ "error": "conflict", "message": why })),
                    );
                }
                let due = self.due.lock().unwrap().take();
                if args["said"] != true && due.is_none() {
                    return conflict();
                }
                let n = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
                ok(
                    json!({ "token": format!("run-{n}"), "kind": "fix", "piece": { "n": 1, "next": { "kind": "fix", "what": due } } }),
                )
            }
            "run_done" if self.done_down.load(Ordering::SeqCst) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "down", "message": "down" })),
            ),
            "run_beat" => {
                let verdict = if self.stops.load(Ordering::SeqCst) {
                    "stop"
                } else {
                    "ok"
                };
                let tokens = args["tokens"].as_array().cloned().unwrap_or_default();
                let runs: serde_json::Map<String, Value> = tokens
                    .iter()
                    .map(|t| (t.as_str().unwrap_or("").to_string(), json!(verdict)))
                    .collect();
                ok(json!({ "runs": runs }))
            }
            "facts_get" => ok(json!({ "paused": false })),
            "add" => {
                let it = &args["items"][0];
                let id = it["id"].as_str().unwrap_or("").to_string();
                if !self.taken_ids.lock().unwrap().insert(id.clone()) {
                    return conflict();
                }
                let item = json!({ "id": id, "title": it["title"], "status": "claimed", "rank": 1 });
                ok(json!({ "item": item, "token": format!("lease-{id}") }))
            }
            "expert_queue_add" => {
                let n = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
                let at = crate::telemetry::now_ms() + i64::from(n);
                let id = format!("q-{n}");
                rows.push(json!({
                    "itemId": item, "id": id, "text": args["text"], "at": at, "by": args["by"], "state": "queued",
                    "pictureIds": args.get("pictureIds").cloned().unwrap_or(json!([]))
                }));
                ok(json!({ "id": id }))
            }
            "expert_queue_take" => {
                let ids: Vec<String> = serde_json::from_value(args["ids"].clone()).unwrap_or_default();
                let mut got = vec![];
                for id in ids {
                    match rows.iter_mut().find(|r| r["id"] == id && r["itemId"] == item) {
                        Some(r) => {
                            r["state"] = json!("taken");
                            got.push(r.clone());
                        }
                        None => return conflict(),
                    }
                }
                ok(json!({ "rows": got }))
            }
            "expert_queue_done" => {
                let ids: Vec<Value> = args["ids"].as_array().cloned().unwrap_or_default();
                rows.retain(|r| !(r["itemId"] == item && ids.contains(&r["id"])));
                ok(json!({ "ok": true }))
            }
            "health" => {
                if let Some(happens) = self.on_health.lock().unwrap().take() {
                    happens();
                }
                ok(Value::Null)
            }
            "expert_continues_set" => {
                self.notes.lock().unwrap().insert(item, args["from"].clone());
                ok(Value::Null)
            }
            "draft_queue" if self.queue_refused.load(Ordering::SeqCst) => conflict(),
            "draft_queue" => ok(json!({ "draft": { "id": "draft-1" } })),
            "release" if self.release_refused.lock().unwrap().is_some() => {
                let code = self.release_refused.lock().unwrap().unwrap();
                let status = if code == "stale_lease" {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR
                };
                (status, Json(json!({ "error": code, "message": code })))
            }
            "expert_ship" => {
                let refused = *self.ship_op_refused.lock().unwrap();
                let lost = self.ship_reply_lost.swap(false, Ordering::SeqCst);
                let status = match refused {
                    Some("not_found") => StatusCode::NOT_FOUND,
                    Some("bad_request") => StatusCode::BAD_REQUEST,
                    Some("forbidden") => StatusCode::FORBIDDEN,
                    Some("conflict" | "stale_lease") => StatusCode::CONFLICT,
                    Some(_) => StatusCode::INTERNAL_SERVER_ERROR,
                    None if lost => StatusCode::INTERNAL_SERVER_ERROR,
                    None => {
                        return ok(
                            json!({ "piece": format!("{}#1", args["id"].as_str().unwrap_or("")), "pieces": [] }),
                        );
                    }
                };
                let code = refused.unwrap_or("down");
                (status, Json(json!({ "error": code, "message": code })))
            }
            "revise" => ok(json!({ "revised": "applied", "status": "todo" })),
            "expert_queue_clear" => {
                rows.retain(|r| r["itemId"] != item);
                ok(Value::Null)
            }
            "expert_queue_list" => {
                let mut sessions = serde_json::Map::new();
                for r in rows.iter() {
                    let k = r["itemId"].as_str().unwrap_or("").to_string();
                    sessions
                        .entry(k)
                        .or_insert_with(|| json!([]))
                        .as_array_mut()
                        .unwrap()
                        .push(r.clone());
                }
                ok(json!({ "sessions": sessions, "continues": *self.notes.lock().unwrap() }))
            }
            _ => ok(Value::Null),
        }
    }

    pub(super) fn count(&self, op: &str) -> usize {
        self.ops.lock().unwrap().iter().filter(|(o, _)| o == op).count()
    }

    pub(super) fn args(&self, op: &str) -> Vec<Value> {
        (self.ops.lock().unwrap().iter())
            .filter(|(o, _)| o == op)
            .map(|(_, a)| a.clone())
            .collect()
    }

    /// A message the site wrote, which this computer didn't.
    pub(super) fn site_says(&self, item: &str, text: &str) {
        let n = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.rows.lock().unwrap().push(json!({
            "itemId": item, "id": format!("q-{n}"), "text": text,
            "at": crate::telemetry::now_ms() + i64::from(n), "by": "ada", "state": "queued"
        }));
    }

    pub(super) fn cancel(&self, id: &str) {
        self.rows.lock().unwrap().retain(|r| r["id"] != id);
    }
}

pub(super) async fn store() -> (String, Arc<St>) {
    let st = Arc::new(St::default());
    let s = st.clone();
    let app = Router::new()
        .route(
            "/v1/repos/{id}/ops",
            post(move |Json(body): Json<Value>| {
                let s = s.clone();
                async move { s.handle(body) }
            }),
        )
        // Every picture the store is asked for is its own name, but `0…ff`, which it doesn't have.
        .route(
            "/v1/repos/{id}/pictures/{picture}",
            axum::routing::get(
                |axum::extract::Path((_, picture)): axum::extract::Path<(u64, String)>| async move {
                    if picture.contains("-0000-4000-8000-0000000000ff") {
                        (StatusCode::NOT_FOUND, b"{}".to_vec())
                    } else {
                        (StatusCode::OK, picture.into_bytes())
                    }
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), st)
}
