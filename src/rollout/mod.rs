//! Rollout on the server (docs/specs/rollout-on-server.md): the store's machine decides every step of a release;
//! this computer reports what only git can say, polls, and runs exactly the one instruction it is given
//! (`promote`, `traffic <percent>` or `health`) with no model session. Nothing is kept across a restart, and a
//! store that can't be reached means nothing runs (fail closed).
pub mod deps;
mod live;
pub mod report;
mod runner;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::config::ProjectConfig;
pub use deps::{Cmd, Deps, Live};
pub use live::{SpawnArgs, spawn_all};
pub use runner::Runners;

/// How long to wait when the store says nothing about it, and after the first failed poll.
pub(crate) const WAIT: Duration = Duration::from_secs(5);
/// The longest wait after failed polls: it doubles with each one in a row, from [`WAIT`] up to this.
pub(crate) const RETRY_MAX: Duration = Duration::from_secs(5 * 60);
/// How long an instruction's command may run when it names no (good) `timeoutMs`.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// `health` is never run more often than this, whatever the store asks (it guards Cloudflare's API).
pub const HEALTH_MIN: Duration = Duration::from_secs(10);
/// A command running longer than this has its runner beat.
const BEAT_AFTER: Duration = Duration::from_secs(10);
const BEAT_EVERY: Duration = Duration::from_secs(15);
/// How often the report is made again (it is sent only when it changed).
const REPORT_EVERY: Duration = Duration::from_secs(60);
const HEALTH_LINE_MAX: usize = 2048;
const WHY_MAX: usize = 300;

/// The project's staging and production branches when it rolls out through the store: both rollout commands are
/// set, and there is a branch to release from. A saved `site` flag is not read.
pub fn uses_store(cfg: &ProjectConfig) -> Result<(String, Option<String>), &'static str> {
    let rollout = cfg.deploy.production.as_ref().and_then(|p| p.rollout.as_ref());
    let set = |c: &Option<String>| c.as_deref().is_some_and(|c| !crate::text::is_blank(c));
    if !rollout.is_some_and(|r| set(&r.traffic) && set(&r.health)) {
        return Err("no rollout: its settings don't have both a traffic and a health command");
    }
    let branch =
        |t: &Option<crate::config::DeployTarget>| t.as_ref().map(|t| t.branch.clone()).filter(|b| !b.is_empty());
    let staging = branch(&cfg.deploy.staging);
    match branch(&cfg.deploy.production) {
        Some(production) => Ok((production, staging)),
        None => Err("no rollout: the project has no production branch"),
    }
}

/// What the store's poll answers.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Answer {
    held: Option<bool>,
    epoch: Option<Value>,
    #[serde(rename = "do")]
    instruction: Option<Instruction>,
    idle: Option<Value>,
    why: Option<String>,
    after_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Instruction {
    id: Value,
    command: String,
    #[serde(default)]
    sha: Value,
    percent: Option<Value>,
    timeout_ms: Option<Value>,
    /// A person's Deploy to production on the website: whoever pressed it, who must be an admin of the repo.
    #[serde(default)]
    by: Option<Value>,
}

impl Instruction {
    fn timeout(&self) -> Duration {
        match self.timeout_ms.as_ref().and_then(Value::as_u64) {
            Some(ms) if ms > 0 => Duration::from_millis(ms),
            _ => DEFAULT_TIMEOUT,
        }
    }
}

fn is_sha(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The last non-empty line of `text`, cut to its last `max` characters.
fn last_line(text: &str, max: usize) -> Option<String> {
    let line = crate::text::last_line(text)?;
    let skip = line.chars().count().saturating_sub(max);
    Some(line.chars().skip(skip).collect())
}

fn result(id: &Value, ok: bool, why: Option<String>, line: Option<String>) -> Value {
    let mut r = json!({ "id": id, "ok": ok });
    if let Some(why) = why {
        r["why"] = json!(why);
    }
    if let Some(line) = line {
        r["line"] = json!(line);
    }
    r
}

fn failed(id: &Value, why: &str) -> Value {
    result(id, false, Some(why.to_string()), None)
}

/// As [`failed`], tagged `fault: "runner"`: this computer's own side broke, not the site
/// (docs/specs/rollout-on-server.md section 2, 2027-01-01). The store reads the tag to release this computer's
/// lease to another one instead of counting the result toward its "couldn't be read N times" stop.
fn failed_runner(id: &Value, why: &str) -> Value {
    let mut r = failed(id, why);
    r["fault"] = json!("runner");
    r
}

/// Whether `out`, a failed traffic or health command's combined output, shows this computer's own side, not the
/// site's: either the shell or Node crashed before the command could ever reach the site (a missing program or
/// module), or it reached Cloudflare and was refused over this computer's own credentials (a bad or missing
/// `CLOUDFLARE_API_TOKEN`), rather than the site genuinely answering unhealthy or refusing. Conservative on purpose:
/// anything not matched here still stops the rollout as a genuine failure, as it always did (the gate in `live.rs`
/// is the first line of defense; this is the second, for a failure that slips past it, e.g. a shell that reports a
/// missing program as a plain nonzero exit rather than a spawn error `deps::Live::run` can catch itself).
fn crashed_before_asking(out: &str) -> bool {
    const SIGNS: &[&str] = &[
        "is not recognized as an internal or external command", // cmd.exe: the program isn't installed
        "command not found",                                    // a POSIX shell: the same
        "MODULE_NOT_FOUND",                                     // Node couldn't resolve a required module
        "Cannot find module",                                   // tsx's/ts-node's own wording for the same
    ];
    // Cloudflare answering about this computer's own credentials, not the site: Retaskable.com's own
    // `cloud/scripts/rollout.ts` prints exactly `Cloudflare answered <status>: <message>` when Cloudflare's API
    // itself refuses the call (401 the token is rejected, 403 it lacks the permission), and a missing token never
    // reaches Cloudflare at all (`Set CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_API_TOKEN in this machine's
    // environment.`). `Authentication error` (Cloudflare code 10000) and `Invalid API Token`/`Invalid access token`
    // (9106/9109) are Cloudflare's own message text for the same; wrangler's preflight for a command set up to call
    // it directly prints `You are not authenticated` instead, or, where nobody can log in and no token is set, asks
    // to `set a CLOUDFLARE_API_TOKEN environment variable`. None of these can be a genuinely unhealthy site: a
    // real outage shows up as error counts in the health JSON or a `5xx`/timeout, never as this computer's request
    // to Cloudflare's management API being refused.
    const CLOUDFLARE_CREDENTIAL_SIGNS: &[&str] = &[
        "Cloudflare answered 401",
        "Cloudflare answered 403",
        "Authentication error",
        "Invalid API Token",
        "Invalid access token",
        "not authenticated",
        "set a CLOUDFLARE_API_TOKEN environment variable",
    ];
    // A bare `Unauthorized` or a bare `CLOUDFLARE_API_TOKEN` is not enough: the site's own health answer can say
    // `401 Unauthorized`, and any output can name the variable. So a missing token is matched by the words that ask
    // for it (wrangler's above, `rollout.ts`'s `Set CLOUDFLARE_ACCOUNT_ID and ...` below), not the name alone.
    SIGNS.iter().any(|s| out.contains(s))
        || CLOUDFLARE_CREDENTIAL_SIGNS.iter().any(|s| out.contains(s))
        || out.contains("Set CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_API_TOKEN")
        || (out.contains("spawn") && out.contains("ENOENT"))
}

/// What an instruction runs: the project's own command, or the promote.
enum Job {
    Command(String, Duration),
    /// The commit and, for the website's own, who pressed it.
    Promote(String, Option<String>),
}

/// One project's rollout loop.
pub struct Rollout<D: Deps> {
    deps: D,
    traffic: Option<String>,
    health: Option<String>,
    production: String,
    staging: Option<String>,
    /// The last result, sent on every poll until the store moves on: `(instruction id, result)`.
    kept: Option<(Value, Value)>,
    epoch: Option<Value>,
    last_health: Option<Instant>,
    last_report: Option<Instant>,
    sent_report: Option<Value>,
    logged: HashMap<&'static str, String>,
    sink: Box<dyn Fn(&str) + Send + Sync>,
    /// Whether the store's last answer made this computer the project's runner, for the CI watcher.
    runner: Option<Arc<AtomicBool>>,
    /// Polls that failed in a row (the store unreachable or answering 5xx).
    failures: u32,
}

impl<D: Deps> Rollout<D> {
    pub fn new(mut deps: D, cfg: &ProjectConfig, sink: Box<dyn Fn(&str) + Send + Sync>) -> Result<Self, &'static str> {
        let (production, staging) = uses_store(cfg)?;
        // The report reads the deploy settings it starts with, the store's included (not config.json's alone).
        deps.retarget(&cfg.deploy);
        let rollout = cfg
            .deploy
            .production
            .as_ref()
            .and_then(|p| p.rollout.clone())
            .unwrap_or_default();
        Ok(Self {
            deps,
            traffic: rollout.traffic,
            health: rollout.health,
            production,
            staging,
            kept: None,
            epoch: None,
            last_health: None,
            last_report: None,
            sent_report: None,
            logged: HashMap::new(),
            sink,
            runner: None,
            failures: 0,
        })
    }

    /// Keeps `flag` as whether this computer is the project's runner, as the store's last poll answer said.
    pub fn with_runner(mut self, flag: Arc<AtomicBool>) -> Self {
        self.runner = Some(flag);
        self
    }

    fn set_runner(&self, on: bool) {
        if let Some(flag) = &self.runner {
            flag.store(on, Ordering::SeqCst);
        }
    }

    /// Takes the commands as they are allowed now.
    pub fn apply(&mut self, cfg: &ProjectConfig) {
        let rollout = cfg
            .deploy
            .production
            .as_ref()
            .and_then(|p| p.rollout.clone())
            .unwrap_or_default();
        self.traffic = rollout.traffic;
        self.health = rollout.health;
        self.deps.retarget(&cfg.deploy);
        if let Ok((production, staging)) = uses_store(cfg) {
            self.production = production;
            self.staging = staging;
        }
    }

    /// Says `line` unless `key`'s last line was the same.
    fn log(&mut self, key: &'static str, line: String) {
        if self.logged.get(key) != Some(&line) {
            (self.sink)(&line);
            self.logged.insert(key, line);
        }
    }

    /// A new fetch moved main: the next round sends the report at once, not when its minute is up.
    pub fn report_soon(&mut self) {
        self.last_report = None;
    }

    /// One round: the report when it is due, then one poll and what it asks. Returns how long to wait.
    pub async fn cycle(&mut self) -> Duration {
        if self.last_report.is_none_or(|at| at.elapsed() >= REPORT_EVERY) {
            self.last_report = Some(Instant::now());
            self.report().await;
        }
        self.step().await
    }

    async fn report(&mut self) {
        let built = match self.deps.fetch().await {
            Ok(()) => report::build(&self.deps, &self.production, self.staging.as_deref()).await,
            Err(e) => Err(e),
        };
        let report = match built {
            Ok(r) => r,
            Err(e) => return self.log("report", format!("nothing reported: {e}")),
        };
        if self.sent_report.as_ref() == Some(&report) {
            return;
        }
        match self.deps.report(report.clone()).await {
            Ok(()) => {
                self.log("report", report::summary(&report));
                self.sent_report = Some(report);
            }
            Err(e) => self.log("report", format!("nothing reported: {e}")),
        }
    }

    /// One poll, and the instruction it brings, if any.
    pub async fn step(&mut self) -> Duration {
        let kept = self.kept.as_ref().map(|(_, r)| r.clone());
        let answer = match self.deps.poll(kept).await.map(serde_json::from_value::<Answer>) {
            Ok(Ok(a)) => a,
            Ok(Err(e)) => return self.poll_error(&format!("couldn't read the answer: {e}")),
            Err(e) => return self.poll_error(&e),
        };
        self.failures = 0;
        if answer.epoch.is_some() {
            self.epoch = answer.epoch.clone();
        }
        // An idle answer to another computer carries no epoch: only the runner's answers do.
        self.set_runner(answer.held != Some(false) && answer.epoch.is_some());
        let after = |a: &Answer| a.after_ms.filter(|&ms| ms > 0).map_or(WAIT, Duration::from_millis);
        if answer.held == Some(false) {
            self.kept = None;
            self.log("poll", "another computer runs the rollout".into());
            return WAIT;
        }
        let Some(instruction) = answer.instruction.clone() else {
            let why = answer
                .why
                .clone()
                .or_else(|| answer.idle.as_ref().and_then(|v| v.as_str().map(String::from)));
            self.log("poll", format!("idle: {}", why.unwrap_or_default()));
            return after(&answer);
        };
        if self.kept.as_ref().is_some_and(|(id, _)| *id == instruction.id) {
            return after(&answer);
        }
        let sha = instruction.sha.as_str().unwrap_or_default();
        // Characters, not bytes: the server sends the sha and a byte slice would panic mid-character.
        let sha9: String = crate::text::truncate(sha, 9);
        let told = match instruction
            .percent
            .as_ref()
            .filter(|_| instruction.command == "traffic")
        {
            Some(p) => format!("told to traffic {p} {sha9}"),
            None => format!("told to {} {sha9}", instruction.command),
        };
        self.log("poll", told);
        self.act(&instruction).await
    }

    /// A poll that failed: tried again after 5 seconds, then 10, 20 and so on up to 5 minutes, back to 5 once the store answers
    /// (rollout-on-server.md). Said on the first failure, the third and every 20th, with the count and the wait, not every time.
    fn poll_error(&mut self, e: &str) -> Duration {
        self.failures += 1;
        let wait = WAIT
            .saturating_mul(1u32.checked_shl(self.failures - 1).unwrap_or(u32::MAX))
            .min(RETRY_MAX);
        if matches!(self.failures, 1 | 3) || self.failures.is_multiple_of(20) {
            (self.sink)(&format!(
                "poll error: {e} ({} in a row, trying again in {}s)",
                self.failures,
                wait.as_secs()
            ));
        }
        wait
    }

    /// Runs one instruction and keeps its result; says how long to wait before the next poll.
    async fn act(&mut self, i: &Instruction) -> Duration {
        let name = i.command.as_str();
        let command = match name {
            _ if !is_sha(&i.sha) => return self.finish(i, failed(&i.id, "that isn't a commit")),
            "traffic" => {
                let percent = i.percent.as_ref().and_then(Value::as_u64).filter(|p| *p <= 100);
                match (self.traffic.as_deref(), percent) {
                    (Some(t), Some(p)) => format!("{t} {p}"),
                    _ => return self.finish(i, failed(&i.id, "no traffic command, or a bad percent")),
                }
            }
            "health" => {
                if let Some(wait) = self
                    .last_health
                    .and_then(|at| HEALTH_MIN.checked_sub(at.elapsed()).filter(|w| !w.is_zero()))
                {
                    self.log(
                        "health",
                        format!("health asked again too soon, waits {}s", wait.as_secs() + 1),
                    );
                    return wait;
                }
                match self.health.clone() {
                    Some(h) => h,
                    None => return self.finish(i, failed(&i.id, "no health command")),
                }
            }
            // Production only: the merge is the release and its build is uploaded already.
            "promote" if self.staging.is_none() => return self.finish(i, result(&i.id, true, None, None)),
            "promote" => String::new(),
            other => return self.finish(i, failed(&i.id, &format!("unknown instruction {other}"))),
        };
        if name == "health" {
            self.last_health = Some(Instant::now());
        }
        let by = i.by.as_ref().and_then(Value::as_str).filter(|b| !b.is_empty());
        let job = match name {
            "promote" => Job::Promote(i.sha.as_str().unwrap_or_default().to_string(), by.map(String::from)),
            _ => Job::Command(command, i.timeout()),
        };
        let Some(out) = self.run_beating(job).await else {
            return WAIT;
        };
        let r = if name == "promote" {
            // The refusal's own words, whole (`cut(errorMessage(err), 300)`), not the last line of them.
            match out.code {
                0 => result(&i.id, true, None, None),
                _ => failed(&i.id, &crate::text::truncate(out.out.trim(), WHY_MAX)),
            }
        } else if out.timed_out {
            failed(&i.id, "timed out")
        } else if out.code == 0 {
            let line = (name == "health")
                .then(|| last_line(&out.out, HEALTH_LINE_MAX))
                .flatten();
            result(&i.id, true, None, line)
        } else {
            let why = last_line(&out.out, WHY_MAX).unwrap_or_else(|| format!("exit {}", out.code));
            if out.runner_fault.is_some() || crashed_before_asking(&out.out) {
                failed_runner(&i.id, &why)
            } else {
                failed(&i.id, &why)
            }
        };
        self.finish(i, r)
    }

    /// Keeps and logs a result; the next poll goes out at once.
    fn finish(&mut self, i: &Instruction, r: Value) -> Duration {
        let sha = i.sha.as_str().unwrap_or_default();
        let what = format!("{} {}", i.command, crate::text::truncate(sha, 9));
        let line = match (r["ok"] == true, r["why"].as_str()) {
            (true, _) => format!("{what}: ok"),
            (false, why) => format!("{what}: failed, {}", why.unwrap_or_default()),
        };
        self.log("result", line);
        self.kept = Some((i.id.clone(), r));
        Duration::ZERO
    }

    /// Runs the command; while it takes longer than 10 seconds beats every 15. `None` when a beat said this
    /// computer no longer runs the rollout: the result is dropped.
    async fn run_beating(&mut self, job: Job) -> Option<Cmd> {
        let epoch = self.epoch.clone().unwrap_or(Value::Null);
        let out = {
            let run = async {
                match job {
                    Job::Command(command, timeout) => match self.deps.install_deps().await {
                        Ok(()) => self.deps.run(command, timeout).await,
                        // The install's own failure is this computer's, not the site's: plain words, the command
                        // never starts.
                        Err(why) => Cmd::runner_failed(why),
                    },
                    // A promote that stopped is code 1 with its words; the push itself is never cut by this, and it
                    // is never a runner fault (`act` never tags a promote).
                    Job::Promote(sha, by) => match self.deps.promote(sha, by).await {
                        Ok(()) => Cmd::default(),
                        Err(why) => Cmd::ran(1, why, false),
                    },
                }
            };
            tokio::pin!(run);
            let mut next = BEAT_AFTER;
            loop {
                tokio::select! {
                    out = &mut run => break Some(out),
                    _ = tokio::time::sleep(next) => {
                        next = BEAT_EVERY;
                        if let Ok(a) = self.deps.beat(epoch.clone()).await && a["held"] == false {
                            break None;
                        }
                    }
                }
            }
        };
        if out.is_none() {
            self.kept = None;
            self.set_runner(false);
            self.log("result", "no longer the runner, result dropped".into());
        }
        out
    }
}
