use crate::env::Env;
use std::path::PathBuf;

use serde_json::json;

use super::*;
use crate::engines::claude::SessionReader;
use crate::engines::{Effort, SessionStart};

#[cfg(windows)]
fn print_file_command(file: &Path) -> (PathBuf, Vec<String>) {
    (
        PathBuf::from("cmd"),
        vec![
            "/C".to_string(),
            "type".to_string(),
            file.to_string_lossy().into_owned(),
        ],
    )
}

#[cfg(not(windows))]
fn print_file_command(file: &Path) -> (PathBuf, Vec<String>) {
    (PathBuf::from("cat"), vec![file.to_string_lossy().into_owned()])
}

/// The `SpawnSpec` every test below shares (no envs, prompt "hi", known session id "known"),
/// varying only the command, its two watchdog timeouts, and (when a test needs one) its
/// `tree_tx`.
fn spec<'a>(
    bin: &'a Path,
    args: &'a [String],
    cwd: &'a Path,
    end_after_result: Option<Duration>,
    watch: Watch,
    tree_tx: Option<tokio::sync::oneshot::Sender<Arc<ProcessTree>>>,
) -> SpawnSpec<'a> {
    SpawnSpec {
        bin,
        args,
        envs: &[],
        cwd,
        prompt: "hi",
        known_session_id: "known",
        end_after_result,
        watch,
        tree_tx,
        steer: None,
    }
}

/// Runs `spawn_and_read` with [`spec`]'s shared shape and no transcript sink, varying only the
/// command, its reader, and the two watchdog timeouts under test.
async fn run_spawn(
    bin: &Path,
    args: &[String],
    cwd: &Path,
    end_after_result: Option<Duration>,
    quiet: Option<Duration>,
    reader: Box<dyn super::super::engine::EngineReader>,
) -> SessionResult {
    spawn_and_read(
        spec(bin, args, cwd, end_after_result, Watch { quiet, longest: None }, None),
        reader,
        None,
    )
    .await
    .unwrap()
}

/// Runs `spawn_and_read` against a command that prints `out`'s contents, the shared shape
/// both "a session printed this" tests below spawn.
async fn read_printed_file(dir: &Path, out: &Path) -> SessionResult {
    let (bin, args) = print_file_command(out);
    run_spawn(&bin, &args, dir, None, None, Box::new(SessionReader::new(false))).await
}

#[tokio::test]
async fn a_scoped_session_is_touched_on_each_line_it_prints() {
    use crate::engines::{choose::Role, engine::EngineId};
    use crate::orchestrator::live::sessions::{SessionInfo, Sessions};
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("lines.jsonl");
    std::fs::write(&out, "{\"type\":\"system\"}\n{\"type\":\"system\"}\n").unwrap();
    let sessions = Sessions::default();
    let guard = sessions.register(SessionInfo {
        project: "p".into(),
        item_id: "i".into(),
        title: None,
        role: Role::Implementer,
        lane: None,
        engine: EngineId::default(),
        model: "m".into(),
        run: None,
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    guard.scope(read_printed_file(dir.path(), &out)).await;
    let row = &sessions.snapshot()[0];
    assert!(row.last_output > row.started);
}

#[tokio::test]
async fn spawn_and_read_marks_a_process_that_wont_start() {
    let dir = std::env::temp_dir();
    let missing = dir.join("retaskable-no-such-claude");
    let err = spawn_and_read(
        spec(&missing, &[], &dir, None, Watch::default(), None),
        Box::new(SessionReader::new(false)),
        None,
    )
    .await
    .unwrap_err();
    assert!(err.downcast_ref::<CouldNotStart>().is_some(), "{err:#}");
}

#[tokio::test]
async fn spawn_and_read_returns_the_result_event_a_session_printed() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.jsonl");
    std::fs::write(
        &out,
        r#"{"type":"result","subtype":"success","is_error":false,"structured_output":{"status":"pr_opened"},"total_cost_usd":1.25,"session_id":"sess-1"}"#,
    )
    .unwrap();
    let result = read_printed_file(dir.path(), &out).await;
    assert!(result.ok);
    assert_eq!(result.subtype, "success");
    assert_eq!(result.structured, Some(json!({"status": "pr_opened"})));
    assert_eq!(result.cost_usd, Some(1.25));
    assert_eq!(result.session_id, "sess-1");
    assert!(!result.signed_out);
    assert!(!result.limit_hit);
}

#[tokio::test]
async fn spawn_and_read_reports_no_result_when_the_session_exits_without_one() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("empty.jsonl");
    std::fs::write(&out, "").unwrap();
    let result = read_printed_file(dir.path(), &out).await;
    assert!(!result.ok);
    assert_eq!(result.subtype, "exited");
    assert_eq!(result.session_id, "known");
    assert!(result.error.unwrap().contains("exited with code 0"));
}

/// A command that waits `secs` seconds and prints nothing at all, like a session gone quiet.
#[cfg(windows)]
fn silent_command(secs: u32) -> (PathBuf, Vec<String>) {
    (
        PathBuf::from("cmd"),
        vec!["/C".to_string(), format!("ping -n {} 127.0.0.1 >nul", secs + 1)],
    )
}

#[cfg(not(windows))]
fn silent_command(secs: u32) -> (PathBuf, Vec<String>) {
    (PathBuf::from("sleep"), vec![secs.to_string()])
}

#[tokio::test]
async fn spawn_and_read_kills_a_session_thats_been_silent_past_the_quiet_timeout() {
    // The silent command runs far longer than the quiet timeout so a slow `taskkill`/`kill`
    // under a loaded CI box (RUST_TEST_THREADS is capped, but still shares the host with
    // other tests' own subprocesses) still finishes well before the command would have
    // exited on its own, instead of the margin itself flaking the assertion.
    let dir = tempfile::tempdir().unwrap();
    let (bin, args) = silent_command(20);
    let started = std::time::Instant::now();
    let result = run_spawn(
        &bin,
        &args,
        dir.path(),
        None,
        Some(Duration::from_millis(300)),
        Box::new(SessionReader::new(false)),
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "it waited out the silent process instead of killing it"
    );
    assert!(!result.ok);
    assert_eq!(result.subtype, "killed_for_silence");
    assert_eq!(result.session_id, "known");
    assert!(result.error.unwrap().contains("no output"));
}

#[tokio::test]
async fn spawn_and_read_kills_a_silent_sessions_grandchild_too() {
    // A silent session that itself started a grandchild (e.g. a build or a dev server): the
    // watchdog's kill has to take the whole tree with it, not just the direct child it was
    // handed, which `crate::lanes::kill_tree(pid)` alone (walking only that pid's own
    // descendants at kill time) could still miss if the grandchild had reparented.
    let dir = tempfile::tempdir().unwrap();
    let (bin, args, ticks) = crate::test_support::grandchild_tick_command(dir.path());
    let result = run_spawn(
        &bin,
        &args,
        dir.path(),
        None,
        Some(Duration::from_millis(600)),
        Box::new(SessionReader::new(false)),
    )
    .await;
    assert!(!result.ok);
    assert_eq!(result.subtype, "killed_for_silence");

    let size_right_after = std::fs::metadata(&ticks).unwrap().len();
    assert!(
        size_right_after > 0,
        "the grandchild never ticked before the watchdog's kill"
    );
    std::thread::sleep(Duration::from_millis(400));
    let size_later = std::fs::metadata(&ticks).unwrap().len();
    assert_eq!(
        size_right_after, size_later,
        "the grandchild kept touching its file after the watchdog's kill"
    );
}

#[tokio::test]
async fn spawn_and_read_reports_interrupted_when_something_outside_cuts_the_tree_mid_session() {
    // Something outside this session's own loop (a restart or Quit, 07.4-stopping-and-
    // restarting.md) cuts its tree and kills it while it's still running, before it ever
    // printed a result: that must come back as `interrupted`, not a watchdog silence-kill or
    // a plain no-result crash.
    let dir = tempfile::tempdir().unwrap();
    let (bin, args) = silent_command(20);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let run = spawn_and_read(
        spec(&bin, &args, dir.path(), None, Watch::default(), Some(tx)),
        Box::new(SessionReader::new(false)),
        None,
    );
    let cut = async move {
        let tree = rx.await.unwrap();
        tree.cut();
        let _ = tokio::task::spawn_blocking(move || tree.kill_and_wait(KILL_LIMIT)).await;
    };
    let (result, ()) = tokio::join!(run, cut);
    let result = result.unwrap();
    assert!(!result.ok);
    assert_eq!(result.subtype, "interrupted");
    assert_eq!(result.session_id, "known");
}

/// A command that prints a line, waits `secs` seconds, then prints `out`'s contents —
/// proving the quiet timer resets on any output, not just a result.
#[cfg(windows)]
fn print_wait_then_print_file_command(secs: u32, file: &Path) -> (PathBuf, Vec<String>) {
    (
        PathBuf::from("cmd"),
        vec![
            "/C".to_string(),
            format!(
                "echo still here & ping -n {} 127.0.0.1 >nul & type {}",
                secs + 1,
                file.display()
            ),
        ],
    )
}

#[cfg(not(windows))]
fn print_wait_then_print_file_command(secs: u32, file: &Path) -> (PathBuf, Vec<String>) {
    (
        PathBuf::from("sh"),
        vec![
            "-c".to_string(),
            format!("echo still here; sleep {secs}; cat '{}'", file.display()),
        ],
    )
}

#[tokio::test]
async fn spawn_and_read_resets_the_quiet_timer_on_every_line_not_just_a_result() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.jsonl");
    std::fs::write(
        &out,
        r#"{"type":"result","subtype":"success","is_error":false,"structured_output":{},"session_id":"sess-1"}"#,
    )
    .unwrap();
    // Each individual gap (the startup print, then before the file's contents) is well under
    // the quiet timeout, even though their sum isn't — proving the timer resets per line.
    let (bin, args) = print_wait_then_print_file_command(1, &out);
    let result = run_spawn(
        &bin,
        &args,
        dir.path(),
        None,
        Some(Duration::from_secs(3)),
        Box::new(SessionReader::new(false)),
    )
    .await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.session_id, "sess-1");
}

/// Prints a line every 300 ms for `secs` seconds, so it is never quiet.
#[cfg(unix)]
fn chatty_command(secs: u32) -> (PathBuf, Vec<String>) {
    let script = format!(
        "i=0; while [ $i -lt {} ]; do echo tick; sleep 0.3; i=$((i+1)); done",
        secs * 3
    );
    (PathBuf::from("sh"), vec!["-c".to_string(), script])
}

#[cfg(unix)]
async fn run_chatty(secs: u32, watch: Watch) -> SessionResult {
    let dir = tempfile::tempdir().unwrap();
    let (bin, args) = chatty_command(secs);
    let spec = spec(&bin, &args, dir.path(), None, watch, None);
    spawn_and_read(spec, Box::new(SessionReader::new(false)), None)
        .await
        .unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn spawn_and_read_kills_a_chatty_session_past_its_longest() {
    let watch = Watch {
        quiet: Some(Duration::from_secs(5)),
        longest: Some(Duration::from_millis(900)),
    };
    let started = std::time::Instant::now();
    let result = run_chatty(30, watch).await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "it let the chatty session run on"
    );
    assert!(!result.ok);
    assert_eq!(result.subtype, "cursor_time");
    assert_eq!(result.session_id, "known");
    assert!(result.error.unwrap().contains("past its time limit"));
}

#[cfg(unix)]
#[tokio::test]
async fn spawn_and_read_leaves_a_session_that_ends_before_longest_alone() {
    let watch = Watch {
        quiet: None,
        longest: Some(Duration::from_secs(30)),
    };
    let result = run_chatty(1, watch).await;
    assert_ne!(result.subtype, "cursor_time");
    assert_ne!(result.subtype, "killed_for_silence");
}

#[cfg(unix)]
#[tokio::test]
async fn spawn_and_read_with_no_longest_keeps_a_chatty_session_running() {
    let result = run_chatty(2, Watch::default()).await;
    assert_ne!(result.subtype, "cursor_time");
}

#[test]
fn engine_of_defaults_a_missing_id_to_claude_code() {
    assert_eq!(engine_of(None).unwrap().id(), EngineId::Claude);
    assert_eq!(engine_of(Some(EngineId::Claude)).unwrap().id(), EngineId::Claude);
}

#[test]
fn engine_of_resolves_the_cursor_engine_by_id() {
    assert_eq!(engine_of(Some(EngineId::Cursor)).unwrap().id(), EngineId::Cursor);
}

#[test]
fn engine_of_resolves_the_pi_engine_by_id() {
    assert_eq!(engine_of(Some(EngineId::Pi)).unwrap().id(), EngineId::Pi);
}

#[test]
fn engine_of_resolves_the_codex_engine_by_id() {
    assert_eq!(engine_of(Some(EngineId::Codex)).unwrap().id(), EngineId::Codex);
}

/// A command that prints `out`'s contents and then lingers for 30 seconds, like a Codex whose
/// sandboxed child is still running after the turn is done.
#[cfg(windows)]
fn print_then_linger_command(file: &Path) -> (PathBuf, Vec<String>) {
    (
        PathBuf::from("cmd"),
        vec![
            "/C".to_string(),
            format!("type {} & ping -n 30 127.0.0.1 >nul", file.display()),
        ],
    )
}

#[cfg(not(windows))]
fn print_then_linger_command(file: &Path) -> (PathBuf, Vec<String>) {
    (
        PathBuf::from("sh"),
        vec!["-c".to_string(), format!("cat '{}'; sleep 30", file.display())],
    )
}

#[tokio::test]
async fn a_process_that_lingers_after_its_result_is_ended_and_the_result_stands() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("codex.jsonl");
    std::fs::write(
        &out,
        [
            json!({"type": "thread.started", "thread_id": "t-linger"}),
            json!({"type": "item.completed", "item": {"type": "agent_message", "text": "```json
{\"ok\":true}
```"}}),
            json!({"type": "turn.completed", "usage": {"input_tokens": 1, "output_tokens": 2}}),
        ]
        .iter()
        .map(|line| {
            format!(
                "{line}
"
            )
        })
        .collect::<String>(),
    )
    .unwrap();
    let (bin, args) = print_then_linger_command(&out);
    let started = std::time::Instant::now();
    let result = run_spawn(
        &bin,
        &args,
        dir.path(),
        Some(Duration::from_millis(300)),
        None,
        Box::new(crate::engines::codex::CodexReader::new(json!({"type": "object"}))),
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "it didn't wait out the lingering process"
    );
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.structured, Some(json!({"ok": true})));
}

/// Stands in for an engine's own `args`/`env`/`prompt`/`reader`: whatever `args` it's given is
/// exactly what the runner spawns, proving `run_session` never special-cases an engine.
struct ArgsEngine {
    args: Vec<String>,
}
impl Engine for ArgsEngine {
    fn id(&self) -> EngineId {
        EngineId::Claude
    }
    fn binary(&self, _env: &Env, _windows: bool, _path_dirs: &[PathBuf]) -> Result<PathBuf> {
        unreachable!("not exercised by run_session")
    }
    fn args(&self, _spec: &SessionSpec) -> Vec<String> {
        self.args.clone()
    }
    fn env(&self, _spec: &SessionSpec) -> Vec<(String, String)> {
        vec![]
    }
    fn prompt(&self, spec: &SessionSpec) -> String {
        spec.prompt.clone()
    }
    fn reader(&self, spec: &SessionSpec) -> Box<dyn super::super::engine::EngineReader> {
        Box::new(SessionReader::new(spec.model == "local"))
    }
    fn summarize(&self, _event: &serde_json::Value, _at: i64) -> Vec<super::super::engine::SessionEvent> {
        unreachable!("not exercised by run_session")
    }
}

/// A command that prints one successful `result` event, and an `ArgsEngine` built to run it
/// — the shared fixture both "`run_session` ran a successful session" tests below start from.
fn success_session(dir: &Path) -> (PathBuf, ArgsEngine) {
    let out = dir.join("out.jsonl");
    std::fs::write(
        &out,
        r#"{"type":"result","subtype":"success","is_error":false,"structured_output":{"status":"pr_opened"},"session_id":"sess-1"}"#,
    )
    .unwrap();
    let (bin, args) = print_file_command(&out);
    (bin, ArgsEngine { args })
}

#[test]
fn a_budget_is_dropped_only_on_a_subscription() {
    let mut spec = SessionSpec {
        engine: None,
        model: "sonnet".to_string(),
        prompt: "hi".to_string(),
        schema: json!({"type": "object"}),
        cwd: PathBuf::new(),
        max_turns: None,
        budget_usd: 5.0,
        start: SessionStart::Ephemeral,
        readonly: false,
        shell: true,
        cursor: None,
        local: None,
        sandbox: false,
        effort: Effort::default(),
    };
    assert_eq!(uncapped_on(&spec, true).unwrap().budget_usd, 0.0);
    assert!(uncapped_on(&spec, false).is_none());
    spec.budget_usd = 0.0;
    assert!(uncapped_on(&spec, true).is_none());
}

#[tokio::test]
async fn run_session_dispatches_through_the_engine_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, engine) = success_session(dir.path());
    let spec = crate::engines::engine::test_spec(dir.path(), "hi");
    let result = run_session(&engine, &bin, &spec, "known", None, Watch::default())
        .await
        .unwrap();
    assert!(result.ok);
    assert_eq!(result.session_id, "sess-1");
}

// TranscriptSink: teeing a session's raw output to the run's own .jsonl

#[tokio::test]
async fn spawn_and_read_tees_the_sessions_raw_lines_to_the_sink_after_opening_it_itself() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.jsonl");
    let line = r#"{"type":"result","subtype":"success","is_error":false,"structured_output":{},"session_id":"sess-1"}"#;
    std::fs::write(&out, line).unwrap();
    let (bin, args) = print_file_command(&out);
    let sink_path = dir.path().join("deep").join("sess-1.jsonl");
    let file = open_sink(
        &TranscriptSink {
            path: sink_path.clone(),
            lane: Some(3),
            append: false,
            said: None,
        },
        &base_spec(dir.path()),
    )
    .unwrap();

    spawn_and_read(
        spec(&bin, &args, dir.path(), None, Watch::default(), None),
        Box::new(SessionReader::new(false)),
        Some(file),
    )
    .await
    .unwrap();

    let written = std::fs::read_to_string(&sink_path).unwrap();
    let lines: Vec<&str> = written.lines().collect();
    assert_eq!(lines.len(), 2);
    let meta: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(meta["type"], "retaskable_meta");
    assert_eq!(meta["model"], "sonnet");
    assert_eq!(meta["engine"], "claude");
    assert_eq!(meta["lane"], 3);
    assert!(meta["at"].is_i64());
    assert_eq!(lines[1], line);
}

#[test]
fn only_a_resumed_session_that_appends_carries_on_in_its_run_file() {
    use crate::engines::engine::SessionStart;
    let dir = tempfile::tempdir().unwrap();
    let sink = |append| TranscriptSink {
        path: dir.path().join("s.jsonl"),
        lane: None,
        append,
        said: None,
    };
    let with = |start: SessionStart| SessionSpec {
        start,
        ..base_spec(dir.path())
    };
    let metas = || {
        std::fs::read_to_string(dir.path().join("s.jsonl"))
            .unwrap()
            .lines()
            .filter(|l| l.contains("retaskable_meta"))
            .count()
    };
    open_sink(&sink(true), &with(SessionStart::Fresh("s".into()))).unwrap();
    assert_eq!(metas(), 1);
    open_sink(&sink(true), &with(SessionStart::Resume("s".into()))).unwrap();
    open_sink(&sink(true), &with(SessionStart::Resume("s".into()))).unwrap();
    assert_eq!(metas(), 3, "each turn's meta line starts its part");
    open_sink(&sink(false), &with(SessionStart::Resume("s".into()))).unwrap();
    assert_eq!(metas(), 1, "a resumed run that doesn't append replaces the file");
    open_sink(&sink(true), &with(SessionStart::Resume("s".into()))).unwrap();
    open_sink(&sink(true), &with(SessionStart::Fresh("s".into()))).unwrap();
    assert_eq!(metas(), 1, "a fresh start replaces it");
}

#[tokio::test]
async fn run_session_opens_the_sink_itself_so_a_transcript_reads_back_through_started_on_and_read_transcripts() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, engine) = success_session(dir.path());
    let data_dir = tempfile::tempdir().unwrap();
    let sink = TranscriptSink {
        path: crate::paths::run_dir(data_dir.path(), "proj", "A1").join("sess-1.jsonl"),
        lane: Some(2),
        append: false,
        said: None,
    };

    let result = run_session(
        &engine,
        &bin,
        &base_spec(dir.path()),
        "sess-1",
        Some(&sink),
        Watch::default(),
    )
    .await
    .unwrap();
    assert!(result.ok);

    let started = crate::engines::transcripts::started_on(data_dir.path(), "proj", "A1", "sess-1").unwrap();
    assert_eq!(started.engine, EngineId::Claude);
    assert_eq!(started.model, "sonnet");
    assert_eq!(started.lane, Some(2));

    let transcripts = crate::engines::transcripts::read_transcripts(data_dir.path(), "proj", "A1");
    assert_eq!(transcripts.len(), 1);
    assert!(transcripts[0].events.iter().any(|e| e.text == "Finished: done"));
}

#[test]
fn a_claude_session_on_the_local_model_records_local_in_its_header_and_started_on_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut local = base_spec(dir.path());
    local.local = Some(crate::engines::engine::LocalTarget {
        base_url: "http://127.0.0.1:11436".into(),
        model: "tiel-coder-35b".into(),
    });
    let sink = TranscriptSink {
        path: crate::paths::run_dir(dir.path(), "proj", "A1").join("drafter.jsonl"),
        lane: None,
        append: false,
        said: None,
    };
    open_sink(&sink, &local).unwrap();
    let started = crate::engines::transcripts::started_on(dir.path(), "proj", "A1", "drafter").unwrap();
    assert_eq!((started.engine, started.model.as_str()), (EngineId::Claude, "local"));
    // Without a local target the header keeps the spec's model.
    open_sink(&sink, &base_spec(dir.path())).unwrap();
    let started = crate::engines::transcripts::started_on(dir.path(), "proj", "A1", "drafter").unwrap();
    assert_eq!(started.model, "sonnet");
}

/// The most of `n` sessions on `model`/`engine` that ran at once. Each session logs `s` when it starts and `e` when it
/// ends. With `together`, a session waits (up to ten seconds) until all `n` have started, so sessions that may run
/// side by side always do; without it each holds briefly, and sessions that must take turns never overlap.
#[cfg(unix)]
async fn most_at_once(n: usize, model: &str, engine: EngineId, together: bool) -> usize {
    let dir = tempfile::tempdir().unwrap();
    let (_, _) = success_session(dir.path());
    let (out, log) = (dir.path().join("out.jsonl"), dir.path().join("marks"));
    let hold = if together {
        format!(
            "i=0; while [ $(grep -c s {l}) -lt {n} ] && [ $i -lt 1000 ]; do sleep 0.01; i=$((i+1)); done",
            l = log.display()
        )
    } else {
        "sleep 0.05".to_string()
    };
    let fake = ArgsEngine {
        args: vec![
            "-c".into(),
            format!(
                "echo s >> {l}; {hold}; echo e >> {l}; cat {o}",
                l = log.display(),
                o = out.display()
            ),
        ],
    };
    let spec = SessionSpec {
        model: model.to_string(),
        engine: Some(engine),
        ..base_spec(dir.path())
    };
    let runs = (0..n).map(|_| run_session_tracked(&fake, Path::new("sh"), &spec, "k", None, Watch::default(), None));
    for r in futures_util::future::join_all(runs).await {
        assert!(r.unwrap().ok);
    }
    let (mut now, mut most) = (0usize, 0usize);
    for mark in std::fs::read_to_string(log).unwrap().lines() {
        if mark == "s" {
            now += 1;
            most = most.max(now);
        } else {
            now -= 1;
        }
    }
    most
}

#[cfg(unix)]
#[tokio::test]
async fn an_opus_cap_of_one_runs_opus_sessions_one_after_the_other() {
    super::super::model_slots::set_global(super::super::model_slots::ModelSlots::new(
        crate::config::ModelConcurrency {
            opus: Some(1),
            sonnet: None,
        },
    ));
    assert_eq!(most_at_once(2, "opus", EngineId::Claude, false).await, 1);
    // Uncapped sessions all start before any ends: each waits for the others.
    assert_eq!(most_at_once(2, "sonnet", EngineId::Claude, true).await, 2);
    for engine in [EngineId::Cursor, EngineId::Pi, EngineId::Codex] {
        assert_eq!(most_at_once(2, "opus", engine, true).await, 2);
    }
}

/// A sink with nothing of its own for the meta line.
fn no_sink() -> TranscriptSink {
    TranscriptSink {
        path: std::path::PathBuf::new(),
        lane: None,
        append: false,
        said: None,
    }
}

fn base_spec(cwd: &Path) -> SessionSpec {
    crate::engines::engine::test_spec(cwd, "hi")
}

#[test]
fn killed_for_time_is_a_failed_cursor_time_result_naming_whole_minutes() {
    let r = killed_for_time("known", Duration::from_secs(25 * 60 + 59));
    assert!(!r.ok);
    assert_eq!(r.subtype, "cursor_time");
    assert_eq!(r.session_id, "known");
    assert_eq!(r.error.as_deref(), Some("killed after 25 minutes, past its time limit"));
    assert!(!r.limit_hit && !r.signed_out);
}

#[test]
fn meta_line_names_the_engine_model_and_lane_it_started_on() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = base_spec(dir.path());
    spec.engine = Some(EngineId::Codex);
    spec.model = "gpt-x".to_string();
    let sink = TranscriptSink {
        lane: Some(3),
        said: Some(Said {
            by: "ada".into(),
            text: "Fix the login".into(),
        }),
        ..no_sink()
    };
    let line: serde_json::Value = serde_json::from_str(&meta_line(&spec, &sink)).unwrap();
    assert_eq!(line["type"], "retaskable_meta");
    assert_eq!(line["engine"], EngineId::Codex.to_string());
    assert_eq!(line["model"], "gpt-x");
    assert_eq!(line["lane"], 3);
    assert_eq!((&line["said"], &line["by"]), (&json!("Fix the login"), &json!("ada")));
    assert!(line["at"].is_i64() || line["at"].is_u64());
}

#[test]
fn meta_line_defaults_to_claude_and_leaves_out_a_missing_lane() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = base_spec(dir.path());
    spec.engine = None;
    let line: serde_json::Value = serde_json::from_str(&meta_line(&spec, &no_sink())).unwrap();
    assert_eq!(line["engine"], EngineId::Claude.to_string());
    assert!(line.get("lane").is_none() && line.get("said").is_none());
}

#[test]
fn meta_line_only_says_local_for_a_claude_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = base_spec(dir.path());
    spec.local = Some(crate::engines::engine::LocalTarget {
        base_url: "http://127.0.0.1:11436".into(),
        model: "tiel-coder-35b".into(),
    });
    let model_of = |spec: &SessionSpec| {
        let v: serde_json::Value = serde_json::from_str(&meta_line(spec, &no_sink())).unwrap();
        v["model"].as_str().unwrap().to_string()
    };
    spec.engine = Some(EngineId::Claude);
    assert_eq!(model_of(&spec), "local");
    spec.engine = Some(EngineId::Codex);
    assert_eq!(model_of(&spec), spec.model);
}

/// OpenCode works in `$PWD` rather than its real working folder, so a session's `PWD` is its own folder, never the
/// agent's.
#[cfg(unix)]
#[tokio::test]
async fn a_session_s_pwd_is_its_own_folder_not_the_agents() {
    let dir = tempfile::tempdir().unwrap();
    let lane = dir.path().join("lane");
    std::fs::create_dir(&lane).unwrap();
    let sink_path = dir.path().join("out.jsonl");
    let file = open_sink(
        &TranscriptSink {
            path: sink_path.clone(),
            lane: None,
            append: false,
            said: None,
        },
        &base_spec(&lane),
    )
    .unwrap();
    // `printenv` reports `PWD` as it was handed over (a shell would set it again from the real folder).
    let (bin, args) = (PathBuf::from("printenv"), vec!["PWD".to_string()]);
    assert_ne!(std::env::var("PWD").ok().as_deref(), lane.to_str());
    spawn_and_read(
        spec(&bin, &args, &lane, None, Watch::default(), None),
        Box::new(SessionReader::new(false)),
        Some(file),
    )
    .await
    .unwrap();
    let written = std::fs::read_to_string(&sink_path).unwrap();
    assert_eq!(written.lines().nth(1), lane.to_str(), "{written}");
}

/// smart-coder's judge refuses a review's `finish` and it goes on: its answer stands and it is stopped before it edits.
#[cfg(not(windows))]
#[tokio::test]
async fn a_session_whose_answer_is_taken_early_is_ended_before_it_changes_more() {
    let dir = tempfile::tempdir().unwrap();
    let wrote = serde_json::json!({"tool": "create_file", "path": ".retaskable-result.json", "content": "{\"verdict\": \"approve\"}"});
    let turn = serde_json::json!({"type": "ModelTurn", "raw": wrote.to_string()});
    let refused = serde_json::json!({"type": "ToolResult", "summary": "finish refused: not done"});
    std::fs::write(dir.path().join("out"), format!("{turn}\n{refused}\n")).unwrap();
    let args = [
        "-c".to_string(),
        "cat out; sleep 2; echo more > edited; sleep 60".to_string(),
    ];
    let schema =
        serde_json::json!({"type": "object", "properties": {"verdict": {"type": "string"}}, "required": ["verdict"]});
    let reader = super::super::smart_coder::SmartCoderReader::new(schema, dir.path(), false);
    let start = std::time::Instant::now();
    let result = run_spawn(Path::new("sh"), &args, dir.path(), None, None, Box::new(reader)).await;
    assert!(result.ok, "{:?}", result.error);
    assert!(start.elapsed() < Duration::from_secs(10));
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!dir.path().join("edited").exists());
}
