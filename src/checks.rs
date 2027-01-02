//! Stage 1: deterministic checks (docs/specs/agent/06.3-review.md, "Stage 1: deterministic
//! checks") — orchestrator code, never a model. First, an npm install if the lane needs one
//! (the same rule as the base checkout's, section 6.8); a failed install counts as a failed
//! blocking check named after the command, and the configured `checks` don't run. Otherwise
//! every `checks` command (section 10) runs in the lane, outside the sandbox (section 4.2), each
//! with its own timeout, keeping its exit code and the last ~200 lines of output. Alongside that,
//! `git diff --stat origin/<baseBranch>...HEAD`, the changed files, and whether the backlog file
//! is among them. [`StageOneResult::outcome`] is what `item_lifecycle::ItemRun::checks_finished`
//! (already ported) needs to decide whether the slice goes on to review or back to
//! `implementing`; wiring that decision into a real lane is the not-yet-built orchestrator loop's
//! job.
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::config::CheckConfig;
use crate::item_lifecycle::CheckOutcome;
use crate::lanes;
use crate::orchestrator::steps::CheckTime;
use crate::proc;
use crate::roblox;

/// How much of a check's output stage 1 keeps (06.3-review.md: "the last ~200 lines").
const TAIL_LINES: usize = 200;

/// What a Rokit install refused for an untrusted tool ends with (roblox-projects.md 4.4).
const UNTRUSTED: &str = "Run `rokit install` once in a terminal on this computer and say yes to the tools.";

/// One command's result: a configured `checks` entry, or the npm install itself when it fails
/// (counted as "a failed blocking check named after the command", section 06.3-review.md).
#[derive(Debug, Clone, PartialEq)]
pub struct CheckRun {
    pub name: String,
    pub command: String,
    pub blocking: bool,
    pub exit_code: i32,
    pub timed_out: bool,
    pub output_tail: String,
    /// The check also fails on the base branch's commit (the baseline): not this change's fault.
    pub preexisting: bool,
    /// How long the run took, in seconds.
    pub seconds: f64,
}

impl CheckRun {
    pub fn passed(&self) -> bool {
        self.exit_code == 0 && !self.timed_out
    }

    /// The program this check couldn't find on this computer (`cargo` for `sh: 1: cargo: not found`, exit 127; or
    /// `cmd`'s "'cargo' is not recognized as an internal or external command"), when that is why it failed. That is a
    /// fact about this computer, not about the code the check was run on.
    pub fn missing_program(&self) -> Option<String> {
        if self.passed() || self.timed_out {
            return None;
        }
        self.output_tail.lines().rev().find_map(|line| {
            let line = line.trim();
            if self.exit_code == 127 {
                let said = line
                    .strip_suffix(": command not found")
                    .or_else(|| line.strip_suffix(": not found"))?;
                let program = said.rsplit(": ").next().unwrap_or(said).trim();
                return (!program.is_empty()).then(|| program.to_string());
            }
            // Windows' shell: exit 1, the program named in quotes.
            let said = line.strip_suffix("is not recognized as an internal or external command,")?;
            let program = said.trim().trim_matches('\'');
            (self.exit_code == 1 && !program.is_empty()).then(|| program.to_string())
        })
    }

    /// Why this computer, rather than the code, failed this run, when it did: a missing program, a tool Rokit isn't
    /// trusted to run, or Roblox's type definitions that couldn't be fetched. Such a run holds the item.
    pub fn computer_fault(&self) -> Option<String> {
        if self.passed() {
            return None;
        }
        if let Some(program) = self.missing_program() {
            return Some(format!("`{program}` isn't installed here"));
        }
        [UNTRUSTED, roblox::definitions::NOT_FETCHED]
            .into_iter()
            .find(|said| self.output_tail.ends_with(said))
            .map(|said| said.trim_end_matches('.').to_string())
    }
}

/// Stage 1's full evidence for a lane at its current head.
#[derive(Debug, Clone, PartialEq)]
pub struct StageOneResult {
    /// In the order they ran: the install first if the lane needed one, then every configured
    /// check — empty if the install failed.
    pub checks: Vec<CheckRun>,
    pub diff_stat: String,
    pub changed_files: Vec<String>,
    pub backlog_changed: bool,
}

impl StageOneResult {
    /// Each check's name, whether it passed and its seconds, for a `step_end`.
    pub fn check_times(&self) -> Vec<CheckTime> {
        (self.checks.iter())
            .map(|c| CheckTime {
                name: c.name.clone(),
                ok: c.passed(),
                sec: c.seconds,
            })
            .collect()
    }

    /// The blocking checks that didn't pass, in the order they ran, except those that fail on main too and those
    /// that could not run on this computer ([`Self::unrunnable`]).
    pub fn blocking_failures(&self) -> Vec<&CheckRun> {
        self.checks
            .iter()
            .filter(|c| c.blocking && !c.passed() && !c.preexisting && c.computer_fault().is_none())
            .collect()
    }

    /// The blocking checks this computer can't run ([`CheckRun::computer_fault`]).
    pub fn unrunnable(&self) -> Vec<&CheckRun> {
        (self.checks.iter())
            .filter(|c| c.blocking && c.computer_fault().is_some())
            .collect()
    }

    /// `Failed` when any blocking check (or a failed install, which counts as one) didn't pass;
    /// a non-blocking failure is only evidence for the later review stages.
    pub fn outcome(&self) -> CheckOutcome {
        if self.blocking_failures().is_empty() {
            CheckOutcome::Passed
        } else {
            CheckOutcome::Failed
        }
    }
}

/// Runs stage 1 in `lane_dir`, already checked out at the slice's head.
pub fn run(lane_dir: &Path, base_branch: &str, checks: &[CheckConfig], backlog_path: &str) -> Result<StageOneResult> {
    run_with(
        lane_dir,
        base_branch,
        checks,
        backlog_path,
        proc::run_command_with_timeout,
    )
}

/// [`run`] with each command's process tree handed to `on_tree`, so a run's `stop` can cut it.
pub fn run_registered(
    lane_dir: &Path,
    base_branch: &str,
    checks: &[CheckConfig],
    backlog_path: &str,
    on_tree: &(dyn Fn(std::sync::Arc<crate::process_tree::ProcessTree>) + Sync),
) -> Result<StageOneResult> {
    run_with(lane_dir, base_branch, checks, backlog_path, |command, cwd, timeout| {
        proc::run_command_in_tree(command, cwd, timeout, on_tree)
    })
}

/// [`run`] with the command runner injected, so tests don't need a real `npm` or the configured
/// checks' real commands.
fn run_with(
    lane_dir: &Path,
    base_branch: &str,
    checks: &[CheckConfig],
    backlog_path: &str,
    runner: impl Fn(&str, &Path, Duration) -> Result<(i32, String, bool)>,
) -> Result<StageOneResult> {
    let runs = run_all(lane_dir, checks, &runner);
    finish(lane_dir, base_branch, backlog_path, runs)
}

/// The install when `dir` needs one, then every configured check. A failed install stops there,
/// as the only run. In a Roblox checkout the type definitions are put in place first and a failed
/// blocking check stops the rest. Also what the baseline runs on the base checkout.
pub(crate) fn run_all(
    dir: &Path,
    checks: &[CheckConfig],
    runner: &impl Fn(&str, &Path, Duration) -> Result<(i32, String, bool)>,
) -> Vec<CheckRun> {
    run_all_with(dir, checks, runner, &roblox::definitions::provide)
}

/// [`run_all`] with the Roblox definitions' provider injected, so tests fetch nothing.
fn run_all_with(
    dir: &Path,
    checks: &[CheckConfig],
    runner: &impl Fn(&str, &Path, Duration) -> Result<(i32, String, bool)>,
    definitions: &impl Fn(&Path) -> Result<()>,
) -> Vec<CheckRun> {
    let is_roblox = roblox::is_roblox(dir);
    if is_roblox {
        roblox::definitions::exclude_outputs(dir);
    }
    let mut runs = Vec::new();
    for command in proc::install_commands(dir) {
        let mut install = run_timed(dir, runner, command, command, true, proc::NPM_INSTALL_TIMEOUT);
        if !install.passed() {
            // An untrusted tool holds the item the same way, with the one-terminal fix
            // (roblox-projects.md 4.4).
            if command == "rokit install" && install.output_tail.to_lowercase().contains("trust") {
                install.output_tail = format!("{}\n{UNTRUSTED}", install.output_tail);
            }
            runs.push(install);
            return runs;
        }
        runs.push(install);
    }
    if is_roblox
        && !checks.is_empty()
        && let Err(e) = definitions(dir)
    {
        runs.push(CheckRun {
            name: "Roblox type definitions".into(),
            command: "fetch globalTypes.d.luau".into(),
            blocking: true,
            exit_code: 1,
            timed_out: false,
            output_tail: format!("{e:#}\n{}", roblox::definitions::NOT_FETCHED),
            preexisting: false,
            seconds: 0.0,
        });
        return runs;
    }
    for check in checks {
        let run = run_timed(
            dir,
            runner,
            &check.name,
            &check.command,
            check.blocking,
            Duration::from_secs(check.timeout_sec),
        );
        let stop = is_roblox && run.blocking && !run.passed();
        runs.push(run);
        if stop {
            break;
        }
    }
    runs
}

fn finish(lane_dir: &Path, base_branch: &str, backlog_path: &str, checks: Vec<CheckRun>) -> Result<StageOneResult> {
    let changed_files = changed_files(lane_dir, base_branch)?;
    let backlog_changed = changed_files.iter().any(|f| f == backlog_path);
    Ok(StageOneResult {
        checks,
        diff_stat: diff_stat(lane_dir, base_branch)?,
        changed_files,
        backlog_changed,
    })
}

fn run_timed(
    lane_dir: &Path,
    runner: &impl Fn(&str, &Path, Duration) -> Result<(i32, String, bool)>,
    name: &str,
    command: &str,
    blocking: bool,
    timeout: Duration,
) -> CheckRun {
    let began = std::time::Instant::now();
    let result = runner(command, lane_dir, timeout);
    let seconds = began.elapsed().as_secs_f64();
    match result {
        Ok((exit_code, output, timed_out)) => CheckRun {
            name: name.to_string(),
            command: command.to_string(),
            blocking,
            exit_code,
            timed_out,
            output_tail: proc::tail_lines(&output, TAIL_LINES),
            preexisting: false,
            seconds,
        },
        // The command itself couldn't be started at all (e.g. the shell is missing), rather than
        // running and failing: still a failed check, not a reason to abort stage 1.
        Err(e) => {
            // The shell itself isn't there: the same fact as a missing program, said as the shell says it.
            let no_shell = (e.chain())
                .filter_map(|c| c.downcast_ref::<std::io::Error>())
                .any(|io| io.kind() == std::io::ErrorKind::NotFound);
            CheckRun {
                name: name.to_string(),
                command: command.to_string(),
                blocking,
                exit_code: if no_shell { 127 } else { -1 },
                timed_out: false,
                output_tail: if no_shell {
                    format!("sh: 1: shell: not found ({e:#})")
                } else {
                    format!("{e:#}")
                },
                preexisting: false,
                seconds,
            }
        }
    }
}

/// The note an item is held with when `unrunnable` checks can't run here.
pub fn unrunnable_note(unrunnable: &[&CheckRun]) -> String {
    let parts: Vec<String> = unrunnable
        .iter()
        .filter_map(|c| c.computer_fault().map(|why| format!("check `{}`: {why}", c.name)))
        .collect();
    format!(
        "This computer can't run {}. The item is held, not sent back: that is about this computer, not the change",
        parts.join("; ")
    )
}

/// `checksSummary` (checks.ts): each check as "✓ name" or "✗ name (non-blocking)", one per line
/// — the evidence a scout or the stage 3 reviewer reads for context, with " (fails on main)" for
/// a `preexisting` failure. The durations go to the event log instead.
pub fn checks_summary(checks: &[CheckRun]) -> String {
    checks
        .iter()
        .map(|c| {
            format!(
                "{} {}{}{}",
                if c.passed() { "✓" } else { "✗" },
                c.name,
                if c.blocking { "" } else { " (non-blocking)" },
                if c.preexisting && !c.passed() {
                    " (fails on main)"
                } else {
                    ""
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn diff_stat(lane_dir: &Path, base_branch: &str) -> Result<String> {
    let range = format!("origin/{base_branch}...HEAD");
    lanes::git_output_in_worktree(lane_dir, &["diff", "--stat", &range]).context("git diff --stat")
}

fn changed_files(lane_dir: &Path, base_branch: &str) -> Result<Vec<String>> {
    let range = format!("origin/{base_branch}...HEAD");
    let out =
        lanes::git_output_in_worktree(lane_dir, &["diff", "--name-only", &range]).context("git diff --name-only")?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{commit_file, repo_with_origin};

    fn ok(_: &str, _: &Path, _: Duration) -> Result<(i32, String, bool)> {
        Ok((0, String::new(), false))
    }

    fn check(name: &str, command: &str, blocking: bool) -> CheckConfig {
        CheckConfig {
            name: name.to_string(),
            command: command.to_string(),
            blocking,
            timeout_sec: 30,
        }
    }

    #[test]
    fn run_collects_diff_evidence_and_passes_when_only_a_nonblocking_check_fails() {
        let root = tempfile::tempdir().unwrap();
        let repo = repo_with_origin(root.path());
        commit_file(&repo, "docs/backlog.md", "- an item");
        commit_file(&repo, "src/new.rs", "fn new() {}");
        let checks = vec![check("test", "exit 0", true), check("lint", "exit 1", false)];

        let result = run_with(
            &repo,
            "main",
            &checks,
            "docs/backlog.md",
            proc::run_command_with_timeout,
        )
        .unwrap();

        assert_eq!(result.outcome(), CheckOutcome::Passed);
        assert!(result.blocking_failures().is_empty());
        assert_eq!(result.checks.len(), 2);
        assert!(result.checks[0].passed());
        assert!(!result.checks[1].passed());
        assert!(result.changed_files.contains(&"docs/backlog.md".to_string()));
        assert!(result.changed_files.contains(&"src/new.rs".to_string()));
        assert!(result.backlog_changed);
        assert!(result.diff_stat.contains("2 files changed"), "{}", result.diff_stat);
    }

    #[test]
    fn run_fails_when_a_blocking_check_fails_and_still_reports_the_diff() {
        let root = tempfile::tempdir().unwrap();
        let repo = repo_with_origin(root.path());
        commit_file(&repo, "src/new.rs", "fn new() {}");
        let checks = vec![check("test", "exit 1", true)];

        let result = run_with(
            &repo,
            "main",
            &checks,
            "docs/backlog.md",
            proc::run_command_with_timeout,
        )
        .unwrap();

        assert_eq!(result.outcome(), CheckOutcome::Failed);
        assert_eq!(result.blocking_failures().len(), 1);
        assert!(!result.backlog_changed);
        assert!(!result.diff_stat.is_empty());
    }

    #[test]
    fn run_skips_the_configured_checks_when_the_install_fails() {
        let root = tempfile::tempdir().unwrap();
        let repo = repo_with_origin(root.path());
        std::fs::write(repo.join("package.json"), "{}").unwrap();
        commit_file(&repo, "src/new.rs", "fn new() {}");
        let calls = std::cell::RefCell::new(Vec::new());
        let runner = |command: &str, _: &Path, _: Duration| {
            calls.borrow_mut().push(command.to_string());
            Ok((1, "boom".to_string(), false))
        };
        let checks = vec![check("test", "exit 0", true)];

        let result = run_with(&repo, "main", &checks, "docs/backlog.md", runner).unwrap();

        assert_eq!(calls.borrow().as_slice(), ["npm install".to_string()]);
        assert_eq!(result.checks.len(), 1);
        assert_eq!(result.checks[0].name, "npm install");
        assert!(result.checks[0].blocking);
        assert!(!result.checks[0].passed());
        assert!(result.checks[0].output_tail.contains("boom"));
        assert!(result.checks[0].seconds >= 0.0);
        assert_eq!(result.outcome(), CheckOutcome::Failed);
    }

    #[test]
    fn run_all_installs_rokit_then_wally_before_the_checks() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("default.project.json"), "{}").unwrap();
        std::fs::write(dir.path().join("wally.toml"), "").unwrap();
        std::fs::write(dir.path().join("rokit.toml"), "").unwrap();
        let calls = std::cell::RefCell::new(Vec::new());
        let runner = |command: &str, _: &Path, _: Duration| {
            calls.borrow_mut().push(command.to_string());
            Ok((0, String::new(), false))
        };
        let runs = run_all_with(
            dir.path(),
            &[check("test", "lune run test", true)],
            &runner,
            &|_| Ok(()),
        );
        assert_eq!(
            calls.borrow().as_slice(),
            [
                "rokit install".to_string(),
                "wally install".to_string(),
                "lune run test".to_string()
            ]
        );
        assert_eq!(runs.len(), 3);
    }

    #[test]
    fn run_all_runs_no_check_when_a_roblox_install_fails_and_says_so_for_an_untrusted_tool() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("default.project.json"), "{}").unwrap();
        std::fs::write(dir.path().join("rokit.toml"), "").unwrap();
        let runner = |command: &str, _: &Path, _: Duration| {
            Ok((
                1,
                if command == "rokit install" {
                    "tool is not trusted".to_string()
                } else {
                    String::new()
                },
                false,
            ))
        };
        let runs = run_all(dir.path(), &[check("test", "lune run test", true)], &runner);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].name, "rokit install");
        assert!(
            runs[0].output_tail.contains("say yes to the tools"),
            "{}",
            runs[0].output_tail
        );
        // It holds the item rather than sending it back.
        assert!(runs[0].computer_fault().is_some());
    }

    fn roblox_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("default.project.json"), "{}").unwrap();
        std::fs::write(dir.path().join("wally.toml"), "").unwrap();
        dir
    }

    #[test]
    fn a_failed_blocking_check_stops_the_later_ones_in_a_roblox_checkout_only() {
        let checks = [
            check("stylua", "bad", false),
            check("types", "bad", true),
            check("test", "good", true),
        ];
        let runner = |command: &str, _: &Path, _: Duration| Ok((i32::from(command == "bad"), String::new(), false));
        let names = |runs: Vec<CheckRun>| runs.into_iter().map(|r| r.name).collect::<Vec<_>>();
        let roblox = roblox_dir();
        assert_eq!(
            names(run_all_with(roblox.path(), &checks, &runner, &|_| Ok(()))),
            ["wally install", "stylua", "types"]
        );
        let other = tempfile::tempdir().unwrap();
        let fetched = |_: &Path| -> Result<()> { panic!("only a Roblox checkout needs the definitions") };
        assert_eq!(
            names(run_all_with(other.path(), &checks, &runner, &fetched)),
            ["stylua", "types", "test"]
        );
    }

    #[test]
    fn definitions_that_cannot_be_fetched_hold_the_item_and_run_no_check() {
        let dir = roblox_dir();
        let runner = |_: &str, _: &Path, _: Duration| Ok((0, String::new(), false));
        let runs = run_all_with(dir.path(), &[check("test", "good", true)], &runner, &|_| {
            anyhow::bail!("offline")
        });
        let result = StageOneResult {
            checks: runs,
            diff_stat: String::new(),
            changed_files: vec![],
            backlog_changed: false,
        };
        assert_eq!(result.checks.len(), 2);
        assert!(result.blocking_failures().is_empty());
        let note = unrunnable_note(&result.unrunnable());
        assert!(note.contains("Couldn't fetch the Roblox type definitions"), "{note}");
    }

    #[test]
    fn run_all_installs_first_then_runs_the_checks_when_the_install_succeeds() {
        let root = tempfile::tempdir().unwrap();
        let repo = repo_with_origin(root.path());
        std::fs::write(repo.join("package.json"), "{}").unwrap();
        commit_file(&repo, "src/new.rs", "fn new() {}");
        let checks = vec![check("test", "exit 0", true)];

        let result = run_with(&repo, "main", &checks, "docs/backlog.md", ok).unwrap();

        assert_eq!(result.checks.len(), 2);
        assert_eq!(result.checks[0].name, "npm install");
        assert_eq!(result.checks[1].name, "test");
        assert!(result.checks[1].seconds >= 0.0);
        let times = result.check_times();
        assert_eq!(
            times.iter().map(|t| (t.name.as_str(), t.ok)).collect::<Vec<_>>(),
            [("npm install", true), ("test", true)]
        );
        assert_eq!(result.outcome(), CheckOutcome::Passed);
    }

    #[test]
    fn a_timed_out_check_does_not_pass_even_with_exit_code_zero() {
        let run = CheckRun {
            name: "slow".to_string(),
            command: "sleep 100".to_string(),
            blocking: true,
            exit_code: 0,
            timed_out: true,
            output_tail: String::new(),
            preexisting: false,
            seconds: 0.0,
        };
        assert!(!run.passed());
    }

    #[test]
    fn checks_summary_marks_each_check_passed_or_failed_and_names_non_blocking_ones() {
        let checks = vec![
            CheckRun {
                name: "test".to_string(),
                command: "exit 0".to_string(),
                blocking: true,
                exit_code: 0,
                timed_out: false,
                output_tail: String::new(),
                preexisting: false,
                seconds: 0.0,
            },
            CheckRun {
                name: "lint".to_string(),
                command: "exit 1".to_string(),
                blocking: false,
                exit_code: 1,
                timed_out: false,
                output_tail: String::new(),
                preexisting: false,
                seconds: 0.0,
            },
        ];
        assert_eq!(checks_summary(&checks), "✓ test\n✗ lint (non-blocking)");
    }

    #[test]
    fn checks_summary_notes_a_preexisting_failure_as_failing_on_main() {
        let mut test = CheckRun {
            name: "test".to_string(),
            command: "exit 1".to_string(),
            blocking: true,
            exit_code: 1,
            timed_out: false,
            output_tail: String::new(),
            preexisting: true,
            seconds: 0.0,
        };
        let result = |c: &CheckRun| StageOneResult {
            checks: vec![c.clone()],
            diff_stat: String::new(),
            changed_files: vec![],
            backlog_changed: false,
        };
        assert_eq!(checks_summary(std::slice::from_ref(&test)), "✗ test (fails on main)");
        assert_eq!(result(&test).outcome(), CheckOutcome::Passed);
        test.preexisting = false;
        assert_eq!(checks_summary(std::slice::from_ref(&test)), "✗ test");
        assert_eq!(result(&test).outcome(), CheckOutcome::Failed);
    }

    #[test]
    fn outcome_is_passed_when_there_are_no_checks_at_all() {
        let result = StageOneResult {
            checks: Vec::new(),
            diff_stat: String::new(),
            changed_files: Vec::new(),
            backlog_changed: false,
        };
        assert_eq!(result.outcome(), CheckOutcome::Passed);
    }

    fn run_with_output(exit_code: i32, output: &str) -> CheckRun {
        CheckRun {
            name: "test".into(),
            command: "cargo test".into(),
            blocking: true,
            exit_code,
            timed_out: false,
            output_tail: output.into(),
            preexisting: false,
            seconds: 0.0,
        }
    }

    #[test]
    fn a_missing_program_is_told_from_a_failing_check_by_exit_127_and_the_shells_words() {
        let missing = |code, out| run_with_output(code, out).missing_program();
        assert_eq!(missing(127, "sh: 1: cargo: not found\n").as_deref(), Some("cargo"));
        assert_eq!(missing(127, "bash: pnpm: command not found").as_deref(), Some("pnpm"));
        let cmd = "'cargo' is not recognized as an internal or external command,";
        assert_eq!(missing(1, cmd).as_deref(), Some("cargo"));
        // A check that really fails, or says "not found" without exit 127, is red as before.
        assert_eq!(missing(1, "test result: FAILED"), None);
        assert_eq!(missing(1, "sh: 1: cargo: not found"), None);
        assert_eq!(missing(0, "sh: 1: cargo: not found"), None);
    }

    #[test]
    fn an_install_with_no_npm_here_is_unrunnable_like_any_other_check() {
        let root = tempfile::tempdir().unwrap();
        let repo = repo_with_origin(root.path());
        std::fs::write(repo.join("package.json"), "{}").unwrap();
        commit_file(&repo, "src/new.rs", "fn new() {}");
        let runner = |_: &str, _: &Path, _: Duration| Ok((127, "sh: 1: npm: not found".to_string(), false));

        let result = run_with(&repo, "main", &[], "docs/backlog.md", runner).unwrap();

        assert!(result.blocking_failures().is_empty());
        assert_eq!(result.unrunnable()[0].missing_program().as_deref(), Some("npm"));
        assert_eq!(result.outcome(), CheckOutcome::Passed);
    }

    #[test]
    fn a_missing_program_is_not_a_blocking_failure_but_a_real_failure_still_is() {
        let result = |runs| StageOneResult {
            checks: runs,
            diff_stat: String::new(),
            changed_files: vec![],
            backlog_changed: false,
        };
        let missing = result(vec![run_with_output(127, "sh: 1: cargo: not found")]);
        assert!(missing.blocking_failures().is_empty());
        assert_eq!(missing.unrunnable().len(), 1);
        assert!(unrunnable_note(&missing.unrunnable()).contains("`cargo` isn't installed here"));
        let red = result(vec![run_with_output(101, "test result: FAILED")]);
        assert_eq!(red.blocking_failures().len(), 1);
        assert_eq!(red.outcome(), CheckOutcome::Failed);
        assert!(red.unrunnable().is_empty());
    }
}
