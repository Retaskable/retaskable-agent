use super::*;
use crate::engines::claude::ClaudeEngine;
use crate::engines::engine::{Engine, test_spec};

fn sandboxed(dir: &Path) -> SessionSpec {
    let mut spec = test_spec(dir, "do the thing");
    spec.sandbox = true;
    spec
}

fn git_vars(spec: &SessionSpec) -> Vec<(String, String)> {
    let env = ClaudeEngine.env(spec).into_iter();
    env.filter(|(k, _)| k.starts_with("GIT_CONFIG")).collect()
}

#[test]
fn the_sessions_git_ignores_the_sandboxs_placeholders_and_nobody_elses_does() {
    let dir = tempfile::tempdir().unwrap();
    crate::git_bin::test_git_stdout(dir.path(), &["init", "-q"]);
    // The project's own skills are no placeholder.
    let skill = dir.path().join(".claude/skills/own");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "x").unwrap();
    let spec = sandboxed(dir.path());
    ClaudeEngine.prepare(&spec).unwrap();
    std::fs::write(dir.path().join(".bashrc"), "").unwrap();
    std::fs::write(dir.path().join(".claude/settings.json"), "").unwrap();
    std::fs::write(dir.path().join("new.txt"), "").unwrap();
    let status = |env: Vec<(String, String)>| {
        let mut cmd = crate::git_bin::command(dir.path());
        let out = cmd.args(["status", "--short", "-uall"]).envs(env).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let git = git_vars(&spec);
    assert_eq!(git.len(), 3);
    assert_eq!(status(git), "?? .claude/skills/own/SKILL.md\n?? new.txt\n");
    assert!(status(Vec::new()).contains(".bashrc"));
}

#[test]
fn a_session_outside_the_sandbox_or_a_git_checkout_keeps_its_own_git() {
    let dir = tempfile::tempdir().unwrap();
    let spec = sandboxed(dir.path());
    ClaudeEngine.prepare(&spec).unwrap();
    assert!(git_vars(&spec).is_empty(), "no checkout");
    crate::git_bin::test_git_stdout(dir.path(), &["init", "-q"]);
    let mut open = sandboxed(dir.path());
    open.sandbox = false;
    ClaudeEngine.prepare(&open).unwrap();
    assert!(git_vars(&open).is_empty(), "no sandbox");
}
