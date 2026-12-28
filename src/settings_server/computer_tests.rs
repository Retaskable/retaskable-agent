//! **This computer** over HTTP (`computer_routes.rs`, agent-settings.md section 4.8): what the card shows, a change through
//! `POST /api/computer`, and what is refused (no session, no CSRF, a body that isn't JSON, a switch this computer hasn't).
use std::sync::atomic::{AtomicBool, Ordering};

use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::test_support::*;
use super::*;
use crate::tray::agent::Login;

struct FakeLogin(AtomicBool);
impl Login for FakeLogin {
    fn is_on(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    fn set(&self, on: bool) -> anyhow::Result<()> {
        self.0.store(on, Ordering::SeqCst);
        Ok(())
    }
}

struct Rig {
    app: Router,
    cookie: String,
    csrf: String,
    login: Arc<FakeLogin>,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn new(with_computer: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let server = Arc::new(SettingsServer::new(
            data.clone(),
            4700,
            4700,
            false,
            Env::from_pairs([("HOME", "/home/x")]),
            || 1_700_000_000,
            |_: i32| {},
            test_keychain(&data),
        ));
        let login = Arc::new(FakeLogin(AtomicBool::new(false)));
        if with_computer {
            server.set_computer(Computer {
                login: Some(login.clone() as Arc<dyn Login>),
                keep_awake: None,
                log_file: Some(std::path::PathBuf::from("retaskable.log")),
                windows: false,
            });
        }
        let app = app(server.clone());
        let (cookie, csrf) = sign_in(&app, &server).await;
        Self {
            app,
            cookie,
            csrf,
            login,
            _dir: dir,
        }
    }

    async fn send(&self, req: Request<Body>) -> (StatusCode, Value) {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        (status, json_body(res).await)
    }

    async fn get(&self, cookie: Option<&str>) -> (StatusCode, Value) {
        let mut req = request("GET", "/api/computer");
        if let Some(c) = cookie {
            req = req.header("Cookie", c);
        }
        self.send(req.body(Body::empty()).unwrap()).await
    }

    async fn post(&self, csrf: Option<&str>, body: &str) -> (StatusCode, Value) {
        let mut req = request("POST", "/api/computer")
            .header("Origin", format!("http://{HOST}"))
            .header("Cookie", self.cookie.clone());
        if let Some(c) = csrf {
            req = req.header("X-CSRF-Token", c);
        }
        self.send(req.body(Body::from(body.to_string())).unwrap()).await
    }
}

#[tokio::test]
async fn the_card_shows_each_switch_this_computer_has_and_where_the_log_is() {
    let rig = Rig::new(true).await;
    let (status, body) = rig.get(Some(&rig.cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "startAtLogin": false,
            "startAtLoginLabel": "Start at login",
            "keepAwake": null,
            "logFile": "retaskable.log",
        })
    );
    assert_eq!(rig.get(None).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_tick_turns_start_at_login_on_and_off_and_the_answer_says_so() {
    let rig = Rig::new(true).await;
    let (status, body) = rig.post(Some(&rig.csrf), r#"{"startAtLogin":true}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["startAtLogin"], true);
    assert!(rig.login.is_on());
    let (_, body) = rig.post(Some(&rig.csrf), r#"{"startAtLogin":false}"#).await;
    assert_eq!(body["startAtLogin"], false);
    assert!(!rig.login.is_on());
}

#[tokio::test]
async fn a_change_needs_the_csrf_token_json_and_a_switch_this_computer_has() {
    let rig = Rig::new(true).await;
    assert_eq!(
        rig.post(None, r#"{"startAtLogin":true}"#).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        rig.post(Some("wrong"), r#"{"startAtLogin":true}"#).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert!(!rig.login.is_on(), "nothing changed");
    assert_eq!(rig.post(Some(&rig.csrf), "nope").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        rig.post(Some(&rig.csrf), r#"{"somethingElse":true}"#).await.0,
        StatusCode::BAD_REQUEST
    );
    // This computer has no way to be held awake.
    assert_eq!(
        rig.post(Some(&rig.csrf), r#"{"keepAwake":true}"#).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn an_agent_with_no_tray_has_nothing_to_switch() {
    let rig = Rig::new(false).await;
    // An error here once read as a failed sign-in, and the page never opened on a computer with no desktop.
    let (status, body) = rig.get(Some(&rig.cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["startAtLogin"].is_null() && body["keepAwake"].is_null() && body["logFile"].is_null());
    assert_eq!(
        rig.post(Some(&rig.csrf), r#"{"keepAwake":true}"#).await.0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
}
