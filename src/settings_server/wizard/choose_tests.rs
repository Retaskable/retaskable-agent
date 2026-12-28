//! The wizard's first step (docs/specs/setup-wizard.md section 3.4, step 1): what it asks, what it saves, and what the
//! engine chosen changes in the steps after it.
use serde_json::json;

use super::choose::{ChoiceFacts, EngineFound};
use super::steps::{State, steps};
use super::tests::{done_facts, rig, state_of, step};
use crate::config::{self, Engine};
use crate::env::Env;
use crate::settings_server::StatusCode;

pub(super) fn found() -> Vec<EngineFound> {
    let e = |engine, ready| EngineFound {
        engine,
        ready,
        models: vec![],
    };
    vec![
        e(Engine::Claude, Ok(())),
        e(Engine::Pi, Ok(())),
        e(Engine::Codex, Err("Codex isn't installed on this computer.".into())),
    ]
}

pub(super) fn chosen(engine: Engine) -> ChoiceFacts {
    ChoiceFacts {
        made: true,
        engine,
        models: Default::default(),
        found: found(),
        drive: true,
        backlog: true,
        ci: true,
        restart: false,
    }
}

#[test]
fn a_new_computer_is_asked_what_it_does_first() {
    let mut f = done_facts();
    f.choice.made = false;
    let all = steps(&f);
    assert_eq!((all[0].id, all[0].state), ("choose", State::Needs));
    f.choice.made = true;
    let (state, s) = state_of(&f, "choose");
    assert_eq!(state, State::Done);
    assert!(s.detail.contains("Direct Drive, the backlog, CI"), "{}", s.detail);
}

#[test]
fn another_engine_needs_no_claude_sign_in_but_must_be_here() {
    let mut f = done_facts();
    f.claude.status = super::steps::ClaudeStatus::SignedOut;
    f.choice = chosen(Engine::Pi);
    let (state, s) = state_of(&f, "claude");
    assert_eq!((state, s.title), (State::Done, "pi"));
    f.choice = chosen(Engine::Codex);
    let (state, s) = state_of(&f, "claude");
    assert_eq!(state, State::Failed);
    assert!(
        s.failed.as_deref().unwrap_or_default().contains("isn't installed"),
        "{:?}",
        s.failed
    );
}

#[test]
fn ci_off_says_pull_requests_still_need_checks() {
    let mut f = done_facts();
    f.ci.off = true;
    let (state, s) = state_of(&f, "ci");
    assert_eq!(state, State::Done);
    assert!(s.detail.contains("GitHub Actions"), "{}", s.detail);
}

#[test]
fn an_installed_runner_with_no_project_yet_is_not_told_to_use_docker_compose() {
    let mut f = done_facts();
    f.ci.state = "notInstalled".into();
    f.ci.program = true;
    assert_eq!(state_of(&f, "ci").0, State::Done);
    f.ci.program = false;
    let (state, s) = state_of(&f, "ci");
    assert_eq!(state, State::Needs);
    assert!(
        !s.todo.as_deref().unwrap_or_default().contains("docker compose"),
        "{:?}",
        s.todo
    );
}

#[tokio::test]
async fn direct_drive_with_ci_saves_both_and_ci_still_runs() {
    let rig = rig().await;
    assert_eq!(step(&rig.get("/api/wizard").await, "choose")["state"], "needs");
    let body = json!({ "engine": "pi", "models": { "smart": "muse" }, "drive": true, "backlog": false, "ci": true });
    let (status, said) = rig.post("/api/wizard/choose", body).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    let (cfg, env) = (config::load(rig.dir.path()).unwrap(), Env::empty());
    assert_eq!(config::engine_choice(&cfg, &env).default, Some(Engine::Pi));
    assert_eq!(config::tier_models(&cfg, &env).top.as_deref(), Some("muse"));
    assert!(config::expert_only(&cfg, &env) && !config::no_experts(&cfg, &env));
    assert_eq!(config::ci_slots(&cfg, &env), 1);
    let view = rig.get("/api/wizard").await;
    let s = step(&view, "choose");
    assert_eq!(
        (&s["state"], &s["data"]["backlog"], &s["data"]["ci"]),
        (&json!("done"), &json!(false), &json!(true))
    );

    let body = json!({ "engine": "pi", "drive": false, "backlog": true, "ci": false });
    assert_eq!(rig.post("/api/wizard/choose", body).await.0, StatusCode::OK);
    let cfg = config::load(rig.dir.path()).unwrap();
    assert!(!config::expert_only(&cfg, &env) && config::no_experts(&cfg, &env));
    assert_eq!(config::ci_slots(&cfg, &env), 0);
}

#[tokio::test]
async fn a_computer_with_nothing_to_do_or_an_unknown_engine_is_refused_and_nothing_is_saved() {
    let rig = rig().await;
    for body in [
        json!({ "engine": "pi", "drive": false, "backlog": false, "ci": true }),
        json!({ "engine": "nope", "drive": true, "backlog": false, "ci": false }),
        json!({ "engine": "pi" }),
    ] {
        assert_eq!(rig.post("/api/wizard/choose", body).await.0, StatusCode::BAD_REQUEST);
    }
    let cfg = config::load(rig.dir.path()).unwrap();
    assert_eq!(config::engine_choice(&cfg, &Env::empty()).default, None);
    assert!(!config::expert_only(&cfg, &Env::empty()));
}

#[tokio::test]
async fn ci_turns_off_and_on_where_the_runner_never_ran() {
    let rig = rig().await;
    for off in [true, false] {
        let (status, said) = rig.post("/api/wizard/ci", json!({ "off": off })).await;
        assert_eq!(status, StatusCode::OK, "{said}");
        let slots = config::ci_slots(&config::load(rig.dir.path()).unwrap(), &Env::empty());
        assert_eq!(slots == 0, off);
        assert_eq!(step(&rig.get("/api/wizard").await, "ci")["data"]["off"], off);
    }
}
