//! Real expert sessions on OpenCode, smart-coder and pi through [`ClaudeExperts`] (expert-chat.md, "Choosing the engine
//! and model"): a first turn that sets up the lane and writes a file, then a second, fresh session told the
//! conversation the way the driver builds it, which must remember what it wrote. They need the real programs and a
//! model server, so they are ignored by default:
//!
//! ```text
//! cargo test --lib live_tests -- --ignored --nocapture --test-threads=1
//! ```
//!
//! The programs are found as the agent finds them (`RETASKABLE_OPENCODE`, `RETASKABLE_SMART_CODER`, `RETASKABLE_PI`,
//! else the `PATH`). `RETASKABLE_CLAUDE` is pointed at nothing, so a turn that reached for Claude Code would fail.
use super::*;
use crate::ask::pictures::Pictures;
use crate::orchestrator::live::sessions::Sessions;
use crate::test_support::{item_lifecycle_cfg, repo_with_origin};
use tokio::sync::Notify;

const FIRST: &str = "Create a file notes.txt containing the single word: apple";
const SECOND: &str = "What word did you write into notes.txt earlier in this conversation? Answer it in your reply's \
                      answer text without reading any file.";

fn job(project: &ProjectConfig, engine: EngineId, message: String, prepare: bool) -> ExpertJob {
    ExpertJob {
        project: project.clone(),
        item: "expert-live".into(),
        branch: "retaskable/expert-live-live".into(),
        lane: Some(1),
        session_id: None,
        message,
        said: None,
        pictures: Pictures::default(),
        prepare,
        from_branch: false,
        stop: Arc::new(Notify::new()),
        sessions: Sessions::default(),
        steer: None,
        engine,
        model: None,
        mode: crate::expert::Mode::Expert,
        viewer_age: None,
    }
}

async fn two_turns(engine: EngineId) {
    // Kept after the run, so its transcripts can be read.
    let root = tempfile::Builder::new()
        .prefix(&format!("live-expert-{engine}-"))
        .tempdir()
        .unwrap()
        .keep();
    eprintln!("{engine}: working in {}", root.display());
    let repo = repo_with_origin(&root);
    let mut project = item_lifecycle_cfg();
    project.repo_path = repo.to_string_lossy().into_owned();
    project.worktrees_dir = root.join("lanes").to_string_lossy().into_owned();
    project.base_branch = "main".into();
    let no_claude = root.join("no-such-claude").to_string_lossy().into_owned();
    let env = Env::new(move |k| {
        if k == "RETASKABLE_CLAUDE" {
            return Some(no_claude.clone());
        }
        std::env::var(k).ok().filter(|v| !v.is_empty())
    });
    let data = root.join("data");
    let host = ClaudeExperts::new(data.clone(), env, Default::default());
    let transcripts = paths::run_dir(&data, &project.id_or_derived(), "expert-live");

    // Turn 1: a fresh session sets up the lane and writes the file.
    let end = host.turn(job(&project, engine, FIRST.into(), true)).await;
    let TurnEnd::Done { reply, .. } = end else {
        panic!(
            "{engine}: turn 1 ended {end:?}; transcripts in {}",
            transcripts.display()
        );
    };
    eprintln!("{engine} turn 1 reply: {reply:?}");
    let lane = lanes::lane_path(&worktrees(&project), 1);
    let notes = std::fs::read_to_string(lane.join("notes.txt")).unwrap_or_default();
    eprintln!("{engine} notes.txt: {notes:?}");
    assert_eq!(notes.trim().to_lowercase(), "apple", "{engine}: notes.txt");

    // Turn 2: another fresh session in the same lane, told the conversation the way the driver tells it.
    let talk = vec![format!("{}{FIRST}", expert::PERSON), expert::answer_line(&reply)];
    let message = expert::with_conversation(&talk, crate::expert::THEIR_MESSAGE, SECOND);
    let end = host.turn(job(&project, engine, message, false)).await;
    let TurnEnd::Done { reply, .. } = end else {
        panic!(
            "{engine}: turn 2 ended {end:?}; transcripts in {}",
            transcripts.display()
        );
    };
    eprintln!("{engine} turn 2 reply: {reply:?}");
    assert!(
        reply.summary.to_lowercase().contains("apple"),
        "{engine}: turn 2 answered {:?}",
        reply.summary
    );
    // Neither turn was Claude Code: each wrote its engine in its transcript's meta line.
    let started = crate::engines::first_started_on(&data, &project.id_or_derived(), "expert-live").unwrap();
    assert_eq!(started.engine, engine);
}

#[tokio::test]
#[ignore = "needs OpenCode and a model server"]
async fn an_opencode_expert_session_writes_then_remembers_across_turns() {
    two_turns(EngineId::OpenCode).await;
}

#[tokio::test]
#[ignore = "needs smart-coder and a model server"]
async fn a_smart_coder_expert_session_writes_then_remembers_across_turns() {
    two_turns(EngineId::SmartCoder).await;
}

#[tokio::test]
#[ignore = "needs pi and a model server"]
async fn a_pi_expert_session_writes_then_remembers_across_turns() {
    two_turns(EngineId::Pi).await;
}
