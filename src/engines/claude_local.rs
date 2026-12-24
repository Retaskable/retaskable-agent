//! What a Claude Code session on the local model may do (docs/specs/agent/07.2-local-model.md, **Permissions**).
//! Auto mode asks Anthropic's safety check about every action it can't clear itself, and that check doesn't run
//! against a local server, so there it refuses nearly every command. A local session runs under `acceptEdits`
//! instead, and its commands are allowed as a whole only because they can't leave Claude Code's sandbox: the session
//! doesn't start without one, and no command may ask to run outside it.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::engine::SessionSpec;

pub const PERMISSION_MODE: &str = "acceptEdits";

/// Tools a local session uses without asking, sandboxed or not: a subagent has the session's own limits.
const ALLOWED: [&str; 2] = ["Agent", "WebFetch"];

/// Runs on Anthropic's servers, so a local model never has it.
pub const NO_SERVER_TOOLS: &str = "WebSearch";

/// The package caches a build writes outside the lane. Never a tool's own settings or programs (`~/.gradle/init.d`,
/// `~/.cargo/bin`), which would run outside the sandbox later. One that doesn't exist is ignored.
const CACHES: [&str; 12] = [
    "~/.cargo/registry",
    "~/.cargo/git",
    "~/.npm",
    "~/.gradle/.tmp",
    "~/.gradle/android",
    "~/.gradle/caches",
    "~/.gradle/daemon",
    "~/.gradle/kotlin-profile",
    "~/.gradle/native",
    "~/.gradle/notifications",
    "~/.gradle/workers",
    "~/.gradle/wrapper",
];

/// Where a sandboxed command may connect: GitHub and the package registries.
const DOMAINS: [&str; 14] = [
    "github.com",
    "*.github.com",
    "*.githubusercontent.com",
    "crates.io",
    "*.crates.io",
    "registry.npmjs.org",
    "pypi.org",
    "files.pythonhosted.org",
    "repo.maven.apache.org",
    "repo1.maven.org",
    "maven.google.com",
    "dl.google.com",
    "plugins.gradle.org",
    "*.gradle.org",
];

/// What the sandbox puts in the lane as empty devices while a command runs, to keep the real ones from being written.
/// `git add -A` fails on a device, so the session's git ignores them.
const PLACEHOLDERS: &str = "\
/.bash_profile
/.bashrc
/.gitconfig
/.gitmodules
/.idea
/.mcp.json
/.profile
/.ripgreprc
/.vscode
/.zprofile
/.zshrc
/.claude/.cc-writes
/.claude/agents
/.claude/commands
/.claude/hooks
/.claude/launch.json
/.claude/loop.md
/.claude/output-styles
/.claude/routines
/.claude/scheduled_tasks.json
/.claude/settings.json
/.claude/settings.local.json
/.claude/skills
/.claude/workflows
";

/// The tools that need no answer from anyone. All of `Bash` only in the sandbox; `--disallowedTools` still wins.
pub fn allowed_tools(sandbox: bool) -> Vec<String> {
    let bash = sandbox.then_some("Bash");
    ALLOWED.into_iter().chain(bash).map(str::to_string).collect()
}

/// `settings` (the sandbox every Claude session gets) with no way round it, and with what a build needs let in.
pub fn sandbox_settings(mut settings: Value) -> Value {
    settings["failIfUnavailable"] = json!(true);
    settings["allowUnsandboxedCommands"] = json!(false);
    settings["filesystem"] = json!({ "allowWrite": CACHES });
    settings["network"]["allowedDomains"] = json!(DOMAINS);
    settings
}

/// The lane's own git folder's ignore file for [`PLACEHOLDERS`], or `None` outside a git checkout.
fn ignore_file(cwd: &Path) -> Option<PathBuf> {
    let out = git_line(cwd, &["rev-parse", "--absolute-git-dir"])?;
    Some(PathBuf::from(out).join("retaskable-sandbox-ignore"))
}

fn git_line(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = crate::git_bin::command(cwd).args(args).output().ok()?;
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !line.is_empty()).then_some(line)
}

/// Writes the ignore file: the person's own global one, which it stands in for, then the placeholders.
pub fn prepare(spec: &SessionSpec) -> Result<()> {
    let Some(file) = ignore_file(&spec.cwd) else {
        return Ok(());
    };
    let own = git_line(&spec.cwd, &["config", "--path", "--get", "core.excludesFile"])
        .map(PathBuf::from)
        .or_else(|| {
            let env = crate::env::Env::from_process();
            let config = env.get("XDG_CONFIG_HOME").map(PathBuf::from);
            Some(
                config
                    .or_else(|| Some(super::resolve::home(&env)?.join(".config")))?
                    .join("git")
                    .join("ignore"),
            )
        })
        .and_then(|f| std::fs::read_to_string(f).ok())
        .unwrap_or_default();
    std::fs::write(&file, format!("{own}\n{PLACEHOLDERS}")).with_context(|| format!("writing {}", file.display()))
}

/// Points the session's git, and only that, at the ignore file [`prepare`] wrote.
pub fn git_env(spec: &SessionSpec) -> Vec<(String, String)> {
    let Some(file) = ignore_file(&spec.cwd).filter(|f| f.is_file()) else {
        return Vec::new();
    };
    vec![
        ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
        ("GIT_CONFIG_KEY_0".to_string(), "core.excludesFile".to_string()),
        ("GIT_CONFIG_VALUE_0".to_string(), file.to_string_lossy().into_owned()),
    ]
}

#[cfg(test)]
#[path = "claude_local_tests.rs"]
mod tests;
