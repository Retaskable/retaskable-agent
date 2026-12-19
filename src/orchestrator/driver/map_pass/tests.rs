use std::process::Command;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use serde_json::{Value, json};

use super::*;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn repo() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    git(r, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(r.join("web")).unwrap();
    std::fs::create_dir_all(r.join("api")).unwrap();
    std::fs::write(r.join("web/a.ts"), "export const a = 1;\n".repeat(30)).unwrap();
    std::fs::write(r.join("api/b.py"), "x = 1\n".repeat(30)).unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "one"]);
    let commit = git(r, &["rev-parse", "HEAD"]);
    // A later, uncommitted change must not be in the picture of the commit.
    std::fs::write(r.join("web/later.ts"), "export const b = 1;\n".repeat(500)).unwrap();
    (dir, commit)
}

/// A store that records every op it is sent and answers `status`.
async fn store(status: StatusCode) -> (String, Arc<Mutex<Vec<Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let app = Router::new().route(
        "/v1/repos/{id}/ops",
        post(move |axum::Json(body): axum::Json<Value>| {
            let s = s.clone();
            async move {
                s.lock().unwrap().push(body);
                if status.is_success() {
                    axum::Json(json!({ "value": { "ok": true } })).into_response()
                } else {
                    (status, axum::Json(json!({ "error": "bad_request", "message": "no" }))).into_response()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), seen)
}

fn job(base: String, repo_path: &Path, commit: &str, state: &Path, ask: Ask) -> Job {
    Job {
        client: Arc::new(Client::new(base)),
        repo: 7,
        token: "t".into(),
        project: "o/r".into(),
        repo_path: repo_path.to_path_buf(),
        commit: commit.to_string(),
        state_dir: state.to_path_buf(),
        ask,
    }
}

fn answer(v: Value) -> Ask {
    Arc::new(move |_| {
        let v = v.clone();
        Box::pin(async move { Ok(v) })
    })
}

fn no_model() -> Ask {
    Arc::new(|_| Box::pin(async { Err("no model".to_string()) }))
}

#[tokio::test]
async fn a_commit_is_built_in_a_worktree_named_sent_and_remembered() {
    let (dir, commit) = repo();
    let state = tempfile::tempdir().unwrap();
    let (base, seen) = store(StatusCode::OK).await;
    let ask = answer(json!({ "parts": [
        { "id": "web", "name": "The web app", "about": "What people see.", "proposedLines": 40, "proposedDeps": 0 }
    ]}));
    let out = publish(job(base, dir.path(), &commit, state.path(), ask)).await;
    assert_eq!(out, Outcome::Sent(commit.clone()));

    let ops = seen.lock().unwrap();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["op"], "map_put");
    let args = &ops[0]["args"];
    assert_eq!(args["project"], "o/r");
    let snap = &args["snapshot"];
    assert_eq!(snap["commit"], json!(commit));
    assert_eq!(snap["v"], 1);
    let parts = snap["parts"].as_array().unwrap();
    let web = parts.iter().find(|p| p["id"] == "web").unwrap();
    // The commit's 30 lines, not the later uncommitted 500; words from the model; the other part has only its folder name.
    assert_eq!(
        (web["lines"].as_u64(), web["name"].as_str()),
        (Some(30), Some("The web app"))
    );
    assert_eq!(web["proposed"], json!({ "lines": 40, "deps": 0 }));
    let api = parts.iter().find(|p| p["id"] == "api").unwrap();
    assert_eq!(
        (api["name"].as_str(), api["about"].as_str()),
        (Some("api"), Some("No description yet"))
    );

    assert_eq!(send::last_sent(state.path()).as_deref(), Some(commit.as_str()));
    // The worktree is gone.
    assert_eq!(git(dir.path(), &["worktree", "list"]).lines().count(), 1);
}

#[tokio::test]
async fn a_store_that_refuses_the_proposals_gets_the_snapshot_again_without_them() {
    let (dir, commit) = repo();
    let state = tempfile::tempdir().unwrap();
    let (base, seen) = store(StatusCode::BAD_REQUEST).await;
    let ask = answer(json!({ "parts": [
        { "id": "web", "name": "W", "about": "x", "proposedLines": 40, "proposedDeps": 0 }
    ]}));
    let out = publish(job(base, dir.path(), &commit, state.path(), ask)).await;
    assert_eq!(out, Outcome::Failed(commit));
    let ops = seen.lock().unwrap();
    assert_eq!(ops.len(), 2);
    assert!(ops[0]["args"]["snapshot"]["parts"].to_string().contains("proposed"));
    assert!(!ops[1]["args"]["snapshot"]["parts"].to_string().contains("proposed"));
    assert_eq!(send::last_sent(state.path()), None);
}

#[tokio::test]
async fn no_model_sends_the_folder_names_and_a_commit_that_is_not_there_fails_quietly() {
    let (dir, commit) = repo();
    let state = tempfile::tempdir().unwrap();
    let (base, seen) = store(StatusCode::OK).await;
    let out = publish(job(base.clone(), dir.path(), &commit, state.path(), no_model())).await;
    assert_eq!(out, Outcome::Sent(commit));
    assert_eq!(seen.lock().unwrap().len(), 1);

    let gone = "0123456789012345678901234567890123456789".to_string();
    let out = publish(job(base, dir.path(), &gone, state.path(), no_model())).await;
    assert_eq!(out, Outcome::Failed(gone));
    assert_eq!(seen.lock().unwrap().len(), 1);
}
