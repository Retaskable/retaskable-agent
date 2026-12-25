//! Clone on first work: a stub is cloned the first time it is resumed or gets an expert start (promote.rs).
use std::time::Duration;

use super::*;
use crate::add_project::promote;
use crate::commands::{Command, Seen};
use crate::eligible::Stub;
use crate::view::AgentView;

fn stub() -> Stub {
    Stub {
        id: "app".into(),
        repo: "Org/app".into(),
        organisation_slug: Some("acme".into()),
        organisation_id: None,
        base_branch: None,
    }
}

/// A view that knows `Org/app` as a stub, with the rig's add flow.
fn view_for(rig: &Rig) -> AgentView {
    let v = AgentView::blank();
    v.add_project.set(rig.add.clone());
    v.stubs.replace(vec![stub()], vec![]);
    v
}

/// Runs the add's job once the clone has been asked for, as its own thread would.
async fn run_jobs(rig: &Rig) {
    tokio::time::sleep(Duration::from_millis(50)).await;
    rig.run();
}

fn command(name: &str, args: Value) -> Command {
    let now = crate::telemetry::now_ms();
    Command {
        id: "c1".into(),
        name: name.into(),
        args,
        issued_by: "jc".into(),
        issued_at: now,
        expires_at: now + 60_000,
    }
}

#[tokio::test]
async fn resuming_a_stub_clones_it_writes_the_entry_with_the_stubs_organisation_and_ends_resumed() {
    let rig = Rig::new(false);
    rig.seed_first();
    let view = view_for(&rig);
    view.paused.set("app", Some("old".into()));
    let (done, ()) = tokio::join!(promote::clone_stub(&view, "app", true), run_jobs(&rig));
    assert_eq!(done, Ok("app".to_string()));
    let entry = &rig.config()["projects"][1];
    assert_eq!(entry["id"], "app");
    assert_eq!(entry["githubRepo"], "Org/app");
    assert_eq!(entry["organisationSlug"], "acme");
    assert_eq!(entry["repoPath"], rig.code().join("app").to_string_lossy().as_ref());
    // Resumed: nothing holds it at the next start, with the variable set or not.
    assert_eq!(view.paused.reason("app"), None);
    let ids = ["first".to_string(), "app".to_string()];
    let env = Env::from_pairs([(crate::start_paused::VAR, "1")]);
    let paused = crate::start_paused::apply(&rig.data(), &env, &ids, |_, _| {});
    assert_eq!(paused, ["first"], "the cloned project is not paused again");
    // The stub goes once the agent restarts to take the project.
    assert!(view.stubs.get("app").is_some());
    promote::restart(&view, "app");
    assert!(view.stubs.get("app").is_none());
    assert_eq!(rig.restarts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_clone_marks_the_stub_with_the_reason_and_the_command_answers_it() {
    let rig = Rig::new(true);
    rig.seed_first();
    let view = view_for(&rig);
    let (done, ()) = tokio::join!(promote::clone_stub(&view, "app", true), run_jobs(&rig));
    let why = done.unwrap_err();
    assert!(why.contains("Repository not found") && !why.contains(LEAKY), "{why}");
    let kept = view.stubs.clone_failure("app").unwrap();
    assert_eq!(kept, format!("Can't clone: {why}"));
    assert!(
        view.stubs.get("app").is_some(),
        "still a stub, so it can be tried again"
    );
    assert_eq!(rig.restarts.load(Ordering::SeqCst), 0);
    // A second try clears the mark while it runs.
    promote::start(&view, "app").unwrap();
    assert_eq!(view.stubs.clone_failure("app"), None);
}

#[tokio::test]
async fn the_resume_command_on_a_stub_answers_pending_then_acks_with_the_new_id() {
    let rig = Rig::new(false);
    rig.seed_first();
    let view = view_for(&rig);
    let (tx, mut out) = tokio::sync::mpsc::unbounded_channel();
    view.item_commands.set_out("app", Some(tx));
    let cmd = command("resume", json!({ "computer": true }));
    let got = crate::commands::run(&cmd, "app", &mut Seen::default(), &view, &|_| {}, rig.dir.path());
    assert_eq!(got, json!({ "type": "pending", "id": "c1" }));
    run_jobs(&rig).await;
    let answer = tokio::time::timeout(Duration::from_secs(5), out.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer, json!({ "type": "ack", "id": "c1", "result": { "id": "app" } }));
    assert_eq!(view.paused.reason("app"), None);
}

#[tokio::test]
async fn an_expert_start_on_a_stub_starts_the_clone_says_so_and_leaves_the_project_paused() {
    let rig = Rig::new(false);
    rig.seed_first();
    let view = view_for(&rig);
    let cmd = command("expert_start", json!({ "request": "look at the build" }));
    let got = crate::commands::run(&cmd, "app", &mut Seen::default(), &view, &|_| {}, rig.dir.path());
    assert_eq!(got["type"], "nack");
    assert_eq!(
        got["reason"],
        "Cloning Org/app for the first time: the session starts by itself once it's cloned."
    );
    run_jobs(&rig).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(rig.config()["projects"][1]["id"], "app");
    let ids = ["first".to_string(), "app".to_string()];
    let paused = crate::start_paused::apply(&rig.data(), &Env::empty(), &ids, |_, _| {});
    assert_eq!(paused, ["app"], "still starts paused: experts ignore it");
    assert_eq!(rig.restarts.load(Ordering::SeqCst), 1);
    let kept = rig.data().join("expert-after-clone").join("app.json");
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(kept).unwrap()).unwrap();
    assert_eq!(kept["args"]["request"], "look at the build");
}

#[tokio::test]
async fn a_direct_drive_start_on_a_stub_is_cloned_first_too_and_kept_as_one() {
    let rig = Rig::new(false);
    rig.seed_first();
    let view = view_for(&rig);
    let cmd = command("drive_start", json!({ "request": "tidy the docs" }));
    let got = crate::commands::run(&cmd, "app", &mut Seen::default(), &view, &|_| {}, rig.dir.path());
    assert_eq!(
        got["reason"],
        "Cloning Org/app for the first time: the session starts by itself once it's cloned."
    );
    run_jobs(&rig).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let kept = rig.data().join("expert-after-clone").join("app.json");
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(kept).unwrap()).unwrap();
    assert_eq!(kept["name"], "drive_start");
    assert_eq!(kept["args"]["request"], "tidy the docs");
}

#[tokio::test]
async fn a_project_already_cloned_is_not_a_stub_and_resumes_as_before() {
    let rig = Rig::new(false);
    rig.seed_first();
    let view = view_for(&rig);
    let mut cloned = view;
    cloned.projects.push(crate::view::ProjectView {
        id: "app".into(),
        github_repo: "Org/app".into(),
        backlog_path: "b".into(),
        repo_path: Default::default(),
        worktrees_dir: Default::default(),
        base_branch: String::new(),
        play_command: String::new(),
        phone: None,
        organisation_id: None,
        organisation_slug: None,
        code_host: "github".into(),
        code_host_ref: String::new(),
    });
    assert!(!promote::is_stub(&cloned, "app"));
    cloned.paused.set("app", Some("x".into()));
    let cmd = command("resume", json!({ "computer": true }));
    let got = crate::commands::run(&cmd, "app", &mut Seen::default(), &cloned, &|_| {}, rig.dir.path());
    assert_eq!(got, json!({ "type": "ack", "id": "c1" }));
    assert_eq!(cloned.paused.reason("app"), None);
    assert_eq!(rig.clones.load(Ordering::SeqCst), 0);
}
