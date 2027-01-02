//! Play main (docs/specs/agent/04-architecture.md "Play main", 09-web-ui.md section 9.3): the
//! project's `playCommand` run in the base checkout at `origin/<baseBranch>`, in a visible window
//! and outside any sandbox (the orchestrator's own commands are never sandboxed, 04.2). It holds
//! the base checkout ([`crate::base_hold::hold_base`]) for as long as it runs, so the baseline is refused meanwhile,
//! and it is refused while another holds it. `stop` kills its process tree.

use crate::text::is_blank;
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use crate::lanes;
use crate::process_tree::ProcessTree;
use crate::sync::lock;
use crate::view::ProjectView;

/// How long `stop` waits for the process to close.
pub const STOP_LIMIT: Duration = Duration::from_secs(15);

static RUNNING: LazyLock<Mutex<HashMap<String, Arc<ProcessTree>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Ports a Roblox Play is serving, so a second Play on the same port is refused (4.7).
static ROJO_PORTS: LazyLock<Mutex<HashMap<u16, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn rojo_ports() -> std::collections::HashSet<u16> {
    lock(&ROJO_PORTS).keys().copied().collect()
}

fn claim_rojo_port(port: u16, key: &str) {
    lock(&ROJO_PORTS).insert(port, key.to_string());
}

fn release_rojo_port(port: u16, key: &str) {
    let mut ports = lock(&ROJO_PORTS);
    if ports.get(&port).is_some_and(|owner| owner == key) {
        ports.remove(&port);
    }
}

/// Whether Play main is running for `project`.
pub fn running(project: &str) -> bool {
    lock(&RUNNING).contains_key(project)
}

/// Starts Play main: takes the base checkout, moves it to `origin/<baseBranch>`, and runs
/// `playCommand` there on its own thread. `Ok` once the process has started.
pub fn start(project: &str, p: &ProjectView) -> Result<(), String> {
    if is_blank(&p.play_command) {
        return Err("No play command set for this project.".to_string());
    }
    if running(project) {
        return Err("Play main is already running.".to_string());
    }
    let hold = crate::base_hold::hold_base(project, "Play main")?;
    let dir = lanes::prepare_base_checkout(&p.repo_path, &p.worktrees_dir, &p.base_branch)
        .map_err(|e| format!("Couldn't prepare the base checkout: {e:#}"))?;
    let (tree, done, _port) = spawn_play(&dir, &p.play_command, "play", project, Some(&p.id))?;
    lock(&RUNNING).insert(project.to_string(), tree);
    let project = project.to_string();
    std::thread::spawn(move || {
        while !done.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // The base checkout is let go before the project stops counting as running, so `stop` returning means a
        // `start` can follow at once.
        drop(hold);
        lock(&RUNNING).remove(&project);
    });
    Ok(())
}

/// What Play this build says to a project that builds Retaskable itself (TS `commands.ts`'s `playRefusal`).
pub const SELF_HOSTED: &str =
    "Retaskable can't run a second copy of itself. Playtests happen on main: use Update to main.";

/// Whether `repo_path` is the checkout this agent was built from and runs out of (`selfHosted` in the TS agent: Retaskable working
/// on the very checkout it runs from). Only in a development build: a release build has no checkout to be.
pub fn self_hosted(repo_path: &str) -> bool {
    let same =
        |a: &str, b: &str| matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b);
    cfg!(debug_assertions) && !crate::text::is_blank(repo_path) && same(repo_path, env!("CARGO_MANIFEST_DIR"))
}

/// A game running in an item's lane (`play { lane: k }`): the orchestrator `Machine` keeps it and lets the lane go
/// once [`LaneGame::finished`] or [`LaneGame::stop`].
pub struct LaneGame {
    tree: Arc<ProcessTree>,
    done: Arc<AtomicBool>,
}

impl LaneGame {
    /// Whether the process has ended.
    pub fn finished(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    /// Kills the process tree, on its own thread so the loop isn't held up; [`LaneGame::finished`] turns true
    /// once it's gone.
    pub fn stop(&self) {
        let tree = self.tree.clone();
        std::thread::spawn(move || {
            tree.kill_and_wait(STOP_LIMIT);
        });
    }
}

/// Runs `command` visibly in `dir` with `RETASKABLE_LANE=<lane>` (`play` for lane 0), unsandboxed.
pub fn start_in_lane(dir: &Path, command: &str, lane: u32) -> Result<LaneGame, String> {
    // Lane 0 is the play checkout's, as Play main is: `RETASKABLE_LANE=play`.
    let lane_name = if lane == 0 {
        "play".to_string()
    } else {
        lane.to_string()
    };
    let (tree, done, _port) = spawn_play(dir, command, &lane_name, &lane_name, None)?;
    // A restart or Quit closes it with everything else (TS `shutdown` kills the games), not leaving it running on Linux and macOS.
    ProcessTree::register(&tree);
    Ok(LaneGame { tree, done })
}

type PlayHandle = (Arc<ProcessTree>, Arc<AtomicBool>, Option<u16>);

/// Starts `command` in `dir`: a `rojo serve` in a Roblox checkout gets the 4.7 preflight,
/// captured output and Studio-connection watch; anything else runs as before. Returns the
/// port claimed, if any.
fn spawn_play(dir: &Path, command: &str, lane: &str, key: &str, project: Option<&str>) -> Result<PlayHandle, String> {
    if crate::roblox::play::is_rojo_serve(command) && crate::roblox::is_roblox(dir) {
        let port = crate::roblox::play::resolve_port(command, dir);
        crate::roblox::play::preflight(command, dir, port, &rojo_ports())?;
        claim_rojo_port(port, key);
        let effective = crate::roblox::play::effective_command(command, port);
        match crate::roblox::play::spawn_captured(dir, &effective, lane) {
            Ok((tree, done, output)) => {
                let events = project.map(|id| {
                    (
                        crate::paths::project_dir(
                            &crate::paths::current_data_dir(&crate::env::Env::from_process()),
                            id,
                        )
                        .join("events"),
                        id.to_string(),
                    )
                });
                crate::roblox::play::start_monitor(
                    port,
                    tree.clone(),
                    done.clone(),
                    output,
                    command.to_string(),
                    events,
                );
                let released = (port, key.to_string());
                let flag = done.clone();
                std::thread::spawn(move || {
                    while !flag.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    release_rojo_port(released.0, &released.1);
                });
                Ok((tree, done, Some(port)))
            }
            Err(e) => {
                release_rojo_port(port, key);
                Err(e)
            }
        }
    } else {
        let (tree, done) = spawn(dir, command, lane)?;
        Ok((tree, done, None))
    }
}

/// Starts `command` in `dir`; the flag is set when it ends.
fn spawn(dir: &Path, command: &str, lane: &str) -> Result<(Arc<ProcessTree>, Arc<AtomicBool>), String> {
    let mut cmd = shell(command);
    cmd.current_dir(dir)
        .env(
            "PATH",
            crate::roblox::path_with_rokit(
                &std::env::var("PATH").unwrap_or_default(),
                dir,
                &crate::env::Env::from_process(),
            ),
        )
        .env("RETASKABLE_LANE", lane)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ProcessTree::prepare_sync(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start `{command}`: {e}"))?;
    let tree = match ProcessTree::join_sync(&child) {
        Ok(tree) => Arc::new(tree),
        Err(e) => {
            let _ = child.kill();
            return Err(format!("Couldn't track the play process: {e:#}"));
        }
    };
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    std::thread::spawn(move || {
        let _ = child.wait();
        flag.store(true, Ordering::SeqCst);
    });
    Ok((tree, done))
}

/// Stops Play main: kills its process tree and waits up to [`STOP_LIMIT`] for it to close.
pub fn stop(project: &str) -> Result<(), String> {
    let tree = lock(&RUNNING).get(project).cloned();
    let Some(tree) = tree else {
        return Err("Play main isn't running.".to_string());
    };
    let began = std::time::Instant::now();
    if tree.kill_and_wait(STOP_LIMIT) {
        while running(project) && began.elapsed() < STOP_LIMIT {
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    } else {
        Err("Play main didn't close within 15 seconds.".to_string())
    }
}

/// Restarts Play main: stops it if it is running (nacking as [`stop`] does, and starting nothing, if it didn't
/// close), then [`start`]s it with its own checks and refusals. Not running is not an error.
pub fn restart(project: &str, p: &ProjectView) -> Result<(), String> {
    if running(project) {
        stop(project)?;
    }
    start(project, p)
}

// A window opens for this one (no CREATE_NO_WINDOW), unlike every other child.
#[cfg(windows)]
pub(crate) fn shell(command: &str) -> std::process::Command {
    let mut c = std::process::Command::new("cmd");
    crate::spawn::cmd_line(&mut c, command);
    c
}

#[cfg(not(windows))]
pub(crate) fn shell(command: &str) -> std::process::Command {
    let mut c = std::process::Command::new("sh");
    c.args(["-c", command]);
    c
}

#[cfg(test)]
mod tests;
