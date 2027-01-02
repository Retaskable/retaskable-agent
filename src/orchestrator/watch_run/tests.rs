//! `watch` runs against a fake `gh` and a repo whose base branch has a workflow.
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::backlog::Client;
use crate::config::ProjectConfig;
use crate::orchestrator::driver::{RunContext, RunEnd, RunEndSender, RunProcesses};
use crate::runs::RunLocks;
use crate::test_support::write_executable;

/// A git repo whose `origin/main` has a workflow that runs on pull requests, so CI counts as covering the base.
pub(crate) fn repo_with_ci(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(
        repo.join(".github/workflows/ci.yml"),
        "on:\n  pull_request:\n    branches: [main]\njobs:\n  t:\n    runs-on: x\n",
    )
    .unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "."],
        &["commit", "-qm", "ci"],
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    ] {
        crate::git_bin::run_test_git(&repo, args);
    }
    repo
}

/// A fake `gh` (unix): `pr checks` prints `checks` and exits `code`, or fails when `error` exists or hangs when
/// `hang` does; `run view` prints `log`; every call is logged to `calls.log`. When `checks.next` exists, a read
/// that has answered moves it (and `code.next`) into place, so the next read sees it: a change tied to a read, not
/// to a clock.
pub(crate) fn fake_gh(dir: &Path) -> PathBuf {
    let path = dir.join("fake_gh.sh");
    let script = r#"#!/bin/sh
d=$(dirname "$0")
echo "$*" >> "$d/calls.log"
case "$*" in
  "pr list "*) if [ -f "$d/list" ]; then cat "$d/list"; else echo '[]'; fi;;
  *--json*) echo '[]';;
  "run view "*) cat "$d/log";;
  "pr checks "*)
    [ -f "$d/hang" ] && sleep 30
    if [ -f "$d/error" ]; then echo boom >&2; exit 1; fi
    cat "$d/checks"
    c=$(cat "$d/code" 2>/dev/null || echo 0)
    if [ -f "$d/checks.next" ]; then mv "$d/checks.next" "$d/checks"; mv "$d/code.next" "$d/code"; fi
    exit $c;;
esac
"#;
    write_executable(&path, script);
    path
}

/// Writes atomically (temp file, then rename), so a fake `gh` running meanwhile never reads a
/// file `fs::write` has truncated but not yet filled.
pub(crate) fn set(dir: &Path, name: &str, text: &str) {
    let temp = dir.join(format!("{name}.tmp"));
    std::fs::write(&temp, text).unwrap();
    std::fs::rename(temp, dir.join(name)).unwrap();
}

pub(crate) fn calls(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty()) // `write_executable` runs the script once with nothing
        .map(String::from)
        .collect()
}

/// A run with no lane against the store at `url`; its process registrations are kept open (leaked) so a registered
/// tree isn't cut as the loop's gone.
pub(crate) fn lane_free_request(
    token: &str,
    kind: RunKind,
    piece: crate::backlog::runs::RunPiece,
    config: ProjectConfig,
    url: &str,
    ends: RunEndSender,
) -> RunRequest {
    let (processes, processes_rx) = RunProcesses::channel();
    std::mem::forget(processes_rx);
    RunRequest {
        token: token.into(),
        kind,
        piece,
        other: Default::default(),
        lane: None,
        engine: None,
        ends,
        events: crate::orchestrator::driver::RunEventSender::channel().0,
        project: "p".into(),
        processes,
        stop: Default::default(),
        context: RunContext {
            project: "p".into(),
            config,
            client: std::sync::Arc::new(Client::new(url)),
            repo: 1,
            token: String::new(),
            locks: RunLocks::default(),
            fall: None,
            wakes: None,
        },
    }
}

fn request(repo: &Path, change: Value, max_minutes: u32) -> (RunRequest, tokio::sync::mpsc::UnboundedReceiver<RunEnd>) {
    let (ends, rx) = RunEndSender::channel();
    let mut config = ProjectConfig {
        repo_path: repo.display().to_string(),
        base_branch: "main".into(),
        ..Default::default()
    };
    config.tuning.store.as_mut().unwrap().ci_max_minutes = max_minutes;
    let piece = serde_json::from_value(json!({ "title": "t", "change": change })).unwrap();
    let request = lane_free_request("W1", RunKind::Watch, piece, config, "http://127.0.0.1:1", ends);
    (request, rx)
}

async fn run(dir: &Path, change: Value, max_minutes: u32) -> RunEnd {
    let repo = repo_with_ci(dir);
    let (request, mut rx) = request(&repo, change, max_minutes);
    let runner = WatchRuns::with(fake_gh(dir), Duration::from_millis(5), Some(Duration::from_millis(1)));
    runner.start(request).unwrap();
    let end = tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .expect("the run ended")
        .unwrap();
    crate::backlog::store_contract::check(RunKind::Watch, &end);
    end
}

#[test]
fn it_runs_watch_and_only_watch() {
    assert_eq!(WatchRuns::new().kinds(), [RunKind::Watch]);
}

/// The first read of the checks is pending (`gh` exits 8); every read after it passes.
fn pending_then_pass(dir: &Path) {
    set(dir, "checks", "t\tpending\t0\thttps://x/t\t\n");
    set(dir, "code", "8");
    set(dir, "code.next", "0");
    set(dir, "checks.next", "t\tpass\t1s\thttps://x/t\t\n");
}

#[tokio::test]
async fn passing_checks_end_green_after_pending_ones_settle() {
    let dir = tempfile::tempdir().unwrap();
    pending_then_pass(dir.path());
    let end = run(dir.path(), json!({ "number": 7 }), 120).await;
    assert_eq!((end.token.as_str(), end.outcome), ("W1", RunOutcome::Green));
    assert!(calls(dir.path()).len() > 1, "it read more than once");
    assert_eq!(calls(dir.path())[0], "pr checks 7");
}

#[tokio::test]
async fn a_failing_check_ends_red_with_its_name_link_and_log_tail() {
    let dir = tempfile::tempdir().unwrap();
    let link = "https://github.com/o/r/actions/runs/42/job/9";
    set(
        dir.path(),
        "checks",
        &format!("ok\tpass\t1s\thttps://x/ok\t\nbuild\tfail\t1s\t{link}\t\n"),
    );
    set(dir.path(), "code", "8");
    set(dir.path(), "log", "one\ntwo\n");
    let end = run(dir.path(), json!("https://github.com/o/r/pull/7"), 120).await;
    assert_eq!(end.outcome, RunOutcome::Red);
    assert_eq!(
        end.result["checks"],
        json!([{ "name": "build", "link": link, "log": "one\ntwo" }])
    );
    let what = end.result["what"].as_str().unwrap();
    assert!(
        what.contains("build") && what.contains(link) && what.contains("one\ntwo"),
        "{what}"
    );
}

#[tokio::test]
async fn ci_still_pending_past_the_limit_ends_failed() {
    let dir = tempfile::tempdir().unwrap();
    set(dir.path(), "checks", "t\tpending\t0\thttps://x/t\t\n");
    set(dir.path(), "code", "8");
    let end = run(dir.path(), json!(7), 0).await;
    let RunOutcome::Failed(why) = end.outcome else {
        panic!("{:?}", end.outcome)
    };
    assert!(why.contains("pending after the limit"), "{why}");
}

/// A project that requires CI, whose base has it, where nothing ever ran: the watch gives up (`ciMaxMinutes` and
/// `ciGraceMinutes` both 0, so at once), and before it does it forces GitHub to try again (the `ci-ready` label off
/// then back on), not just another passive relabel-and-wait.
#[tokio::test]
async fn a_watch_that_gives_up_with_nothing_ever_started_forces_a_rerun() {
    let dir = tempfile::tempdir().unwrap();
    set(dir.path(), "checks", "");
    let repo = repo_with_ci(dir.path());
    let (mut request, mut rx) = request(&repo, json!(7), 0);
    request.context.config.require_ci = true;
    request.context.config.ci_when_ready = Some(true);
    request.context.config.tuning.store.as_mut().unwrap().ci_grace_minutes = 0;
    let runner = WatchRuns::with(
        fake_gh(dir.path()),
        Duration::from_millis(5),
        Some(Duration::from_millis(1)),
    );
    runner.start(request).unwrap();
    let end = tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .expect("the run ended")
        .unwrap();
    let RunOutcome::Failed(why) = end.outcome else {
        panic!("{:?}", end.outcome)
    };
    assert!(why.contains("never started"), "{why}");
    let calls = calls(dir.path());
    assert!(
        calls.iter().any(|c| c.contains("ci-ready")),
        "expected a forced rerun to toggle the ci-ready label, got {calls:?}"
    );
}

/// A project that requires CI, whose base has it, where nothing has shown up yet but `ciMaxMinutes` (60) is far off:
/// the watch keeps waiting (never ends), and once the held wait passes the early-force threshold (set to 20ms here,
/// `EARLY_FORCE_MINUTES` in production) it forces a rerun once — the `ci-ready` label off then back on, two more
/// calls on top of the one `put_label` already made when the hold started — and never again, however many more polls
/// go by.
#[tokio::test]
async fn a_held_wait_forces_a_rerun_once_early_long_before_giving_up() {
    let dir = tempfile::tempdir().unwrap();
    set(dir.path(), "checks", "");
    let repo = repo_with_ci(dir.path());
    let (mut request, mut rx) = request(&repo, json!(7), 60);
    request.context.config.require_ci = true;
    request.context.config.ci_when_ready = Some(true);
    request.context.config.tuning.store.as_mut().unwrap().ci_grace_minutes = 0;
    let runner = WatchRuns::with_early_force(
        fake_gh(dir.path()),
        Duration::from_millis(5),
        Some(Duration::from_millis(1)),
        Duration::from_millis(20),
    );
    runner.start(request).unwrap();
    let ready_calls = |dir: &Path| calls(dir).iter().filter(|c| c.contains("ci-ready")).count();
    // Poll for it rather than sleeping a fixed span: a real `gh` subprocess's spawn time varies.
    tokio::time::timeout(Duration::from_secs(10), async {
        while ready_calls(dir.path()) < 3 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("one label put when the hold started, two more (off, on) from the one early forced rerun never arrived");
    assert!(
        tokio::time::timeout(Duration::from_millis(50), rx.recv())
            .await
            .is_err(),
        "ciMaxMinutes is still far off: the hold keeps waiting, it doesn't give up"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(ready_calls(dir.path()), 3, "never a second forced rerun this run");
}

/// A watch never ended by the agent's own clock: only the store's `ceilingMs` (here 0, so at once) bounds it, and with none the beat's
/// `stop` is all that ends it.
#[tokio::test]
async fn the_watchs_limit_is_the_stores_ceiling_ms_and_none_is_held_here() {
    let dir = tempfile::tempdir().unwrap();
    set(dir.path(), "checks", "t\tpending\t0\thttps://x/t\t\n");
    set(dir.path(), "code", "8");
    let repo = repo_with_ci(dir.path());
    let (mut request, mut rx) = request(&repo, json!(7), 120);
    assert_eq!(request.ceiling(), None);
    request.other.insert("ceilingMs".into(), json!(0));
    assert_eq!(request.ceiling(), Some(Duration::ZERO));
    let runner = WatchRuns::with(
        fake_gh(dir.path()),
        Duration::from_millis(5),
        Some(Duration::from_millis(1)),
    );
    runner.start(request).unwrap();
    let end = tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .expect("ended")
        .unwrap();
    let RunOutcome::Failed(why) = end.outcome else {
        panic!("{:?}", end.outcome)
    };
    assert!(why.contains("time limit"), "{why}");
}

#[tokio::test]
async fn a_gh_error_is_retried_and_the_fifth_in_a_row_ends_failed() {
    let dir = tempfile::tempdir().unwrap();
    set(dir.path(), "error", "");
    let end = run(dir.path(), json!(7), 120).await;
    let RunOutcome::Failed(why) = end.outcome else {
        panic!("{:?}", end.outcome)
    };
    assert!(why.contains("boom"), "{why}");
    assert_eq!(calls(dir.path()).len(), 5);
}

#[tokio::test]
async fn a_piece_with_no_change_and_no_open_one_on_its_branch_ends_failed() {
    let dir = tempfile::tempdir().unwrap();
    let end = run(dir.path(), Value::Null, 120).await;
    assert_eq!(
        end.outcome,
        RunOutcome::Failed("The piece has no change to watch, and no open one is on its branch.".into())
    );
    // Only the lookup by branch: no checks were read.
    let asked = calls(dir.path());
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].starts_with("pr list --head retaskable/"), "{asked:?}");
}

#[tokio::test]
async fn a_piece_with_no_recorded_change_is_watched_by_the_change_open_on_its_branch() {
    let dir = tempfile::tempdir().unwrap();
    set(
        dir.path(),
        "list",
        r#"[{"number":4012,"url":"https://github.com/o/r/pull/4012"}]"#,
    );
    set(dir.path(), "checks", "t\tpass\t1s\thttps://x/t\t\n");
    let repo = repo_with_ci(dir.path());
    let (mut request, mut rx) = request(&repo, Value::Null, 120);
    request.piece.branch = Some("retaskable/p-1-s0".into());
    let runner = WatchRuns::with(
        fake_gh(dir.path()),
        Duration::from_millis(5),
        Some(Duration::from_millis(1)),
    );
    runner.start(request).unwrap();
    let end = tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(end.outcome, RunOutcome::Green);
    let asked = calls(dir.path());
    assert_eq!(
        asked[0], "pr list --head retaskable/p-1-s0 --state open --json number,url",
        "{asked:?}"
    );
    assert_eq!(asked[1], "pr checks 4012", "{asked:?}");
}

#[tokio::test]
async fn a_piece_that_only_has_a_pr_url_is_watched_without_a_lookup() {
    let dir = tempfile::tempdir().unwrap();
    set(dir.path(), "checks", "t\tpass\t1s\thttps://x/t\t\n");
    let repo = repo_with_ci(dir.path());
    let (mut request, mut rx) = request(&repo, Value::Null, 120);
    request.piece =
        serde_json::from_value(json!({ "title": "t", "prUrl": "https://github.com/o/r/pull/9", "prNumber": 9 }))
            .unwrap();
    let runner = WatchRuns::with(
        fake_gh(dir.path()),
        Duration::from_millis(5),
        Some(Duration::from_millis(1)),
    );
    runner.start(request).unwrap();
    let end = tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(end.outcome, RunOutcome::Green);
    assert_eq!(calls(dir.path())[0], "pr checks https://github.com/o/r/pull/9");
}

/// The `ci` events a watch of `dir`'s fake `gh` sends, as (state, ms), and how the run ended.
async fn ci_events(
    dir: &Path,
    change_after: impl std::future::Future<Output = ()> + Send + 'static,
) -> (Vec<(String, f64)>, RunEnd) {
    let repo = repo_with_ci(dir);
    let (mut request, mut rx) = request(&repo, json!({ "number": 7 }), 120);
    let (events, mut events_rx) = crate::orchestrator::driver::RunEventSender::channel();
    request.events = events;
    tokio::spawn(change_after);
    WatchRuns::with(fake_gh(dir), Duration::from_millis(5), Some(Duration::from_millis(1)))
        .start(request)
        .unwrap();
    let end = tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let mut seen = Vec::new();
    while let Ok(crate::telemetry::Event::Ci(c)) = events_rx.try_recv() {
        assert_eq!(c.item.as_deref(), Some("t"));
        seen.push((c.state.unwrap(), c.ms.unwrap()));
    }
    (seen, end)
}

#[tokio::test]
async fn pending_reads_then_pass_send_two_ci_events_never_a_repeat() {
    let dir = tempfile::tempdir().unwrap();
    pending_then_pass(dir.path());
    let (seen, end) = ci_events(dir.path(), async {}).await;
    assert_eq!(end.outcome, RunOutcome::Green);
    let states: Vec<&str> = seen.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(states, ["pending", "pass"]);
    assert!(seen[0].1 < seen[1].1);
}

#[tokio::test]
async fn a_red_run_ends_with_a_fail_event() {
    let dir = tempfile::tempdir().unwrap();
    set(dir.path(), "checks", "t\tfail\t1s\thttps://x/t\t\n");
    set(dir.path(), "code", "1");
    set(dir.path(), "log", "boom\n");
    let (seen, end) = ci_events(dir.path(), async {}).await;
    assert_eq!(end.outcome, RunOutcome::Red);
    assert_eq!(seen.last().map(|(s, _)| s.as_str()), Some("fail"));
}

#[tokio::test]
async fn gh_errors_send_no_ci_event() {
    let dir = tempfile::tempdir().unwrap();
    set(dir.path(), "error", "");
    let (seen, end) = ci_events(dir.path(), async {}).await;
    assert!(matches!(end.outcome, RunOutcome::Failed(_)));
    assert!(seen.is_empty());
}

#[test]
fn no_checks_or_a_green_with_the_no_ci_note_read_as_none() {
    use crate::ci_watch::{Check, CheckState};
    let check = |state| Check {
        name: "t".into(),
        state,
        link: String::new(),
        started: None,
    };
    let wait = Decision::Wait;
    assert_eq!(ci_state(&[], &wait), "none");
    assert_eq!(
        ci_state(
            &[check(CheckState::Pass)],
            &Decision::Green {
                note: Some("no CI".into())
            }
        ),
        "none"
    );
    assert_eq!(
        ci_state(&[check(CheckState::Pass), check(CheckState::Pending)], &wait),
        "pending"
    );
    assert_eq!(
        ci_state(&[check(CheckState::Pass), check(CheckState::Fail)], &wait),
        "fail"
    );
    assert_eq!(
        ci_state(&[check(CheckState::Pass), check(CheckState::Skipping)], &wait),
        "pass"
    );
}

#[tokio::test]
async fn a_repo_with_no_ci_sends_none() {
    let dir = tempfile::tempdir().unwrap();
    let repo = repo_with_ci(dir.path());
    let git = |args: &[&str]| crate::git_bin::run_test_git(&repo, args);
    // The base branch's workflow is gone, so no CI covers it.
    git(&["rm", "-rq", ".github"]);
    git(&["commit", "-qm", "x"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    set(dir.path(), "checks", "");
    let (mut request, mut rx) = request(&repo, json!({ "number": 7 }), 120);
    let (events, mut events_rx) = crate::orchestrator::driver::RunEventSender::channel();
    request.events = events;
    WatchRuns::with(fake_gh(dir.path()), Duration::from_millis(5), None)
        .start(request)
        .unwrap();
    let end = tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(end.outcome, RunOutcome::Green);
    let Ok(crate::telemetry::Event::Ci(c)) = events_rx.try_recv() else {
        panic!("no ci event")
    };
    assert_eq!(c.state.as_deref(), Some("none"));
    assert!(events_rx.try_recv().is_err());
}

/// How many times the checks were read (a pending read also asks for `--json`).
fn reads(dir: &Path) -> usize {
    calls(dir).iter().filter(|c| *c == "pr checks 7").count()
}

/// The poll is a minute here, so only the store's push can end the wait inside the test's 20 seconds.
#[tokio::test]
async fn a_push_reads_the_checks_at_once_instead_of_waiting_out_the_poll() {
    let dir = tempfile::tempdir().unwrap();
    pending_then_pass(dir.path());
    let repo = repo_with_ci(dir.path());
    let (mut request, mut rx) = request(&repo, json!({ "number": 7 }), 120);
    let signals = crate::work_signal::WorkSignals::default();
    request.context.wakes = Some(signals.clone());
    let runner = WatchRuns::with(
        fake_gh(dir.path()),
        Duration::from_secs(60),
        Some(Duration::from_millis(1)),
    );
    runner.start(request).unwrap();
    // The first read is pending; the run now waits a minute.
    while calls(dir.path()).is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(reads(dir.path()), 1, "no second read before a push");
    // The CI runner reported `ci_finish`: the store pushed `work_available`.
    crate::backlog_socket::wake::wake(&signals, "p", &crate::backlog_socket::Push::WorkAvailable);
    let end = tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .expect("the push ended the wait")
        .unwrap();
    assert_eq!(end.outcome, RunOutcome::Green);
    assert_eq!(reads(dir.path()), 2);
}

/// A push for another project, or none, leaves the poll as the only wake.
#[tokio::test]
async fn a_push_for_another_project_does_not_wake_the_watch() {
    let dir = tempfile::tempdir().unwrap();
    pending_then_pass(dir.path());
    let repo = repo_with_ci(dir.path());
    let (mut request, mut rx) = request(&repo, json!({ "number": 7 }), 120);
    let signals = crate::work_signal::WorkSignals::default();
    request.context.wakes = Some(signals.clone());
    let runner = WatchRuns::with(
        fake_gh(dir.path()),
        Duration::from_secs(60),
        Some(Duration::from_millis(1)),
    );
    runner.start(request).unwrap();
    while calls(dir.path()).is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    signals.wake_ci("other");
    assert!(
        tokio::time::timeout(Duration::from_secs(7), rx.recv()).await.is_err(),
        "still waiting out its poll"
    );
    assert_eq!(reads(dir.path()), 1);
}

#[test]
fn no_checks_within_the_grace_is_not_green_for_a_project_requiring_ci() {
    let none_ran = || Decision::Green {
        note: Some("no CI checks ran".into()),
    };
    let min = |m: u64| Duration::from_secs(m * 60);
    // Requires CI: keeps waiting, then ends as failed (a person), never green.
    assert_eq!(hold_for_ci(none_ran(), true, min(11), 120), (Decision::Wait, true));
    assert!(matches!(
        hold_for_ci(none_ran(), true, min(121), 120),
        (Decision::Failed { .. }, true)
    ));
    // A project without CI keeps today's behaviour, as do real results.
    assert_eq!(hold_for_ci(none_ran(), false, min(11), 120), (none_ran(), false));
    assert_eq!(
        hold_for_ci(Decision::Green { note: None }, true, min(11), 120),
        (Decision::Green { note: None }, false)
    );
}

#[test]
fn a_held_wait_is_due_for_one_early_force_past_the_threshold_and_never_a_second() {
    let after = Duration::from_secs(10 * 60);
    // Not due yet, whether or not it was already forced.
    assert!(!due_for_early_force(after - Duration::from_secs(1), false, after));
    assert!(!due_for_early_force(after - Duration::from_secs(1), true, after));
    // Due right at the threshold, but only once: already forced never fires again, however long it's gone on.
    assert!(due_for_early_force(after, false, after));
    assert!(!due_for_early_force(after, true, after));
    assert!(!due_for_early_force(after * 10, true, after));
}
