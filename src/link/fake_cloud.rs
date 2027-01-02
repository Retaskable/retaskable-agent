//! A fake cloud for tests that link through the settings page: both device endpoints (`/api/device` and `/v1/device`),
//! a code that waits until the test approves, denies or expires it, and every body it was sent. Real HTTP on loopback,
//! so no test waits on a fixed sleep: a test waits on what it is watching changing.
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header::AUTHORIZATION};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};

/// The device code and refresh token it hands out: a test checks they are never in what the page is sent.
pub const DEVICE_CODE: &str = "DEVICE-SECRET-1";
pub const REFRESH: &str = "REFRESH-SECRET-1";
pub const USER_CODE: &str = "ABCD-1234";
/// What `/mint` hands out, when it's supported and asked with a bearer token this fake accepts.
pub const MINTED_REFRESH: &str = "MINTED-REFRESH-1";

#[derive(Default)]
pub struct FakeCloud {
    base: Mutex<String>,
    /// What `/token` answers for the device code; `None` is "authorization_pending".
    answer: Mutex<Option<(StatusCode, Value)>>,
    /// Every body POSTed to `/code`.
    pub codes: Mutex<Vec<Value>>,
    /// Whether `/mint` exists at all here: `false` is an older site or store, which answers 404 (program_link.rs
    /// `try_mint`'s fallback).
    mint_supported: Mutex<bool>,
    /// The bearer token every `/mint` call carried, to check it's the root's own access token, never a refresh
    /// token or nothing.
    pub mint_bearers: Mutex<Vec<String>>,
    /// Every body POSTed to `/mint`, to check the role asked for.
    pub mints: Mutex<Vec<Value>>,
}

impl FakeCloud {
    /// The person approves the code.
    pub fn approve(&self) {
        let ok = json!({ "refresh_token": REFRESH, "agent_id": 7 });
        *self.answer.lock().unwrap() = Some((StatusCode::OK, ok));
    }

    /// The store answers the poll with `error` (`access_denied`, `expired_token`).
    pub fn refuse(&self, error: &str) {
        *self.answer.lock().unwrap() = Some((StatusCode::BAD_REQUEST, json!({ "error": error })));
    }

    /// How many codes were asked for.
    pub fn asked(&self) -> usize {
        self.codes.lock().unwrap().len()
    }

    pub fn base(&self) -> String {
        self.base.lock().unwrap().clone()
    }

    /// This fake's `/mint` answers a minted sibling's tokens, as a site or store built with it would.
    pub fn support_mint(&self) {
        *self.mint_supported.lock().unwrap() = true;
    }

    /// How many times `/mint` was asked.
    pub fn minted(&self) -> usize {
        self.mints.lock().unwrap().len()
    }
}

async fn code(State(f): State<Arc<FakeCloud>>, Json(body): Json<Value>) -> Json<Value> {
    f.codes.lock().unwrap().push(body);
    let base = f.base();
    Json(json!({
        "device_code": DEVICE_CODE,
        "user_code": USER_CODE,
        "verification_uri": format!("{base}/link"),
        "verification_uri_complete": format!("{base}/link?code={USER_CODE}"),
        "interval": 1,
        "expires_in": 600,
    }))
}

async fn token(State(f): State<Arc<FakeCloud>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    if body["grant_type"] == "refresh_token" {
        let ok = body["refresh_token"] == REFRESH;
        return match ok {
            true => (
                StatusCode::OK,
                Json(json!({ "access_token": "ACCESS-1", "refresh_token": REFRESH, "expires_in": 3600 })),
            ),
            false => (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_grant" }))),
        };
    }
    let (status, json) = f
        .answer
        .lock()
        .unwrap()
        .clone()
        .unwrap_or((StatusCode::BAD_REQUEST, json!({ "error": "authorization_pending" })));
    (status, Json(json))
}

/// `POST /api/device/mint` or `/v1/device/mint` (program_link.rs `try_mint`): a root agent's own access token, and
/// the role asked for (absent at the cloud, which mints only the Chat Agent). 404 until [`FakeCloud::support_mint`].
async fn mint(
    State(f): State<Arc<FakeCloud>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let bearer = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    f.mint_bearers.lock().unwrap().push(bearer);
    f.mints.lock().unwrap().push(body);
    if !*f.mint_supported.lock().unwrap() {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" })));
    }
    (
        StatusCode::OK,
        Json(json!({
            "access_token": "MINTED-ACCESS-1",
            "token_type": "Bearer",
            "expires_in": 900,
            "refresh_token": MINTED_REFRESH,
            "agent_id": 42,
        })),
    )
}

/// Starts one on a free loopback port.
pub async fn spawn() -> Arc<FakeCloud> {
    let fake = Arc::new(FakeCloud::default());
    let app = Router::new()
        .route("/api/device/code", post(code))
        .route("/api/device/token", post(token))
        .route("/api/device/mint", post(mint))
        .route("/v1/device/code", post(code))
        .route("/v1/device/token", post(token))
        .route("/v1/device/mint", post(mint))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *fake.base.lock().unwrap() = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    fake
}
