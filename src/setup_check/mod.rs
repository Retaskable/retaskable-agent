//! docs/specs/first-run-check.md section 3.1: the checks that tell a person what's missing
//! before their first session, ported from `agent/src/setupCheck.ts` and
//! `agent/src/engines/probe.ts`. This agent has no Node runtime to check, so `node` isn't
//! ported; everything else (`git`, `ghInstalled`, `gh`, `claude`, `claudeSignedIn`, `cursor`) is.
use crate::env::Env;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;
use tokio::time::timeout;

use crate::engines::resolve::{
    codex_found, home, opencode_found, pi_found, resolve_claude_on_path, resolve_codex_on_path, resolve_cursor_on_path,
    resolve_opencode_on_path, resolve_pi_on_path, resolve_smart_coder_on_path, smart_coder_found,
};

pub mod runner;
pub use runner::SetupCheckRunner;

const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

mod fixes {
    pub const GIT: &str = "Install git from git-scm.com.";
    pub const GH_MISSING: &str = "Install the GitHub CLI from cli.github.com, then run `gh auth login`.";
    pub const GH_LIMITED: &str = "Nothing to change on this computer: wait for GitHub's limit to reset.";
    pub const GH: &str = "Run `gh auth login` in a terminal on this computer.";
    pub const CLAUDE: &str = "Install Claude Code: `npm install -g @anthropic-ai/claude-code`.";
    pub const CLAUDE_SIGNED_IN: &str = "Run `claude` in a terminal on this computer and sign in.";
    pub const CURSOR_MISSING: &str = "Install Cursor's agent from cursor.com/cli, then run `cursor-agent login`.";
    pub const DOCKER: &str = "Start Docker (or install it) on this computer.";
    pub const CURSOR: &str = "Run `cursor-agent login`.";
    pub const PI: &str = "Install pi from pi.dev.";
    pub const CODEX: &str = "Install Codex: `npm install -g @openai/codex`, then run `codex login`.";
    pub const CODEX_SIGNED_IN: &str = "Run `codex login`.";
    pub const OPENCODE: &str = "Install OpenCode from opencode.ai.";
    pub const SMART_CODER: &str =
        "Install smart-coder, and set RETASKABLE_SMART_CODER to a wrapper that names its model server.";
}

/// One check: `ok: None` means "couldn't tell", matching `SetupCheck` in `shared/types.ts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupCheck {
    pub ok: Option<bool>,
    pub detail: String,
    pub fix: Option<String>,
    /// Informational, not a result: `ok` stays `None` and it's kept off the wire; the line shows "–", not "?".
    pub info: bool,
}

impl SetupCheck {
    pub(crate) fn pass(detail: impl Into<String>) -> Self {
        Self {
            ok: Some(true),
            detail: detail.into(),
            fix: None,
            info: false,
        }
    }

    fn fail(detail: impl Into<String>, fix: &str) -> Self {
        Self {
            ok: Some(false),
            detail: detail.into(),
            fix: Some(fix.to_string()),
            info: false,
        }
    }

    pub(crate) fn unknown(detail: impl Into<String>, fix: Option<&str>) -> Self {
        Self {
            ok: None,
            detail: detail.into(),
            fix: fix.map(str::to_string),
            info: false,
        }
    }
}

/// `SetupChecks` in `shared/types.ts`, minus `node`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupChecks {
    pub git: SetupCheck,
    pub gh_installed: SetupCheck,
    pub gh: SetupCheck,
    pub claude: SetupCheck,
    pub claude_signed_in: SetupCheck,
    pub cursor: SetupCheck,
    /// `pi --version`, present only when the binary ran; never counted by `setup_checks_pass`.
    pub pi: Option<SetupCheck>,
    /// `codex --version`, same rules as `pi`.
    pub codex: Option<SetupCheck>,
    /// `opencode --version`, same rules as `pi`.
    pub opencode: Option<SetupCheck>,
    /// `smart-coder help` (it has no `--version`), same rules as `pi`.
    pub smart_coder: Option<SetupCheck>,
    /// Docker for agent CI (agent-ci.md section 3.6); `None` unless the `agent-ci` flag is On.
    pub docker: Option<SetupCheck>,
    /// `rokit --version`, shown when found, or when missing and a Roblox project is on this
    /// computer (roblox-projects.md 4.6); never counted by `setup_checks_pass` nor in `hello.checks`.
    pub rokit: Option<SetupCheck>,
    /// The models an engine that passed its check lists itself (`opencode models`, `pi --list-models`), for an
    /// expert session's choice (expert-chat.md, "Choosing the engine and model"). Empty when it said none, failed
    /// or timed out. Not part of [`SetupChecks::to_json`]: the hub's checks don't take it.
    pub models: BTreeMap<crate::engines::EngineId, Vec<String>>,
}

impl SetupCheck {
    fn to_json(&self) -> Value {
        let mut v = serde_json::json!({ "ok": self.ok, "detail": self.detail });
        if let Some(fix) = &self.fix {
            v["fix"] = Value::String(fix.clone());
        }
        v
    }
}

impl SetupChecks {
    /// The engines that can run here: Claude Code when installed and signed in, the others when found and passing.
    /// What the run offer's `engines` and an expert session's choice both list.
    pub fn passing_engines(&self) -> Vec<crate::engines::EngineId> {
        use crate::engines::EngineId;
        let pass = |s: &Option<SetupCheck>| s.as_ref().is_some_and(|s| s.ok == Some(true));
        [
            (
                EngineId::Claude,
                self.claude.ok == Some(true) && self.claude_signed_in.ok == Some(true),
            ),
            (EngineId::Cursor, self.cursor.ok == Some(true)),
            (EngineId::Pi, pass(&self.pi)),
            (EngineId::Codex, pass(&self.codex)),
            (EngineId::OpenCode, pass(&self.opencode)),
            (EngineId::SmartCoder, pass(&self.smart_coder)),
        ]
        .into_iter()
        .filter_map(|(e, ok)| ok.then_some(e))
        .collect()
    }

    /// Every check unknown ("not checked"), for a runner built without a real probe.
    pub(crate) fn all_unknown() -> Self {
        let unknown = || SetupCheck::unknown("not checked", None);
        Self {
            git: unknown(),
            gh_installed: unknown(),
            gh: unknown(),
            claude: unknown(),
            claude_signed_in: unknown(),
            cursor: unknown(),
            pi: None,
            codex: None,
            opencode: None,
            smart_coder: None,
            docker: None,
            rokit: None,
            models: BTreeMap::new(),
        }
    }

    /// `SetupChecks` in `shared/types.ts`. `node` is a stand-in: the hub's schema asks for one.
    pub fn to_json(&self) -> Value {
        let mut v = serde_json::json!({
            "node": { "ok": true, "detail": "Not needed: this agent is a compiled program" },
            "git": self.git.to_json(),
            "ghInstalled": self.gh_installed.to_json(),
            "gh": self.gh.to_json(),
            "claude": self.claude.to_json(),
            "claudeSignedIn": self.claude_signed_in.to_json(),
            "cursor": self.cursor.to_json(),
        });
        for (key, check) in [
            ("pi", &self.pi),
            ("codex", &self.codex),
            ("opencode", &self.opencode),
            ("smartCoder", &self.smart_coder),
            ("docker", &self.docker),
        ] {
            if let Some(c) = check {
                v[key] = c.to_json();
            }
        }
        v
    }
}

struct RunOutput {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// `firstLine` in `shared/text.ts` / `agent/src/engines/probe.ts`, cut to 200 chars.
fn first_line(s: &str) -> String {
    let line = crate::text::first_line(s).unwrap_or("");
    crate::text::truncate(line, 200)
}

/// `run` (`agent/src/proc.ts`): never through a shell, timed out and killed after `timeout`.
async fn run_timeout(bin: impl AsRef<Path>, args: &[&str], budget: Duration) -> Option<RunOutput> {
    let mut cmd = crate::spawn::tokio_command(bin.as_ref());
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd.spawn().ok()?;
    let output = timeout(budget, child.wait_with_output()).await.ok()?.ok()?;
    Some(RunOutput {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

async fn run(bin: impl AsRef<Path>, args: &[&str]) -> Option<RunOutput> {
    run_timeout(bin, args, CHECK_TIMEOUT).await
}

async fn run_opt(bin: Option<&Path>, args: &[&str]) -> Option<RunOutput> {
    match bin {
        Some(bin) => run(bin, args).await,
        None => None,
    }
}

fn git_check(r: Option<&RunOutput>) -> SetupCheck {
    match r {
        Some(r) if r.code == Some(0) => {
            let line = first_line(&r.stdout);
            SetupCheck::pass(if line.is_empty() { "git".to_string() } else { line })
        }
        _ => SetupCheck::fail("git isn't installed", fixes::GIT),
    }
}

fn gh_installed_check(r: Option<&RunOutput>) -> SetupCheck {
    match r {
        Some(r) if r.code == Some(0) => {
            let line = first_line(&r.stdout);
            SetupCheck::pass(if line.is_empty() {
                "The GitHub CLI".to_string()
            } else {
                line
            })
        }
        _ => SetupCheck::fail("The GitHub CLI isn't installed", fixes::GH_MISSING),
    }
}

/// What `gh` said of the limit, both streams.
fn said(r: &RunOutput) -> String {
    format!("{}\n{}", r.stderr, r.stdout)
}

/// `gh auth status` asks GitHub, so a used-up API limit fails it though the token is fine. `reset` is when the limit
/// resets, from `gh api rate_limit`, when the output has no header saying.
fn gh_check(auth: Option<&RunOutput>, reset: Option<u64>) -> SetupCheck {
    match auth {
        None => SetupCheck::fail("The GitHub CLI isn't installed", fixes::GH_MISSING),
        Some(r) if r.code == Some(0) => SetupCheck::pass("gh is signed in"),
        Some(r) if crate::gh_limit::is_limited(&said(r)) => {
            let reset = crate::gh_limit::reset_in(&said(r), crate::gh_limit::now()).or(reset);
            SetupCheck::fail(crate::gh_limit::message(reset), fixes::GH_LIMITED)
        }
        Some(_) => SetupCheck::fail("gh isn't signed in", fixes::GH),
    }
}

static VERSION_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+\.\d+\.\d+").unwrap());

fn claude_check(r: Option<&RunOutput>) -> SetupCheck {
    match r {
        Some(r) if r.code == Some(0) => {
            let line = first_line(&r.stdout);
            let detail = match VERSION_RE.find(&line) {
                Some(m) => format!("Claude Code {}", m.as_str()),
                None => "Claude Code".to_string(),
            };
            SetupCheck::pass(detail)
        }
        _ => SetupCheck::fail("Claude Code isn't installed", fixes::CLAUDE),
    }
}

static NOT_SIGNED_IN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)not (logged|signed) in|please (log|sign) in").unwrap());
static UNKNOWN_USAGE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)unknown|usage").unwrap());

fn claude_signed_in_check(installed: bool, r: Option<&RunOutput>, api_key: bool) -> SetupCheck {
    if api_key {
        return SetupCheck::pass("Claude Code uses ANTHROPIC_API_KEY");
    }
    if !installed {
        return SetupCheck::unknown("Checked once Claude Code is installed", None);
    }
    let Some(r) = r else {
        return SetupCheck::unknown(
            "Couldn't tell whether Claude Code is signed in; the trial change will show it",
            Some(fixes::CLAUDE_SIGNED_IN),
        );
    };
    let out = format!("{}\n{}", r.stdout, r.stderr);
    let logged_in = serde_json::from_str::<Value>(&r.stdout)
        .ok()
        .and_then(|v| v.get("loggedIn").and_then(Value::as_bool));
    if logged_in == Some(false) || NOT_SIGNED_IN_RE.is_match(&out) {
        return SetupCheck::fail("Claude Code isn't signed in", fixes::CLAUDE_SIGNED_IN);
    }
    if r.code == Some(0) && (logged_in == Some(true) || (logged_in.is_none() && !UNKNOWN_USAGE_RE.is_match(&out))) {
        return SetupCheck::pass("Claude Code is signed in");
    }
    SetupCheck::unknown(
        "Couldn't tell whether Claude Code is signed in; the trial change will show it",
        Some(fixes::CLAUDE_SIGNED_IN),
    )
}

/// `cursorCheck(probe)`: `installed` stands in for the TypeScript probe's own `--version` call.
fn cursor_check(installed: bool, status: Option<&RunOutput>) -> SetupCheck {
    if !installed {
        return SetupCheck::fail("Cursor's agent isn't installed", fixes::CURSOR_MISSING);
    }
    match status {
        Some(r) if r.code == Some(0) => {
            let line = first_line(&r.stdout);
            let detail = if line.is_empty() { "Signed in".to_string() } else { line };
            let detail = detail.strip_prefix('✓').map(str::trim_start).unwrap_or(&detail);
            SetupCheck::pass(format!("Cursor's agent: {detail}"))
        }
        _ => SetupCheck::fail("Cursor's agent isn't signed in", fixes::CURSOR),
    }
}

/// pi's probe (engines/09-setup.md section 9.1): not installed, a `--version` that failed (its
/// stderr's first line), or a pass naming the first line of `--version`. pi has no sign-in check.
fn pi_check(version: Option<&RunOutput>) -> SetupCheck {
    version_check("pi", version, fixes::PI)
}

/// Codex's probe: pi's three states, then `codex login status` after a good `--version`.
fn codex_check(version: Option<&RunOutput>, login: Option<&RunOutput>) -> SetupCheck {
    let check = version_check("Codex", version, fixes::CODEX);
    if check.ok == Some(true) && !matches!(login, Some(r) if r.code == Some(0)) {
        return SetupCheck::fail("Codex isn't signed in", fixes::CODEX_SIGNED_IN);
    }
    check
}

/// OpenCode's probe: pi's three states. Its providers are its own, so there is no sign-in check
/// (engines/15-the-opencode-engine.md).
fn opencode_check(version: Option<&RunOutput>) -> SetupCheck {
    version_check("OpenCode", version, fixes::OPENCODE)
}

/// smart-coder's probe: it has no `--version`, so `help` answering passes, as "installed"
/// (engines/16-the-smart-coder-engine.md).
fn smart_coder_check(help: Option<&RunOutput>) -> SetupCheck {
    let check = version_check("smart-coder", help, fixes::SMART_CODER);
    if check.ok == Some(true) {
        return SetupCheck::pass("installed");
    }
    check
}

/// `opencode models`: one `provider/model` per line. Anything else on a line (a log line, a blank) is skipped.
pub fn parse_opencode_models(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains(char::is_whitespace) && l.contains('/'))
        .map(String::from)
        .collect()
}

/// `pi --list-models`: a table whose header starts `provider  model`, then one row per model; each row's first two
/// columns make `provider/model`. Nothing before the header counts, and no header means no models.
pub fn parse_pi_models(out: &str) -> Vec<String> {
    let mut lines = out.lines();
    let header = lines.by_ref().find(|l| {
        let mut cols = l.split_whitespace();
        cols.next() == Some("provider") && cols.next() == Some("model")
    });
    if header.is_none() {
        return Vec::new();
    }
    lines
        .filter_map(|l| {
            let mut cols = l.split_whitespace();
            Some(format!("{}/{}", cols.next()?, cols.next()?))
        })
        .collect()
}

/// An engine's own model list: `parse` of what `args` printed, run only when its check passed. Empty on a failure.
async fn models_of(
    bin: &Path,
    check: Option<&SetupCheck>,
    args: &[&str],
    parse: fn(&str) -> Vec<String>,
) -> Vec<String> {
    if !check.is_some_and(|c| c.ok == Some(true)) {
        return Vec::new();
    }
    match run(bin, args).await {
        Some(r) if r.code == Some(0) => parse(&r.stdout),
        _ => Vec::new(),
    }
}

fn version_check(name: &str, r: Option<&RunOutput>, fix: &str) -> SetupCheck {
    let Some(r) = r else {
        return SetupCheck::fail(format!("{name} isn't installed"), fix);
    };
    if r.code != Some(0) {
        return SetupCheck::fail(first_line(&r.stderr), fix);
    }
    let line = first_line(&r.stdout);
    SetupCheck::pass(if line.is_empty() { name.to_string() } else { line })
}

const ROKIT_MISSING: &str = "Rokit isn't installed";
const ROKIT_FIX: &str = "Install it from github.com/rojo-rbx/rokit.";

/// The Rokit line (roblox-projects.md 4.6): "Rokit 1.x" when `--version` answers, the missing
/// line when it doesn't. Shown by `setup_check_lines` only when `Some`.
fn rokit_check(version: Option<&RunOutput>) -> SetupCheck {
    match version {
        Some(r) if r.code == Some(0) => {
            let line = first_line(&r.stdout);
            SetupCheck::pass(match VERSION_RE.find(&line) {
                Some(m) => format!("Rokit {}", m.as_str()),
                None => "Rokit".to_string(),
            })
        }
        _ => SetupCheck::fail(ROKIT_MISSING, ROKIT_FIX),
    }
}

/// The `rokit` binary to probe: on `PATH`, or in `~/.rokit/bin` (roblox-projects.md 4.6).
fn rokit_bin(env: &Env, path_dirs: &[std::path::PathBuf]) -> std::path::PathBuf {
    let name = if cfg!(windows) { "rokit.exe" } else { "rokit" };
    for dir in std::iter::once(crate::roblox::rokit_bin_dir(env).unwrap_or_default()).chain(path_dirs.iter().cloned()) {
        if dir.join(name).is_file() {
            return dir.join(name);
        }
    }
    std::path::PathBuf::from(name)
}

/// The Rokit line when found, or when missing and a Roblox checkout is under the data folder's
/// projects; `None` otherwise (roblox-projects.md 4.6).
fn rokit_line(env: &Env, version: Option<&RunOutput>) -> Option<SetupCheck> {
    let found = matches!(version, Some(r) if r.code == Some(0));
    if !found && !crate::roblox::any_roblox_checkout(&crate::paths::data_dir(env, None).join("projects")) {
        return None;
    }
    Some(rokit_check(version))
}

/// `runSetupChecks()`: runs every probe, never through a shell, the git/`gh`/engine probes
/// concurrently the same way the TypeScript agent does so a missing binary's 20s timeout doesn't
/// stack with the others.
pub async fn run_setup_checks(env: &Env) -> SetupChecks {
    let claude_bin = resolve_claude_on_path(env).ok();
    let cursor_bin = resolve_cursor_on_path(env);
    let api_key = env.get("ANTHROPIC_API_KEY").is_some();

    let pi_bin = resolve_pi_on_path(env);
    let codex_bin = resolve_codex_on_path(env);
    let opencode_bin = resolve_opencode_on_path(env);
    let smart_coder_bin = resolve_smart_coder_on_path(env);

    let rokit_bin = rokit_bin(env, &crate::env_path::path_dirs(env));
    let (git, gh_version, gh_auth, claude_version, cursor_version, pi_version, codex_version, rokit_version) = tokio::join!(
        run("git", &["--version"]),
        run("gh", &["--version"]),
        run("gh", &["auth", "status"]),
        run_opt(claude_bin.as_deref(), &["--version"]),
        run(&cursor_bin, &["--version"]),
        run(&pi_bin, &["--version"]),
        run(&codex_bin, &["--version"]),
        run(&rokit_bin, &["--version"]),
    );
    let dirs = crate::env_path::path_dirs(env);
    let (opencode_version, smart_coder_help) = tokio::join!(
        async {
            if opencode_found(env, cfg!(windows), &dirs, home(env)) {
                Some(run(&opencode_bin, &["--version"]).await)
            } else {
                None
            }
        },
        async {
            if smart_coder_found(env, cfg!(windows), &dirs) {
                Some(run(&smart_coder_bin, &["help"]).await)
            } else {
                None
            }
        },
    );
    let gh_reset = match &gh_auth {
        Some(r) if r.code != Some(0) && crate::gh_limit::is_limited(&said(r)) => {
            crate::gh_limit::ask_reset(Path::new("gh")).await
        }
        _ => None,
    };
    let git = git_check(git.as_ref());
    let claude = claude_check(claude_version.as_ref());
    let claude_ok = claude.ok == Some(true);
    let cursor_installed = matches!(&cursor_version, Some(r) if r.code == Some(0));

    let codex_ok = matches!(&codex_version, Some(r) if r.code == Some(0));
    let (claude_auth, cursor_status, codex_login) = tokio::join!(
        async {
            if claude_ok && !api_key {
                run_opt(claude_bin.as_deref(), &["auth", "status"]).await
            } else {
                None
            }
        },
        async {
            if cursor_installed {
                run(&cursor_bin, &["status"]).await
            } else {
                None
            }
        },
        async {
            if codex_ok {
                run(&codex_bin, &["login", "status"]).await
            } else {
                None
            }
        },
    );
    let (pi, codex) = (
        pi_found(env, cfg!(windows), &dirs).then(|| pi_check(pi_version.as_ref())),
        codex_found(env, cfg!(windows), &dirs).then(|| codex_check(codex_version.as_ref(), codex_login.as_ref())),
    );

    let opencode = opencode_version.map(|r| opencode_check(r.as_ref()));
    let (opencode_models, pi_models) = tokio::join!(
        models_of(&opencode_bin, opencode.as_ref(), &["models"], parse_opencode_models),
        models_of(&pi_bin, pi.as_ref(), &["--list-models"], parse_pi_models),
    );
    let models = [
        (crate::engines::EngineId::OpenCode, opencode_models),
        (crate::engines::EngineId::Pi, pi_models),
    ]
    .into_iter()
    .filter(|(_, m)| !m.is_empty())
    .collect();

    SetupChecks {
        git,
        gh_installed: gh_installed_check(gh_version.as_ref()),
        gh: gh_check(gh_auth.as_ref(), gh_reset),
        claude,
        claude_signed_in: claude_signed_in_check(claude_ok, claude_auth.as_ref(), api_key),
        cursor: cursor_check(cursor_installed, cursor_status.as_ref()),
        pi,
        codex,
        opencode,
        smart_coder: smart_coder_help.map(|r| smart_coder_check(r.as_ref())),
        rokit: rokit_line(env, rokit_version.as_ref()),
        docker: None,
        models,
    }
}

/// Only Claude Code's sign-in, for the setup wizard (docs/specs/setup-wizard.md section 3.4): installed, then
/// `ANTHROPIC_API_KEY` in this process's environment as it is now (a key saved on the page is put there), else
/// `claude auth status`, which counts a `CLAUDE_CODE_OAUTH_TOKEN` in the environment as signed in.
pub async fn claude_sign_in_check(env: &Env) -> SetupCheck {
    let Some(bin) = resolve_claude_on_path(env).ok() else {
        return SetupCheck::fail("Claude Code isn't installed", fixes::CLAUDE);
    };
    let version = run(&bin, &["--version"]).await;
    if !matches!(&version, Some(r) if r.code == Some(0)) {
        return SetupCheck::fail("Claude Code isn't installed", fixes::CLAUDE);
    }
    let api_key = std::env::var("ANTHROPIC_API_KEY").is_ok_and(|k| !crate::text::is_blank(&k));
    let auth = if api_key {
        None
    } else {
        run(&bin, &["auth", "status"]).await
    };
    claude_signed_in_check(true, auth.as_ref(), api_key)
}

/// The Docker line (agent-ci.md section 3.6): `docker version` answers and, given the project's image, it runs.
pub async fn docker_check(program: impl AsRef<std::ffi::OsStr>, in_image: bool, image: Option<&str>) -> SetupCheck {
    use crate::docker_probe::{DockerState, probe, probe_image};
    let program = program.as_ref();
    let mut state = probe(program, in_image).await;
    if let (DockerState::Ok, Some(image)) = (&state, image) {
        state = probe_image(program, image).await;
    }
    match state {
        DockerState::Missing(_) if in_image => SetupCheck {
            ok: None,
            detail: "CI runner: runs separately (docker/ci), not beside this agent".into(),
            fix: None,
            info: true,
        },
        DockerState::Ok => SetupCheck::pass("Docker is running"),
        DockerState::Missing(why) | DockerState::Stopped(why) => SetupCheck::fail(why, fixes::DOCKER),
    }
}

fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_lowercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// `claudeReady` in `shared/setupCheckText.ts`: installed, and not known to be signed out.
pub fn claude_ready(c: &SetupChecks) -> bool {
    c.claude.ok == Some(true) && c.claude_signed_in.ok != Some(false)
}

/// `engineReady`: Claude Code ready, or Cursor's agent signed in.
pub fn engine_ready(c: &SetupChecks) -> bool {
    claude_ready(c) || c.cursor.ok == Some(true)
}

/// `showCursor`: only shown once Claude Code isn't the ready default.
pub fn show_cursor(c: &SetupChecks) -> bool {
    !claude_ready(c)
}

/// `setupChecksPass`: git, a signed-in `gh` and a ready engine. Couldn't-tell isn't a failure.
pub fn setup_checks_pass(c: &SetupChecks) -> bool {
    c.git.ok == Some(true) && c.gh.ok == Some(true) && engine_ready(c)
}

/// `setupCheckLine`: "✓ detail", "✗ detail: fix" (the fix's first letter lowered), "? detail".
pub fn setup_check_line(check: &SetupCheck) -> String {
    match check.ok {
        None if check.info => format!("– {}", check.detail),
        Some(true) => format!("✓ {}", check.detail),
        None => format!("? {}", check.detail),
        Some(false) => match &check.fix {
            Some(fix) => format!("✗ {}: {}", check.detail, lower_first(fix)),
            None => format!("✗ {}", check.detail),
        },
    }
}

/// `setupCheckLines`: git, gh, Claude Code, Claude Code's sign-in, Cursor only when shown, pi, Codex, OpenCode and
/// smart-coder only when found, and Docker only with the `agent-ci` flag On.
/// `ghInstalled` is a separate check, not one of these lines.
pub fn setup_check_lines(c: &SetupChecks) -> Vec<String> {
    let mut shown = vec![&c.git, &c.gh, &c.claude, &c.claude_signed_in];
    if show_cursor(c) {
        shown.push(&c.cursor);
    }
    let mut lines: Vec<String> = shown.into_iter().map(setup_check_line).collect();
    for (name, check) in [
        ("pi", &c.pi),
        ("Codex", &c.codex),
        ("OpenCode", &c.opencode),
        ("smart-coder", &c.smart_coder),
    ] {
        let Some(check) = check else { continue };
        lines.push(match check.ok {
            // A pass names the engine before its version, as Cursor's does; the check keeps the raw version.
            Some(true) => format!("✓ {name}: {}", check.detail),
            _ => setup_check_line(check),
        });
    }
    lines.extend(c.docker.as_ref().map(setup_check_line));
    lines.extend(c.rokit.as_ref().map(setup_check_line));
    lines
}

/// `setupCheckReport`: "Setup check:" followed by each line, indented.
pub fn setup_check_report(c: &SetupChecks) -> String {
    let mut lines = vec!["Setup check:".to_string()];
    lines.extend(setup_check_lines(c).into_iter().map(|l| format!("  {l}")));
    lines.join("\n")
}

#[cfg(test)]
mod tests;
