use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::orchestrator::driver::RunEndSender;
use crate::orchestrator::session::tests::{fake_gh, fake_name, project_in};

const COMMIT: &str = "echo 'fn a() {}' > small.rs; git add -A; git -c user.name=t -c user.email=t@t commit -qm small";

struct Rig {
    fall: Option<crate::orchestrator::driver::FallOver>,
    _dir: tempfile::TempDir,
    root: PathBuf,
    starter: Arc<PieceStarter>,
}

/// A project over a real repo whose `claude` saves each prompt as `prompt<n>.txt`, does `steps[n-1]` in the lane
/// (shell), then prints `answer`.
fn rig(steps: &[&str], answer: &str) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let repo = crate::test_support::repo_with_origin(&root);
    // A reviewer session (its prompt says so) is counted apart and answers from `review<m>.jsonl` (else the
    // approving `review_default.jsonl`); `review<m>.sleep` makes it hang.
    let mut script = format!(
        "#!/bin/sh\n[ $# -eq 0 ] && exit 0\nR='{}'\ncat > \"$R/in.txt\"\nif grep -q 'You are the final reviewer' \"$R/in.txt\"; then\nm=$(cat \"$R/count_r\" 2>/dev/null || echo 0); m=$((m+1)); echo $m > \"$R/count_r\"\ncp \"$R/in.txt\" \"$R/reviewer$m.txt\"\n[ -f \"$R/review$m.sleep\" ] && sleep 60\nf=\"$R/review$m.jsonl\"; [ -f \"$f\" ] || f=\"$R/review_default.jsonl\"\ncat \"$f\"; exit 0\nfi\nn=$(cat \"$R/count\" 2>/dev/null || echo 0); n=$((n+1)); echo $n > \"$R/count\"\necho \"$@\" >> \"$R/args_all\"\ncp \"$R/in.txt\" \"$R/prompt$n.txt\"\ncase $n in\n",
        root.display()
    );
    for (i, step) in steps.iter().enumerate() {
        script += &format!("{}) {step};;\n", i + 1);
    }
    script += &format!("esac\ncat \"{}\"\n", root.join("out.jsonl").display());
    let bin = root.join(fake_name());
    crate::test_support::write_executable(&bin, &script);
    std::fs::write(root.join("out.jsonl"), answer).unwrap();
    std::fs::write(root.join("review_default.jsonl"), reviewed("approve", "Fine.")).unwrap();
    let gh = root.join("gh.sh");
    fake_gh(&gh, &root);
    let project = project_in(&root, &repo);
    let (bin, gh) = (bin.to_string_lossy().into_owned(), gh.to_string_lossy().into_owned());
    let env = Env::new(move |k| match k {
        "RETASKABLE_CLAUDE" => Some(bin.clone()),
        "RETASKABLE_GH" => Some(gh.clone()),
        _ => None,
    });
    let starter = Arc::new(PieceStarter {
        data_dir: root.join("data"),
        projects: vec![project],
        choice: EngineChoiceConfig::default(),
        cursor_models: Default::default(),
        env,
        max_turns: 50,
        machine: "pc".into(),
        sessions: Default::default(),
    });
    Rig {
        fall: None,
        _dir: dir,
        root,
        starter,
    }
}

fn answer(status: &str, extra: &str) -> String {
    format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"structured_output":{{"status":"{status}","summary":"s"{extra}}},"session_id":"s"}}"#
    )
}

struct Started {
    ends: UnboundedReceiver<RunEnd>,
    trees: UnboundedReceiver<(String, Arc<crate::process_tree::ProcessTree>)>,
}

fn request(rig: &Rig, kind: RunKind, piece: Value) -> (RunRequest, Started) {
    let (ends, rx) = RunEndSender::channel();
    let (processes, trees) = crate::orchestrator::driver::RunProcesses::channel();
    let request = RunRequest {
        token: "tok".into(),
        project: "p".into(),
        processes,
        stop: Default::default(),
        kind,
        piece: serde_json::from_value(piece).unwrap(),
        other: Default::default(),
        lane: Some(lanes::lane_path(&rig.root.join("worktrees"), 1)),
        engine: None,
        ends,
        events: crate::orchestrator::driver::RunEventSender::channel().0,
        context: crate::orchestrator::driver::RunContext::for_test(),
    };
    (request, Started { ends: rx, trees })
}

fn piece() -> Value {
    json!({ "id": "pc1", "title": "Show the thing", "what": "Show it.", "doneWhen": "It shows." })
}

async fn end_of(rx: &mut UnboundedReceiver<RunEnd>) -> RunEnd {
    let end = tokio::time::timeout(Duration::from_secs(120), rx.recv())
        .await
        .expect("an end")
        .expect("the channel stays open");
    crate::backlog::store_contract::check(crate::backlog::runs::RunKind::Build, &end);
    end
}

fn origin_has(rig: &Rig, branch: &str) -> bool {
    !crate::git_bin::test_git_stdout(&rig.root.join("origin.git"), &["branch", "--list", branch]).is_empty()
}

const BRANCH: &str = "retaskable/pc1-show-the-thing-s0";

#[tokio::test]
async fn a_build_run_is_listed_on_its_lane_while_it_runs_and_not_after() {
    let r = rig(&[&format!("sleep 1; {COMMIT}")], &answer("pr_opened", ""));
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let rows = crate::orchestrator::fake_session_tests::rows_once_running(&r.starter.sessions).await;
    let info = &rows[0].info;
    assert_eq!(
        (info.project.as_str(), info.item_id.as_str(), info.role),
        ("p", "pc1", Role::Implementer)
    );
    assert_eq!((info.title.as_deref(), info.lane), (Some("Show the thing"), Some(1)));
    assert_eq!(info.engine, EngineId::Claude);
    assert!(!info.model.is_empty());
    assert_eq!(end_of(&mut s.ends).await.outcome, RunOutcome::PrOpened);
    assert!(r.starter.sessions.snapshot().is_empty());
}

#[tokio::test]
async fn a_build_run_opens_the_change_and_ends_pr_opened() {
    let r = rig(&[COMMIT], &answer("pr_opened", ""));
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert_eq!(end.outcome, RunOutcome::PrOpened);
    assert_eq!(end.result["branch"], BRANCH);
    assert_eq!(end.result["prNumber"], 7);
    assert_eq!(end.result["prUrl"], "https://github.com/o/p/pull/7");
    assert!(origin_has(&r, BRANCH));
    let prompt = std::fs::read_to_string(r.root.join("prompt1.txt")).unwrap();
    assert!(
        prompt.contains("Show the thing") && prompt.contains("It shows."),
        "{prompt}"
    );
    let args = std::fs::read_to_string(r.root.join("args_all")).unwrap();
    assert!(
        args.contains("--permission-mode auto") && !args.contains("--dangerously"),
        "{args}"
    );
    let files = std::fs::read_dir(paths::run_dir(&r.root.join("data"), "p", "pc1")).unwrap();
    assert_eq!(files.count(), 1);
}

fn gh_log(r: &Rig) -> String {
    std::fs::read_to_string(r.root.join("gh.log")).unwrap_or_default()
}

#[tokio::test]
async fn a_build_run_puts_ci_ready_on_the_change_when_the_project_requires_ci() {
    let mut r = rig(&[COMMIT], &answer("pr_opened", ""));
    for p in &mut Arc::get_mut(&mut r.starter).unwrap().projects {
        p.require_ci = true;
        p.ci_when_ready = Some(true);
    }
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    assert_eq!(end_of(&mut s.ends).await.outcome, RunOutcome::PrOpened);
    let log = gh_log(&r);
    assert!(
        log.contains("repos/o/p/issues/7/labels") && log.contains("labels[]=ci-ready"),
        "{log}"
    );
}

/// requireCi with neither `ciWhenReady` nor `agentCi` set, and `.agent-ci/` on the base branch (as Retaskable.com): the
/// agent-ci runner is detected from the base, so the label goes on.
#[tokio::test]
async fn a_build_run_detects_an_agent_ci_base_and_labels_with_no_ci_when_ready_set() {
    let mut r = rig(&[COMMIT], &answer("pr_opened", ""));
    let repo = r.root.join("repo");
    std::fs::create_dir_all(repo.join(".agent-ci")).unwrap();
    std::fs::write(repo.join(".agent-ci/ci.yml"), "x: 1\n").unwrap();
    for args in [
        &["add", "-A"][..],
        &["commit", "-qm", "agent-ci"],
        &["push", "-q", "origin", "main"],
    ] {
        crate::git_bin::run_test_git(&repo, args);
    }
    for p in &mut Arc::get_mut(&mut r.starter).unwrap().projects {
        p.require_ci = true;
        assert!(p.ci_when_ready.is_none() && !p.agent_ci);
    }
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    assert_eq!(end_of(&mut s.ends).await.outcome, RunOutcome::PrOpened);
    assert!(gh_log(&r).contains("labels[]=ci-ready"), "{}", gh_log(&r));
}

#[tokio::test]
async fn a_build_run_adds_no_label_for_a_project_without_ci() {
    let r = rig(&[COMMIT], &answer("pr_opened", ""));
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    assert_eq!(end_of(&mut s.ends).await.outcome, RunOutcome::PrOpened);
    assert!(!gh_log(&r).contains("ci-ready"));
}

/// A run of `kind` for a piece whose branch is already pushed: it carries on from that branch.
async fn carries_on_from_the_pushed_branch(kind: RunKind) {
    let r = rig(
        &[
            "test -f pushed.rs && echo 'fn b() {}' > more.rs; git add -A; git -c user.name=t -c user.email=t@t commit -qm more",
        ],
        &answer("pr_opened", ""),
    );
    let repo = r.root.join("repo");
    let git = |args: &[&str]| crate::git_bin::run_test_git(&repo, args);
    git(&["checkout", "-q", "-b", "pushed-branch"]);
    std::fs::write(repo.join("pushed.rs"), "fn p() {}").unwrap();
    git(&["add", "-A"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "pushed"]);
    git(&["push", "-q", "origin", "pushed-branch"]);
    git(&["checkout", "-q", "main"]);
    let mut p = piece();
    p["branch"] = json!("pushed-branch");
    p["next"] = json!({ "what": "Fix the red check." });
    let (req, mut s) = request(&r, kind, p);
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert_eq!(end.outcome, RunOutcome::PrOpened, "{:?}", end.result);
    assert_eq!(end.result["branch"], "pushed-branch");
    let tree = crate::git_bin::command(&r.root.join("origin.git"))
        .args(["ls-tree", "--name-only", "pushed-branch"])
        .output()
        .unwrap();
    let tree = String::from_utf8_lossy(&tree.stdout);
    assert!(tree.contains("pushed.rs") && tree.contains("more.rs"), "{tree}");
    let prompt = std::fs::read_to_string(r.root.join("prompt1.txt")).unwrap();
    assert!(prompt.contains("Fix the red check."), "{prompt}");
}

#[tokio::test]
async fn a_fix_run_starts_from_the_pushed_branch() {
    carries_on_from_the_pushed_branch(RunKind::Fix).await;
}

#[tokio::test]
async fn a_build_run_for_a_piece_with_a_pushed_branch_carries_on_from_it() {
    carries_on_from_the_pushed_branch(RunKind::Build).await;
}

#[tokio::test]
async fn questions_after_a_commit_push_first() {
    let q = r#","questions":[{"question":"Which?","options":["a","b"]}]"#;
    let r = rig(&[COMMIT], &answer("needs_clarification", q));
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert_eq!(end.outcome, RunOutcome::Questions);
    assert_eq!(end.result["branch"], BRANCH);
    assert!(origin_has(&r, BRANCH));
    assert_eq!(end.result["questions"][0]["question"], "Which?");
}

#[tokio::test]
async fn questions_before_any_commit_push_nothing() {
    let q = r#","questions":[{"question":"Which?","options":["a","b"]}]"#;
    let r = rig(&["true"], &answer("needs_clarification", q));
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert_eq!(end.outcome, RunOutcome::Questions);
    assert!(end.result.get("branch").is_none());
    assert!(!origin_has(&r, BRANCH));
}

#[tokio::test]
async fn a_starter_error_gives_the_run_back() {
    let r = rig(&[], &answer("pr_opened", ""));
    let (mut req, _s) = request(&r, RunKind::Build, piece());
    req.project = "nope".into();
    assert!(r.starter.start(req).unwrap_err().contains("no project nope"));
}

#[tokio::test]
async fn cutting_the_registered_tree_ends_the_run_interrupted() {
    let r = rig(&["sleep 60"], &answer("pr_opened", ""));
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let (token, tree) = tokio::time::timeout(Duration::from_secs(60), s.trees.recv())
        .await
        .expect("the session's tree")
        .unwrap();
    assert_eq!(token, "tok");
    tree.cut();
    tree.kill_and_wait(crate::process_tree::KILL_LIMIT);
    let end = end_of(&mut s.ends).await;
    assert_eq!(end.outcome, RunOutcome::Interrupted);
}

/// pieces.md section 2, `[Decided]` 2027-01-01: a restart picks a `build` or `fix` run back up instead of starting
/// it over from the base. This drives the same steps `orchestrator::driver::runs::checkpoint_lanes` does (commit
/// and push the lane's work, refresh the checkpoint's note) around the cut a stop would do, then starts the same
/// piece's next run and checks it reuses the lane, resumes the checkpointed session, and never redoes the commit.
#[tokio::test]
async fn a_restart_resumes_the_same_lane_and_session_instead_of_starting_over() {
    let r = rig(&[&format!("{COMMIT}; sleep 60"), "true"], &answer("pr_opened", ""));
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let (_, tree) = tokio::time::timeout(Duration::from_secs(60), s.trees.recv())
        .await
        .expect("the session's tree")
        .unwrap();

    // The checkpoint is written as soon as the session starts, before anything stops it.
    let project_dir = paths::project_dir(&r.root.join("data"), "p");
    let lane_dir = lanes::lane_path(&r.root.join("worktrees"), 1);
    let cp = piece_checkpoint::read(&project_dir, "pc1").expect("a checkpoint for the running session");
    assert_eq!((cp.lane, cp.branch.as_str()), (1, BRANCH));
    assert!(cp.engine_resumes(), "{cp:?}");
    let session_id = cp.session_id.clone();

    // The tree is handed over as soon as the session's process is spawned, before its prompt has even reached it
    // on stdin: wait for the fake session's commit to actually land in the lane before cutting it, or the cut can
    // win the race and leave nothing for `checkpoint_lane` to find.
    while !crate::git_bin::test_git_stdout(&lane_dir, &["log", "-1", "--format=%s"]).contains("small") {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The computer stops: the run is cut, as a beat's `stop` or a restart's `stop_every_live_run_now` would, then
    // its lane is checkpointed (`checkpoint_lanes`'s own steps, run here directly since this rig has no `ProjectLoop`).
    tree.cut();
    tree.kill_and_wait(crate::process_tree::KILL_LIMIT);
    assert_eq!(end_of(&mut s.ends).await.outcome, RunOutcome::Interrupted);
    piece_checkpoint::checkpoint_lane(&lane_dir, BRANCH).unwrap();
    let note = piece_checkpoint::progress_note(&lane_dir, "origin/main");
    piece_checkpoint::stopped_with_note(&project_dir, "pc1", note);

    // The interrupted session's commit is not lost: it's on the pushed branch, for the next run's lane to reuse.
    assert!(origin_has(&r, BRANCH));
    let cp_after_stop = piece_checkpoint::read(&project_dir, "pc1").unwrap();
    assert_eq!(
        cp_after_stop.session_id, session_id,
        "the session id survives the stop's note refresh"
    );
    assert!(
        cp_after_stop.note.as_deref().is_some_and(|n| n.contains("small")),
        "{cp_after_stop:?}"
    );

    // The same piece's next run resumes that session in the same lane instead of starting over from the base.
    let (req2, mut s2) = request(&r, RunKind::Build, piece());
    r.starter.start(req2).unwrap();
    let end = end_of(&mut s2.ends).await;
    assert_eq!(end.outcome, RunOutcome::PrOpened, "{:?}", end.result);
    let args = std::fs::read_to_string(r.root.join("args_all")).unwrap();
    assert!(args.contains(&format!("--resume {session_id}")), "{args}");
    let prompt2 = std::fs::read_to_string(r.root.join("prompt2.txt")).unwrap();
    assert!(prompt2.contains("A restart interrupted this run"), "{prompt2}");
    assert!(
        !prompt2.contains("Show the thing"),
        "a resumed run's prompt is never the full brief again: {prompt2}"
    );

    // The second run's own step is a no-op (`true`): `small.rs` only ends up in the opened change because the
    // second run's lane was reset onto the checkpoint's branch, not the base, so the first run's commit carried
    // forward instead of the piece starting over.
    let tree = crate::git_bin::command(&r.root.join("origin.git"))
        .args(["ls-tree", "--name-only", BRANCH])
        .output()
        .unwrap();
    let tree = String::from_utf8_lossy(&tree.stdout);
    assert!(tree.contains("small.rs"), "{tree}");

    // Nothing is left to resume once the run has ended on its own.
    assert!(piece_checkpoint::read(&project_dir, "pc1").is_none());
}

fn check(name: &str, command: &str, blocking: bool) -> crate::config::CheckConfig {
    crate::config::CheckConfig {
        name: name.into(),
        command: command.into(),
        blocking,
        timeout_sec: 60,
    }
}

/// `rig` with the project's checks and rounds set.
fn rig_checked(steps: &[&str], checks: Vec<crate::config::CheckConfig>, rounds: u32) -> Rig {
    let mut r = rig(steps, &answer("pr_opened", ""));
    let starter = Arc::get_mut(&mut r.starter).unwrap();
    starter.projects[0].checks = checks;
    starter.projects[0].max_check_rounds = rounds;
    r
}

async fn end_with(r: &Rig) -> RunEnd {
    let (req, mut s) = request(r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    end_of(&mut s.ends).await
}

/// A commit that breaks `BROKEN_BY_BAD` (it passes on the base branch, where the baseline runs it) and one that fixes it.
const BAD: &str = "touch bad.txt; git add -A; git -c user.name=t -c user.email=t@t commit -qm bad";
const FIXED: &str = "git rm -q bad.txt; git -c user.name=t -c user.email=t@t commit -qm fixed";
const BROKEN_BY_BAD: &str = "test ! -f bad.txt";

#[tokio::test]
async fn passing_checks_let_the_run_end_pr_opened_with_their_evidence() {
    let r = rig_checked(&[COMMIT], vec![check("ok", "true", true)], 3);
    let end = end_with(&r).await;
    assert_eq!(end.outcome, RunOutcome::PrOpened);
    assert_eq!(end.result["checks_summary"], "✓ ok");
    assert!(end.result["diff_stat"].as_str().unwrap().contains("small.rs"));
}

#[tokio::test]
async fn a_blocking_failure_goes_back_to_the_session_and_a_second_round_passes() {
    let c = check("needs-fix", &format!("echo still-broken; {BROKEN_BY_BAD}"), true);
    let r = rig_checked(&[BAD, FIXED], vec![c], 3);
    let end = end_with(&r).await;
    assert_eq!(end.outcome, RunOutcome::PrOpened);
    let prompt = std::fs::read_to_string(r.root.join("prompt2.txt")).unwrap();
    assert!(
        prompt.contains("still-broken") && prompt.contains(BROKEN_BY_BAD),
        "{prompt}"
    );
    assert_eq!(end.result["checks_summary"], "✓ needs-fix");
}

#[tokio::test]
async fn a_non_blocking_failure_does_not_block() {
    let r = rig_checked(&[COMMIT], vec![check("lint", "false", false)], 3);
    let end = end_with(&r).await;
    assert_eq!(end.outcome, RunOutcome::PrOpened);
    assert_eq!(end.result["checks_summary"], "✗ lint (non-blocking)");
    assert!(!r.root.join("prompt2.txt").exists());
}

#[tokio::test]
async fn failing_past_max_check_rounds_fails_naming_the_checks() {
    let checks = vec![
        check("unit", BROKEN_BY_BAD, true),
        check("types", BROKEN_BY_BAD, true),
        check("lint", BROKEN_BY_BAD, false),
    ];
    let r = rig_checked(&[BAD, "true"], checks, 1);
    let end = end_with(&r).await;
    let RunOutcome::Failed(why) = end.outcome else {
        panic!("{:?}", end.outcome)
    };
    assert!(why.contains("unit, types") && !why.contains("lint"), "{why}");
    assert!(!origin_has(&r, BRANCH));
}

#[tokio::test]
async fn a_failed_install_counts_as_a_failed_blocking_check() {
    // The checkout's own `node_modules/.bin` comes first on the check's PATH, so this `npm` stands in for the real one
    // (CI has none). A lockfile with no installed copy makes the lane need an install.
    let step = r#"mkdir -p node_modules/.bin; printf '#!/bin/sh\necho npm ERR: install failed\nexit 1\n' > node_modules/.bin/npm; chmod +x node_modules/.bin/npm; echo '{}' > package.json; echo '{}' > package-lock.json; git add -Af; git -c user.name=t -c user.email=t@t commit -qm pkg"#;
    let r = rig_checked(&[step, "true"], vec![check("ok", "true", true)], 1);
    let end = end_with(&r).await;
    let RunOutcome::Failed(why) = end.outcome else {
        panic!("{:?}", end.outcome)
    };
    assert!(why.contains("npm"), "{why}");
    assert!(
        std::fs::read_to_string(r.root.join("prompt2.txt"))
            .unwrap()
            .contains("npm")
    );
}

#[test]
fn it_asks_for_build_and_fix() {
    let r = rig(&[], "");
    assert_eq!(r.starter.kinds(), vec![RunKind::Build, RunKind::Fix]);
}

fn reviewed(verdict: &str, summary: &str) -> String {
    format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"structured_output":{{"verdict":"{verdict}","summary":"{summary}","comments":[{{"body":"rename the thing"}}]}},"session_id":"r"}}"#
    )
}

const COMMIT_B: &str = "echo 'fn b() {}' > b.rs; git add -A; git -c user.name=t -c user.email=t@t commit -qm b";

fn script_review(r: &Rig, m: u32, verdict: &str) {
    std::fs::write(
        r.root.join(format!("review{m}.jsonl")),
        reviewed(verdict, "Needs work."),
    )
    .unwrap();
}

fn comment(r: &Rig) -> String {
    std::fs::read_to_string(r.root.join("gh_comment")).unwrap_or_default()
}

#[tokio::test]
async fn an_approving_review_posts_its_comment_and_ends_pr_opened() {
    let r = rig(&[COMMIT], &answer("pr_opened", ""));
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert_eq!(end.outcome, RunOutcome::PrOpened);
    assert!(comment(&r).contains("**Verdict:** approve"), "{}", comment(&r));
    assert!(
        std::fs::read_to_string(r.root.join("gh.log"))
            .unwrap()
            .contains("pr comment 7")
    );
    let prompt = std::fs::read_to_string(r.root.join("reviewer1.txt")).unwrap();
    assert!(prompt.contains("The piece: Show it."), "{prompt}");
}

#[tokio::test]
async fn a_request_for_changes_resumes_the_implementer_then_re_reviews() {
    let r = rig(&[COMMIT, COMMIT_B], &answer("pr_opened", ""));
    script_review(&r, 1, "request_changes");
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert_eq!(end.outcome, RunOutcome::PrOpened);
    let fix = std::fs::read_to_string(r.root.join("prompt2.txt")).unwrap();
    assert!(fix.contains("rename the thing"), "{fix}");
    assert!(
        std::fs::read_to_string(r.root.join("args_all"))
            .unwrap()
            .lines()
            .nth(1)
            .unwrap()
            .contains("--resume")
    );
    let again = std::fs::read_to_string(r.root.join("reviewer2.txt")).unwrap();
    assert!(again.contains("re-review"), "{again}");
    assert_eq!(comment(&r).matches("**Verdict:**").count(), 2);
    let log = std::fs::read_to_string(r.root.join("gh.log")).unwrap();
    assert_eq!(log.matches("pr comment").count(), 2);
}

#[tokio::test]
async fn too_many_review_rounds_end_failed_with_the_requests() {
    let mut r = rig(&[COMMIT, COMMIT_B], &answer("pr_opened", ""));
    Arc::get_mut(&mut r.starter).unwrap().projects[0].max_review_rounds = 1;
    script_review(&r, 1, "request_changes");
    script_review(&r, 2, "request_changes");
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    let RunOutcome::Failed(why) = end.outcome else {
        panic!("{:?}", end.outcome)
    };
    assert!(
        why.contains("after 1 rounds") && why.contains("rename the thing"),
        "{why}"
    );
}

#[tokio::test]
async fn a_verdict_needing_a_person_ends_failed_with_why() {
    let r = rig(&[COMMIT], &answer("pr_opened", ""));
    script_review(&r, 1, "needs_human");
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let RunOutcome::Failed(why) = end_of(&mut s.ends).await.outcome else {
        panic!("not failed")
    };
    assert!(why.contains("needs a person") && why.contains("Needs work."), "{why}");
}

#[tokio::test]
async fn a_verdict_needing_a_person_with_questions_ends_questions() {
    let r = rig(&[COMMIT], &answer("pr_opened", ""));
    let line = r#"{"type":"result","subtype":"success","is_error":false,"structured_output":{"verdict":"needs_human","summary":"s","questions":[{"question":"Which way?","options":["a","b"]}]},"session_id":"s"}"#;
    std::fs::write(r.root.join("review1.jsonl"), line).unwrap();
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert_eq!(end.outcome, RunOutcome::Questions);
    assert_eq!(end.result["questions"][0]["question"], "Which way?");
    assert_eq!(end.result["prNumber"], 7);
    assert_eq!(end.result["what"], "Which way?");
}

#[tokio::test]
async fn cutting_a_review_session_ends_the_run_interrupted() {
    let r = rig(&[COMMIT], &answer("pr_opened", ""));
    std::fs::write(r.root.join("review1.sleep"), "").unwrap();
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let mut last = None;
    for _ in 0..2 {
        last = Some(
            tokio::time::timeout(Duration::from_secs(60), s.trees.recv())
                .await
                .expect("a session's tree")
                .unwrap(),
        );
    }
    let (_, tree) = last.unwrap();
    tree.cut();
    tree.kill_and_wait(crate::process_tree::KILL_LIMIT);
    assert_eq!(end_of(&mut s.ends).await.outcome, RunOutcome::Interrupted);
    assert!(comment(&r).is_empty());
}

/// Makes `RETASKABLE_<var>` a stub that appends its arguments to `<name>.log` and prints nothing.
fn stub(r: &mut Rig, var: &str, name: &str) {
    let path = r
        .root
        .join(format!("stub-{name}{}", if cfg!(windows) { ".cmd" } else { "" }));
    crate::test_support::write_executable(
        &path,
        &format!(
            "#!/bin/sh\ncat > /dev/null\necho \"$@\" >> '{}'\n",
            r.root.join(format!("{name}.log")).display()
        ),
    );
    let (var, path) = (var.to_string(), path.to_string_lossy().into_owned());
    let starter = Arc::get_mut(&mut r.starter).unwrap();
    let old = starter.env.clone();
    starter.env = Env::new(move |k| if k == var { Some(path.clone()) } else { old.get(k) });
}

#[tokio::test]
async fn a_piece_on_cursor_codex_or_pi_runs_that_binary() {
    for (engine, var) in [
        ("cursor", "RETASKABLE_CURSOR"),
        ("codex", "RETASKABLE_CODEX"),
        ("pi", "RETASKABLE_PI"),
    ] {
        let mut r = rig(&[COMMIT], &answer("pr_opened", ""));
        stub(&mut r, var, engine);
        let mut p = piece();
        p["engine"] = json!(engine);
        let (req, mut s) = request(&r, RunKind::Build, p);
        r.starter.start(req).unwrap();
        let end = end_of(&mut s.ends).await;
        assert!(r.root.join(format!("{engine}.log")).exists(), "{engine} didn't run");
        assert!(!r.root.join("prompt1.txt").exists());
        assert_ne!(end.outcome, RunOutcome::Interrupted, "{engine}");
    }
}

#[tokio::test]
async fn an_unknown_engine_is_refused_and_fails_the_run() {
    let r = rig(&[COMMIT], &answer("pr_opened", ""));
    let mut p = piece();
    p["engine"] = json!("steam");
    let (req, mut s) = request(&r, RunKind::Build, p);
    r.starter.start(req).unwrap();
    assert_eq!(
        end_of(&mut s.ends).await.outcome,
        RunOutcome::Failed("this computer can't run steam sessions yet".into())
    );
}

#[tokio::test]
async fn a_review_on_cursor_runs_scouts_on_the_scout_model_and_the_reviewer_on_top() {
    let mut r = rig(&[COMMIT], &answer("pr_opened", ""));
    stub(&mut r, "RETASKABLE_CURSOR", "cursor");
    {
        let starter = Arc::get_mut(&mut r.starter).unwrap();
        starter.choice = serde_json::from_value(json!({ "roles": { "review": "cursor" } })).unwrap();
        starter.cursor_models = serde_json::from_value(json!({ "top": "gpt-top", "scout": "gpt-scout" })).unwrap();
        starter.projects[0].review.min_scout_diff_lines = 0;
    }
    let mut p = piece();
    p["engine"] = json!("claude");
    let (req, mut s) = request(&r, RunKind::Build, p);
    r.starter.start(req).unwrap();
    end_of(&mut s.ends).await;
    // The implementer stayed on Claude.
    assert!(r.root.join("prompt1.txt").exists());
    let log = std::fs::read_to_string(r.root.join("cursor.log")).unwrap();
    assert!(log.contains("--model gpt-scout"), "{log}");
    assert!(log.contains("--model gpt-top"), "{log}");
}

#[tokio::test]
async fn a_scout_is_listed_with_no_lane_while_it_runs_and_not_after() {
    let root = std::env::temp_dir().join(format!("scout-go-{}", std::process::id()));
    let go = root.join("go");
    std::fs::create_dir_all(&root).unwrap();
    let hold = format!("while [ ! -f '{}' ]; do sleep 0.05; done", go.display());
    let mut r = rig(&[COMMIT, &hold, &hold, &hold], &answer("pr_opened", ""));
    Arc::get_mut(&mut r.starter).unwrap().projects[0]
        .review
        .min_scout_diff_lines = 0;
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let rows = loop {
        let rows = r.starter.sessions.rows_when_running().await;
        if !rows.is_empty() && rows.iter().all(|row| row.info.role == crate::engines::Role::Scout) {
            break rows;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    let info = &rows[0].info;
    assert_eq!((info.project.as_str(), info.item_id.as_str()), ("p", "pc1"));
    assert_eq!(info.title.as_deref(), Some("Show the thing"));
    assert_eq!((info.role, info.lane), (crate::engines::Role::Scout, None));
    assert_eq!(info.engine, crate::engines::EngineId::Claude);
    assert!(rows.iter().all(|row| row.info.role == crate::engines::Role::Scout));
    std::fs::write(&go, "").unwrap();
    end_of(&mut s.ends).await;
    assert!(r.starter.sessions.snapshot().is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_piece_on_an_engine_this_agent_cannot_run_ends_failed_outside_with_nothing_run() {
    for engine in ["steam"] {
        let r = rig(&[COMMIT], &answer("pr_opened", ""));
        let mut p = piece();
        p["engine"] = json!(engine);
        let (req, mut s) = request(&r, RunKind::Build, p);
        r.starter.start(req).unwrap();
        let end = end_of(&mut s.ends).await;
        assert_eq!(
            end.outcome,
            RunOutcome::Failed(format!("this computer can't run {engine} sessions yet"))
        );
        assert_eq!(end.result["outside"], true);
        assert!(!r.root.join("prompt1.txt").exists());
    }
}

fn role_is_cursor(r: &mut Rig) {
    let choice = serde_json::from_value(json!({ "default": "cursor" })).unwrap();
    Arc::get_mut(&mut r.starter).unwrap().choice = choice;
}

#[tokio::test]
async fn a_build_told_to_start_on_claude_while_the_role_is_cursor_runs_on_claude() {
    let mut r = rig(&[COMMIT], &answer("pr_opened", ""));
    role_is_cursor(&mut r);
    let (mut req, mut s) = request(&r, RunKind::Build, piece());
    req.engine = Some(crate::engines::EngineId::Claude);
    // The review roles get the same out set, so they follow.
    req.context.fall = Some(crate::orchestrator::driver::FallOver {
        out: [crate::engines::EngineId::Cursor].into(),
        used: vec![crate::engines::EngineId::Cursor, crate::engines::EngineId::Claude],
    });
    r.starter.start(req).unwrap();
    assert_eq!(end_of(&mut s.ends).await.outcome, RunOutcome::PrOpened);
    assert!(r.root.join("prompt1.txt").exists(), "the session ran on Claude");
}

#[tokio::test]
async fn a_pieces_own_engine_that_is_out_goes_to_the_one_that_takes_over() {
    use crate::engines::EngineId::{Claude, Cursor};
    let r = rig(&[COMMIT], &answer("pr_opened", ""));
    let mut p = piece();
    p["engine"] = json!("cursor");
    let (mut req, mut s) = request(&r, RunKind::Build, p);
    req.context.fall = Some(crate::orchestrator::driver::FallOver {
        out: [Cursor].into(),
        used: vec![Cursor, Claude],
    });
    r.starter.start(req).unwrap();
    assert_eq!(end_of(&mut s.ends).await.outcome, RunOutcome::PrOpened);
    assert!(r.root.join("prompt1.txt").exists(), "the session ran on Claude");
}

#[tokio::test]
async fn a_piece_with_no_engine_follows_the_role() {
    let mut r = rig(&[COMMIT], &answer("pr_opened", ""));
    role_is_cursor(&mut r);
    let (req, _s) = request(&r, RunKind::Build, piece());
    let err = r.starter.start(req).unwrap_err();
    assert!(err.starts_with("the cursor-agent binary wasn't found"), "{err}");
}

#[tokio::test]
async fn a_session_whose_stream_ends_without_a_result_never_ends_pr_opened() {
    // The engine exits mid-work: a commit and a tool call, then nothing (no `result` event).
    let cut = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t","name":"Bash","input":{"command":"ls"}}]},"session_id":"s"}"#;
    let r = rig(&[COMMIT], cut);
    let (req, mut s) = request(&r, RunKind::Build, piece());
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert!(matches!(end.outcome, RunOutcome::Failed(_)), "{:?}", end.outcome);
    assert!(end.result.get("prUrl").is_none());
    assert!(!origin_has(&r, BRANCH), "a session that didn't finish pushes nothing");
}

#[tokio::test]
async fn a_limit_ends_limited_naming_the_pieces_engine() {
    let r = rig(
        &[":"],
        r#"{"type":"result","subtype":"success","is_error":true,"api_error_status":429,"result":"limit","session_id":"s"}"#,
    );
    let mut p = piece();
    p["engine"] = json!("claude");
    let (req, mut s) = request(&r, RunKind::Build, p);
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert!(
        matches!(end.outcome, RunOutcome::Limited { ref engine, .. } if engine == "claude"),
        "{:?}",
        end.outcome
    );
}

/// pieces.md section 3.6, "A usage limit isn't a failure": a `limited` end must not throw the piece's checkpoint
/// away like a real failure does, since the session was cut short by its engine's quota, not by the work. The
/// session here commits real work, then its engine hits its usage limit before anything is ever pushed by the
/// normal publish path (a limited answer is never `needs_push`): the checkpoint is this piece's only record of
/// that commit, and nothing else pushes the lane for a `limited` end, so `run()` must checkpoint the lane (as a
/// stop's `checkpoint_lanes` would) instead of clearing it.
#[tokio::test]
async fn a_limit_keeps_the_piece_checkpointed_instead_of_throwing_it_away() {
    let r = rig(
        &[COMMIT],
        r#"{"type":"result","subtype":"success","is_error":true,"api_error_status":429,"result":"limit","session_id":"s"}"#,
    );
    let mut p = piece();
    p["engine"] = json!("claude");
    let (req, mut s) = request(&r, RunKind::Build, p);
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert!(matches!(end.outcome, RunOutcome::Limited { .. }), "{:?}", end.outcome);

    let project_dir = paths::project_dir(&r.root.join("data"), "p");
    let cp = piece_checkpoint::read(&project_dir, "pc1");
    let cp = cp.expect("a limited run's checkpoint must not be thrown away like a failure's");
    assert_eq!(cp.branch, BRANCH);
    assert!(
        origin_has(&r, BRANCH),
        "the lane's commit, never pushed by the normal publish path, must still be pushed so the checkpoint's \
         branch is resumable"
    );
}

#[tokio::test]
async fn a_chore_that_asks_questions_ends_failed_and_its_change_is_closed() {
    let q = r#","questions":[{"question":"Which?","options":["a","b"]}]"#;
    let r = rig(&[COMMIT], &answer("needs_clarification", q));
    std::fs::write(r.root.join("gh_list"), r#"[{"number":7,"url":"https://x/pull/7"}]"#).unwrap();
    let mut p = piece();
    p["chore"] = json!({ "kind": "tidy" });
    let (url, _log) = lock_store("free").await;
    let (mut req, mut s) = request(&r, RunKind::Build, p);
    on_store(&mut req, &url);
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    let RunOutcome::Failed(why) = &end.outcome else {
        panic!("{:?}", end.outcome)
    };
    assert!(why.contains("Which?"), "{why}");
    let log = std::fs::read_to_string(r.root.join("gh.log")).unwrap_or_default();
    assert!(log.contains("pr close 7 --comment"), "{log}");
}

/// A store whose `lock_take` answers per `mode` ("free", "held" by another, "error"); every op body is logged.
async fn lock_store(mode: &'static str) -> (String, Arc<Mutex<Vec<Value>>>) {
    use axum::{Json, Router, extract::State, response::IntoResponse, routing::post};
    let log: Arc<Mutex<Vec<Value>>> = Default::default();
    let app = Router::new()
        .route(
            "/v1/repos/{id}/ops",
            post(
                move |State(s): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    s.lock().unwrap().push(body.clone());
                    let value = match (body["op"].as_str().unwrap(), mode) {
                        ("lock_take", "held") => json!({ "held": false, "by": "other-pc", "note": "pc9 on x" }),
                        ("lock_take", _) => json!({ "held": true, "token": "L1" }),
                        _ => Value::Null,
                    };
                    if mode == "error" {
                        return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, Json(json!({}))).into_response();
                    }
                    Json(json!({ "value": value })).into_response()
                },
            ),
        )
        .with_state(log.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), log)
}

fn ops(log: &Arc<Mutex<Vec<Value>>>) -> Vec<String> {
    log.lock()
        .unwrap()
        .iter()
        .map(|b| b["op"].as_str().unwrap().to_string())
        .collect()
}

fn chore_piece(kind: &str) -> Value {
    let mut p = piece();
    p["chore"] = json!({ "kind": kind });
    p
}

fn on_store(req: &mut RunRequest, url: &str) {
    req.context.client = Arc::new(crate::backlog::Client::new(url));
}

#[tokio::test]
async fn a_tidy_chore_takes_its_lock_then_runs_then_drops_it() {
    let (url, log) = lock_store("free").await;
    let r = rig(
        &[COMMIT],
        &answer("pr_opened", r#","change_title":"T","change_body":"B""#),
    );
    let (mut req, mut s) = request(&r, RunKind::Build, chore_piece("tidy"));
    on_store(&mut req, &url);
    let locks = req.context.locks.clone();
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert!(matches!(end.outcome, RunOutcome::PrOpened), "{:?}", end.outcome);
    assert_eq!(ops(&log), ["lock_take", "run_change", "lock_drop"]);
    let first = log.lock().unwrap()[0].clone();
    assert_eq!(first["args"]["name"], "chore-tidy");
    assert_eq!(first["args"]["note"], "pc1 on pc");
    assert!(r.root.join("prompt1.txt").exists(), "the session ran");
    assert_eq!(locks.count(), 0);
}

#[tokio::test]
async fn a_lock_held_by_another_ends_interrupted_with_no_session() {
    let (url, log) = lock_store("held").await;
    let r = rig(&[COMMIT], &answer("pr_opened", ""));
    let (mut req, mut s) = request(&r, RunKind::Build, chore_piece("tests"));
    on_store(&mut req, &url);
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert!(matches!(end.outcome, RunOutcome::Interrupted), "{:?}", end.outcome);
    assert_eq!(ops(&log), ["lock_take"]);
    assert!(!r.root.join("prompt1.txt").exists());
}

#[tokio::test]
async fn a_store_error_ends_failed_outside_with_nothing_started() {
    let (url, log) = lock_store("error").await;
    let r = rig(&[COMMIT], &answer("pr_opened", ""));
    let (mut req, mut s) = request(&r, RunKind::Build, chore_piece("bugs"));
    on_store(&mut req, &url);
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    assert!(matches!(end.outcome, RunOutcome::Failed(_)), "{:?}", end.outcome);
    assert_eq!(end.result["outside"], true);
    assert_eq!(ops(&log), ["lock_take"]);
    assert!(!r.root.join("prompt1.txt").exists());
}

#[tokio::test]
async fn a_lock_lost_mid_run_stops_the_push() {
    use crate::backlog::runs::BeatVerdict;
    let (url, log) = lock_store("free").await;
    let wait = format!("touch started; while [ ! -f go ]; do sleep 0.1; done; {COMMIT}");
    let r = rig(
        &[&wait],
        &answer("pr_opened", r#","change_title":"T","change_body":"B""#),
    );
    let (mut req, mut s) = request(&r, RunKind::Build, chore_piece("specs"));
    on_store(&mut req, &url);
    let locks = req.context.locks.clone();
    r.starter.start(req).unwrap();
    let lane = lanes::lane_path(&r.root.join("worktrees"), 1);
    while !lane.join("started").exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    locks.apply_beat(&[("L1".to_string(), BeatVerdict::Stop)].into_iter().collect());
    std::fs::write(lane.join("go"), "").unwrap();
    let end = end_of(&mut s.ends).await;
    assert!(matches!(end.outcome, RunOutcome::Interrupted), "{:?}", end.outcome);
    assert!(!origin_has(&r, "retaskable/pc1-show-the-thing"), "nothing pushed");
    assert_eq!(ops(&log), ["lock_take", "lock_drop"]);
}

#[tokio::test]
async fn a_roadmap_piece_and_a_playtest_fix_send_no_lock_take() {
    for p in [piece(), chore_piece("playtest_fix")] {
        let (url, log) = lock_store("free").await;
        let r = rig(
            &[COMMIT],
            &answer("pr_opened", r#","change_title":"T","change_body":"B""#),
        );
        let (mut req, mut s) = request(&r, RunKind::Build, p);
        on_store(&mut req, &url);
        r.starter.start(req).unwrap();
        end_of(&mut s.ends).await;
        assert_eq!(ops(&log), ["run_change"], "no lock, only the change told");
    }
}

fn sync_piece() -> Value {
    let mut p = piece();
    p["chore"] = json!({ "kind": "sync_main" });
    p["syncSha"] = json!("0123456789abcdef");
    p["remaining"] = json!("- src/a.rs");
    p
}

async fn sync_run(r: &Rig) -> RunEnd {
    let (url, _log) = lock_store("free").await;
    let (mut req, mut s) = request(r, RunKind::Build, sync_piece());
    on_store(&mut req, &url);
    r.starter.start(req).unwrap();
    end_of(&mut s.ends).await
}

#[tokio::test]
async fn a_main_sync_runs_on_its_own_branch_and_ends_pr_opened_without_a_review() {
    let r = rig(&[COMMIT], &answer("pr_opened", r#","change_title":"Resolved it""#));
    let end = sync_run(&r).await;
    assert_eq!(end.outcome, RunOutcome::PrOpened);
    let log = std::fs::read_to_string(r.root.join("gh.log")).unwrap();
    assert!(log.contains("--title Sync: main into main (0 commits)"), "{log}");
    assert!(!log.contains("Resolved it"), "{log}");
    assert!(origin_has(&r, "retaskable/sync-main-0123456"));
    assert!(!origin_has(&r, BRANCH));
    let prompt = std::fs::read_to_string(r.root.join("prompt1.txt")).unwrap();
    assert!(
        prompt.contains("main sync") && prompt.contains("- src/a.rs"),
        "{prompt}"
    );
    assert!(!r.root.join("reviewer1.txt").exists(), "no reviewer");
    assert!(!r.root.join("count_r").exists());
}

#[tokio::test]
async fn a_main_sync_that_asks_questions_ends_questions() {
    let q = r#","questions":[{"question":"Which?","options":["a","b"]}]"#;
    let r = rig(&[COMMIT], &answer("needs_clarification", q));
    assert_eq!(sync_run(&r).await.outcome, RunOutcome::Questions);
}

#[path = "piece_runs_model_tests.rs"]
mod model_tests;

#[path = "piece_runs_limit_tests.rs"]
mod limit;

#[path = "piece_runs_approval_tests.rs"]
mod approval;

#[path = "piece_runs_held_tests.rs"]
mod held;

#[path = "piece_runs_head_tests.rs"]
mod head;

#[path = "piece_runs_ask_tests.rs"]
mod ask;

#[path = "piece_runs_change_tests.rs"]
mod change;

#[path = "piece_runs_flaky_tests.rs"]
mod flaky;

#[path = "piece_runs_adopt_tests.rs"]
mod adopt;

#[tokio::test]
async fn a_run_whose_lane_cannot_be_prepared_ends_failed_with_why_not_interrupted() {
    // The piece's pushed branch is not a ref name, so git refuses the lane. `interrupted` put the run back at once
    // and the same computer took it again every pass; `failed` is counted against the piece.
    let r = rig(&[COMMIT], &answer("pr_opened", ""));
    let mut p = piece();
    p["branch"] = json!("not a branch~name");
    let (req, mut s) = request(&r, RunKind::Build, p);
    r.starter.start(req).unwrap();
    let end = end_of(&mut s.ends).await;
    let RunOutcome::Failed(why) = &end.outcome else {
        panic!("{:?}", end.outcome)
    };
    assert!(why.starts_with("Couldn't prepare the lane"), "{why}");
    assert!(!r.root.join("prompt1.txt").exists());
}

#[tokio::test]
async fn a_piece_the_store_numbers_is_built_on_its_records_branch_not_one_named_for_its_title() {
    let r = rig(&[COMMIT], &answer("pr_opened", ""));
    let p = json!({ "id": "i1-piece-2", "itemTitle": "Intent rows: take rows", "title": "Take: draft wanted ~ rows",
        "what": "W", "doneWhen": "D" });
    let (req, mut s) = request(&r, RunKind::Build, p);
    r.starter.start(req).unwrap();
    assert_eq!(end_of(&mut s.ends).await.outcome, RunOutcome::PrOpened);
    assert!(origin_has(
        &r,
        "retaskable/i1-piece-2-intent-rows-take-rows-take-draft-wanted-s0"
    ));
}

fn file_again() -> ProjectConfig {
    ProjectConfig {
        repo_path: "/work/p".into(),
        max_check_rounds: 0,
        ..Default::default()
    }
}

#[test]
fn a_run_takes_the_stores_numbers_from_the_loops_project_not_the_files() {
    // The file's project holds none of them (0 outside the tests); the loop's has the store's.
    let mut file = file_again();
    file.code_gates.max_file_lines = 0;
    let mut laid = file.clone();
    laid.max_check_rounds = 4;
    laid.max_review_rounds = 6;
    laid.code_gates.max_file_lines = 1000;
    laid.expert_helpers = 7;
    let got = super::with_store_numbers(file, &laid);
    assert_eq!(
        (
            got.max_check_rounds,
            got.max_review_rounds,
            got.code_gates.max_file_lines,
            got.expert_helpers
        ),
        (4, 6, 1000, 7)
    );
    // Another project's context gives it nothing.
    let other = ProjectConfig::default();
    assert_eq!(super::with_store_numbers(file_again(), &other).max_check_rounds, 0);
}
