//! **Add project** over HTTP (`project_routes.rs`, agent-settings.md section 4.7): the picker's lists from a fake `gh`,
//! an add with a fake clone (a temp repo) through to `config.json`, the working start and the restart, and what is refused
//! (no session, no CSRF, another computer, a bad or repeated name, a failed clone). No token reaches a response. Also
//! **Start** (section 4.9): cloning a project that is still only a stub. There is no pause any more: un-approving an
//! item on retaskable.com is how work on it is held.
use std::sync::atomic::{AtomicI32, Ordering};

use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::test_support::*;
use super::*;
use crate::add_project::AddProject;
use crate::add_project::tests::{LEAKY, make_repo};
use crate::repo::RepoSummary;
use crate::repo_picker::RepoPicker;

struct Rig {
    dir: tempfile::TempDir,
    app: Router,
    cookie: String,
    csrf: String,
    /// The code agent's exit code once an add asked it to restart, else 0.
    exited: Arc<AtomicI32>,
    /// The agent's own view, shared with the connectors and the driver.
    view: crate::view::AgentView,
    seen: Mutex<String>,
}

impl Rig {
    async fn new(clone_fails: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let first = dir.path().join("code").join("first");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::write(
            data.join("config.json"),
            json!({ "version": 2, "projects": [{ "id": "first", "repoPath": first, "githubRepo": "me/first", "baseBranch": "main" }] })
                .to_string(),
        )
        .unwrap();
        let exited = Arc::new(AtomicI32::new(0));
        let code = exited.clone();
        let server = Arc::new(SettingsServer::new(
            data.clone(),
            4700,
            4700,
            false,
            Env::from_pairs([("GH_TOKEN", LEAKY)]),
            || 1_700_000_000,
            |_: i32| {},
            test_keychain(&data),
        ));
        let repo = |name: &str| RepoSummary {
            name_with_owner: name.into(),
            description: Some("A thing".into()),
            visibility: "PRIVATE".into(),
            is_fork: false,
        };
        let add = AddProject::with(
            data.clone(),
            Env::from_pairs([("GH_TOKEN", LEAKY)]),
            RepoPicker::with(
                Box::new(|| Ok(vec!["me".into(), "Org".into()])),
                Box::new(move |owner| {
                    if owner == "Org" {
                        Ok(vec![repo("Org/app")])
                    } else {
                        Ok(vec![repo("me/first"), repo("me/other")])
                    }
                }),
                Box::new(std::time::Instant::now),
            ),
            Box::new(move |name, dest| {
                if clone_fails {
                    anyhow::bail!("Couldn't clone {name}: not found (token {LEAKY})");
                }
                make_repo(dest, None);
                Ok(())
            }),
            Box::new(|_| Some("trunk".into())),
            // Inline, so the answer to the POST is the finished add: no waiting on a thread.
            Box::new(|job| job()),
            Box::new(move || code.store(75, Ordering::SeqCst)),
        );
        server.set_add_project(add.clone());
        let view =
            crate::test_support::agent_view(vec![], vec![crate::test_support::project_view("first")], "1.2.3", 1);
        // `post_start` clones a stub through the view's own add flow, the same `add` the page's POSTs use.
        view.add_project.set(add);
        server.set_status_source(crate::settings_server::StatusSource {
            view: view.clone(),
            started: std::time::Instant::now(),
            checks: Default::default(),
            live: Default::default(),
        });
        let app = app(server.clone());
        let (cookie, csrf) = sign_in(&app, &server).await;
        Self {
            dir,
            app,
            cookie,
            csrf,
            exited,
            view,
            seen: Default::default(),
        }
    }

    async fn send(&self, req: Request<Body>) -> (StatusCode, Value) {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let body = json_body(res).await;
        self.seen.lock().unwrap().push_str(&body.to_string());
        (status, body)
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        let req = request("GET", path)
            .header("Cookie", self.cookie.clone())
            .body(Body::empty())
            .unwrap();
        self.send(req).await
    }

    async fn add(&self, repo: &str) -> (StatusCode, Value) {
        let req = request("POST", "/api/projects")
            .header("Origin", format!("http://{HOST}"))
            .header("Cookie", self.cookie.clone())
            .header("X-CSRF-Token", self.csrf.clone())
            .body(Body::from(json!({ "repo": repo }).to_string()))
            .unwrap();
        self.send(req).await
    }

    async fn start(&self, id: &str) -> (StatusCode, Value) {
        let req = request("POST", &format!("/api/projects/{id}/start"))
            .header("Origin", format!("http://{HOST}"))
            .header("Cookie", self.cookie.clone())
            .header("X-CSRF-Token", self.csrf.clone())
            .body(Body::empty())
            .unwrap();
        self.send(req).await
    }

    /// Makes `id` a stub of `repo`: on this computer's list, reachable, but with no checkout yet.
    fn add_stub(&self, id: &str, repo: &str) {
        self.view.stubs.replace(
            vec![crate::eligible::Stub {
                id: id.to_string(),
                repo: repo.to_string(),
                organisation_slug: None,
                organisation_id: None,
                base_branch: None,
            }],
            vec![],
        );
    }

    fn config(&self) -> Value {
        let text = std::fs::read_to_string(self.dir.path().join("data/config.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn no_token_was_sent(&self) {
        let seen = self.seen.lock().unwrap();
        assert!(
            !seen.contains(LEAKY) && !seen.contains("ghp_"),
            "a token reached the page: {seen}"
        );
    }
}

#[tokio::test]
async fn the_picker_lists_owners_then_an_owners_repos_marking_the_ones_added() {
    let rig = Rig::new(false).await;
    let (status, body) = rig.get("/api/projects/owners").await;
    assert_eq!((status, body), (StatusCode::OK, json!({ "owners": ["me", "Org"] })));
    let (status, body) = rig.get("/api/projects/repos?owner=me").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["repos"],
        json!([
            { "nameWithOwner": "me/first", "description": "A thing", "private": true, "fork": false, "added": true },
            { "nameWithOwner": "me/other", "description": "A thing", "private": true, "fork": false, "added": false },
        ])
    );
    let (status, _) = rig.get("/api/projects/repos?owner=stranger").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = rig.get("/api/projects/repos").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no owner");
    rig.no_token_was_sent();
}

#[tokio::test]
async fn an_add_clones_writes_the_entry_starts_it_working_and_restarts_the_agent() {
    let rig = Rig::new(false).await;
    let (status, body) = rig.add("Org/app").await;
    assert_eq!((status, body), (StatusCode::ACCEPTED, json!({ "adding": true })));
    let (_, view) = rig.get("/api/projects").await;
    assert_eq!(view["canAdd"], true);
    assert_eq!(view["add"]["state"], "done");
    assert_eq!(view["add"]["id"], "app");
    assert_eq!(view["projects"][1]["id"], "app");
    assert_eq!(view["projects"][1]["githubRepo"], "Org/app");
    let entry = &rig.config()["projects"][1];
    assert_eq!(entry["baseBranch"], "trunk");
    assert_eq!(entry["backlogPath"], "docs/specs/engines/10-build-order.md");
    assert!(
        rig.dir.path().join("code/app/.git").exists(),
        "cloned beside the first project"
    );
    // There is no pause any more: the clone is restarted into, straight to working.
    assert_eq!(rig.exited.load(Ordering::SeqCst), 75);
    rig.no_token_was_sent();
}

#[tokio::test]
async fn a_repo_added_already_and_a_bad_name_are_refused_in_words() {
    let rig = Rig::new(false).await;
    let (status, body) = rig.add("me/FIRST").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("added already"), "{body}");
    for bad in ["nope", "a/b/c", "../x", ""] {
        let (status, body) = rig.add(bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}");
        assert!(body["error"].as_str().unwrap().contains("owner/name"), "{body}");
    }
    let (status, _) = rig
        .send(
            request("POST", "/api/projects")
                .header("Origin", format!("http://{HOST}"))
                .header("Cookie", rig.cookie.clone())
                .header("X-CSRF-Token", rig.csrf.clone())
                .body(Body::from("not json"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(rig.config()["projects"].as_array().unwrap().len(), 1);
    assert_eq!(rig.exited.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_failed_clone_is_shown_in_words_with_no_token_and_changes_nothing() {
    let rig = Rig::new(true).await;
    let before = rig.config();
    assert_eq!(rig.add("Org/app").await.0, StatusCode::ACCEPTED);
    let (_, view) = rig.get("/api/projects").await;
    assert_eq!(view["add"]["state"], "failed");
    let message = view["add"]["message"].as_str().unwrap();
    assert!(message.contains("Couldn't clone Org/app"), "{message}");
    assert_eq!(rig.config(), before);
    assert_eq!(rig.exited.load(Ordering::SeqCst), 0);
    rig.no_token_was_sent();
}

#[tokio::test]
async fn an_add_needs_a_session_and_the_csrf_token_and_a_get_is_no_way_to_add() {
    let rig = Rig::new(false).await;
    let post = |cookie: Option<&str>, csrf: Option<&str>| {
        let mut req = request("POST", "/api/projects").header("Origin", format!("http://{HOST}"));
        if let Some(c) = cookie {
            req = req.header("Cookie", c.to_string());
        }
        if let Some(c) = csrf {
            req = req.header("X-CSRF-Token", c.to_string());
        }
        rig.app
            .clone()
            .oneshot(req.body(Body::from(json!({ "repo": "Org/app" }).to_string())).unwrap())
    };
    assert_eq!(post(None, None).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        post(Some(&rig.cookie), None).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post(Some(&rig.cookie), Some("wrong")).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let foreign = request("POST", "/api/projects")
        .header("Origin", "http://evil.example")
        .header("Cookie", rig.cookie.clone())
        .header("X-CSRF-Token", rig.csrf.clone())
        .body(Body::from(json!({ "repo": "Org/app" }).to_string()))
        .unwrap();
    assert!(!rig.app.clone().oneshot(foreign).await.unwrap().status().is_success());
    let unsigned = request("GET", "/api/projects").body(Body::empty()).unwrap();
    assert_eq!(
        rig.app.clone().oneshot(unsigned).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        rig.config()["projects"].as_array().unwrap().len(),
        1,
        "none of them added it"
    );
    assert!(!rig.dir.path().join("code/app").exists());
}

#[tokio::test]
async fn another_computer_signed_in_by_password_can_look_but_cannot_add() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = SettingsServer::new(
        dir.path().to_path_buf(),
        4700,
        4700,
        true,
        Env::empty(),
        || 1_700_000_000,
        |_: i32| {},
        test_keychain(dir.path()),
    );
    let own: std::net::IpAddr = "192.168.1.20".parse().unwrap();
    set_own_addresses(&mut server, vec![own]);
    MachineStore::load(dir.path())
        .unwrap()
        .set_network(NetworkAccess {
            enabled: true,
            password_hash: Some(crate::password::hash_password("a good enough password")),
        })
        .unwrap();
    server.set_add_project(AddProject::with(
        dir.path().to_path_buf(),
        Env::empty(),
        RepoPicker::new(),
        Box::new(|_, _| panic!("a clone started for another computer")),
        Box::new(|_| None),
        Box::new(|job| job()),
        Box::new(|| panic!("a restart for another computer")),
    ));
    let remote = app_from(Arc::new(server), "192.168.1.50".parse().unwrap());
    let host = format!("{own}:4700");
    let res = remote
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/settings/session")
                .header("Host", host.clone())
                .header("Origin", format!("http://{host}"))
                .body(Body::from(json!({ "password": "a good enough password" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie = res.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf = json_body(res).await["csrfToken"].as_str().unwrap().to_string();
    let view = remote
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/projects")
                .header("Host", host.clone())
                .header("Cookie", cookie.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(json_body(view).await["canAdd"], json!(false));
    let res = remote
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/projects")
                .header("Host", host.clone())
                .header("Origin", format!("http://{host}"))
                .header("Cookie", cookie)
                .header("X-CSRF-Token", csrf)
                .body(Body::from(json!({ "repo": "Org/app" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(!dir.path().join("config.json").exists());
}

#[test]
fn the_page_has_the_add_project_card_and_its_script_builds_no_markup_and_holds_no_token() {
    let page = include_str!("../../assets/settings.html");
    assert_eq!(page.matches("id=\"projectsBox\"").count(), 1);
    assert_eq!(page.matches("{{PROJECTS_JS}}").count(), 1);
    let js = include_str!("../../assets/settings-projects.js");
    assert!(!js.contains("innerHTML") && !js.contains("insertAdjacentHTML") && !js.contains("fetch("));
    // There is no pause any more: un-approving the item on retaskable.com is how work on it is held.
    assert!(js.contains("\"Add project\"") && !js.contains("Pause") && !js.contains("Resume"));
    assert!(js.lines().count() < 1000 && page.lines().count() < 1000);
    // The served page has the script in it, and no placeholder left.
    let served = crate::page_host::assemble(page);
    assert!(served.contains("RT.projects = {") && !served.contains("{{PROJECTS_JS}}"));
}

#[test]
fn each_project_is_a_row_with_a_state_chip_and_the_profile_is_read_again_after_every_settings_load() {
    let js = include_str!("../../assets/settings-projects.js");
    assert!(js.contains("\"proj\"") && js.contains("\"Working\""));
    // A GH_TOKEN saved on the page must show in "Who this computer works as" without a restart: the profile is
    // fetched by loadSettings (run after every save), not only once at sign-in.
    let page = include_str!("../../assets/settings.html");
    let load = page
        .split("function loadSettings()")
        .nth(1)
        .unwrap()
        .split("\n  }")
        .next()
        .unwrap();
    assert!(load.contains("loadProfile()"));
    assert_eq!(page.matches("api(\"/api/profile\")").count(), 1);
}

#[tokio::test]
async fn starting_a_stub_clones_it_writes_the_entry_and_restarts_the_agent() {
    let rig = Rig::new(false).await;
    let (_, view) = rig.get("/api/projects").await;
    assert_eq!(view["canStart"], true);
    rig.add_stub("app", "Org/app");
    let (status, body) = rig.start("app").await;
    assert_eq!((status, body), (StatusCode::ACCEPTED, json!({ "cloning": true })));
    // The clone runs inline (the rig's `add` runs its job on the calling thread), but `post_start`
    // waits for it on a spawned task, so give that task a turn before checking.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(rig.config()["projects"][1]["githubRepo"], "Org/app");
    assert!(rig.view.stubs.get("app").is_none(), "the stub is gone once cloned");
    assert_eq!(rig.exited.load(Ordering::SeqCst), 75);
    rig.no_token_was_sent();
}

#[tokio::test]
async fn starting_an_unknown_project_is_404_and_an_already_added_one_is_409() {
    let rig = Rig::new(false).await;
    assert_eq!(rig.start("nope").await.0, StatusCode::NOT_FOUND);
    assert_eq!(rig.start("first").await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn start_needs_a_session_the_csrf_token_and_this_computer() {
    let rig = Rig::new(false).await;
    rig.add_stub("app", "Org/app");
    let post = |cookie: Option<&str>, csrf: Option<&str>| {
        let mut req = request("POST", "/api/projects/app/start").header("Origin", format!("http://{HOST}"));
        if let Some(c) = cookie {
            req = req.header("Cookie", c.to_string());
        }
        if let Some(c) = csrf {
            req = req.header("X-CSRF-Token", c.to_string());
        }
        rig.app.clone().oneshot(req.body(Body::empty()).unwrap())
    };
    assert_eq!(post(None, None).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        post(Some(&rig.cookie), None).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post(Some(&rig.cookie), Some("wrong")).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let foreign = request("POST", "/api/projects/app/start")
        .header("Origin", "http://evil.example")
        .header("Cookie", rig.cookie.clone())
        .header("X-CSRF-Token", rig.csrf.clone())
        .body(Body::empty())
        .unwrap();
    assert!(!rig.app.clone().oneshot(foreign).await.unwrap().status().is_success());
    assert!(rig.view.stubs.get("app").is_some(), "none of them started it");
}

#[tokio::test]
async fn another_computer_signed_in_by_password_cannot_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = SettingsServer::new(
        dir.path().to_path_buf(),
        4700,
        4700,
        true,
        Env::empty(),
        || 1_700_000_000,
        |_: i32| {},
        test_keychain(dir.path()),
    );
    let own: std::net::IpAddr = "192.168.1.20".parse().unwrap();
    set_own_addresses(&mut server, vec![own]);
    MachineStore::load(dir.path())
        .unwrap()
        .set_network(NetworkAccess {
            enabled: true,
            password_hash: Some(crate::password::hash_password("a good enough password")),
        })
        .unwrap();
    server.set_add_project(AddProject::with(
        dir.path().to_path_buf(),
        Env::empty(),
        RepoPicker::new(),
        Box::new(|_, _| panic!("a clone")),
        Box::new(|_| None),
        Box::new(|job| job()),
        Box::new(|| panic!("a restart")),
    ));
    let view = crate::test_support::agent_view(vec![], vec![crate::test_support::project_view("first")], "1", 1);
    view.stubs.replace(
        vec![crate::eligible::Stub {
            id: "app".into(),
            repo: "Org/app".into(),
            organisation_slug: None,
            organisation_id: None,
            base_branch: None,
        }],
        vec![],
    );
    server.set_status_source(crate::settings_server::StatusSource {
        view: view.clone(),
        started: std::time::Instant::now(),
        checks: Default::default(),
        live: Default::default(),
    });
    let remote = app_from(Arc::new(server), "192.168.1.50".parse().unwrap());
    let host = format!("{own}:4700");
    let res = remote
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/settings/session")
                .header("Host", host.clone())
                .header("Origin", format!("http://{host}"))
                .body(Body::from(json!({ "password": "a good enough password" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie = res.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf = json_body(res).await["csrfToken"].as_str().unwrap().to_string();
    let res = remote
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/projects/app/start")
                .header("Host", host.clone())
                .header("Origin", format!("http://{host}"))
                .header("Cookie", cookie)
                .header("X-CSRF-Token", csrf)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(view.stubs.get("app").is_some());
}

/// `GET /api/testflight` (docs/specs/testflight-setup-card.md): signed in only, and it lists each project with its why.
#[tokio::test]
async fn the_testflight_card_needs_a_session_and_lists_each_project() {
    let rig = Rig::new(false).await;
    let (status, body) = rig.get("/api/testflight").await;
    assert_eq!(status, StatusCode::OK);
    if cfg!(target_os = "macos") {
        assert_eq!(body["mac"], true);
        assert_eq!(body["projects"][0]["id"], "first");
        assert_eq!(body["projects"][0]["ready"], false, "the test project has no app/ios");
        assert!(body["summary"].as_str().unwrap().starts_with("Not ready yet"), "{body}");
    } else {
        assert_eq!(body["mac"], false);
    }
    let anonymous = rig
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/testflight")
                .header("host", "localhost:4700")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
}
