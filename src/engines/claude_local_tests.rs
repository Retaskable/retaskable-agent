use super::*;
use crate::engines::claude::ClaudeEngine;
use crate::engines::engine::{Engine, LocalTarget, test_spec};

fn local(dir: &Path, sandbox: bool) -> SessionSpec {
    let mut spec = test_spec(dir, "do the thing");
    spec.model = "local".to_string();
    spec.local = Some(LocalTarget {
        base_url: "http://localhost:8081".to_string(),
        model: "muse".to_string(),
    });
    spec.sandbox = sandbox;
    spec
}

/// The values after a variadic flag, up to the next flag.
fn values<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    let at = args.iter().position(|a| a == flag);
    at.map(|i| &args[i + 1..])
        .unwrap_or_default()
        .iter()
        .take_while(|a| !a.starts_with("--"))
        .map(String::as_str)
        .collect()
}

fn sandbox_of(args: &[String]) -> Value {
    let settings: Value = serde_json::from_str(values(args, "--settings")[0]).unwrap();
    settings["sandbox"].clone()
}

#[test]
fn a_local_session_runs_its_commands_unasked_only_in_a_sandbox_it_cannot_leave() {
    let dir = tempfile::tempdir().unwrap();
    let args = ClaudeEngine.args(&local(dir.path(), true));
    assert_eq!(values(&args, "--permission-mode"), ["acceptEdits"]);
    assert_eq!(values(&args, "--allowedTools"), ["Agent", "WebFetch", "Bash"]);
    let sandbox = sandbox_of(&args);
    assert_eq!(sandbox["enabled"], json!(true));
    assert_eq!(sandbox["failIfUnavailable"], json!(true));
    assert_eq!(sandbox["allowUnsandboxedCommands"], json!(false));

    let args = ClaudeEngine.args(&local(dir.path(), false));
    assert_eq!(values(&args, "--permission-mode"), ["acceptEdits"]);
    assert_eq!(values(&args, "--allowedTools"), ["Agent", "WebFetch"]);
    assert!(!args.contains(&"--settings".to_string()));
}

#[test]
fn a_local_session_is_still_refused_pushes_and_never_skips_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let args = ClaudeEngine.args(&local(dir.path(), true));
    let refused = values(&args, "--disallowedTools");
    assert!(refused.contains(&"Bash(*git push*)") && refused.contains(&"Bash(*gh pr merge*)"));
    assert!(refused.contains(&"WebSearch"));
    assert!(!args.iter().any(|a| a.contains("dangerously") || a.contains("bypass")));
}

#[test]
fn a_read_only_local_session_without_a_shell_has_bash_refused_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = local(dir.path(), true);
    spec.readonly = true;
    spec.shell = false;
    let refused_args = ClaudeEngine.args(&spec);
    let refused = values(&refused_args, "--disallowedTools");
    assert!(refused.contains(&"Bash") && refused.contains(&"Edit"));
}

#[test]
fn a_session_on_anthropic_keeps_auto_mode_and_the_plain_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = test_spec(dir.path(), "do the thing");
    spec.sandbox = true;
    let args = ClaudeEngine.args(&spec);
    assert_eq!(values(&args, "--permission-mode"), ["auto"]);
    assert!(!args.contains(&"--allowedTools".to_string()));
    assert!(!values(&args, "--disallowedTools").contains(&"WebSearch"));
    assert_eq!(sandbox_of(&args).get("failIfUnavailable"), None);
    ClaudeEngine.prepare(&spec).unwrap();
    assert!(!ClaudeEngine.env(&spec).iter().any(|(k, _)| k.starts_with("GIT_CONFIG")));
}

#[test]
fn the_sandbox_lets_caches_in_but_never_settings_or_programs() {
    let settings = sandbox_settings(json!({"enabled": true, "network": {"allowMachLookup": ["x"]}}));
    assert_eq!(settings["network"]["allowMachLookup"], json!(["x"]));
    let writes = settings["filesystem"]["allowWrite"].as_array().unwrap();
    assert!(writes.contains(&json!("~/.cargo/registry")));
    for whole in ["~", "~/.gradle", "~/.cargo", "~/.cargo/bin"] {
        assert!(!writes.contains(&json!(whole)), "{whole}");
    }
}

#[test]
fn the_sessions_git_ignores_the_sandboxs_placeholders_and_nobody_elses_does() {
    let dir = tempfile::tempdir().unwrap();
    crate::git_bin::test_git_stdout(dir.path(), &["init", "-q"]);
    let spec = local(dir.path(), true);
    ClaudeEngine.prepare(&spec).unwrap();
    std::fs::write(dir.path().join(".bashrc"), "").unwrap();
    std::fs::write(dir.path().join("new.txt"), "").unwrap();
    let status = |env: Vec<(String, String)>| {
        let mut cmd = crate::git_bin::command(dir.path());
        let out = cmd.args(["status", "--short"]).envs(env).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let git: Vec<_> = ClaudeEngine
        .env(&spec)
        .into_iter()
        .filter(|(k, _)| k.starts_with("GIT_CONFIG"))
        .collect();
    assert_eq!(git.len(), 3);
    assert_eq!(status(git).trim(), "?? new.txt");
    assert!(status(Vec::new()).contains(".bashrc"));
}

#[test]
fn outside_a_git_checkout_there_is_nothing_to_ignore() {
    let dir = tempfile::tempdir().unwrap();
    let spec = local(dir.path(), true);
    prepare(&spec).unwrap();
    assert!(git_env(&spec).is_empty());
}

#[test]
fn only_a_quick_writing_session_gets_a_planner_and_it_thinks_much() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = local(dir.path(), true);
    assert!(!ClaudeEngine.args(&spec).contains(&"--agents".to_string()));
    spec.effort = Effort::Low;
    let args = ClaudeEngine.args(&spec);
    let agents: Value = serde_json::from_str(values(&args, "--agents")[0]).unwrap();
    assert_eq!(agents["planner"]["effort"], "high");
    assert!(values(&args, "--append-system-prompt")[0].contains("`planner`"));
    spec.readonly = true;
    assert!(!ClaudeEngine.args(&spec).contains(&"--agents".to_string()));
}
