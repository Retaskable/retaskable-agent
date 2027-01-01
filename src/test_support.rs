//! A tiny local git repo with an `origin` remote, shared by this crate's own `#[cfg(test)]`
//! modules that need real git plumbing to exercise (repo checks). Also a baseline
//! `ProjectConfig` for the item-lifecycle state machine and its callers (`item_lifecycle`,
//! `orchestrator`), since the derived `Default` leaves every round/slice cap at 0, which would
//! escalate to `needs_human` on the very first failure or claim.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::config::ProjectConfig;

pub(crate) fn item_lifecycle_cfg() -> ProjectConfig {
    ProjectConfig {
        max_check_rounds: 3,
        max_review_rounds: 3,
        max_conflict_rounds: 5,
        max_slices_per_item: 10,
        ..Default::default()
    }
}

/// Writes `contents` as an executable file a test can spawn at once.
///
/// On Linux a program can't be started while any process still holds it open for writing
/// (`ETXTBSY`, "Text file busy"). Another test thread forking at the wrong moment hands the child
/// our write descriptor until that child execs, so a spawn right after the write sometimes fails.
/// Once a spawn has succeeded nothing has the file open for writing and nothing will again, so
/// this runs the file once, retrying while it's busy, and tests can then spawn it freely. The fake
/// programs tests write are all harmless to run with no arguments. The run is in the file's own
/// folder, so a fake that writes a relative file on that run writes it there, never into the
/// checkout the tests run from.
pub(crate) fn write_executable(path: &Path, contents: &str) {
    std::fs::write(path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Stdio;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = std::time::Instant::now();
        loop {
            let mut probe = Command::new(path);
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                probe.current_dir(dir);
            }
            match probe
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(mut child) => {
                    let _ = child.wait();
                    return;
                }
                Err(e) if e.raw_os_error() == Some(26) && started.elapsed() < std::time::Duration::from_secs(10) => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(e) => panic!("starting {}: {e}", path.display()),
            }
        }
    }
}

/// Git for Windows' `sh`, which every Windows computer running these tests has beside its `git`.
#[cfg(windows)]
pub(crate) fn git_sh() -> &'static Path {
    static SH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    SH.get_or_init(|| {
        let out = Command::new("git").arg("--exec-path").output().unwrap();
        let exec = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        (exec.ancestors().map(|d| d.join("bin").join("sh.exe")))
            .find(|p| p.is_file())
            .expect("Git for Windows' bin/sh.exe")
    })
}

/// A command for `program`, as [`crate::spawn::command`] makes in tests on Windows: `sh` and the fake programs tests
/// write (`#!/bin/sh` files, which Windows can't start itself) run in Git's `sh`.
#[cfg(windows)]
pub(crate) fn script_command(program: &std::ffi::OsStr) -> Command {
    use std::io::Read;
    if program == "sh" {
        return Command::new(git_sh());
    }
    let mut head = [0; 2];
    let is_script = std::fs::File::open(program).is_ok_and(|mut f| f.read_exact(&mut head).is_ok() && &head == b"#!");
    if !is_script {
        return Command::new(program);
    }
    let mut cmd = Command::new(git_sh());
    // Arguments reach the script as given: Git's `sh` would otherwise expand `*` and `{a}` in them.
    cmd.arg(program).env("MSYS", "noglob");
    cmd
}

/// Starts a long-lived process whose command line contains `dir`, so a scan for processes inside
/// it (`lanes::processes_in`) finds it. Shared by `lanes.rs`'s and `shutdown.rs`'s own tests.
pub(crate) fn hold_process(dir: &Path) -> std::process::Child {
    #[cfg(windows)]
    {
        let script = dir.join("hold.cmd");
        // Absolute path in the script body so CIM's CommandLine matches even when the
        // launcher rewrites argv.
        let marker = dir.to_string_lossy().replace('"', "");
        std::fs::write(
            &script,
            format!("@echo off\nrem retaskable-lane {marker}\n:loop\nping -n 60 127.0.0.1 >nul\ngoto loop\n"),
        )
        .unwrap();
        Command::new("cmd")
            .args(["/C", "call", script.to_str().unwrap()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }
    #[cfg(not(windows))]
    {
        let script = dir.join("hold.sh");
        std::fs::write(&script, "#!/bin/sh\nwhile true; do sleep 3600; done\n").unwrap();
        let _ = Command::new("chmod").args(["+x", script.to_str().unwrap()]).status();
        Command::new("sh")
            .arg(&script)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }
}

/// Starts a long-lived process whose command line contains `dir`, the same way [`hold_process`]
/// does, but detached from the test binary's own process tree: on Windows it's created through
/// WMI (`Win32_Process::Create`) rather than as this process's child, and on Unix the shell that
/// starts it backgrounds it and exits right away, which the OS then reparents to init. Either way
/// it isn't a descendant of the test process, so it stands in for a person's own process that
/// happens to sit in the same folder the agent scans — one `lanes::descendants_of` must not
/// reach. Returns its pid; the caller stops it with [`kill_unrelated_process`].
pub(crate) fn hold_unrelated_process(dir: &Path) -> u32 {
    #[cfg(windows)]
    {
        // `processes_in` matches on the directory plus a trailing separator, to tell `lane-1`
        // apart from `lane-10`; a bare directory with nothing after it never has one, so the
        // marker names a file under it instead, the same way the real command line a script's own
        // path produces always does. `rem` eats the rest of its line, so this goes after the ping
        // it would otherwise swallow; CIM still reports the whole command line verbatim either way.
        let marker = dir.join("marker.txt").to_string_lossy().replace('"', "");
        let command_line = format!("cmd.exe /c \"ping -n 120 127.0.0.1 >nul & rem retaskable-lane {marker}\"");
        // The command line is embedded in a single-quoted PowerShell string, so its own single
        // quotes (there are none in a Windows path, but keep this safe) must be doubled.
        let script = format!(
            "(Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{{CommandLine='{}'}}).ProcessId",
            command_line.replace('\'', "''")
        );
        let output = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .unwrap_or_else(|_| {
                panic!(
                    "starting an unrelated process: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
            })
    }
    #[cfg(not(windows))]
    {
        let script = dir.join("hold_unrelated.sh");
        let pidfile = dir.join("hold_unrelated.pid");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho $$ > '{}'\nwhile true; do sleep 3600; done\n",
                pidfile.display()
            ),
        )
        .unwrap();
        let _ = Command::new("chmod").args(["+x", script.to_str().unwrap()]).status();
        // The backgrounded process stays alive after this shell exits, which the wait below
        // confirms; the OS has then already reparented it to init, off this test's own tree.
        let mut launcher = Command::new("sh")
            .arg("-c")
            .arg(format!("'{}' &", script.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let _ = launcher.wait();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Ok(contents) = std::fs::read_to_string(&pidfile)
                && let Ok(pid) = contents.trim().parse()
            {
                return pid;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for the unrelated process's pid file"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// Stops a process started by [`hold_unrelated_process`] by pid, since it isn't a `Child` this
/// process holds a handle to.
pub(crate) fn kill_unrelated_process(pid: u32) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill").args(["-KILL", &pid.to_string()]).output();
    }
}

/// Writes the scripts [`grandchild_tick_command`] and [`grandchild_tick_shell_command`] both
/// start: one that keeps appending to a file forever, held by a wrapper that backgrounds it as a
/// grandchild and then itself hangs. Returns the wrapper to run and the file the grandchild keeps
/// touching.
fn write_grandchild_tick_scripts(dir: &Path) -> (PathBuf, PathBuf) {
    let ticks = dir.join("ticks.txt");
    #[cfg(windows)]
    {
        let tick_script = dir.join("tick.cmd");
        std::fs::write(
            &tick_script,
            format!(
                "@echo off\n:loop\n>>\"{}\" echo tick\nping -n 1 127.0.0.1 >nul\ngoto loop\n",
                ticks.display()
            ),
        )
        .unwrap();
        let hold_script = dir.join("hold_tick.cmd");
        std::fs::write(
            &hold_script,
            format!(
                "@echo off\nstart /B \"\" cmd /C call \"{}\"\nping -n 60 127.0.0.1 >nul\n",
                tick_script.display()
            ),
        )
        .unwrap();
        (hold_script, ticks)
    }
    #[cfg(not(windows))]
    {
        let script = dir.join("hold_tick.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n(while true; do date +%s%N >> '{}'; sleep 0.05; done) &\nsleep 60\n",
                ticks.display()
            ),
        )
        .unwrap();
        let _ = Command::new("chmod").args(["+x", script.to_str().unwrap()]).status();
        (script, ticks)
    }
}

/// A command that starts a grandchild which keeps appending to a file forever, so a kill that
/// only reaches the direct child (not the whole tree) would leave it running. Shared by
/// `process_tree.rs`'s and `engines/runner.rs`'s own tests that check a kill reaches the whole
/// tree, not just the process it was given. Returns the command to run and the file the
/// grandchild keeps touching; the caller still has to wait for the first tick before trusting the
/// grandchild has actually started.
pub(crate) fn grandchild_tick_command(dir: &Path) -> (PathBuf, Vec<String>, PathBuf) {
    let (hold_script, ticks) = write_grandchild_tick_scripts(dir);
    #[cfg(windows)]
    {
        (
            PathBuf::from("cmd"),
            vec![
                "/C".to_string(),
                "call".to_string(),
                hold_script.to_string_lossy().into_owned(),
            ],
            ticks,
        )
    }
    #[cfg(not(windows))]
    {
        (
            PathBuf::from("sh"),
            vec![hold_script.to_string_lossy().into_owned()],
            ticks,
        )
    }
}

/// The same grandchild-starting command as [`grandchild_tick_command`], but as a single shell
/// command string — what `proc::run_command_with_timeout` takes, instead of a `bin`/`args` pair.
pub(crate) fn grandchild_tick_shell_command(dir: &Path) -> (String, PathBuf) {
    let (hold_script, ticks) = write_grandchild_tick_scripts(dir);
    #[cfg(windows)]
    let command = format!("\"{}\"", hold_script.display());
    #[cfg(not(windows))]
    let command = format!("sh \"{}\"", hold_script.display());
    (command, ticks)
}

/// Waits for `path` to exist and be non-empty, so a test only starts timing a kill once the
/// grandchild it's watching has actually ticked at least once.
pub(crate) fn wait_for_first_tick(path: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if std::fs::metadata(path).is_ok_and(|m| m.len() > 0) {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "the grandchild never ticked");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

pub(crate) fn git(dir: &Path) -> Command {
    crate::git_bin::command(dir)
}

pub(crate) fn run(cmd: &mut Command) {
    let status = cmd.status().unwrap();
    assert!(status.success(), "{cmd:?} failed");
}

/// Writes `file` (making its folders) and commits it on `repo`'s current branch, with the file's name as the message.
pub(crate) fn commit_file(repo: &Path, file: &str, contents: impl AsRef<[u8]>) {
    let path = repo.join(file);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, contents).unwrap();
    run(git(repo).args(["add", file]));
    run(git(repo).args(["commit", "--quiet", "-m", file]));
}

/// Where `branch` is on `repo`'s `origin`, or empty when origin has no such branch.
pub(crate) fn remote_sha(repo: &Path, branch: &str) -> String {
    let out = git(repo)
        .args(["ls-remote", "origin", &format!("refs/heads/{branch}")])
        .output()
        .unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string()
}

fn init_repo(dir: &Path, branch: &str) {
    run(git(dir).args(["init", "--quiet"]));
    run(git(dir).args(["config", "user.email", "test@example.com"]));
    run(git(dir).args(["config", "user.name", "Test"]));
    run(git(dir).args(["checkout", "-b", branch]));
    std::fs::write(dir.join("README.md"), "hello").unwrap();
    run(git(dir).args(["add", "README.md"]));
    run(git(dir).args(["commit", "--quiet", "-m", "initial"]));
}

/// A repo with an `origin` remote, both on `main`.
pub(crate) fn repo_with_origin(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_repo(&repo, "main");
    let origin = root.join("origin.git");
    run(crate::git_bin::command(root)
        .args(["clone", "--bare", "--quiet"])
        .arg(&repo)
        .arg(&origin));
    run(git(&repo).args(["remote", "add", "origin"]).arg(&origin));
    run(git(&repo).args(["push", "-u", "--quiet", "origin", "main"]));
    repo
}

/// Stub binaries for claude, cursor-agent, pi and codex (except those in `missing`) in `root`, each logging
/// `<program> <args>` to `calls.txt`, running `claude_step` first when it is claude, and printing `out.jsonl`.
/// Gives each program's `RETASKABLE_*` variable and path.
#[cfg(unix)]
pub(crate) fn stub_engine_vars(
    root: &Path,
    out: &str,
    claude_step: &str,
    missing: &[&str],
) -> Vec<(&'static str, String)> {
    std::fs::write(root.join("out.jsonl"), out).unwrap();
    let mut vars = Vec::new();
    for (var, program) in [
        ("RETASKABLE_CLAUDE", "claude"),
        ("RETASKABLE_CURSOR", "cursor-agent"),
        ("RETASKABLE_PI", "pi"),
        ("RETASKABLE_CODEX", "codex"),
    ] {
        let bin = root.join(format!("{program}.sh"));
        if !missing.contains(&program) {
            let step = if program == "claude" { claude_step } else { "" };
            let script = format!(
                "#!/bin/sh\n[ $# -eq 0 ] && exit 0\necho \"{program} $@\" >> '{r}/calls.txt'\ncat >/dev/null\n{step}\ncat '{r}/out.jsonl'\n",
                r = root.display()
            );
            write_executable(&bin, &script);
        }
        vars.push((var, bin.to_string_lossy().into_owned()));
    }
    vars
}

/// [`stub_engine_vars`] as an `Env`.
#[cfg(unix)]
pub(crate) fn stub_engines(root: &Path, out: &str, claude_step: &str, missing: &[&str]) -> crate::env::Env {
    let vars = stub_engine_vars(root, out, claude_step, missing);
    crate::env::Env::new(move |k| vars.iter().find(|(v, _)| *v == k).map(|(_, p)| p.clone()))
}

/// A `ProjectView` with only an id (and the repo derived from it), shared by the tests that need projects in an `AgentView`.
pub(crate) fn project_view(id: &str) -> crate::view::ProjectView {
    crate::view::ProjectView {
        id: id.to_string(),
        github_repo: format!("o/{id}"),
        backlog_path: "backlog".into(),
        repo_path: PathBuf::new(),
        worktrees_dir: PathBuf::new(),
        base_branch: String::new(),
        play_command: String::new(),
        phone: None,
        organisation_id: None,
        organisation_slug: None,
        code_host: "github".into(),
        code_host_ref: format!("o/{id}"),
    }
}

/// An `AgentView` with every part but these defaulted, for tests that read the snapshot.
pub(crate) fn agent_view(
    tags: Vec<String>,
    projects: Vec<crate::view::ProjectView>,
    version: &str,
    lanes: u32,
) -> crate::view::AgentView {
    use crate::lane_pool::LaneSizes;
    use crate::view::AgentView;
    AgentView {
        machine: "pc".into(),
        tags: tags.into(),
        projects,
        version: version.into(),
        lanes,
        chore_lane: Some(lanes),
        lane_sizes: LaneSizes::default(),
        paused: Default::default(),
        store_paused: Default::default(),
        item_commands: Default::default(),
        work: Default::default(),
        restart: Default::default(),
        settings: Default::default(),
        live: Default::default(),
        checks: Default::default(),
        owner: Default::default(),
        setup: None,
        github: Default::default(),
        backlog_link: Default::default(),
        add_project: Default::default(),
        stubs: Default::default(),
    }
}

/// A fake `gh` that creates the returned `ran` file when run, so a test can show a call was not made.
pub(crate) fn fake_gh_that_marks(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let ran = dir.join("ran");
    let gh = dir.join(if cfg!(windows) { "gh.cmd" } else { "gh.sh" });
    let script = if cfg!(windows) {
        format!("@echo off\r\necho x > \"{}\"\r\n", ran.display())
    } else {
        format!("#!/bin/sh\ntouch \"{}\"\n", ran.display())
    };
    write_executable(&gh, &script);
    let _ = std::fs::remove_file(&ran); // the helper ran the script once
    (gh, ran)
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn the_first_run_of_a_written_program_is_in_its_own_folder() {
        let d = tempfile::tempdir().unwrap();
        let name = format!("probe-{}.log", std::process::id());
        let program = d.path().join("fake");
        super::write_executable(&program, &format!("#!/bin/sh\necho ran >> {name}\n"));
        assert!(d.path().join(&name).exists(), "the run wrote beside the program");
        assert!(!std::path::Path::new(&name).exists(), "and not where the tests run");
    }
}
