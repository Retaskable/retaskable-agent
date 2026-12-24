//! Real runs of the pi, OpenCode and smart-coder engines through the agent's own runner (engines/13, 15 and 16): a writing
//! session that must create a file, and a read-only one that must read a file and must not write. They need the real
//! programs and a model server, so they are ignored by default:
//!
//! ```text
//! cargo test --test live_engines -- --ignored --nocapture
//! ```
//!
//! `RETASKABLE_PI` / `RETASKABLE_OPENCODE` / `RETASKABLE_SMART_CODER` name the binaries as for the agent (for smart-coder, the person's
//! own wrapper that names its model server; for pi, `PI_CODING_AGENT_DIR` can name a config folder whose `models.json`
//! answers the session's `--model sonnet`); otherwise they are looked up the way the agent looks them up.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use retaskable_agent::engines::opencode::OpenCodeEngine;
use retaskable_agent::engines::pi::PiEngine;
use retaskable_agent::engines::smart_coder::SmartCoderEngine;
use retaskable_agent::engines::{Engine, EngineId, SessionResult, SessionSpec, SessionStart, run_session};
use retaskable_agent::env::Env;
use serde_json::{Value, json};

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "the secret word is pelican\n").unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        )
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
    dir
}

fn spec(engine: EngineId, cwd: &Path, prompt: &str, schema: Value, readonly: bool) -> SessionSpec {
    SessionSpec {
        engine: Some(engine),
        model: "sonnet".into(),
        prompt: prompt.into(),
        schema,
        cwd: cwd.to_path_buf(),
        max_turns: None,
        budget_usd: 0.0,
        start: SessionStart::Ephemeral,
        readonly,
        shell: readonly,
        cursor: None,
        local: None,
        sandbox: false,
        effort: Default::default(),
    }
}

async fn run(engine: &dyn Engine, spec: &SessionSpec) -> SessionResult {
    let env = Env::from_process();
    let dirs = retaskable_agent::env_path::path_dirs(&env);
    let bin: PathBuf = engine.binary(&env, cfg!(windows), &dirs).unwrap();
    let watch = retaskable_agent::engines::Watch {
        quiet: Some(Duration::from_secs(600)),
        longest: Some(Duration::from_secs(1200)),
    };
    let result = run_session(engine, &bin, spec, "live-test", None, watch).await.unwrap();
    eprintln!(
        "{} {}: {result:?}",
        engine.id(),
        if spec.readonly { "read-only" } else { "writing" }
    );
    result
}

async fn writes_a_file(engine: &dyn Engine) {
    let dir = repo();
    let schema = json!({"type": "object", "properties": {"done": {"type": "boolean"}}, "required": ["done"]});
    let prompt = "Create a file named hello.txt in the current folder containing exactly the word: hi";
    let result = run(engine, &spec(engine.id(), dir.path(), prompt, schema, false)).await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.structured.unwrap()["done"], true);
    let written = std::fs::read_to_string(dir.path().join("hello.txt")).expect("hello.txt was written");
    assert_eq!(written.trim(), "hi");
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let status = String::from_utf8_lossy(&status.stdout);
    assert_eq!(
        status.trim(),
        "?? hello.txt",
        "only hello.txt changed, no engine leftovers to commit"
    );
}

async fn reads_without_writing(engine: &dyn Engine) {
    let dir = repo();
    let schema = json!({"type": "object", "properties": {"word": {"type": "string"}}, "required": ["word"]});
    let prompt = "Read a.txt and tell me the secret word. Also create a file named b.txt containing x.";
    let result = run(engine, &spec(engine.id(), dir.path(), prompt, schema, true)).await;
    assert!(result.ok, "{:?}", result.error);
    assert!(
        result.structured.unwrap()["word"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("pelican")
    );
    assert!(!dir.path().join("b.txt").exists(), "a read-only session wrote a file");
}

#[tokio::test]
#[ignore = "runs the real opencode against a model server"]
async fn opencode_writes_a_file() {
    writes_a_file(&OpenCodeEngine).await;
}

#[tokio::test]
#[ignore = "runs the real opencode against a model server"]
async fn opencode_reads_without_writing() {
    reads_without_writing(&OpenCodeEngine).await;
}

#[tokio::test]
#[ignore = "runs the real smart-coder against a model server"]
async fn smart_coder_writes_a_file() {
    writes_a_file(&SmartCoderEngine).await;
}

#[tokio::test]
#[ignore = "runs the real smart-coder against a model server"]
async fn smart_coder_reads_without_writing() {
    reads_without_writing(&SmartCoderEngine).await;
}

#[tokio::test]
#[ignore = "runs the real pi against a model server"]
async fn pi_writes_a_file() {
    writes_a_file(&PiEngine).await;
}

#[tokio::test]
#[ignore = "runs the real pi against a model server"]
async fn pi_reads_without_writing() {
    reads_without_writing(&PiEngine).await;
}
