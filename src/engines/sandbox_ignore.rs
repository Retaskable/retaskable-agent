//! What Claude Code's sandbox leaves in a lane, kept out of the session's git (docs/specs/agent/04-architecture.md
//! section 4.2).
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::engine::SessionSpec;

/// What the sandbox puts in the lane as empty devices while a command runs, to keep the real ones from being written.
/// `git add -A` fails on a device, so the session's git ignores them.
const PLACEHOLDERS: [&str; 24] = [
    ".bash_profile",
    ".bashrc",
    ".gitconfig",
    ".gitmodules",
    ".idea",
    ".mcp.json",
    ".profile",
    ".ripgreprc",
    ".vscode",
    ".zprofile",
    ".zshrc",
    ".claude/.cc-writes",
    ".claude/agents",
    ".claude/commands",
    ".claude/hooks",
    ".claude/launch.json",
    ".claude/loop.md",
    ".claude/output-styles",
    ".claude/routines",
    ".claude/scheduled_tasks.json",
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".claude/skills",
    ".claude/workflows",
];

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

/// Whether the project has its own at `path`: something in it, where a placeholder is empty.
fn is_real(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(m) if m.is_dir() => std::fs::read_dir(path).is_ok_and(|mut d| d.next().is_some()),
        Ok(m) => m.len() > 0,
        Err(_) => false,
    }
}

/// Writes the ignore file: the person's own global one, which it stands in for, then the placeholders the project
/// has nothing of its own at (a new file in a project's `.claude/skills` still shows).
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
    let ignored: String = PLACEHOLDERS
        .iter()
        .filter(|p| !is_real(&spec.cwd.join(p)))
        .map(|p| format!("/{p}\n"))
        .collect();
    std::fs::write(&file, format!("{own}\n{ignored}")).with_context(|| format!("writing {}", file.display()))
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
#[path = "sandbox_ignore_tests.rs"]
mod tests;
