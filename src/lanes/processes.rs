//! Finding and stopping what a lane left running: the processes whose command line sits inside a
//! folder, and the process tree under a pid.
use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};

use super::norm_path;

/// Stops every process whose program or command line is inside `dir`, with its children. A session
/// can leave a server running (`wrangler dev`, `vite`) that outlives it and, on Windows, holds
/// files the clean can't remove. Returns how many it stopped.
pub fn kill_processes_in(dir: &Path) -> Result<usize> {
    let pids = processes_in(dir)?;
    for pid in &pids {
        kill_tree(*pid)?;
    }
    Ok(pids.len())
}

pub(crate) fn processes_in(dir: &Path) -> Result<Vec<u32>> {
    // Command lines may use either the path as given or its resolved form: on macOS, /var and
    // /tmp are symlinks to /private/..., so a process started as `/var/folders/.../lane-1/...`
    // never matches a root resolved to `/private/var/folders/.../lane-1/`.
    let given = root_str(dir);
    let resolved_root = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let resolved = root_str(&resolved_root);
    let self_pid = std::process::id();
    let stdout = list_processes()?;
    let mut pids = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((pid_str, rest)) = line.split_once(|c: char| c.is_whitespace()) else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        // Command lines use ordinary paths; normalize so a `\\?\` root still matches.
        let hay = {
            #[cfg(windows)]
            {
                norm_path(Path::new(rest)).to_lowercase()
            }
            #[cfg(not(windows))]
            {
                rest.to_string()
            }
        };
        if hay.contains(&given) || hay.contains(&resolved) {
            pids.push(pid);
        }
    }
    Ok(pids)
}

/// Normalizes `path` to compare against a `ps`/CIM command line: drops a Windows `\\?\` prefix,
/// adds a trailing separator so `lane-1` doesn't match `lane-10`, and lowercases on Windows
/// (case-insensitive paths).
fn root_str(path: &Path) -> String {
    let mut s = norm_path(path);
    if !s.ends_with(std::path::MAIN_SEPARATOR) {
        s.push(std::path::MAIN_SEPARATOR);
    }
    #[cfg(windows)]
    {
        s = s.to_lowercase();
    }
    s
}

fn list_processes() -> Result<String> {
    #[cfg(windows)]
    {
        let output = crate::spawn::command("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                r#"Get-CimInstance Win32_Process | ForEach-Object { "$($_.ProcessId)`t$($_.ExecutablePath) $($_.CommandLine)" }"#,
            ])
            .output()
            .context("listing processes")?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
    #[cfg(not(windows))]
    {
        let all = crate::proc_table::all().context("listing processes")?;
        Ok(all.iter().map(|p| format!("{} {}\n", p.pid, p.args)).collect())
    }
}

pub(crate) fn kill_tree(pid: u32) -> Result<()> {
    #[cfg(windows)]
    {
        let _ = crate::spawn::command("taskkill")
            .args(["/pid", &pid.to_string(), "/T", "/F"])
            .output();
        Ok(())
    }
    #[cfg(not(windows))]
    {
        // `kill` alone only stops the matched pid: a child (e.g. a `node` worker started with
        // relative args) rarely carries the lane path on its own command line, so walk the
        // process tree and stop its descendants too, to match `taskkill /T` on Windows.
        for p in std::iter::once(pid).chain(descendants_of(pid)) {
            let _ = i32::try_from(p).map(|p| crate::proc_table::signal(p, libc::SIGTERM));
        }
        Ok(())
    }
}

/// Every running pid paired with its parent pid, for [`descendants_of`].
fn process_parent_pairs() -> Vec<(u32, u32)> {
    #[cfg(windows)]
    {
        let output = crate::spawn::command("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                r#"Get-CimInstance Win32_Process | ForEach-Object { "$($_.ProcessId) $($_.ParentProcessId)" }"#,
            ])
            .output();
        let Ok(output) = output else {
            return Vec::new();
        };
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        crate::proc_table::all()
            .unwrap_or_default()
            .iter()
            .map(|p| (p.pid, p.ppid))
            .collect()
    }
}

/// Every pid descending from `pid` (children, grandchildren, ...), by walking the live process
/// tree. Used both by [`kill_tree`] on Linux/macOS, where stopping only the matched pid misses a
/// relocated child, and by `shutdown::stop_other_sessions` to tell the agent's own sessions apart
/// from someone else's unrelated process that happens to share a command line path
/// (docs/specs/agent/07.4-stopping-and-restarting.md, the restart-cuts-sessions review).
pub(crate) fn descendants_of(pid: u32) -> Vec<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (child, parent) in process_parent_pairs() {
        children.entry(parent).or_default().push(child);
    }
    let mut out = Vec::new();
    let mut queue = vec![pid];
    while let Some(current) = queue.pop() {
        if let Some(kids) = children.get(&current) {
            for &kid in kids {
                out.push(kid);
                queue.push(kid);
            }
        }
    }
    out
}
