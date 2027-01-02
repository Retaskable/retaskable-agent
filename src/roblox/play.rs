//! Local Play for a Roblox checkout (docs/specs/agent/roblox-projects.md 4.7): `rojo serve` on a
//! known port, watched for a Studio connection. Pure helpers (port, probe parsing, monitor) are
//! injected so tests need no Studio and no waiting.
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::process_tree::ProcessTree;

/// Port when neither the command nor `default.project.json` names one.
pub const DEFAULT_PORT: u16 = 34872;
const REMIND_AFTER: Duration = Duration::from_secs(120);
const TIMEOUT_AFTER: Duration = Duration::from_secs(600);
const LOOK_EVERY: Duration = Duration::from_secs(5);

/// Whether `command` is a `rojo serve` invocation.
pub fn is_rojo_serve(command: &str) -> bool {
    let mut words = command.split_whitespace();
    matches!((words.next(), words.next()), (Some("rojo"), Some("serve")))
}

/// The port to serve: `--port` on the command, else `servePort` in `default.project.json`, else
/// [`DEFAULT_PORT`].
pub fn resolve_port(command: &str, dir: &Path) -> u16 {
    let mut words = command.split_whitespace().peekable();
    while let Some(word) = words.next() {
        if let Some(value) = word.strip_prefix("--port=") {
            if let Ok(port) = value.parse() {
                return port;
            }
        } else if word == "--port"
            && let Some(Ok(port)) = words.next().map(str::parse::<u16>)
        {
            return port;
        }
    }
    if let Ok(text) = std::fs::read(dir.join("default.project.json"))
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&text)
        && let Some(port) = value.get("servePort").and_then(serde_json::Value::as_u64)
        && let Ok(port) = u16::try_from(port)
    {
        return port;
    }
    DEFAULT_PORT
}

/// `command` with `--port` appended when it doesn't already name one, so the port said is served.
pub fn effective_command(command: &str, port: u16) -> String {
    if command
        .split_whitespace()
        .any(|w| w == "--port" || w.starts_with("--port="))
    {
        command.to_string()
    } else {
        format!("{command} --port {port}")
    }
}

/// Whether `program` is on `path` (or in Rokit's bin dir, first as in 4.3).
pub fn on_path(program: &str, path: &str, dir: &Path) -> bool {
    let env = crate::env::Env::from_process();
    let effective = super::path_with_rokit(path, dir, &env);
    std::env::split_paths(&effective).any(|entry| {
        entry.join(program).is_file()
            || entry.join(format!("{program}.exe")).is_file()
            || entry.join(format!("{program}.cmd")).is_file()
    })
}

/// Whether something already holds `port` on the loopback interface.
pub fn port_busy(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
}

/// Preflight refusals, in order: `rojo` present, port free, no other Play on the port.
pub fn preflight(command: &str, dir: &Path, port: u16, other_ports: &HashSet<u16>) -> Result<(), String> {
    let path = std::env::var("PATH").unwrap_or_default();
    if !on_path("rojo", &path, dir) {
        return Err("rojo isn't installed here. Run `rokit install` in the project.".to_string());
    }
    if other_ports.contains(&port) {
        return Err(format!("Play is already running on port {port}."));
    }
    if port_busy(port) {
        return Err(format!("Port {port} is already in use."));
    }
    let _ = command;
    Ok(())
}

/// Shared captured output lines for one Play.
pub type Output = Arc<Mutex<Vec<String>>>;

fn drain<R: std::io::Read + Send + 'static>(reader: R, output: Output) {
    let mut lines = Vec::new();
    for line in BufReader::new(reader).lines().map_while(Result::ok) {
        lines.push(line);
    }
    // Keep only the tail: exit reporting needs the last 20 lines.
    let mut guard = output.lock().unwrap();
    guard.extend(lines);
    if guard.len() > 200 {
        let excess = guard.len() - 200;
        guard.drain(..excess);
    }
}

/// Spawns `command` (captured) in `dir`; returns the tree, done flag and captured output.
pub fn spawn_captured(
    dir: &Path,
    command: &str,
    lane: &str,
) -> Result<(Arc<ProcessTree>, Arc<AtomicBool>, Output), String> {
    let mut cmd = crate::play::shell(command);
    cmd.current_dir(dir)
        .env(
            "PATH",
            super::path_with_rokit(
                &std::env::var("PATH").unwrap_or_default(),
                dir,
                &crate::env::Env::from_process(),
            ),
        )
        .env("RETASKABLE_LANE", lane)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    ProcessTree::prepare_sync(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start `{command}`: {e}"))?;
    let tree = match ProcessTree::join_sync(&child) {
        Ok(tree) => Arc::new(tree),
        Err(e) => {
            let _ = child.kill();
            return Err(format!("Couldn't track the play process: {e:#}"));
        }
    };
    let output: Output = Arc::new(Mutex::new(Vec::new()));
    let mut drains = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let out = output.clone();
        drains.push(std::thread::spawn(move || drain(stdout, out)));
    }
    if let Some(stderr) = child.stderr.take() {
        let out = output.clone();
        drains.push(std::thread::spawn(move || drain(stderr, out)));
    }
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    std::thread::spawn(move || {
        let _ = child.wait();
        // Join the drain threads before flagging done: monitor reports the captured
        // output when it sees `done`, so it must only see it at EOF on both streams.
        for drain in drains {
            let _ = drain.join();
        }
        flag.store(true, Ordering::SeqCst);
    });
    Ok((tree, done, output))
}

#[derive(Debug, PartialEq)]
pub enum MonitorEnd {
    Connected,
    TimedOut,
    Exited,
}

/// Watches for a Studio connection. `probe` says whether one is established now; `elapsed` is
/// time since Play started; `sleep` waits between looks; `say` reports to the log. Two
/// established looks 5 s apart count as connected; a reminder at 2 minutes; at 10 minutes the
/// server is stopped and it times out. A server that exits reports its last 20 lines.
#[allow(clippy::too_many_arguments)]
pub fn monitor(
    port: u16,
    done: &Arc<AtomicBool>,
    output: &Output,
    tree: &Arc<ProcessTree>,
    probe: &dyn Fn() -> bool,
    elapsed: &dyn Fn() -> Duration,
    sleep: &dyn Fn(Duration),
    say: &mut dyn FnMut(&str),
) -> MonitorEnd {
    let mut seen_once = false;
    let mut reminded = false;
    loop {
        if done.load(Ordering::SeqCst) {
            let tail: Vec<String> = output.lock().unwrap().iter().rev().take(20).cloned().collect();
            for line in tail.iter().rev() {
                say(line);
            }
            return MonitorEnd::Exited;
        }
        if elapsed() >= TIMEOUT_AFTER {
            tree.kill_and_wait(crate::play::STOP_LIMIT);
            say("Play timed out: no Studio connection");
            return MonitorEnd::TimedOut;
        }
        if elapsed() >= REMIND_AFTER && !reminded {
            reminded = true;
            say(&format!("Open this project in Studio and connect to port {port}."));
        }
        if probe() {
            if seen_once {
                return MonitorEnd::Connected;
            }
            seen_once = true;
        } else {
            seen_once = false;
        }
        sleep(LOOK_EVERY);
    }
}

// Only called from `studio_connected` on Linux; kept compiled everywhere so its pure parsing is
// tested on every platform.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn established_from_tcp(text: &str, port: u16) -> bool {
    let want = format!("{:04X}", port);
    text.lines().skip(1).any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (Some(local), Some(state)) = (fields.get(1), fields.get(3)) else {
            return false;
        };
        // Local address is `IP:PORT` in hex; state 01 is ESTABLISHED.
        local.rsplit(':').next() == Some(want.as_str()) && *state == "01"
    })
}

#[cfg(any(windows, target_os = "macos"))]
fn run_output(program: &str, args: &[&str]) -> String {
    crate::spawn::command(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Whether an established TCP connection to `port` is seen (no new dependency).
pub fn studio_connected(port: u16) -> bool {
    #[cfg(target_os = "linux")]
    {
        for file in ["/proc/net/tcp", "/proc/net/tcp6"] {
            if let Ok(text) = std::fs::read_to_string(file)
                && established_from_tcp(&text, port)
            {
                return true;
            }
        }
        false
    }
    #[cfg(windows)]
    {
        run_output("netstat", &["-ano"])
            .lines()
            .any(|l| l.contains(&format!(":{port} ")) && l.contains("ESTABLISHED"))
    }
    #[cfg(target_os = "macos")]
    {
        !run_output("lsof", &["-iTCP", &format!(":{port}"), "-sTCP:ESTABLISHED", "-n"]).is_empty()
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        false
    }
}

pub fn start_monitor(
    port: u16,
    tree: Arc<ProcessTree>,
    done: Arc<AtomicBool>,
    output: Output,
    command: String,
    events: Option<(std::path::PathBuf, String)>,
) {
    std::thread::spawn(move || {
        let started = Instant::now();
        // "Say" (4.7) is the agent's log and, when a project is known, its event log.
        let mut log = events.as_ref().map(|(dir, _project)| {
            let mut log = crate::telemetry::EventLog::new();
            log.open(dir);
            log
        });
        let mut say = |line: &str| {
            tracing::info!("{line}");
            if let (Some(log), Some((_dir, project))) = (&mut log, &events) {
                log.add_in(
                    project,
                    crate::telemetry::Event::Error(crate::telemetry::event::Error {
                        r#where: Some("play".to_string()),
                        error: Some(line.to_string()),
                        ..Default::default()
                    }),
                );
            }
        };
        say(&format!(
            "Running `{}` on port {port}. Connect from Studio.",
            effective_command(&command, port)
        ));
        let _ = monitor(
            port,
            &done,
            &output,
            &tree,
            &|| studio_connected(port),
            &|| started.elapsed(),
            &|d| std::thread::sleep(d),
            &mut say,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roblox_dir() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        std::fs::write(path.join("default.project.json"), "{}").unwrap();
        std::fs::write(path.join("rokit.toml"), "").unwrap();
        (dir, path)
    }

    #[test]
    fn port_comes_from_command_then_project_file_then_default() {
        let (_d, dir) = roblox_dir();
        assert_eq!(resolve_port("rojo serve --port 4000", &dir), 4000);
        assert_eq!(resolve_port("rojo serve --port=4001", &dir), 4001);
        std::fs::write(dir.join("default.project.json"), r#"{"servePort": 5000}"#).unwrap();
        assert_eq!(resolve_port("rojo serve", &dir), 5000);
        std::fs::write(dir.join("default.project.json"), r#"{"servePort": "x"}"#).unwrap();
        assert_eq!(resolve_port("rojo serve", &dir), DEFAULT_PORT);
    }

    #[test]
    fn effective_command_adds_port_only_when_absent() {
        assert_eq!(effective_command("rojo serve", 34872), "rojo serve --port 34872");
        assert_eq!(
            effective_command("rojo serve --port 4000", 34872),
            "rojo serve --port 4000"
        );
    }

    #[test]
    fn only_rojo_serve_counts() {
        assert!(is_rojo_serve("rojo serve"));
        assert!(is_rojo_serve("rojo serve --port 1"));
        assert!(!is_rojo_serve("rojo build"));
        assert!(!is_rojo_serve("lune run test"));
    }

    #[test]
    fn tcp_parser_matches_only_established_connections_on_the_port() {
        let text = "  sl  local_address rem_address   st\n  0: 0100007F:87B0 0100007F:9C40 01 00000000:00000000\n  1: 0100007F:87B1 0100007F:9C40 06 00000000:00000000\n";
        // 0x87B0 = 34736, 0x87B1 = 34737
        assert!(established_from_tcp(text, 34736));
        assert!(!established_from_tcp(text, 34737)); // TIME_WAIT, not established
        assert!(!established_from_tcp(text, 34872));
    }

    #[test]
    fn monitor_connects_on_two_looks_and_stops_checking() {
        let done = Arc::new(AtomicBool::new(false));
        let output: Output = Arc::new(Mutex::new(Vec::new()));
        let (tree, _d, _o) = spawn_captured(&std::env::temp_dir(), "sleep 60", "play").unwrap();
        let mut said = Vec::new();
        let looks = std::cell::Cell::new(0u32);
        let end = monitor(
            34872,
            &done,
            &output,
            &tree,
            &|| {
                looks.set(looks.get() + 1);
                true
            },
            &|| Duration::from_secs(0),
            &|_| {},
            &mut |line| said.push(line.to_string()),
        );
        assert_eq!(end, MonitorEnd::Connected);
        assert_eq!(looks.get(), 2);
        assert!(said.is_empty());
        tree.kill_and_wait(crate::play::STOP_LIMIT);
    }

    #[test]
    fn monitor_reminds_then_times_out_and_kills() {
        let done = Arc::new(AtomicBool::new(false));
        let output: Output = Arc::new(Mutex::new(Vec::new()));
        let (tree, _d, _o) = spawn_captured(&std::env::temp_dir(), "sleep 60", "play").unwrap();
        let mut said = Vec::new();
        let clock = std::cell::Cell::new(0u64);
        let end = monitor(
            34872,
            &done,
            &output,
            &tree,
            &|| false,
            &|| Duration::from_secs(clock.get()),
            &|_| clock.set(clock.get() + 5),
            &mut |line| said.push(line.to_string()),
        );
        assert_eq!(end, MonitorEnd::TimedOut);
        assert_eq!(
            said,
            vec![
                "Open this project in Studio and connect to port 34872.".to_string(),
                "Play timed out: no Studio connection".to_string()
            ]
        );
        let _ = done;
        let _ = tree.kill_and_wait(crate::play::STOP_LIMIT);
    }

    #[cfg(windows)]
    const THREE_LINES: &str = "echo out1&echo err1>&2&echo out2";
    #[cfg(not(windows))]
    const THREE_LINES: &str = "echo out1; echo err1 >&2; echo out2";

    #[test]
    fn real_spawn_reports_all_output_after_quick_exit() {
        // A fast-exiting command: `done` must not be set until stdout/stderr are drained.
        let (tree, done, output) = spawn_captured(&std::env::temp_dir(), THREE_LINES, "play").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "spawn did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut said = Vec::new();
        let end = monitor(
            34872,
            &done,
            &output,
            &tree,
            &|| false,
            &|| Duration::from_secs(0),
            &|_| {},
            &mut |line| said.push(line.to_string()),
        );
        assert_eq!(end, MonitorEnd::Exited);
        let mut sorted = said.clone();
        sorted.sort();
        assert_eq!(sorted, vec!["err1", "out1", "out2"]);
        let _ = tree.kill_and_wait(crate::play::STOP_LIMIT);
    }

    #[test]
    fn monitor_reports_last_20_lines_when_server_exits() {
        let done = Arc::new(AtomicBool::new(false));
        let output: Output = Arc::new(Mutex::new(Vec::new()));
        let (tree, _d, _o) = spawn_captured(&std::env::temp_dir(), "sleep 60", "play").unwrap();
        *output.lock().unwrap() = (0..25).map(|i| format!("line {i}")).collect();
        let mut said = Vec::new();
        let end = monitor(
            34872,
            &done,
            &output,
            &tree,
            &|| false,
            &|| Duration::from_secs(0),
            &|_| done.store(true, Ordering::SeqCst),
            &mut |line| said.push(line.to_string()),
        );
        assert_eq!(end, MonitorEnd::Exited);
        assert_eq!(said.len(), 20);
        assert_eq!(said.first().unwrap(), "line 5");
        let _ = tree.kill_and_wait(crate::play::STOP_LIMIT);
    }
}
