//! **Add project** on the code agent's tab (agent-settings.md section 4.7): the person's GitHub owners and repos to
//! pick from, the projects already added, and one add at a time. An add is a settings change (it writes `config.json`
//! and starts the project paused), not a command, so the POST has the same checks as a saved setting: the session, its
//! CSRF token, the Origin and Host (the envelope) and, like the Link buttons, this computer only. A GET needs only the
//! session. Nothing here names or carries a token: `add_project` scrubs every message it sends.
//!
//! **Pause / Resume** (section 4.7) is the same kind of change: `POST /api/projects/{id}/paused` `{ paused }` sets this
//! computer's pause on a project, through the same `commands::pause_computer` / `resume_computer` the site's `pause` and
//! `resume` with `computer: true` run, so the saved file, the reason and the snapshot the hub gets are one code path.
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Json;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use super::SettingsServer;
use crate::add_project::{AddProject, Refusal};
use crate::commands::{pause_computer, resume_computer};
use crate::page_host::{bad_request, csrf_ok, internal_error, json_error, unauthorized};
use crate::view::StorePause;

fn adder(settings: &SettingsServer) -> Result<Arc<AddProject>, Box<Response>> {
    settings
        .add_project
        .get()
        .cloned()
        .ok_or_else(|| Box::new(internal_error("This agent can't add a project from the page.")))
}

fn refused(r: Refusal) -> Response {
    match r {
        Refusal::Bad(m) => bad_request(&m),
        Refusal::Conflict(m) => json_error(StatusCode::CONFLICT, &m),
    }
}

/// `GET /api/projects`: the projects added, where the one add is, where a clone would go, and whether this request may add.
pub(super) async fn get_projects(
    State(settings): State<Arc<SettingsServer>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if settings.authenticate(&headers).is_none() {
        return unauthorized("Sign in first.");
    }
    let add = match adder(&settings) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let projects: Vec<Value> = add
        .projects()
        .into_iter()
        .map(|(id, repo)| {
            let mut row = json!({ "id": id, "githubRepo": repo, "paused": null, "storePaused": null });
            if let Some(view) = settings.agent_view() {
                // This computer's pause reason, and (read-only) whether the store paused it for every computer.
                row["paused"] = json!(view.paused.reason(&id));
                match view.store_paused.get(&id) {
                    StorePause::Paused(why) => {
                        row["storePaused"] = json!(true);
                        row["storePausedReason"] = json!(why);
                    }
                    StorePause::NotPaused => row["storePaused"] = json!(false),
                    StorePause::Unknown => {}
                }
            }
            row
        })
        .collect();
    let eligible = settings.agent_view().map(|v| eligible_json(&v.stubs));
    Json(json!({
        "projects": projects,
        "eligible": eligible,
        "add": add.status().json(),
        "cloneFolder": add.clone_folder("").to_string_lossy(),
        // Only this computer adds one; another computer signed in by password sees the list.
        "canAdd": settings.is_this_computer(peer.ip(), &headers),
        // Pause and Resume are this computer's too, and need the agent's own view to act on.
        "canPause": settings.agent_view().is_some() && settings.is_this_computer(peer.ip(), &headers),
    }))
    .into_response()
}

/// The owner's other projects: those ready as stubs (no checkout yet), those this computer can't reach and why, and
/// why the list couldn't be read, when it couldn't (eligible.rs).
fn eligible_json(stubs: &crate::eligible::Stubs) -> Value {
    json!({
        "ready": stubs.list().iter().map(|s| json!({ "id": s.id, "repo": s.repo, "cantClone": stubs.clone_failure(&s.id) })).collect::<Vec<_>>(),
        "cant": stubs.cant().iter().map(|c| json!({ "repo": c.repo, "why": c.why })).collect::<Vec<_>>(),
        "note": stubs.note(),
    })
}

/// `POST /api/projects/check`: Check again, reading the owner's projects from retaskable.com now. Answers at once.
pub(super) async fn post_check(
    State(settings): State<Arc<SettingsServer>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let Some(session) = settings.authenticate(&headers) else {
        return unauthorized("Sign in first.");
    };
    if !csrf_ok(&headers, &session.csrf) {
        return unauthorized("Missing or wrong CSRF token.");
    }
    let Some(view) = settings
        .agent_view()
        .filter(|_| settings.is_this_computer(peer.ip(), &headers))
    else {
        return json_error(StatusCode::FORBIDDEN, "Only this computer can check again.");
    };
    view.stubs.check_again();
    (StatusCode::ACCEPTED, Json(json!({ "checking": true }))).into_response()
}

#[derive(Deserialize, Default)]
pub(super) struct Listing {
    #[serde(default)]
    owner: String,
    #[serde(default)]
    fresh: Option<String>,
}

impl Listing {
    fn fresh(&self) -> bool {
        self.fresh.as_deref().is_some_and(|f| f == "1" || f == "true")
    }
}

/// `GET /api/projects/owners`: the person's GitHub login and organisations.
pub(super) async fn get_owners(
    State(settings): State<Arc<SettingsServer>>,
    headers: HeaderMap,
    Query(q): Query<Listing>,
) -> Response {
    if settings.authenticate(&headers).is_none() {
        return unauthorized("Sign in first.");
    }
    let add = match adder(&settings) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let fresh = q.fresh();
    match tokio::task::spawn_blocking(move || add.owners(fresh)).await {
        Ok(Ok(owners)) => Json(json!({ "owners": owners })).into_response(),
        Ok(Err(why)) => json_error(StatusCode::BAD_GATEWAY, &why),
        Err(_) => internal_error("Couldn't ask GitHub."),
    }
}

/// `GET /api/projects/repos?owner=`: that owner's repos, each with whether it is added already.
pub(super) async fn get_repos(
    State(settings): State<Arc<SettingsServer>>,
    headers: HeaderMap,
    Query(q): Query<Listing>,
) -> Response {
    if settings.authenticate(&headers).is_none() {
        return unauthorized("Sign in first.");
    }
    let add = match adder(&settings) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let fresh = q.fresh();
    match tokio::task::spawn_blocking(move || add.repos(&q.owner, fresh)).await {
        Ok(Ok(rows)) => {
            let repos: Vec<Value> = rows
                .into_iter()
                .map(|(r, added)| {
                    json!({
                        "nameWithOwner": r.name_with_owner,
                        "description": r.description,
                        "private": !r.visibility.eq_ignore_ascii_case("public"),
                        "fork": r.is_fork,
                        "added": added,
                    })
                })
                .collect();
            Json(json!({ "repos": repos })).into_response()
        }
        Ok(Err(Refusal::Conflict(why))) => json_error(StatusCode::BAD_GATEWAY, &why),
        Ok(Err(r)) => refused(r),
        Err(_) => internal_error("Couldn't ask GitHub."),
    }
}

#[derive(Deserialize)]
struct AddBody {
    repo: String,
}

/// `POST /api/projects` `{ repo }`: starts adding it. Answers at once; `GET /api/projects` says how it is going.
pub(super) async fn post_project(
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
        return json_error(StatusCode::FORBIDDEN, "Adding a project is done only on this computer.");
    }
    let add = match adder(&settings) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let Ok(AddBody { repo }) = serde_json::from_slice(&body) else {
        return bad_request("No JSON body with a repo.");
    };
    match add.start(&repo) {
        Ok(()) => (StatusCode::ACCEPTED, Json(json!({ "adding": true }))).into_response(),
        Err(r) => refused(r),
    }
}

#[derive(Deserialize)]
struct PausedBody {
    paused: bool,
}

/// `POST /api/projects/{id}/paused` `{ paused }`: pauses or resumes this computer's work on a project, applied live.
/// It is a setting (this computer's pause, kept in `paused.json`), named as one: the site's `pause` and `resume` with
/// `computer: true` run the very same functions, with this page as the one who asked. A project paused for every
/// computer on retaskable.com stays so; that is the store's, shown read-only.
pub(super) async fn post_paused(
    State(settings): State<Arc<SettingsServer>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let Some(session) = settings.authenticate(&headers) else {
        return unauthorized("Sign in first.");
    };
    if !csrf_ok(&headers, &session.csrf) {
        return unauthorized("Missing or wrong CSRF token.");
    }
    if !settings.is_this_computer(peer.ip(), &headers) {
        return json_error(
            StatusCode::FORBIDDEN,
            "Pausing or resuming a project is done only on this computer.",
        );
    }
    let add = match adder(&settings) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let Some(view) = settings.agent_view() else {
        return internal_error("This agent can't pause a project from the page.");
    };
    let Ok(PausedBody { paused }) = serde_json::from_slice(&body) else {
        return bad_request("No JSON body with paused true or false.");
    };
    if crate::add_project::promote::is_stub(view, &id) {
        // Not cloned yet: resuming is what clones it (agent-settings.md section 4.9); there is nothing to pause.
        if paused {
            return json_error(StatusCode::CONFLICT, "It isn't cloned yet: there is nothing to pause.");
        }
        return match crate::add_project::promote::start(view, &id) {
            Ok(started) => {
                let view = view.clone();
                tokio::spawn(async move {
                    // Waited out as the command does, then the agent restarts to take the project.
                    if crate::add_project::promote::finish(&view, &id, started, true)
                        .await
                        .is_ok()
                    {
                        crate::add_project::promote::restart(&view, &id);
                    }
                });
                (StatusCode::ACCEPTED, Json(json!({ "cloning": true }))).into_response()
            }
            Err(why) => json_error(StatusCode::CONFLICT, &why),
        };
    }
    if !add.projects().iter().any(|(known, _)| *known == id) {
        return json_error(StatusCode::NOT_FOUND, "No such project on this computer.");
    }
    if paused {
        pause_computer(view, &id, "the settings page");
    } else {
        resume_computer(view, &id);
    }
    Json(json!({ "paused": view.paused.reason(&id) })).into_response()
}

/// `GET /api/testflight`: whether this Mac can build for TestFlight and what is missing (docs/specs/testflight-setup-card.md).
/// Read only: it needs the session and nothing else.
pub(super) async fn get_testflight(State(settings): State<Arc<SettingsServer>>, headers: HeaderMap) -> Response {
    if settings.authenticate(&headers).is_none() {
        return unauthorized("Sign in first.");
    }
    let projects = match crate::config::load(&settings.dir) {
        Ok(cfg) => cfg.projects,
        Err(_) => return internal_error("Couldn't read the settings."),
    };
    match tokio::task::spawn_blocking(move || {
        crate::testflight::card::card(&crate::testflight::card::probe(), &projects)
    })
    .await
    {
        Ok(card) => Json(card).into_response(),
        Err(_) => internal_error("Couldn't check this computer."),
    }
}
