use super::*;
use axum::{Json, Router, routing::post};
use axum::{extract::State, http::StatusCode};
use std::net::TcpListener as StdTcpListener;
use std::sync::{Arc, Mutex};

pub(crate) type Seen = Arc<Mutex<Vec<Value>>>;

/// A fake store answering every op with `status` and `reply`, recording each request body.
pub(crate) async fn store(status: u16, reply: Value) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let app = Router::new()
        .route(
            "/v1/repos/{id}/ops",
            post(
                move |State((seen, reply)): State<(Seen, Value)>, Json(body): Json<Value>| async move {
                    seen.lock().unwrap().push(body);
                    (StatusCode::from_u16(status).unwrap(), Json(reply))
                },
            ),
        )
        .with_state((seen.clone(), reply));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), seen)
}

#[test]
fn url_defaults_then_takes_the_env_and_trims_a_trailing_slash() {
    assert_eq!(url(&Env::empty()), DEFAULT_URL);
    let env = Env::from_pairs([("RETASKABLE_BACKLOG_URL", "https://example.test/")]);
    assert_eq!(url(&env), "https://example.test");
    let blank = Env::from_pairs([("RETASKABLE_BACKLOG_URL", "   ")]);
    assert_eq!(url(&blank), DEFAULT_URL);
}

/// Starts a fake store answering `handler` on `POST /v1/repos/:id/ops`, and gives its base URL.
async fn fake_store(handler: axum::routing::MethodRouter) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/v1/repos/{id}/ops", handler);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

fn test_agent() -> ClaimNextAgent {
    ClaimNextAgent {
        machine: "box-1".to_string(),
        environment: "Production".to_string(),
        base_branch: "main".to_string(),
        tags: Vec::new(),
        week: None,
    }
}

/// A `reopen` request with no `by`, `what` or `steps`, for tests that don't care about them.
fn reopen_request() -> ReopenRequest<'static> {
    ReopenRequest {
        item_id: "a",
        notes: "The chart didn't load.",
        by: None,
        what: None,
        steps: None,
        key: None,
        title: None,
        pr_url: None,
    }
}

#[tokio::test]
async fn list_reads_the_items_the_store_answers() {
    let base = fake_store(post(|| async {
        Json(json!({
            "value": [
                { "id": "a", "title": "First", "status": "todo", "rank": 0, "doNext": true,
                  "dependsOn": ["b"], "specRefs": ["docs/specs/x.md"], "slice": 1, "remaining": "more" },
                { "id": "b", "title": "Second", "status": "on_main", "rank": 1 },
            ]
        }))
    }))
    .await;

    let items = Client::new(base).list(1, Some("tok")).await.unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].id, "a");
    assert_eq!(items[0].status, ItemStatus::Todo);
    assert!(items[0].do_next);
    assert_eq!(items[0].depends_on, vec!["b".to_string()]);
    assert_eq!(items[0].slice, 1);
    assert_eq!(items[0].remaining, Some("more".to_string()));
    // Fields the store left out take their defaults rather than failing to parse.
    assert_eq!(items[1].id, "b");
    assert_eq!(items[1].status, ItemStatus::OnMain);
    assert!(!items[1].do_next);
    assert!(items[1].depends_on.is_empty());
}

#[tokio::test]
async fn an_unreachable_store_is_its_own_error_not_an_empty_list() {
    // Bind, then drop the listener at once: nothing answers that port, like a down store.
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let err = Client::new(format!("http://{addr}")).list(1, None).await.unwrap_err();
    assert!(
        matches!(err, BacklogError::Unreachable(_)),
        "expected Unreachable, got {err:?}"
    );
}

#[tokio::test]
async fn an_unaddressable_url_is_unreachable_too() {
    let err = Client::new("not a url").list(1, None).await.unwrap_err();
    assert!(
        matches!(err, BacklogError::Unreachable(_)),
        "expected Unreachable, got {err:?}"
    );
}

#[tokio::test]
async fn drafts_sends_its_op_and_reads_each_drafts_pr() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["op"], "drafts");
        Json(json!({
            "value": [
                { "kind": "draft", "id": "draft-1", "status": "merged", "titles": ["Charts"],
                  "prUrl": "https://github.com/x/y/pull/4" },
                { "kind": "draft", "id": "draft-2", "status": "queued", "titles": [], "prUrl": null },
            ]
        }))
    }))
    .await;

    let drafts = Client::new(base).drafts(1, Some("tok")).await.unwrap();
    assert_eq!(drafts[0].pr_url.as_deref(), Some("https://github.com/x/y/pull/4"));
    assert_eq!(drafts[0].titles, ["Charts"]);
    assert_eq!(drafts[1].pr_url, None);
}

#[tokio::test]
async fn claim_next_sends_the_agent_and_reads_back_the_claimed_item() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["op"], "claim_next");
        assert_eq!(req["args"]["agent"]["machine"], "box-1");
        assert_eq!(req["args"]["agent"]["baseBranch"], "main");
        assert!(
            req["args"]["agent"].as_object().unwrap().get("tags").is_none(),
            "left out when this computer has none"
        );
        Json(json!({
            "value": {
                "item": { "id": "a", "title": "First", "status": "claimed", "rank": 0 },
                "token": "lease-1",
                "tier": "opus",
            }
        }))
    }))
    .await;

    let agent = test_agent();
    let answer = Client::new(base).claim_next(1, Some("tok"), &agent).await.unwrap();
    match answer {
        ClaimNextAnswer::Item { item, token } => {
            assert_eq!(item.id, "a");
            assert_eq!(item.tier.as_deref(), Some("opus"));
            assert_eq!(token, "lease-1");
        }
        ClaimNextAnswer::Nothing | ClaimNextAnswer::WaitingFor(_) | ClaimNextAnswer::Passed(_) => {
            panic!("expected an item")
        }
    }
}

#[tokio::test]
async fn claim_next_sends_this_computers_tags_when_it_has_any() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["args"]["agent"]["tags"], json!(["windows", "gpu"]));
        Json(json!({ "value": null }))
    }))
    .await;

    let agent = ClaimNextAgent {
        tags: vec!["windows".to_string(), "gpu".to_string()],
        ..test_agent()
    };
    Client::new(base).claim_next(1, Some("tok"), &agent).await.unwrap();
}

#[tokio::test]
async fn claim_next_reads_a_null_value_as_nothing_not_a_bad_answer() {
    let base = fake_store(post(|| async { Json(json!({ "value": null })) })).await;

    let agent = test_agent();
    let answer = Client::new(base).claim_next(1, Some("tok"), &agent).await.unwrap();
    assert_eq!(answer, ClaimNextAnswer::Nothing);
}

#[tokio::test]
async fn claim_next_reads_waiting_for_as_a_wait_not_an_error() {
    let base = fake_store(post(|| async { Json(json!({ "value": { "waitingFor": ["gpu"] } })) })).await;

    let agent = test_agent();
    let answer = Client::new(base).claim_next(1, Some("tok"), &agent).await.unwrap();
    assert_eq!(answer, ClaimNextAnswer::WaitingFor(json!(["gpu"])));
}

#[tokio::test]
async fn tryout_add_sends_the_merged_slice_with_its_machine() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["op"], "tryout_add");
        assert_eq!(req["args"]["itemId"], "a");
        assert_eq!(req["args"]["mergedAt"], "2026-10-28T00:00:00Z");
        assert_eq!(req["args"]["title"], "Charts");
        assert_eq!(req["args"]["prUrl"], "https://github.com/x/y/pull/4");
        assert_eq!(req["args"]["machine"], "box-1");
        assert_eq!(req["args"]["sha"], "abc1234");
        assert!(req["args"].get("servedAt").is_none());
        Json(json!({}))
    }))
    .await;

    let add = TryoutAdd {
        item_id: "a".to_string(),
        merged_at: "2026-10-28T00:00:00Z".to_string(),
        title: "Charts".to_string(),
        what: "Open the charts page".to_string(),
        steps: vec!["Open it".to_string()],
        pr_url: Some("https://github.com/x/y/pull/4".to_string()),
        sha: Some("abc1234".to_string()),
        served_at: None,
        machine: "box-1".to_string(),
    };
    Client::new(base).tryout_add(1, Some("tok"), &add).await.unwrap();
}

#[tokio::test]
async fn tryout_add_leaves_out_pr_url_when_there_is_none() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert!(req["args"].as_object().unwrap().get("prUrl").is_none());
        Json(json!({}))
    }))
    .await;

    let add = TryoutAdd {
        item_id: "a".to_string(),
        merged_at: "2026-10-28T00:00:00Z".to_string(),
        title: "Charts".to_string(),
        what: "Open the charts page".to_string(),
        steps: vec![],
        pr_url: None,
        sha: None,
        served_at: None,
        machine: "box-1".to_string(),
    };
    Client::new(base).tryout_add(1, None, &add).await.unwrap();
}

#[tokio::test]
async fn tryouts_list_sends_no_args_and_reads_the_waiting_queue_and_its_last_grouping() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["op"], "tryouts_list");
        assert_eq!(req["args"], json!({}));
        Json(json!({
            "value": {
                "waiting": [
                    { "key": "a@2026-10-28T00:00:00Z", "itemId": "a", "title": "Charts",
                      "what": "Open the charts page", "steps": ["Open it"] },
                    { "key": "b@main@sha1", "itemId": "b", "title": "Second", "what": "Look at it",
                      "steps": [], "onBranch": { "branch": "main", "sha": "sha1" } },
                ],
                "groups": { "signature": "a@2026-10-28T00:00:00Z", "at": 1000 },
            }
        }))
    }))
    .await;

    let list = Client::new(base).tryouts_list(1, Some("tok")).await.unwrap();
    assert_eq!(list.waiting.len(), 2);
    assert_eq!(list.waiting[0].steps, vec!["Open it".to_string()]);
    assert!(list.waiting[0].on_branch.is_none());
    assert_eq!(
        list.waiting[1].on_branch,
        Some(OnBranch {
            branch: "main".to_string(),
            sha: "sha1".to_string(),
        })
    );
    let groups = list.groups.unwrap();
    assert_eq!(groups.signature, "a@2026-10-28T00:00:00Z");
    assert_eq!(groups.at, 1000);
}

#[tokio::test]
async fn tryouts_list_reads_no_groups_as_none() {
    let base = fake_store(post(|| async { Json(json!({ "value": { "waiting": [] } })) })).await;

    let list = Client::new(base).tryouts_list(1, Some("tok")).await.unwrap();
    assert!(list.waiting.is_empty());
    assert!(list.groups.is_none());
}

#[tokio::test]
async fn tryout_result_sends_the_key_outcome_and_notes() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["op"], "tryout_result");
        assert_eq!(req["args"]["key"], "a@2026-10-28T00:00:00Z");
        assert_eq!(req["args"]["result"], "problem");
        assert_eq!(req["args"]["notes"], "The chart didn't load.");
        Json(json!({}))
    }))
    .await;

    Client::new(base)
        .tryout_result(
            1,
            Some("tok"),
            "a@2026-10-28T00:00:00Z",
            TryoutOutcome::Problem,
            Some("The chart didn't load."),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn release_playtests_sends_its_op_with_an_empty_body() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["op"], "release_playtests");
        assert_eq!(req["args"], json!({}));
        Json(json!({}))
    }))
    .await;

    Client::new(base).release_playtests(1, Some("tok")).await.unwrap();
}

#[tokio::test]
async fn release_sends_the_item_id_and_its_lease_token() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["op"], "release");
        assert_eq!(req["args"], json!({ "id": "a", "token": "lease-1" }));
        Json(json!({}))
    }))
    .await;

    Client::new(base).release(1, Some("tok"), "a", "lease-1").await.unwrap();
}

#[tokio::test]
async fn report_sends_the_item_id_its_lease_token_and_the_note() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["op"], "report");
        assert_eq!(
            req["args"],
            json!({ "id": "a", "token": "lease-1", "note": "a computer's own failure" })
        );
        Json(json!({}))
    }))
    .await;

    Client::new(base)
        .report(1, Some("tok"), "a", "lease-1", "a computer's own failure")
        .await
        .unwrap();
}

#[tokio::test]
async fn park_sends_the_item_id_its_lease_token_and_what_it_waits_for() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["op"], "park");
        assert_eq!(req["args"], json!({ "id": "a", "token": "lease-1", "for": "answer" }));
        Json(json!({}))
    }))
    .await;

    Client::new(base)
        .park(1, Some("tok"), "a", "lease-1", "answer")
        .await
        .unwrap();
}

#[tokio::test]
async fn release_keeps_the_stores_refusal_code() {
    let base = fake_store(post(|| async {
        (
            axum::http::StatusCode::CONFLICT,
            Json(json!({ "error": "stale_lease", "message": "gone" })),
        )
    }))
    .await;

    let err = Client::new(base).release(1, Some("tok"), "a", "old").await.unwrap_err();
    assert_eq!(err.code(), Some("stale_lease"));
}

#[tokio::test]
async fn reopen_sends_the_notes_and_agent_then_reads_back_the_claimed_item() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["op"], "reopen");
        assert_eq!(req["args"]["id"], "a");
        assert_eq!(req["args"]["notes"], "The chart didn't load.");
        assert_eq!(req["args"]["by"], "jcn");
        assert_eq!(req["args"]["what"], "Open the charts page");
        assert_eq!(req["args"]["steps"][0], "Open it");
        assert_eq!(req["args"]["agent"]["machine"], "box-1");
        Json(json!({
            "value": {
                "reopened": true,
                "item": { "id": "a", "title": "First", "status": "todo", "rank": 0 },
                "token": "lease-1",
            }
        }))
    }))
    .await;

    let agent = test_agent();
    let req = ReopenRequest {
        by: Some("jcn"),
        what: Some("Open the charts page"),
        steps: Some(&["Open it".to_string()]),
        ..reopen_request()
    };
    let answer = Client::new(base).reopen(1, Some("tok"), &req, &agent).await.unwrap();
    match answer {
        ReopenAnswer::Reopened { item, token } => {
            assert_eq!(item.id, "a");
            assert_eq!(token, "lease-1");
        }
        other => panic!("expected it reopened: {other:?}"),
    }
}

#[tokio::test]
async fn reopen_leaves_out_by_what_and_steps_when_there_are_none() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        let args = req["args"].as_object().unwrap();
        assert!(args.get("by").is_none());
        assert!(args.get("what").is_none());
        assert!(args.get("steps").is_none());
        Json(json!({ "value": { "reopened": false } }))
    }))
    .await;

    let agent = test_agent();
    let req = reopen_request();
    Client::new(base).reopen(1, None, &req, &agent).await.unwrap();
}

#[tokio::test]
async fn reopen_sends_the_tryouts_key_title_and_change_so_the_store_can_make_the_fix() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["args"]["key"], "a@2026-11-17T10:00:00Z");
        assert_eq!(req["args"]["title"], "First");
        assert_eq!(req["args"]["prUrl"], "https://github.com/o/p/pull/9");
        Json(json!({ "value": { "reopened": false, "status": "building", "fix": "queued" } }))
    }))
    .await;
    let req = ReopenRequest {
        key: Some("a@2026-11-17T10:00:00Z"),
        title: Some("First"),
        pr_url: Some("https://github.com/o/p/pull/9"),
        ..reopen_request()
    };
    let answer = Client::new(base)
        .reopen(1, Some("tok"), &req, &test_agent())
        .await
        .unwrap();
    assert_eq!(answer, ReopenAnswer::Fix(FixMade::Queued));
}

#[tokio::test]
async fn reopen_reads_each_fix_the_store_made_and_a_store_that_made_none_is_kept() {
    for (said, want) in [
        ("queued", ReopenAnswer::Fix(FixMade::Queued)),
        ("open", ReopenAnswer::Fix(FixMade::Open)),
        ("taken", ReopenAnswer::Fix(FixMade::Taken)),
        ("what", ReopenAnswer::Kept),
    ] {
        let base = fake_store(post(move || async move {
            Json(json!({ "value": { "reopened": false, "fix": said } }))
        }))
        .await;
        let answer = Client::new(base)
            .reopen(1, None, &reopen_request(), &test_agent())
            .await
            .unwrap();
        assert_eq!(answer, want, "{said}");
    }
}

#[tokio::test]
async fn reopen_is_kept_when_the_store_declines_it() {
    let base = fake_store(post(|| async { Json(json!({ "value": { "reopened": false } })) })).await;

    let agent = test_agent();
    let req = reopen_request();
    let answer = Client::new(base).reopen(1, Some("tok"), &req, &agent).await.unwrap();
    assert_eq!(answer, ReopenAnswer::Kept);
}

#[tokio::test]
async fn lock_sends_the_name_and_take_and_reads_who_holds_it() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["op"], "chore_lock");
        assert_eq!(req["args"]["name"], "tryout-groups");
        assert_eq!(req["args"]["take"], true);
        Json(json!({ "value": { "held": true, "by": "box-1" } }))
    }))
    .await;

    let answer = Client::new(base)
        .lock(1, Some("tok"), "tryout-groups", true)
        .await
        .unwrap();
    assert_eq!(
        answer,
        LockAnswer {
            held: true,
            by: Some("box-1".to_string())
        }
    );
}

#[tokio::test]
async fn lock_dropping_sends_take_false_and_reads_a_lock_held_by_no_one() {
    let base = fake_store(post(|Json(req): Json<Value>| async move {
        assert_eq!(req["args"]["take"], false);
        Json(json!({ "value": { "held": false } }))
    }))
    .await;

    let answer = Client::new(base)
        .lock(1, Some("tok"), "tryout-groups", false)
        .await
        .unwrap();
    assert_eq!(answer, LockAnswer { held: false, by: None });
}

#[tokio::test]
async fn a_refusal_is_a_bad_answer_with_its_status_and_message() {
    let base = fake_store(post(|| async {
        (
            axum::http::StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "message": "No access to this repo." })),
        )
    }))
    .await;

    let err = Client::new(base).list(1, Some("tok")).await.unwrap_err();
    match err {
        BacklogError::BadAnswer { status, code, message } => {
            assert_eq!(status, 403);
            assert_eq!(code.as_deref(), Some("forbidden"));
            assert_eq!(message, "No access to this repo.");
        }
        other => panic!("expected BadAnswer, got {other:?}"),
    }
}

#[tokio::test]
async fn a_success_status_with_no_value_is_a_bad_answer_not_an_empty_list() {
    let base = fake_store(post(|| async { Json(json!({})) })).await;

    let err = Client::new(base).list(1, None).await.unwrap_err();
    assert!(
        matches!(err, BacklogError::BadAnswer { status: 200, .. }),
        "expected BadAnswer, got {err:?}"
    );
}

#[tokio::test]
async fn items_that_dont_parse_are_a_bad_answer() {
    let base = fake_store(post(|| async { Json(json!({ "value": [{ "id": "a" }] })) })).await;

    let err = Client::new(base).list(1, None).await.unwrap_err();
    assert!(
        matches!(err, BacklogError::BadAnswer { status: 200, .. }),
        "expected BadAnswer, got {err:?}"
    );
}

fn file_store() -> (tempfile::TempDir, Arc<dyn TokenStore>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::link::FileStore::new(
        dir.path().join("credentials.json"),
        "retaskable",
    ));
    (dir, store)
}

/// Starts a fake store answering the device flow on `/v1/device/code` and `/v1/device/token`, and gives
/// its base URL.
async fn fake_device_store(code: Value, tokens: Vec<Value>) -> String {
    use std::sync::Mutex as StdMutex;
    struct Fake {
        code: Value,
        tokens: StdMutex<std::collections::VecDeque<Value>>,
    }
    let fake = Arc::new(Fake {
        code,
        tokens: StdMutex::new(tokens.into()),
    });
    async fn code_route(axum::extract::State(f): axum::extract::State<Arc<Fake>>) -> Json<Value> {
        Json(f.code.clone())
    }
    async fn token_route(axum::extract::State(f): axum::extract::State<Arc<Fake>>) -> Json<Value> {
        Json(f.tokens.lock().unwrap().pop_front().expect("an answer for /token"))
    }
    let app = Router::new()
        .route("/v1/device/code", post(code_route))
        .route("/v1/device/token", post(token_route))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// The flag is process-wide, so every test that sets, reads or relies on it takes this lock.
static FLAG: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn auto_link_starts_the_device_flow_against_v1_device_and_stores_the_refresh_token() {
    let _flag = FLAG.lock().await;
    set_unlinked_for_test(false);
    let base = fake_device_store(
        json!({ "device_code": "dc", "user_code": "WXYZ-2345", "verification_uri": "https://x/link",
                "verification_uri_complete": "https://x/link?code=WXYZ-2345", "interval": 1, "expires_in": 900 }),
        // As the store answers it: the id is a string (`backlog/src/devices.ts`).
        vec![json!({ "refresh_token": "r1", "agent_id": "9" })],
    )
    .await;
    let env = Env::from_pairs([("RETASKABLE_BACKLOG_URL", base.clone())]);
    let (_dir, store) = file_store();
    let mut shown = None;
    let id = auto_link(store.clone(), reqwest::Client::new(), &env, "9.9.9", |c| {
        shown = Some(c.clone())
    })
    .await
    .unwrap();
    assert_eq!(id, Some(9));
    assert_eq!(shown.unwrap().user_code, "WXYZ-2345");
    assert_eq!(store.get(&base).unwrap().as_deref(), Some("r1"));
    assert!(!unlinked_on_site(), "an approved link clears the flag");
}

fn set_unlinked_for_test(on: bool) {
    UNLINKED_ON_SITE.store(on, Ordering::SeqCst);
}

#[tokio::test]
async fn invalid_grant_to_a_call_with_a_token_sets_the_flag_and_still_errors() {
    let _flag = FLAG.lock().await;
    set_unlinked_for_test(false);
    let (base, _) = store(401, json!({ "error": "invalid_grant" })).await;
    let err = Client::new(base).list(1, Some("tok")).await.unwrap_err();
    assert_eq!(err.code(), Some("invalid_grant"));
    assert!(matches!(err, BacklogError::BadAnswer { status: 401, .. }));
    assert!(unlinked_on_site());
    clear_unlinked_on_site();
    assert!(!unlinked_on_site());
}

#[tokio::test]
async fn another_error_code_or_no_token_leaves_the_flag_alone() {
    let _flag = FLAG.lock().await;
    set_unlinked_for_test(false);
    let (base, _) = store(401, json!({ "error": "unauthorized" })).await;
    Client::new(base).list(1, Some("tok")).await.unwrap_err();
    assert!(!unlinked_on_site());
    let (base, _) = store(401, json!({ "error": "invalid_grant" })).await;
    Client::new(base).list(1, None).await.unwrap_err();
    assert!(!unlinked_on_site());
}

#[tokio::test]
async fn auto_link_does_not_start_the_flow_while_unlinked_on_site() {
    let _flag = FLAG.lock().await;
    // An address nothing listens on: a request to /v1/device would fail, proving none was sent.
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let env = Env::from_pairs([("RETASKABLE_BACKLOG_URL", format!("http://{addr}"))]);
    let (_dir, store) = file_store();
    set_unlinked_for_test(true);
    let id = auto_link(store, reqwest::Client::new(), &env, "9.9.9", |_| {
        panic!("no code expected")
    })
    .await
    .unwrap();
    set_unlinked_for_test(false);
    assert_eq!(id, None);
}

#[tokio::test]
async fn auto_link_does_nothing_when_already_linked() {
    // An address nothing listens on: a request here would fail, proving none was sent.
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let base = format!("http://{addr}");
    let env = Env::from_pairs([("RETASKABLE_BACKLOG_URL", base.clone())]);
    let (_dir, store) = file_store();
    store.set(&base, "already-linked").unwrap();
    let id = auto_link(store, reqwest::Client::new(), &env, "9.9.9", |_| {
        panic!("no code expected")
    })
    .await
    .unwrap();
    assert_eq!(id, None);
}

#[tokio::test]
async fn auto_link_does_nothing_for_a_bad_backlog_url() {
    let env = Env::from_pairs([("RETASKABLE_BACKLOG_URL", "not a url")]);
    let (_dir, store) = file_store();
    let id = auto_link(store, reqwest::Client::new(), &env, "9.9.9", |_| {
        panic!("no code expected")
    })
    .await
    .unwrap();
    assert_eq!(id, None);
}

#[test]
fn an_item_parses_with_and_without_a_size() {
    let base = json!({"id": "a", "title": "A", "status": "todo", "rank": 1});
    let none: Item = serde_json::from_value(base.clone()).unwrap();
    assert_eq!(none.size, None);
    let mut with = base;
    with["size"] = json!("XL");
    assert_eq!(
        serde_json::from_value::<Item>(with).unwrap().size.as_deref(),
        Some("XL")
    );
}

#[test]
fn an_error_carries_the_stores_code_only_when_it_refused_with_one() {
    let refused = |code: Option<&str>| BacklogError::BadAnswer {
        status: 409,
        code: code.map(str::to_string),
        message: "no".into(),
    };
    assert_eq!(refused(Some("not_found")).code(), Some("not_found"));
    assert_eq!(refused(None).code(), None);
    assert_eq!(BacklogError::Unreachable("down".into()).code(), None);
}

#[test]
fn only_a_refusal_with_a_code_below_500_and_not_401_is_final() {
    let bad = |status: u16, code: Option<&str>| BacklogError::BadAnswer {
        status,
        code: code.map(str::to_string),
        message: "m".into(),
    };
    assert!(bad(409, Some("stale_lease")).is_refusal());
    assert!(bad(400, Some("bad_request")).is_refusal());
    // An unlinked computer, a failing store, an unreadable answer and an unreachable store are all sent again.
    assert!(!bad(401, Some("unauthorized")).is_refusal());
    assert!(!bad(500, Some("boom")).is_refusal());
    assert!(!bad(503, Some("boom")).is_refusal());
    assert!(!bad(400, None).is_refusal());
    assert!(!BacklogError::Unreachable("down".into()).is_refusal());
}

#[test]
fn errors_read_as_what_went_wrong() {
    assert_eq!(
        BacklogError::Unreachable("timed out".into()).to_string(),
        "couldn't reach the backlog store: timed out"
    );
    let bad = BacklogError::BadAnswer {
        status: 404,
        code: Some("not_found".into()),
        message: "no such item".into(),
    };
    assert_eq!(bad.to_string(), "the backlog store answered 404: no such item");
}

#[tokio::test]
async fn claim_next_sends_the_week_when_there_is_one_and_reads_a_pass_over() {
    let (base, seen) = store(
        200,
        json!({ "value": { "passed": { "to": "box-2", "retryMs": 60000 } } }),
    )
    .await;
    let agent = ClaimNextAgent {
        week: Some(week::WeekUse {
            used: 0.4,
            resets_at: 5,
        }),
        ..test_agent()
    };
    let answer = Client::new(base).claim_next(1, Some("tok"), &agent).await.unwrap();
    assert_eq!(
        answer,
        ClaimNextAnswer::Passed(week::Passed {
            to: "box-2".into(),
            retry_ms: 60_000
        })
    );
    assert_eq!(
        seen.lock().unwrap()[0]["args"]["agent"]["week"],
        json!({ "used": 0.4, "resetsAt": 5 })
    );
    let (base, seen) = store(200, json!({ "value": null })).await;
    Client::new(base)
        .claim_next(1, Some("tok"), &test_agent())
        .await
        .unwrap();
    assert!(seen.lock().unwrap()[0]["args"]["agent"].get("week").is_none());
}

#[test]
fn an_items_branches_are_its_own_and_each_pieces_when_it_has_one() {
    let item: Item = serde_json::from_value(serde_json::json!({
        "id": "a", "title": "A", "status": "building", "rank": 1, "branch": "retaskable/a",
        "pieces": [{ "title": "One", "branch": "retaskable/a-1" }, { "title": "Two", "branch": null }, { "title": "Three" }]
    }))
    .unwrap();
    assert_eq!(item.branches().collect::<Vec<_>>(), ["retaskable/a", "retaskable/a-1"]);
    let plain: Item =
        serde_json::from_value(serde_json::json!({ "id": "b", "title": "B", "status": "todo", "rank": 2 })).unwrap();
    assert_eq!(plain.branches().count(), 0);
}

#[test]
fn only_a_coded_answer_below_500_is_a_refusal_the_call_is_dropped_for() {
    let bad = |status, code: Option<&str>| BacklogError::BadAnswer {
        status,
        code: code.map(String::from),
        message: "m".into(),
    };
    assert!(bad(409, Some("stale_lease")).is_refusal());
    assert!(
        !bad(500, Some("internal")).is_refusal(),
        "a 5xx is the store being down"
    );
    assert!(!bad(502, None).is_refusal());
    assert!(
        !bad(401, Some("unauthorized")).is_refusal(),
        "unlinked: the result waits for the link"
    );
    assert!(!BacklogError::Unreachable("down".into()).is_refusal());
}

#[test]
fn a_failure_reads_in_plain_words_on_the_page_and_exactly_in_the_log() {
    let stale = BacklogError::BadAnswer {
        status: 409,
        code: Some("stale_lease".into()),
        message: "draft-1 isn't held with that token".into(),
    };
    assert!(stale.plain().starts_with("Another computer took over"));
    assert!(stale.to_string().contains("isn't held with that token"));
    assert!(
        BacklogError::Unreachable("timeout".into())
            .plain()
            .starts_with("Can't reach the shared backlog")
    );
    let refused = BacklogError::BadAnswer {
        status: 401,
        code: None,
        message: "no".into(),
    };
    assert!(refused.plain().contains("link this computer again"));
    let odd = BacklogError::BadAnswer {
        status: 400,
        code: Some("bad_request".into()),
        message: "words".into(),
    };
    assert_eq!(odd.plain(), odd.to_string());
}

#[tokio::test]
async fn draft_details_get_is_empty_at_version_0_when_the_store_holds_none() {
    let (base, seen) = store(200, json!({ "value": null })).await;
    let record = Client::new(base).draft_details_get(1, Some("tok"), "d1").await.unwrap();
    assert_eq!(record, draft_details::DraftDetailsRecord::default());
    assert_eq!(record.version, 0);
    let sent = seen.lock().unwrap();
    assert_eq!(sent[0]["op"], "draft_details_get");
    assert_eq!(sent[0]["args"], json!({ "id": "d1" }));
}

#[tokio::test]
async fn draft_details_get_reads_the_version_and_fields() {
    let (base, _) = store(
        200,
        json!({ "value": { "version": 4, "details": { "request": "Add a snooze button" } } }),
    )
    .await;
    let record = Client::new(base).draft_details_get(1, Some("tok"), "d1").await.unwrap();
    assert_eq!(record.version, 4);
    assert_eq!(record.details["request"], "Add a snooze button");
}

#[tokio::test]
async fn draft_details_get_refuses_an_answer_that_is_not_a_record() {
    let (base, _) = store(200, json!({ "value": { "version": "four" } })).await;
    let err = Client::new(base)
        .draft_details_get(1, Some("tok"), "d1")
        .await
        .unwrap_err();
    match err {
        BacklogError::BadAnswer { status, code, message } => {
            assert_eq!(status, 200);
            assert_eq!(code, None);
            assert!(message.contains("draft's details"));
        }
        other => panic!("expected BadAnswer, got {other:?}"),
    }
}

#[tokio::test]
async fn draft_details_report_sends_the_patch_over_the_version_read() {
    let (base, seen) = store(
        200,
        json!({ "value": { "version": 8, "details": { "files": "a.rs" } } }),
    )
    .await;
    let mut patch = serde_json::Map::new();
    patch.insert("files".into(), json!("a.rs"));
    patch.insert("questions".into(), Value::Null);
    let record = Client::new(base)
        .draft_details_report(1, Some("tok"), ("d1", "lease-1"), 7, &patch)
        .await
        .unwrap();
    assert_eq!(record.version, 8);
    let sent = seen.lock().unwrap();
    assert_eq!(sent[0]["op"], "draft_details_report");
    assert_eq!(
        sent[0]["args"],
        json!({ "id": "d1", "token": "lease-1", "baseVersion": 7, "patch": { "files": "a.rs", "questions": null } })
    );
}

#[tokio::test]
async fn draft_details_report_with_no_answer_takes_the_patch_as_the_next_version() {
    let (base, _) = store(200, json!({ "value": null })).await;
    let mut patch = serde_json::Map::new();
    patch.insert("request".into(), json!("Snooze"));
    let record = Client::new(base)
        .draft_details_report(1, Some("tok"), ("d1", "lease-1"), 7, &patch)
        .await
        .unwrap();
    assert_eq!(record.version, 8);
    assert_eq!(record.details, patch);
}

#[tokio::test]
async fn draft_details_report_surfaces_a_conflict_code() {
    let (base, _) = store(409, json!({ "error": "conflict", "message": "changed" })).await;
    let err = Client::new(base)
        .draft_details_report(1, Some("tok"), ("d1", "lease-1"), 7, &serde_json::Map::new())
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("conflict"));
}

#[tokio::test]
async fn tryout_taken_sends_the_key_and_machine_and_reads_a_taken_problem() {
    let (base, seen) = store(
        200,
        json!({ "value": { "taken": true, "itemId": "i9", "title": "Chart blank", "steps": ["Open it", "Look"],
                           "prUrl": "https://example.test/pr/1", "by": "Sam" } }),
    )
    .await;
    let taken = Client::new(base)
        .tryout_taken(1, Some("tok"), "k1", "box-1")
        .await
        .unwrap();
    assert!(taken.taken);
    assert_eq!(taken.item_id.as_deref(), Some("i9"));
    assert_eq!(taken.steps, vec!["Open it".to_string(), "Look".to_string()]);
    assert_eq!(taken.pr_url.as_deref(), Some("https://example.test/pr/1"));
    assert_eq!(taken.by.as_deref(), Some("Sam"));
    assert_eq!(taken.what, None);
    assert_eq!(taken.merged_at, None);
    let sent = seen.lock().unwrap();
    assert_eq!(sent[0]["op"], "tryout_taken");
    assert_eq!(sent[0]["args"], json!({ "key": "k1", "machine": "box-1" }));
}

#[tokio::test]
async fn tryout_taken_false_leaves_every_other_field_empty() {
    let (base, _) = store(200, json!({ "value": { "taken": false } })).await;
    let taken = Client::new(base).tryout_taken(1, None, "k1", "box-1").await.unwrap();
    assert!(!taken.taken);
    assert!(taken.item_id.is_none() && taken.title.is_none() && taken.steps.is_empty());
}
