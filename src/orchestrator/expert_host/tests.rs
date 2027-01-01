//! `ClaudeExperts::ship` against real git: a lane's uncommitted work is committed and pushed as the item's own branch,
//! the change is opened (a fake `gh`), and the session's own copy on the remote goes.
use super::*;
use crate::test_support::{git, item_lifecycle_cfg, repo_with_origin, run, write_executable};
use std::path::Path;

/// A `gh` that lists no open change and prints the address of the one `pr create` makes.
fn fake_gh(dir: &Path) -> PathBuf {
    let path = dir.join(if cfg!(windows) { "gh.cmd" } else { "gh.sh" });
    if cfg!(windows) {
        let script = "@echo off\r\necho %* | findstr /C:\"pr list\" >nul && (echo [] & exit /b 0)\r\necho https://github.com/o/r/pull/9\r\n";
        std::fs::write(&path, script).unwrap();
    } else {
        let script = "#!/bin/sh\ncase \"$*\" in \"pr list\"*) echo '[]';; *) cat >/dev/null; echo https://github.com/o/r/pull/9;; esac\n";
        write_executable(&path, script);
    }
    path
}

#[tokio::test]
async fn shipping_commits_the_lanes_work_pushes_it_as_the_items_branch_and_opens_the_change() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    let trees = root.path().join("lanes");
    let (session, target) = ("retaskable/expert-x-x", "retaskable/expert-x-x-s0");
    let dir = lanes::prepare(&repo, &trees, 1, session, "main").unwrap();
    // A parked session's branch is on the remote already.
    std::fs::write(dir.join("a.txt"), "first").unwrap();
    run(git(&dir).args(["add", "-A"]));
    run(git(&dir).args(["commit", "--quiet", "-m", "first"]));
    run(git(&dir).args(["push", "--quiet", "origin", &format!("HEAD:refs/heads/{session}")]));
    // Work left uncommitted.
    std::fs::write(dir.join("b.txt"), "second").unwrap();
    let mut project = item_lifecycle_cfg();
    project.repo_path = repo.to_string_lossy().into_owned();
    project.worktrees_dir = trees.to_string_lossy().into_owned();
    project.base_branch = "main".into();
    let gh = fake_gh(root.path());
    let env = Env::from_pairs([("RETASKABLE_GH", gh.to_string_lossy().as_ref())]);
    let host = ClaudeExperts::new(root.path().join("data"), env, Default::default());
    let published = host
        .ship(ShipJob {
            project,
            lane: 1,
            branch: session.into(),
            target: target.into(),
            prepare: false,
            title: "expert-x: X".into(),
            body: "Request\n\nDriven by ada in a Retaskable expert session.".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        (published.change.url.as_str(), published.change.number),
        ("https://github.com/o/r/pull/9", 9)
    );
    // The commit the change is at, for the store's check.
    assert!(
        published.head.as_deref().is_some_and(|h| h.len() == 40),
        "{published:?}"
    );
    let origin = root.path().join("origin.git");
    let shown = |what: &str| {
        let out = crate::git_bin::command(&origin).args(["show", what]).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned())
    };
    assert_eq!(
        shown(&format!("{target}:b.txt")),
        (true, "second".into()),
        "the uncommitted work is in the change"
    );
    assert!(shown(&format!("{target}:a.txt")).0);
    assert!(
        !shown(&format!("{session}:a.txt")).0,
        "the session's own branch is gone from the remote"
    );
    let on = git(&dir).args(["rev-parse", "--abbrev-ref", "HEAD"]).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&on.stdout).trim(),
        target,
        "the lane carries the item's own branch"
    );
}

#[tokio::test]
async fn a_change_gh_cant_open_is_an_error_naming_why() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    let trees = root.path().join("lanes");
    lanes::prepare(&repo, &trees, 1, "retaskable/expert-x-x", "main").unwrap();
    let mut project = item_lifecycle_cfg();
    project.repo_path = repo.to_string_lossy().into_owned();
    project.worktrees_dir = trees.to_string_lossy().into_owned();
    project.base_branch = "main".into();
    let host = ClaudeExperts::new(
        root.path().join("data"),
        Env::from_pairs([(
            "RETASKABLE_GH",
            root.path().join("no-such-gh").to_string_lossy().as_ref(),
        )]),
        Default::default(),
    );
    let why = host
        .ship(ShipJob {
            project,
            lane: 1,
            branch: "retaskable/expert-x-x".into(),
            target: "retaskable/expert-x-x-s0".into(),
            prepare: false,
            title: "t".into(),
            body: "b".into(),
        })
        .await
        .unwrap_err();
    assert!(why.contains("gh pr list"), "{why}");
}

fn project_in(root: &Path, repo: &Path) -> ProjectConfig {
    let mut project = item_lifecycle_cfg();
    project.repo_path = repo.to_string_lossy().into_owned();
    project.worktrees_dir = root.join("lanes").to_string_lossy().into_owned();
    project.base_branch = "main".into();
    project
}

#[test]
fn a_lane_helpers_lane_is_on_its_own_branch_from_the_sessions_last_commit_unpushed() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    let project = project_in(root.path(), &repo);
    let trees = worktrees(&project);
    let session = "retaskable/expert-x-x";
    let dir = lanes::prepare(&repo, &trees, 1, session, "main").unwrap();
    std::fs::write(dir.join("a.txt"), "committed, never pushed").unwrap();
    run(git(&dir).args(["add", "-A"]));
    run(git(&dir).args(["commit", "--quiet", "-m", "first"]));
    let helper_dir = prepare_helper_lane(&project, 2, &helpers::branch(session, 1), session).unwrap();
    assert_eq!(helper_dir, lanes::lane_path(&trees, 2));
    assert_eq!(
        std::fs::read_to_string(helper_dir.join("a.txt")).unwrap(),
        "committed, never pushed"
    );
    let on = git(&helper_dir)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&on.stdout).trim(), "retaskable/expert-x-x-h1");
    // The session's own lane is as it was.
    let on = git(&dir).args(["rev-parse", "--abbrev-ref", "HEAD"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&on.stdout).trim(), session);
}

#[cfg(unix)]
async fn run_stub_helper(own: bool, structured: &str) -> (Ended, String) {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    let project = project_in(root.path(), &repo);
    let session = "retaskable/expert-x-x";
    lanes::prepare(&repo, &worktrees(&project), 1, session, "main").unwrap();
    let out = format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"structured_output":{structured},"session_id":"s"}}"#
    );
    let env = crate::test_support::stub_engines(root.path(), &out, "", &[]);
    let host = ClaudeExperts::new(root.path().join("data"), env, Default::default());
    let ended = host
        .helper(HelperJob {
            project,
            item: "expert-x".into(),
            n: 1,
            task: "look at it".into(),
            from: session.into(),
            lane: if own { 2 } else { 1 },
            own,
            stop: Arc::new(tokio::sync::Notify::new()),
            sessions: Default::default(),
            engine: EngineId::Claude,
        })
        .await;
    let calls = std::fs::read_to_string(root.path().join("calls.txt")).unwrap_or_default();
    (ended, calls)
}

#[cfg(unix)]
#[tokio::test]
async fn a_read_helper_is_a_read_only_haiku_run_whose_result_is_its_answer() {
    let (ended, calls) = run_stub_helper(false, r#"{"result":"found it in a.rs:3"}"#).await;
    assert_eq!(ended, Ended::Finished("found it in a.rs:3".into()));
    assert!(calls.contains("--model haiku"), "{calls}");
    assert!(
        calls.contains("--disallowedTools"),
        "a read helper can't write: {calls}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_lane_helper_may_write_and_a_helper_with_no_result_didnt_finish() {
    let (ended, calls) = run_stub_helper(true, r#"{"result":"done"}"#).await;
    assert_eq!(ended, Ended::Finished("done".into()));
    assert!(
        !calls.contains("--disallowedTools Edit"),
        "a lane helper changes files: {calls}"
    );
    let (ended, _) = run_stub_helper(false, r#"{"result":"  "}"#).await;
    assert!(matches!(ended, Ended::Failed(_)), "{ended:?}");
}

#[cfg(unix)]
async fn run_stub_turn(out: &str) -> TurnEnd {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    let project = project_in(root.path(), &repo);
    let env = crate::test_support::stub_engines(root.path(), out, "", &[]);
    let host = ClaudeExperts::new(root.path().join("data"), env, Default::default());
    host.turn(ExpertJob {
        project,
        item: "expert-x".into(),
        branch: "retaskable/expert-x-x".into(),
        lane: Some(1),
        session_id: None,
        message: "hi".into(),
        said: None,
        pictures: Default::default(),
        prepare: true,
        from_branch: false,
        stop: Arc::new(tokio::sync::Notify::new()),
        sessions: Default::default(),
        steer: None,
        engine: EngineId::Claude,
        model: None,
        mode: crate::expert::Mode::Expert,
        viewer_age: None,
    })
    .await
}

#[cfg(unix)]
#[tokio::test]
async fn a_turn_that_ends_at_the_usage_limit_is_told_apart_from_one_that_failed() {
    let limited = r#"{"type":"result","subtype":"success","is_error":true,"result":"You've hit your limit","api_error_status":429,"session_id":"s"}"#;
    assert_eq!(
        run_stub_turn(limited).await,
        TurnEnd::Limited("You've hit your limit".into())
    );
    let failed =
        r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"it broke","session_id":"s"}"#;
    assert_eq!(run_stub_turn(failed).await, TurnEnd::Failed("it broke".into()));
}

#[cfg(unix)]
#[tokio::test]
async fn each_resumed_turn_adds_its_meta_line_to_the_sessions_run_file() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    let project = project_in(root.path(), &repo);
    let out = r#"{"type":"result","subtype":"success","is_error":false,"structured_output":{"summary":"ok"},"session_id":"sess-9"}"#;
    let env = crate::test_support::stub_engines(root.path(), out, "", &[]);
    let host = ClaudeExperts::new(root.path().join("data"), env, Default::default());
    for n in 0..2 {
        let end = host
            .turn(ExpertJob {
                project: project.clone(),
                item: "expert-x".into(),
                branch: "retaskable/expert-x-x".into(),
                lane: Some(1),
                session_id: Some("sess-9".into()),
                message: format!("turn {n}"),
                said: None,
                pictures: Default::default(),
                prepare: n == 0,
                from_branch: false,
                stop: Arc::new(tokio::sync::Notify::new()),
                sessions: Default::default(),
                steer: None,
                engine: EngineId::Claude,
                model: None,
                mode: crate::expert::Mode::Expert,
                viewer_age: None,
            })
            .await;
        assert!(matches!(end, TurnEnd::Done { .. }), "{end:?}");
    }
    let file = paths::run_dir(&root.path().join("data"), &project.id_or_derived(), "expert-x").join("sess-9.jsonl");
    let turns = crate::expert::history::read_turns(&file);
    assert_eq!(turns.len(), 2, "both turns are there to read back");
    assert!(
        turns
            .iter()
            .all(|t| t.events.len() == 2 && t.events[1].kind == crate::engines::EventKind::Result),
        "each turn keeps its step and its reply: {turns:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_turn_with_an_open_input_takes_a_message_as_it_works() {
    use crate::engines::steer::{SteerEvent, channel};
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    let project = project_in(root.path(), &repo);
    let bin = root.path().join("claude.sh");
    let replay = r#"echo '{"type":"user","isReplay":true,"message":{"role":"user","content":"x"}}'"#;
    let result = r#"echo '{"type":"result","subtype":"success","is_error":false,"structured_output":{"summary":"both"},"session_id":"sess-9"}'"#;
    write_executable(
        &bin,
        &format!(
            "#!/bin/sh\necho \"$@\" > '{}/args.txt'\nread p\n{replay}\nread q\n{replay}\n{result}\ncat >/dev/null\n",
            root.path().display()
        ),
    );
    let path = bin.to_string_lossy().into_owned();
    let env = Env::new(move |k| (k == "RETASKABLE_CLAUDE").then(|| path.clone()));
    let host = ClaudeExperts::new(root.path().join("data"), env, Default::default());
    let (handle, mut heard, steer) = channel();
    assert!(handle.send("one more thing"));
    let end = host
        .turn(ExpertJob {
            project,
            item: "expert-x".into(),
            branch: "retaskable/expert-x-x".into(),
            lane: Some(1),
            session_id: Some("sess-9".into()),
            message: "go".into(),
            said: None,
            pictures: Default::default(),
            prepare: true,
            from_branch: false,
            stop: Arc::new(tokio::sync::Notify::new()),
            sessions: Default::default(),
            steer: Some(steer),
            engine: EngineId::Claude,
            model: None,
            mode: crate::expert::Mode::Expert,
            viewer_age: None,
        })
        .await;
    let TurnEnd::Done { reply, .. } = end else {
        panic!("{end:?}")
    };
    assert_eq!(reply.summary, "both");
    assert_eq!(heard.try_recv().ok(), Some(SteerEvent::Taken));
    let args = std::fs::read_to_string(root.path().join("args.txt")).unwrap();
    assert!(
        args.contains("--input-format stream-json --replay-user-messages"),
        "{args}"
    );
    assert!(!handle.is_open());
}

#[cfg(unix)]
#[tokio::test]
async fn a_turn_on_another_engine_runs_it_fresh_on_the_picked_model_with_the_expert_prompt() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    let project = project_in(root.path(), &repo);
    let env = crate::test_support::stub_engines(root.path(), "", "", &[]);
    let host = ClaudeExperts::new(root.path().join("data"), env, Default::default());
    let (_handle, _heard, steer) = crate::engines::steer::channel();
    host.turn(ExpertJob {
        project,
        item: "expert-x".into(),
        branch: "retaskable/expert-x-x".into(),
        lane: Some(1),
        // Asked to resume all the same: pi never does.
        session_id: Some("sess-9".into()),
        message: "hi".into(),
        said: None,
        pictures: Default::default(),
        prepare: true,
        from_branch: false,
        stop: Arc::new(tokio::sync::Notify::new()),
        sessions: Default::default(),
        steer: Some(steer),
        engine: EngineId::Pi,
        model: Some("v100/qwen4".into()),
        mode: crate::expert::Mode::Expert,
        viewer_age: None,
    })
    .await;
    let calls = std::fs::read_to_string(root.path().join("calls.txt")).unwrap();
    assert!(
        calls.starts_with("pi --mode json --no-session --model v100/qwen4"),
        "{calls}"
    );
    assert!(!calls.contains("claude"), "{calls}");
}

#[test]
fn the_model_is_the_pick_else_the_fast_tier_and_cursor_takes_the_pick_as_its_own() {
    assert_eq!(turn_model(None), "sonnet");
    assert_eq!(turn_model(Some("v100/qwen4")), "v100/qwen4");
    let project = item_lifecycle_cfg();
    let placed = Some(CursorOptions {
        model: Some("auto".into()),
        ..Default::default()
    });
    let model = |picked| cursor_options(&project, placed.clone(), picked).and_then(|c| c.model);
    assert_eq!(model(Some("gpt-5")).as_deref(), Some("gpt-5"));
    assert_eq!(model(None).as_deref(), Some("auto"));
    assert!(
        cursor_options(&project, None, Some("gpt-5")).is_none(),
        "only Cursor has options"
    );
    // Read back from a transcript: the default is no pick.
    assert_eq!(picked_model("sonnet"), None);
    assert_eq!(picked_model(""), None);
    // The runner's word, until 2026-12-24, for a session it moved onto a local model.
    assert_eq!(picked_model("local"), None);
    assert_eq!(picked_model("opus").as_deref(), Some("opus"));
}

/// A Direct Drive turn's end against real git: what is left is committed, the checks run on a change only, and a failing one
/// is told with its output.
#[tokio::test]
async fn a_drive_turns_work_is_committed_and_checked_only_when_there_is_a_change() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    let mut project = project_in(root.path(), &repo);
    let ran = root.path().join("ran");
    let check = |name: &str, command: String| crate::config::CheckConfig {
        name: name.into(),
        command,
        blocking: true,
        timeout_sec: 30,
    };
    project.checks = vec![check("marks", format!("echo x >> \"{}\"", ran.display()))];
    let dir = lanes::prepare(&repo, &worktrees(&project), 1, "retaskable/drive-x-x", "main").unwrap();
    let host = ClaudeExperts::new(
        root.path().join("data"),
        Env::from_pairs([("A", "b")]),
        Default::default(),
    );
    let ready = |project: &ProjectConfig, since: Option<String>| {
        host.ready(ReadyJob {
            project: project.clone(),
            lane: 1,
            since,
        })
    };
    assert!(!ready(&project, None).await.unwrap().changed);
    assert!(!ran.exists(), "nothing to check");
    std::fs::write(dir.join("a.txt"), "work").unwrap();
    let r = ready(&project, None).await.unwrap();
    assert!(
        r.changed && r.failures.is_none() && r.stat.contains("a.txt") && r.diff.contains("+work"),
        "{r:?}"
    );
    assert!(ran.exists());
    let left = git(&dir).args(["status", "--porcelain"]).output().unwrap();
    assert!(left.stdout.is_empty(), "committed");
    // The head the change is open at is no news.
    assert!(!ready(&project, Some(r.head.clone())).await.unwrap().changed);
    project.checks = vec![check("tests", "echo boom && exit 1".into())];
    let r = ready(&project, None).await.unwrap();
    assert!(r.failures.is_some_and(|f| f.contains("tests") && f.contains("boom")));
    // A check whose program isn't here never ran: that is no pass, and nothing the session can put right.
    project.checks = vec![check("tests", "no-such-program-here test".into())];
    let why = ready(&project, None).await.unwrap_err();
    assert!(why.contains("no-such-program-here") && why.contains("`tests`"), "{why}");
}

/// The base merged into the open change by another computer is taken in before the session's next turn; a branch never
/// pushed changes nothing.
#[tokio::test]
async fn a_lane_catches_up_with_its_pushed_branch_and_keeps_its_own_work() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    let project = project_in(root.path(), &repo);
    let branch = "retaskable/drive-x-x";
    let dir = lanes::prepare(&repo, &worktrees(&project), 1, branch, "main").unwrap();
    let commit = |file: &str| {
        std::fs::write(dir.join(file), file).unwrap();
        run(git(&dir).args(["add", "-A"]));
        run(git(&dir).args(["commit", "--quiet", "-m", file]));
    };
    commit("mine.txt");
    catch_up(&dir, branch, "main").await;
    assert!(dir.join("mine.txt").exists(), "never pushed");
    commit("theirs.txt");
    run(git(&dir).args(["push", "--quiet", "origin", &format!("HEAD:refs/heads/{branch}")]));
    run(git(&dir).args(["reset", "--quiet", "--hard", "HEAD~1"]));
    catch_up(&dir, branch, "main").await;
    assert!(dir.join("theirs.txt").exists());
    // Diverged: its own work stays.
    run(git(&dir).args(["reset", "--quiet", "--hard", "HEAD~1"]));
    commit("other.txt");
    catch_up(&dir, branch, "main").await;
    assert!(dir.join("other.txt").exists() && !dir.join("theirs.txt").exists());
}

/// Stop ends the engine itself, whose command line doesn't say which lane it is in (smart-coder's doesn't).
#[cfg(unix)]
#[tokio::test]
async fn stop_ends_an_engine_whose_command_line_doesnt_name_the_lane() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    let project = project_in(root.path(), &repo);
    let (stub, pid_file) = (root.path().join("sc"), root.path().join("pid"));
    write_executable(
        &stub,
        &format!(
            "#!/bin/sh\n[ \"$1\" = agent ] || exit 0\necho $$ > \"{}\"\nexec sleep 20\n",
            pid_file.display()
        ),
    );
    let env = Env::from_pairs([("RETASKABLE_SMART_CODER", stub.to_string_lossy().as_ref())]);
    let host = ClaudeExperts::new(root.path().join("data"), env, Default::default());
    let stop = Arc::new(tokio::sync::Notify::new());
    let turn = tokio::spawn(host.turn(ExpertJob {
        project,
        item: "drive-x".into(),
        branch: "retaskable/drive-x-x".into(),
        lane: Some(1),
        session_id: None,
        message: "hi".into(),
        said: None,
        pictures: Default::default(),
        prepare: true,
        from_branch: false,
        stop: stop.clone(),
        sessions: Default::default(),
        steer: None,
        engine: EngineId::SmartCoder,
        model: None,
        mode: crate::expert::Mode::Drive,
        viewer_age: None,
    }));
    let mut pid = String::new();
    for _ in 0..500 {
        pid = std::fs::read_to_string(&pid_file)
            .unwrap_or_default()
            .trim()
            .to_string();
        if !pid.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let alive = || {
        std::process::Command::new("ps")
            .args(["-p", &pid])
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(!pid.is_empty() && alive(), "started");
    stop.notify_one();
    assert!(matches!(turn.await.unwrap(), TurnEnd::Stopped));
    assert!(!alive(), "still running after Stop");
}

/// In the source root a turn runs in the person's own folder: its branch, commit and uncommitted work stay as they were,
/// and Stop ends what the agent started there and nothing else.
#[cfg(unix)]
#[tokio::test]
async fn a_turn_in_the_source_root_leaves_its_git_and_the_persons_processes_alone() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    run(git(&repo).args(["checkout", "--quiet", "-b", "mine"]));
    std::fs::write(repo.join("unfinished.txt"), "theirs").unwrap();
    let state = || {
        let read = |args: &[&str]| String::from_utf8(git(&repo).args(args).output().unwrap().stdout).unwrap();
        (
            read(&["rev-parse", "--abbrev-ref", "HEAD"]),
            read(&["rev-parse", "HEAD"]),
            read(&["status", "--porcelain"]),
            read(&["branch", "--list"]),
        )
    };
    let before = state();
    // The person's own server: in the folder, and naming it in its command line.
    let mut theirs = std::process::Command::new("sh")
        .args(["-c", "sleep 30; :", &repo.to_string_lossy()])
        .current_dir(&repo)
        .spawn()
        .unwrap();
    let project = project_in(root.path(), &repo);
    let (stub, seen) = (root.path().join("sc"), root.path().join("seen"));
    write_executable(
        &stub,
        &format!(
            "#!/bin/sh\n[ \"$1\" = agent ] || exit 0\necho \"$$ $(pwd -P)\" > \"{}\"\nexec sleep 20\n",
            seen.display()
        ),
    );
    let env = Env::from_pairs([("RETASKABLE_SMART_CODER", stub.to_string_lossy().as_ref())]);
    let host = ClaudeExperts::new(root.path().join("data"), env, Default::default());
    let stop = Arc::new(tokio::sync::Notify::new());
    let turn = tokio::spawn(host.turn(ExpertJob {
        project: project.clone(),
        item: "drive-x".into(),
        branch: String::new(),
        lane: None,
        session_id: None,
        message: "hi".into(),
        said: None,
        pictures: Default::default(),
        prepare: false,
        from_branch: false,
        stop: stop.clone(),
        sessions: Default::default(),
        steer: None,
        engine: EngineId::SmartCoder,
        model: None,
        mode: crate::expert::Mode::SourceRoot,
        viewer_age: None,
    }));
    let mut line = String::new();
    for _ in 0..500 {
        line = std::fs::read_to_string(&seen).unwrap_or_default().trim().to_string();
        if !line.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let (pid, cwd) = line.split_once(' ').expect("the engine started");
    assert_eq!(Path::new(cwd), repo.canonicalize().unwrap());
    stop.notify_one();
    assert!(matches!(turn.await.unwrap(), TurnEnd::Stopped));
    let ps = std::process::Command::new("ps").args(["-p", pid]).output().unwrap();
    assert!(!ps.status.success(), "the engine is still running after Stop");
    let alive = theirs.try_wait().unwrap().is_none();
    let _ = theirs.kill();
    let _ = theirs.wait();
    assert!(alive, "the person's own process was cut");
    assert_eq!(state(), before);
    assert!(!worktrees(&project).exists(), "no lane was made");
}

/// An agent killed mid-turn leaves its engine running in the source root: the next turn there ends that one first, and
/// leaves a process alone that only has its id.
#[cfg(unix)]
#[tokio::test]
async fn the_engine_a_killed_agent_left_in_the_source_root_is_ended_and_no_other() {
    use crate::process_tree::ProcessTree;
    let data = tempfile::tempdir().unwrap();
    let start = || {
        let mut c = tokio::process::Command::new("sleep");
        c.arg("30").kill_on_drop(true);
        ProcessTree::prepare(&mut c);
        c.spawn().unwrap()
    };
    let (mut left, mut other) = (start(), start());
    let tree = ProcessTree::join(&left).unwrap();
    // The agent dies: nothing takes the note away.
    std::mem::forget(super::left_over::note(data.path(), "p", &tree).unwrap());
    super::left_over::end(data.path(), "p");
    let gone = tokio::time::timeout(std::time::Duration::from_secs(5), left.wait()).await;
    assert!(gone.is_ok(), "the engine left behind still runs");
    let file = paths::project_dir(data.path(), "p").join("source-root-engine.txt");
    assert!(!file.exists());

    std::fs::write(&file, format!("{} Thu Jan  1 00:00:00 1970", other.id().unwrap())).unwrap();
    super::left_over::end(data.path(), "p");
    assert!(
        other.try_wait().unwrap().is_none(),
        "another process with its id was ended"
    );
    drop(super::left_over::note(
        data.path(),
        "p",
        &ProcessTree::join(&other).unwrap(),
    ));
    assert!(!file.exists(), "the note outlived its turn");
}
