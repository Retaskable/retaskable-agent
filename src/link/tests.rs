use std::collections::VecDeque;
use std::sync::Mutex as StdMutex;

use axum::{Json, Router, extract::State, http::StatusCode, routing::post};

use super::*;
use crate::config::ConfigFile;

/// A fake cloud's device endpoints: each POST to `/token` takes the next answer, and every body is kept.
#[derive(Default)]
struct Fake {
    code: StdMutex<Option<(StatusCode, Value)>>,
    token: StdMutex<VecDeque<(StatusCode, Value)>>,
    bodies: StdMutex<Vec<Value>>,
}

async fn serve(fake: Arc<Fake>) -> String {
    async fn code(State(f): State<Arc<Fake>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
        f.bodies.lock().unwrap().push(body);
        let (status, json) = f.code.lock().unwrap().clone().unwrap();
        (status, Json(json))
    }
    async fn token(State(f): State<Arc<Fake>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
        f.bodies.lock().unwrap().push(body);
        let (status, json) = f.token.lock().unwrap().pop_front().expect("an answer for /token");
        (status, Json(json))
    }
    let app = Router::new()
        .route("/api/device/code", post(code))
        .route("/api/device/token", post(token))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn store() -> (tempfile::TempDir, Arc<dyn TokenStore>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FileStore::new(dir.path().join("credentials.json"), "retaskable"));
    (dir, store)
}

fn link(store: &dyn TokenStore) -> Link<'_> {
    Link {
        http: reqwest::Client::new(),
        store,
        machine: json!({ "machine": "pc", "os": "Windows", "agentVersion": "0.1.0" }),
        target: CLOUD_TARGET,
        second: Duration::from_millis(1),
    }
}

fn pending(error: &str) -> (StatusCode, Value) {
    (StatusCode::BAD_REQUEST, json!({ "error": error }))
}

#[tokio::test]
async fn a_link_shows_its_code_polls_until_approved_and_keeps_the_refresh_token() {
    let fake = Arc::new(Fake::default());
    *fake.code.lock().unwrap() = Some((
        StatusCode::OK,
        json!({ "device_code": "dc", "user_code": "WXYZ-2345", "verification_uri": "https://x/link",
                "verification_uri_complete": "https://x/link?code=WXYZ-2345", "interval": 1, "expires_in": 900 }),
    ));
    fake.token.lock().unwrap().extend([
        pending("authorization_pending"),
        pending("slow_down"),
        (StatusCode::OK, json!({ "refresh_token": "r1", "agent_id": 7 })),
    ]);
    let url = serve(fake.clone()).await;
    let (_dir, store) = store();
    let mut shown = None;
    let agent = link(store.as_ref())
        .run(&url, |c| shown = Some(c.clone()))
        .await
        .unwrap();
    assert_eq!(agent, 7);
    let shown = shown.unwrap();
    assert_eq!(shown.user_code, "WXYZ-2345");
    assert_eq!(shown.verification_uri_complete, "https://x/link?code=WXYZ-2345");
    assert_eq!(shown.expires_in, 900);
    assert_eq!(store.get(&url).unwrap().as_deref(), Some("r1"));
    let bodies = fake.bodies.lock().unwrap();
    assert_eq!(bodies[0]["machine"], "pc");
    assert_eq!(
        bodies[1],
        json!({ "grant_type": DEVICE_CODE_GRANT, "device_code": "dc" })
    );
    assert_eq!(bodies.len(), 4);
}

#[tokio::test]
async fn a_denied_or_expired_link_says_so() {
    for (error, says) in [
        ("access_denied", "denied"),
        ("expired_token", "expired"),
        ("weird", "Linking failed: weird"),
    ] {
        let fake = Arc::new(Fake::default());
        *fake.code.lock().unwrap() = Some((StatusCode::OK, json!({ "device_code": "dc", "interval": 1 })));
        fake.token.lock().unwrap().push_back(pending(error));
        let url = serve(fake).await;
        let (_dir, store) = store();
        let err = link(store.as_ref()).run(&url, |_| {}).await.unwrap_err();
        assert!(err.to_string().contains(says), "{err}");
        assert_eq!(store.get(&url).unwrap(), None);
    }
}

#[tokio::test]
async fn a_refused_code_and_an_unreachable_cloud_say_why() {
    let fake = Arc::new(Fake::default());
    *fake.code.lock().unwrap() = Some((
        StatusCode::TOO_MANY_REQUESTS,
        json!({ "error": "slow", "error_description": "Too many codes" }),
    ));
    let url = serve(fake).await;
    let (_dir, store) = store();
    let err = link(store.as_ref()).run(&url, |_| {}).await.unwrap_err();
    assert_eq!(err.to_string(), "Couldn't get a code: Too many codes");

    // Nothing listens on port 9 of localhost.
    let err = link(store.as_ref())
        .run("http://127.0.0.1:9", |_| {})
        .await
        .unwrap_err();
    assert!(
        err.to_string().starts_with("Couldn't reach http://127.0.0.1:9: "),
        "{err}"
    );
    assert!(
        err.to_string().ends_with("Check cloud.url or RETASKABLE_CLOUD_URL."),
        "{err}"
    );
}

fn tokens(url: &str, store: Arc<dyn TokenStore>) -> DeviceTokens {
    DeviceTokens::new(url.to_string(), CLOUD_TARGET, store, reqwest::Client::new())
}

#[tokio::test]
async fn an_unlinked_cloud_is_idle_without_asking_it() {
    let (_dir, store) = store();
    // Nothing listens here: asking would answer Unreachable, not Idle.
    assert_eq!(
        tokens("http://127.0.0.1:9", store).access_token(None).await,
        TokenAnswer::Idle
    );
}

#[tokio::test]
async fn access_tokens_are_kept_until_stale_and_each_refresh_keeps_the_rotated_token() {
    let fake = Arc::new(Fake::default());
    fake.token.lock().unwrap().extend([
        (
            StatusCode::OK,
            json!({ "access_token": "a1", "refresh_token": "r2", "expires_in": 3600 }),
        ),
        (
            StatusCode::OK,
            json!({ "access_token": "a2", "refresh_token": "r3", "expires_in": 3600 }),
        ),
    ]);
    let url = serve(fake.clone()).await;
    let (_dir, store) = store();
    store.set(&url, "r1").unwrap();
    let t = tokens(&url, store.clone());
    let token = |a: &str| TokenAnswer::Token {
        url: url.clone(),
        access_token: a.to_string(),
    };
    assert_eq!(t.access_token(None).await, token("a1"));
    assert_eq!(store.get(&url).unwrap().as_deref(), Some("r2"));
    // Kept: no second refresh.
    assert_eq!(t.access_token(None).await, token("a1"));
    // A token the caller found no good isn't handed out again.
    assert_eq!(t.access_token(Some("a1")).await, token("a2"));
    assert_eq!(store.get(&url).unwrap().as_deref(), Some("r3"));
    let bodies = fake.bodies.lock().unwrap();
    assert_eq!(
        bodies[0],
        json!({ "grant_type": "refresh_token", "refresh_token": "r1" })
    );
    assert_eq!(bodies[1]["refresh_token"], "r2");
}

#[tokio::test]
async fn a_token_about_to_expire_is_refreshed() {
    let fake = Arc::new(Fake::default());
    fake.token.lock().unwrap().extend([
        (
            StatusCode::OK,
            json!({ "access_token": "a1", "refresh_token": "r2", "expires_in": 30 }),
        ),
        (
            StatusCode::OK,
            json!({ "access_token": "a2", "refresh_token": "r3", "expires_in": 3600 }),
        ),
    ]);
    let url = serve(fake).await;
    let (_dir, store) = store();
    store.set(&url, "r1").unwrap();
    let t = tokens(&url, store);
    assert!(matches!(t.access_token(None).await, TokenAnswer::Token { access_token, .. } if access_token == "a1"));
    // Under a minute left: refreshed at once.
    assert!(matches!(t.access_token(None).await, TokenAnswer::Token { access_token, .. } if access_token == "a2"));
}

#[tokio::test]
async fn a_token_with_no_expires_in_is_still_kept_not_refreshed_every_call() {
    // The old bug: `expires_in` missing read as 0, so the token looked already past `TOKEN_MARGIN` and every call
    // refreshed it. The fallback keeps it for a real stretch instead.
    let fake = Arc::new(Fake::default());
    fake.token
        .lock()
        .unwrap()
        .push_back((StatusCode::OK, json!({ "access_token": "a1", "refresh_token": "r2" })));
    let url = serve(fake.clone()).await;
    let (_dir, store) = store();
    store.set(&url, "r1").unwrap();
    let t = tokens(&url, store);
    let token = TokenAnswer::Token {
        url: url.clone(),
        access_token: "a1".to_string(),
    };
    assert_eq!(t.access_token(None).await, token);
    // Kept: a second call with no `expires_in` reply queued would panic `Fake` if it tried to refresh again.
    assert_eq!(t.access_token(None).await, token);
}

#[tokio::test]
async fn a_string_encoded_expires_in_is_read_the_same_as_a_number() {
    let fake = Arc::new(Fake::default());
    fake.token.lock().unwrap().push_back((
        StatusCode::OK,
        json!({ "access_token": "a1", "refresh_token": "r2", "expires_in": "3600" }),
    ));
    let url = serve(fake.clone()).await;
    let (_dir, store) = store();
    store.set(&url, "r1").unwrap();
    let t = tokens(&url, store);
    let token = TokenAnswer::Token {
        url: url.clone(),
        access_token: "a1".to_string(),
    };
    assert_eq!(t.access_token(None).await, token);
    assert_eq!(t.access_token(None).await, token);
}

#[tokio::test]
async fn a_zero_or_unreadable_expires_in_falls_back_instead_of_reading_as_already_expired() {
    let fake = Arc::new(Fake::default());
    fake.token.lock().unwrap().push_back((
        StatusCode::OK,
        json!({ "access_token": "a1", "refresh_token": "r2", "expires_in": 0 }),
    ));
    let url = serve(fake.clone()).await;
    let (_dir, store) = store();
    store.set(&url, "r1").unwrap();
    let t = tokens(&url, store);
    let token = TokenAnswer::Token {
        url: url.clone(),
        access_token: "a1".to_string(),
    };
    assert_eq!(t.access_token(None).await, token);
    assert_eq!(t.access_token(None).await, token);
}

#[test]
fn expires_in_seconds_reads_a_number_or_a_numeric_string_and_falls_back_otherwise() {
    assert_eq!(expires_in_seconds(&json!({ "expires_in": 3600 })), 3600);
    assert_eq!(expires_in_seconds(&json!({ "expires_in": "3600" })), 3600);
    assert_eq!(expires_in_seconds(&json!({ "expires_in": " 900 " })), 900);
    assert_eq!(expires_in_seconds(&json!({})), FALLBACK_EXPIRES_IN);
    assert_eq!(expires_in_seconds(&json!({ "expires_in": 0 })), FALLBACK_EXPIRES_IN);
    assert_eq!(
        expires_in_seconds(&json!({ "expires_in": "not a number" })),
        FALLBACK_EXPIRES_IN
    );
    assert_eq!(expires_in_seconds(&json!({ "expires_in": null })), FALLBACK_EXPIRES_IN);
}

#[tokio::test]
async fn invalid_grant_deletes_the_stored_token_and_goes_idle() {
    let fake = Arc::new(Fake::default());
    fake.token.lock().unwrap().push_back((
        StatusCode::BAD_REQUEST,
        json!({ "error": "invalid_grant", "error_description": "unlinked" }),
    ));
    let url = serve(fake).await;
    let (_dir, store) = store();
    store.set(&url, "r1").unwrap();
    assert_eq!(tokens(&url, store.clone()).access_token(None).await, TokenAnswer::Idle);
    assert_eq!(store.get(&url).unwrap(), None);
}

#[tokio::test]
async fn another_failure_keeps_the_stored_token_and_reads_as_unreachable() {
    let fake = Arc::new(Fake::default());
    fake.token
        .lock()
        .unwrap()
        .push_back((StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "boom" })));
    let url = serve(fake).await;
    let (_dir, store) = store();
    store.set(&url, "r1").unwrap();
    assert_eq!(
        tokens(&url, store.clone()).access_token(None).await,
        TokenAnswer::Unreachable
    );
    assert_eq!(
        tokens("http://127.0.0.1:9", store.clone()).access_token(None).await,
        TokenAnswer::Idle
    );
    store.set("http://127.0.0.1:9", "r").unwrap();
    assert_eq!(
        tokens("http://127.0.0.1:9", store.clone()).access_token(None).await,
        TokenAnswer::Unreachable
    );
    assert_eq!(store.get(&url).unwrap().as_deref(), Some("r1"));
}

fn cfg(url: Option<&str>) -> ConfigFile {
    let mut cfg = ConfigFile::default();
    cfg.machine.cloud.url = url.map(String::from);
    cfg
}

#[test]
fn the_cloud_url_is_the_env_then_the_config_then_production() {
    let none = Env::empty();
    assert_eq!(cloud_url(&cfg(None), &none, None).unwrap(), "https://retaskable.com");
    assert_eq!(
        cloud_url(&cfg(Some(" https://a.example/ ")), &none, None).unwrap(),
        "https://a.example"
    );
    let env = Env::from_pairs([("RETASKABLE_CLOUD_URL", "http://localhost:8787/")]);
    assert_eq!(
        cloud_url(&cfg(Some("https://a.example")), &env, None).unwrap(),
        "http://localhost:8787"
    );
    assert!(cloud_url(&cfg(Some("ftp://a.example")), &none, None).is_err());
    assert!(cloud_url(&cfg(Some("not a url")), &none, None).is_err());
}

#[test]
fn every_environment_is_a_cloud_and_a_custom_url_is_added_last() {
    let none = Env::empty();
    let three = [
        "https://retaskable.com",
        "https://staging.retaskable.com",
        "http://localhost:8787",
    ];
    assert_eq!(cloud_urls(&cfg(None), &none, None), three);
    assert_eq!(
        cloud_urls(&cfg(Some("https://staging.retaskable.com")), &none, None),
        three
    );
    assert_eq!(cloud_urls(&cfg(Some("bad")), &none, None), three);
    assert_eq!(
        cloud_urls(&cfg(Some("https://a.example")), &none, None)[3],
        "https://a.example"
    );
    assert_eq!(environment_name("http://localhost:8787/"), "Local");
    assert_eq!(environment_name("https://a.example"), "Custom");
    assert_eq!(environment_url("staging"), Some("https://staging.retaskable.com"));
    assert_eq!(environment_url("backlog"), None);
}

fn build(environment: crate::release::Environment) -> crate::release::Build {
    crate::release::Build {
        os: "win-x64".into(),
        environment,
        version: "1.4.2".into(),
        commit: "abc1234".into(),
    }
}

#[test]
fn a_release_build_s_cloud_is_fixed_to_build_json_s_environment() {
    use crate::release::Environment;
    let none = Env::empty();
    let env = Env::from_pairs([("RETASKABLE_CLOUD_URL", "http://localhost:8787/")]);
    let staging = build(Environment::Staging);
    // Ignores cloud.url and RETASKABLE_CLOUD_URL entirely.
    assert_eq!(
        cloud_url(&cfg(Some("https://a.example")), &env, Some(&staging)).unwrap(),
        "https://staging.retaskable.com"
    );
    assert_eq!(
        cloud_urls(&cfg(Some("https://a.example")), &none, Some(&staging)),
        ["https://staging.retaskable.com"]
    );
    let production = build(Environment::Production);
    assert_eq!(
        cloud_url(&cfg(None), &none, Some(&production)).unwrap(),
        "https://retaskable.com"
    );
    assert_eq!(
        cloud_urls(&cfg(None), &none, Some(&production)),
        ["https://retaskable.com"]
    );
}

#[test]
fn the_machine_is_named_by_retaskable_machine_else_the_hostname() {
    let env = Env::from_pairs([("RETASKABLE_MACHINE", " jcnash-docker ")]);
    assert_eq!(machine_name(&env), "jcnash-docker");
    assert!(!machine_name(&Env::empty()).is_empty());
    let long = "x".repeat(150);
    let info = machine_info(&Env::from_pairs([("RETASKABLE_MACHINE", long)]), "9.9.9");
    assert_eq!(info["machine"].as_str().unwrap().len(), 100);
    assert_eq!(info["agentVersion"], "9.9.9");
}

#[test]
fn the_links_line_names_every_cloud_and_the_backlog_store_by_host() {
    let urls = ["https://staging.retaskable.com".to_string()];
    assert_eq!(
        links_line(&urls, "https://backlog.retaskable.com", |_| false),
        "Links: staging.retaskable.com not linked, backlog store backlog.retaskable.com not linked"
    );
}

#[test]
fn the_links_line_says_linked_only_for_a_stored_url() {
    let urls = [
        "https://retaskable.com".to_string(),
        "https://staging.retaskable.com".to_string(),
    ];
    let line = links_line(&urls, "https://backlog.retaskable.com", |url| {
        url == "https://staging.retaskable.com"
    });
    assert_eq!(
        line,
        "Links: retaskable.com not linked, staging.retaskable.com linked, backlog store backlog.retaskable.com not linked"
    );
}

// ---- pending links (the tray's "Link to" and "Waiting for you") ----

use pending::{BacklogWaiting, Links};

fn code_answer(user_code: &str) -> (StatusCode, Value) {
    (
        StatusCode::OK,
        json!({ "device_code": "dc", "user_code": user_code, "verification_uri": "https://x/link",
                "verification_uri_complete": format!("https://x/link?code={user_code}"), "interval": 1, "expires_in": 900 }),
    )
}

fn links(store: Arc<dyn TokenStore>) -> (Links, Arc<StdMutex<Vec<String>>>) {
    let opened = Arc::new(StdMutex::new(Vec::new()));
    let seen = opened.clone();
    let opener: pending::Opener = Arc::new(move |u| {
        seen.lock().unwrap().push(u.to_string());
        Ok(())
    });
    let machine = json!({ "machine": "pc", "os": "Windows", "agentVersion": "0.1.0" });
    (
        Links::with(store, reqwest::Client::new(), machine, opener, Duration::from_millis(1)),
        opened,
    )
}

/// Waits until `ok` holds, woken by the links' own changes.
async fn until(links: &Links, ok: impl Fn(&Links) -> bool) {
    let mut rx = links.subscribe();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ok(links) {
            rx.changed().await.unwrap();
        }
    })
    .await
    .expect("the links never reached that state");
}

#[tokio::test]
async fn starting_a_link_records_the_code_opens_the_page_and_clears_on_success() {
    let fake = Arc::new(Fake::default());
    *fake.code.lock().unwrap() = Some(code_answer("WXYZ-2345"));
    fake.token.lock().unwrap().extend([
        pending("authorization_pending"),
        (StatusCode::OK, json!({ "refresh_token": "r1", "agent_id": 7 })),
    ]);
    let url = serve(fake.clone()).await;
    let (_dir, store) = store();
    let (links, opened) = links(store.clone());
    let mut rx = links.subscribe();
    assert!(links.start(&url));
    assert!(!links.start(&url), "a second start while one waits does nothing");
    rx.changed().await.unwrap();
    until(&links, |l| {
        l.waiting(&url).is_some() || store.get(&url).unwrap().is_some()
    })
    .await;
    until(&links, |l| {
        l.waiting(&url).is_none() && store.get(&url).unwrap().is_some()
    })
    .await;
    assert_eq!(store.get(&url).unwrap().as_deref(), Some("r1"));
    assert_eq!(*opened.lock().unwrap(), ["https://x/link?code=WXYZ-2345"]);
    assert_eq!(
        fake.bodies
            .lock()
            .unwrap()
            .iter()
            .filter(|b| b["machine"] == "pc")
            .count(),
        1
    );
}

#[tokio::test]
async fn a_waiting_link_shows_its_code_and_a_second_start_starts_no_second_flow() {
    let fake = Arc::new(Fake::default());
    *fake.code.lock().unwrap() = Some(code_answer("AAAA-1111"));
    fake.token.lock().unwrap().extend([
        pending("authorization_pending"),
        pending("authorization_pending"),
        pending("authorization_pending"),
        pending("authorization_pending"),
        pending("authorization_pending"),
        pending("expired_token"),
    ]);
    let url = serve(fake.clone()).await;
    let (_dir, store) = store();
    let (links, _) = links(store);
    assert!(links.start(&url));
    until(&links, |l| l.waiting(&url).is_some()).await;
    assert_eq!(links.waiting(&url).unwrap().user_code, "AAAA-1111");
    assert!(!links.start(&url));
    until(&links, |l| l.waiting(&url).is_none()).await; // expiry clears it
    let codes = fake
        .bodies
        .lock()
        .unwrap()
        .iter()
        .filter(|b| b["machine"] == "pc")
        .count();
    assert_eq!(codes, 1);
}

#[tokio::test]
async fn two_clouds_can_wait_at_once() {
    let mut urls = Vec::new();
    for code in ["AAAA-1111", "BBBB-2222"] {
        let fake = Arc::new(Fake::default());
        *fake.code.lock().unwrap() = Some(code_answer(code));
        fake.token
            .lock()
            .unwrap()
            .extend(std::iter::repeat_with(|| pending("authorization_pending")).take(2000));
        urls.push(serve(fake).await);
    }
    let (_dir, store) = store();
    let (links, _) = links(store);
    assert!(links.start(&urls[0]) && links.start(&urls[1]));
    until(&links, |l| {
        l.waiting(&urls[0]).is_some() && l.waiting(&urls[1]).is_some()
    })
    .await;
    assert_eq!(links.waiting(&urls[0]).unwrap().user_code, "AAAA-1111");
    assert_eq!(links.waiting(&urls[1]).unwrap().user_code, "BBBB-2222");
}

#[tokio::test]
async fn an_error_clears_the_waiting_state_and_a_new_start_is_allowed() {
    let fake = Arc::new(Fake::default());
    *fake.code.lock().unwrap() = Some((StatusCode::TOO_MANY_REQUESTS, json!({ "error": "slow" })));
    let url = serve(fake).await;
    let (_dir, store) = store();
    let (links, opened) = links(store);
    assert!(links.start(&url));
    until(&links, |l| l.start_allowed(&url)).await;
    assert!(opened.lock().unwrap().is_empty());
    assert_eq!(links.waiting(&url), None);
}

#[tokio::test]
async fn the_backlogs_waiting_state_is_set_and_cleared_and_wakes_subscribers() {
    let (_dir, store) = store();
    let (links, _) = links(store);
    let mut rx = links.subscribe();
    links.set_backlog(Some(BacklogWaiting::approve("https://b/link?code=X")));
    rx.changed().await.unwrap();
    let w = links.backlog().unwrap();
    assert_eq!(
        (w.label.as_str(), w.page_url.as_str()),
        ("Approve the shared backlog", "https://b/link?code=X")
    );
    links.set_backlog(Some(BacklogWaiting::unlinked(
        "backlog.retaskable.com",
        "https://b/link",
    )));
    assert_eq!(
        links.backlog().unwrap().label,
        "Unlinked on backlog.retaskable.com: link again?"
    );
    rx.changed().await.unwrap();
    links.set_backlog(None);
    rx.changed().await.unwrap();
    assert_eq!(links.backlog(), None);
}

fn object(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

#[test]
fn text_reads_a_string_as_is_and_other_values_as_json() {
    let json = object(serde_json::json!({ "s": "hi", "n": 5, "b": true }));
    assert_eq!(text(&json, "s"), "hi");
    assert_eq!(text(&json, "n"), "5");
    assert_eq!(text(&json, "b"), "true");
}

#[test]
fn text_of_a_missing_key_is_empty() {
    assert_eq!(text(&object(serde_json::json!({})), "s"), "");
}

#[test]
fn describe_prefers_error_description_then_error_then_message() {
    let all = object(serde_json::json!({ "message": "m", "error": "e", "error_description": "d" }));
    assert_eq!(describe(&all), "d");
    let no_description = object(serde_json::json!({ "message": "m", "error": "e" }));
    assert_eq!(describe(&no_description), "e");
    assert_eq!(describe(&object(serde_json::json!({ "message": "m" }))), "m");
}

#[test]
fn describe_renders_a_non_string_field_as_json() {
    assert_eq!(
        describe(&object(serde_json::json!({ "error": { "code": 7 } }))),
        r#"{"code":7}"#
    );
}

#[test]
fn describe_skips_a_null_field_like_the_next_one_down() {
    let body = object(serde_json::json!({ "error_description": null, "error": "access_denied" }));
    assert_eq!(describe(&body), "access_denied");
    let all_null = object(serde_json::json!({ "error": null, "message": null }));
    assert_eq!(describe(&all_null), r#"{"error":null,"message":null}"#);
}

#[test]
fn describe_falls_back_to_the_whole_body() {
    assert_eq!(describe(&object(serde_json::json!({ "x": 1 }))), r#"{"x":1}"#);
}

#[test]
fn cause_is_the_innermost_error() {
    #[derive(Debug)]
    struct Wrap(&'static str, Option<Box<dyn std::error::Error + 'static>>);
    impl std::fmt::Display for Wrap {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }
    impl std::error::Error for Wrap {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1.as_deref()
        }
    }
    let inner = Wrap("connection refused", None);
    let outer = Wrap(
        "error sending request",
        Some(Box::new(Wrap("tcp connect error", Some(Box::new(inner))))),
    );
    assert_eq!(cause(&outer), "connection refused");
    assert_eq!(cause(&Wrap("alone", None)), "alone");
}

#[test]
fn strip_scheme_drops_http_and_https_only() {
    assert_eq!(strip_scheme("https://a.example"), "a.example");
    assert_eq!(strip_scheme("http://127.0.0.1:3000"), "127.0.0.1:3000");
    assert_eq!(strip_scheme("a.example"), "a.example");
}

#[test]
fn with_no_browser_set_open_url_opens_nothing_and_succeeds() {
    // Set for this test only: another test reading it would see the same, and none opens a real browser.
    unsafe { std::env::set_var("RETASKABLE_NO_BROWSER", "1") };
    assert!(open_url("https://retaskable.com/link?code=ABCD-2345").is_ok());
    unsafe { std::env::remove_var("RETASKABLE_NO_BROWSER") };
    assert!(open_url("ftp://x").is_err(), "a bad address is still refused");
}

#[test]
fn a_machine_name_is_cut_in_utf16_units_as_the_cloud_counts_it() {
    let emoji = "😀".repeat(80);
    let info = machine_info(&Env::from_pairs([("RETASKABLE_MACHINE", emoji)]), "9.9.9");
    assert_eq!(info["machine"].as_str().unwrap().encode_utf16().count(), 100);
}
