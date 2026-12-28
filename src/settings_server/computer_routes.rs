//! **This computer** on the settings page (agent-settings.md section 4.8): Start at login and Keep this computer awake, and
//! where the log is. They were the tray's **More** menu; they are settings of this computer, so they are changed here, by a
//! settings change (`POST /api/computer`) and not a command: the session, its CSRF token, the Origin and Host (the envelope)
//! and, like the Link buttons, this computer only. A GET needs only the session.
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use super::SettingsServer;
use crate::keep_awake::KeepAwake;
use crate::page_host::{bad_request, csrf_ok, internal_error, json_error, unauthorized};
use crate::tray::agent::Login;

/// What this computer can do that the page shows: each is `None` where this build or OS has no way to.
pub struct Computer {
    /// Start at login (a release build's).
    pub login: Option<Arc<dyn Login>>,
    /// Keep this computer awake, where the OS has a way to hold it.
    pub keep_awake: Option<Arc<KeepAwake>>,
    /// The log file, in a release build.
    pub log_file: Option<PathBuf>,
    /// "Start with Windows" instead of "Start at login".
    pub windows: bool,
}

impl Computer {
    fn json(&self) -> Value {
        json!({
            "startAtLogin": self.login.as_ref().map(|l| l.is_on()),
            "startAtLoginLabel": if self.windows { "Start with Windows" } else { "Start at login" },
            "keepAwake": self.keep_awake.as_ref().map(|k| {
                k.tick();
                k.is_on()
            }),
            "logFile": self.log_file.as_ref().map(|f| f.to_string_lossy().into_owned()),
        })
    }
}

fn computer(settings: &SettingsServer) -> Result<Arc<Computer>, Box<Response>> {
    settings.computer.get().cloned().ok_or_else(|| {
        Box::new(internal_error(
            "This agent can't change its computer's settings from the page.",
        ))
    })
}

/// `GET /api/computer`: Start at login, Keep awake (each `null` where there is no way to) and the log's path.
pub(super) async fn get_computer(State(settings): State<Arc<SettingsServer>>, headers: HeaderMap) -> Response {
    if settings.authenticate(&headers).is_none() {
        return unauthorized("Sign in first.");
    }
    // With no desktop (a server, Docker) there is nothing to switch: every one is `null`, and the page hides the card.
    let none =
        || json!({ "startAtLogin": null, "startAtLoginLabel": "Start at login", "keepAwake": null, "logFile": null });
    Json(settings.computer.get().map_or_else(none, |c| c.json())).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ComputerBody {
    start_at_login: Option<bool>,
    keep_awake: Option<bool>,
}

/// `POST /api/computer` `{ startAtLogin?, keepAwake? }`: turns either on or off, and answers as the GET does.
pub(super) async fn post_computer(
    State(settings): State<Arc<SettingsServer>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Some(session) = settings.authenticate(&headers) else {
        return unauthorized("Sign in first.");
    };
    if !csrf_ok(&headers, &session.csrf) {
        return unauthorized("Missing or wrong CSRF token.");
    }
    if !settings.is_this_computer(peer.ip(), &headers) {
        return json_error(StatusCode::FORBIDDEN, "This is changed only on this computer.");
    }
    let c = match computer(&settings) {
        Ok(c) => c,
        Err(r) => return *r,
    };
    let Ok(ComputerBody {
        start_at_login,
        keep_awake,
    }) = serde_json::from_slice(&body)
    else {
        return bad_request("No JSON body with startAtLogin or keepAwake true or false.");
    };
    if let Some(on) = start_at_login {
        let Some(login) = &c.login else {
            return bad_request("This build can't start at login from here.");
        };
        if let Err(e) = login.set(on) {
            return internal_error(&format!("Couldn't change it: {e:#}"));
        }
    }
    if let Some(on) = keep_awake {
        let Some(k) = &c.keep_awake else {
            return bad_request("This computer has no way to be held awake.");
        };
        if let Err(e) = k.set(on) {
            return internal_error(&format!("Couldn't change it: {e:#}"));
        }
    }
    Json(c.json()).into_response()
}
