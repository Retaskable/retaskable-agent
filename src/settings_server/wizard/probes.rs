//! What the wizard asks of the outside world: GitHub through `gh`, Claude Code through `claude`. A trait so every
//! step's check is tested with answers made up; the real one runs the programs (never through a shell), each under a
//! time limit. None of them is ever given a token as an argument: `gh` and `claude` read it from this process's
//! environment, where a saved secret is put.
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::choose::EngineFound;
use super::steps::ClaudeStatus;
use crate::config::Engine;
use crate::env::Env;

const LIMIT: Duration = Duration::from_secs(25);
/// A `claude -p` call has to start Claude Code and answer: longer.
const CLAUDE_LIMIT: Duration = Duration::from_secs(90);
/// How long `claude auth login` is given to print its address, and then to wait for the person at the browser.
const LOGIN_URL_WAIT: Duration = Duration::from_secs(4);
const LOGIN_LIMIT: Duration = Duration::from_secs(600);

pub trait Probes: Send + Sync {
    /// `gh api -i user`'s whole output, or why it didn't answer.
    fn gh_user(&self) -> BoxFuture<'static, Result<String, String>>;
    /// Whether the token can list repos (`gh api user/repos?per_page=1`).
    fn gh_repos(&self) -> BoxFuture<'static, Result<(), String>>;
    /// Whether Claude Code is signed in (`claude auth status`).
    fn claude(&self) -> BoxFuture<'static, ClaudeStatus>;
    /// One tiny `claude -p` call on the cheapest model: what it said, or why it didn't.
    fn claude_test(&self) -> BoxFuture<'static, Result<String, String>>;
    /// Starts `claude auth login` (it opens the browser itself) and answers the sign-in address it printed, if it printed one
    /// within a few seconds, for a computer with no browser of its own (a container). The login keeps waiting for the
    /// person in the background; `claude` then reads as signed in (`claude auth status`) once they finish.
    fn claude_login(&self) -> BoxFuture<'static, Result<Option<String>, String>>;
    /// Every engine Retaskable can run, with whether it is ready on this computer and the models it lists.
    fn engines(&self) -> BoxFuture<'static, Vec<EngineFound>>;
    /// Sets git's identity from the account where git has none, and says whose commits these are now.
    fn identity(&self, user: Value) -> Option<String>;
}

pub struct RealProbes {
    pub env: Env,
}

struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

async fn run(bin: impl AsRef<std::ffi::OsStr>, args: &[&str], limit: Duration) -> Result<Out, String> {
    let mut cmd = crate::spawn::tokio_command(bin);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = cmd.spawn().map_err(|e| e.to_string())?;
    let out = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| format!("it didn't answer within {} seconds", limit.as_secs()))?
        .map_err(|e| e.to_string())?;
    Ok(Out {
        ok: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// What `gh` says went wrong, short and with no token in it.
fn gh_words(out: &Out) -> String {
    let said = format!("{}\n{}", out.stderr, out.stdout);
    if crate::gh_limit::is_limited(&said) {
        return crate::gh_limit::message(crate::gh_limit::reset_in(&said, crate::gh_limit::now()));
    }
    if said.contains("401") || said.to_lowercase().contains("bad credentials") {
        return "GitHub refused the token (HTTP 401): it is wrong, expired or revoked. Create a new one.".into();
    }
    if said.contains("403") {
        return "GitHub refused the token (HTTP 403): it may lack a scope or need SSO authorisation for your organisation.".into();
    }
    if said.to_lowercase().contains("authentication") || said.to_lowercase().contains("gh auth login") {
        return crate::profile::NOT_SIGNED_IN.into();
    }
    format!(
        "GitHub didn't answer: {}",
        crate::text::truncate(
            said.lines()
                .find(|l| !crate::text::is_blank(l))
                .unwrap_or("no reply")
                .trim(),
            160
        )
    )
}

/// The setup checks' answer for each engine, in the page's order.
fn engines_found(c: &crate::setup_check::SetupChecks) -> Vec<EngineFound> {
    use crate::setup_check::SetupCheck;
    let said = |check: Option<&SetupCheck>, missing: &str| match check {
        Some(s) if s.ok == Some(true) => Ok(()),
        Some(s) => Err(match &s.fix {
            Some(fix) => format!("{}: {fix}", s.detail.trim_end_matches('.')),
            None => s.detail.clone(),
        }),
        None => Err(missing.to_string()),
    };
    let claude = if c.claude.ok == Some(true) {
        &c.claude_signed_in
    } else {
        &c.claude
    };
    [
        (Engine::Claude, said(Some(claude), "")),
        (
            Engine::Codex,
            said(c.codex.as_ref(), "Codex isn't installed on this computer."),
        ),
        (Engine::Cursor, said(Some(&c.cursor), "")),
        (
            Engine::Pi,
            said(
                c.pi.as_ref(),
                "pi isn't installed on this computer: install it from pi.dev.",
            ),
        ),
        (
            Engine::OpenCode,
            said(c.opencode.as_ref(), "OpenCode isn't installed on this computer."),
        ),
        (
            Engine::SmartCoder,
            said(c.smart_coder.as_ref(), "smart-coder isn't installed on this computer."),
        ),
    ]
    .into_iter()
    .map(|(engine, ready)| EngineFound {
        engine,
        ready,
        models: (c.models.get(&crate::engines::program_of(engine)).cloned()).unwrap_or_default(),
    })
    .collect()
}

impl Probes for RealProbes {
    fn engines(&self) -> BoxFuture<'static, Vec<EngineFound>> {
        let env = self.env.clone();
        Box::pin(async move { engines_found(&crate::setup_check::run_setup_checks(&env).await) })
    }

    fn gh_user(&self) -> BoxFuture<'static, Result<String, String>> {
        Box::pin(async {
            let args = ["api", "-i", "user"];
            crate::host_call::guard_program("gh", None, &args).map_err(|e| e.to_string())?;
            match run("gh", &args, LIMIT).await {
                Ok(out) if out.ok => Ok(out.stdout),
                Ok(out) => Err(gh_words(&out)),
                Err(e) if e.contains("No such file") || e.contains("not found") => {
                    Err("The GitHub CLI (gh) isn't installed in this program's image.".into())
                }
                Err(e) => Err(format!("GitHub didn't answer: {e}")),
            }
        })
    }

    fn gh_repos(&self) -> BoxFuture<'static, Result<(), String>> {
        Box::pin(async {
            let args = ["api", "user/repos?per_page=1"];
            crate::host_call::guard_program("gh", None, &args).map_err(|e| e.to_string())?;
            match run("gh", &args, LIMIT).await {
                Ok(out) if out.ok => Ok(()),
                Ok(out) => Err(format!("The token can't list your repositories. {}", gh_words(&out))),
                Err(e) => Err(format!("GitHub didn't answer: {e}")),
            }
        })
    }

    fn claude(&self) -> BoxFuture<'static, ClaudeStatus> {
        let env = self.env.clone();
        Box::pin(async move {
            let check = crate::setup_check::claude_sign_in_check(&env).await;
            match check.ok {
                Some(true) => ClaudeStatus::SignedIn(check.detail),
                Some(false) if check.detail.contains("installed") => ClaudeStatus::Missing,
                Some(false) => ClaudeStatus::SignedOut,
                None => ClaudeStatus::Unknown(check.detail),
            }
        })
    }

    fn claude_test(&self) -> BoxFuture<'static, Result<String, String>> {
        let env = self.env.clone();
        Box::pin(async move {
            let bin = crate::engines::resolve::resolve_claude_on_path(&env).map_err(|e| e.to_string())?;
            let args = [
                "-p",
                "Reply with the single word ok.",
                "--model",
                "haiku",
                "--max-turns",
                "1",
            ];
            match run(&bin, &args, CLAUDE_LIMIT).await {
                Ok(out) if out.ok && !crate::text::is_blank(&out.stdout) => {
                    Ok(crate::text::truncate(out.stdout.trim(), 80))
                }
                Ok(out) => Err(format!(
                    "Claude Code didn't answer: {}",
                    crate::text::truncate(
                        out.stderr
                            .lines()
                            .chain(out.stdout.lines())
                            .find(|l| !crate::text::is_blank(l))
                            .unwrap_or("no reply")
                            .trim(),
                        160
                    )
                )),
                Err(e) => Err(format!("Claude Code didn't answer: {e}")),
            }
        })
    }

    fn claude_login(&self) -> BoxFuture<'static, Result<Option<String>, String>> {
        let env = self.env.clone();
        Box::pin(async move {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let bin = crate::engines::resolve::resolve_claude_on_path(&env).map_err(|e| e.to_string())?;
            let args = ["auth", "login"];
            crate::host_call::guard_program(&bin, None, &args).map_err(|e| e.to_string())?;
            let mut cmd = crate::spawn::tokio_command(&bin);
            cmd.args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true);
            let mut child = cmd.spawn().map_err(|e| format!("Claude Code didn't start: {e}"))?;
            let mut lines = BufReader::new(child.stdout.take().ok_or("Claude Code gave no output")?).lines();
            let url = tokio::time::timeout(LOGIN_URL_WAIT, async {
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Some(at) = line.find("https://") {
                        return Some(line[at..].split_whitespace().next().unwrap_or_default().to_string());
                    }
                }
                None
            })
            .await
            .unwrap_or(None);
            // The login waits for the person at the browser: keep it (and drain its output) for a while, then let go.
            tokio::spawn(async move {
                let _ = tokio::time::timeout(LOGIN_LIMIT, async {
                    while let Ok(Some(_)) = lines.next_line().await {}
                    let _ = child.wait().await;
                })
                .await;
            });
            Ok(url)
        })
    }

    fn identity(&self, user: Value) -> Option<String> {
        use crate::git_identity::{Git, RealGit, apply, from_user};
        let identity = from_user(&user)?;
        let set = apply(&RealGit, &identity);
        if !set.is_empty() {
            tracing::info!("Set git's {} from the GitHub account.", set.join(" and "));
        }
        let (name, email) = (RealGit.get("user.name")?, RealGit.get("user.email")?);
        Some(format!("{name} <{email}>"))
    }
}
