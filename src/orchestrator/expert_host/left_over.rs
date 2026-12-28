//! The engine of a source-root turn, on disk while the turn runs. An agent that was killed rather than stopped leaves its
//! engine running on Linux and macOS (Windows' Job object ends it with the agent), and the next turn there would then work
//! beside it. A lane is swept as it's set up; the person's own folder never is, so what was left there is ended by its own
//! id and start time, and nothing else is.
use std::path::{Path, PathBuf};

use crate::paths;
use crate::process_tree::{KILL_LIMIT, ProcessTree};

/// The file is there for as long as this is.
pub(super) struct Noted(PathBuf);

impl Drop for Noted {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn file(data_dir: &Path, project: &str) -> PathBuf {
    paths::project_dir(data_dir, project).join("source-root-engine.txt")
}

/// `<pid> <when it started>`: an id is used again once its process is gone, never with the same start.
fn stamp(pid: u32) -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    let out = crate::spawn::command("ps")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let started = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!started.is_empty()).then(|| format!("{pid} {started}"))
}

/// Notes the engine this turn runs. One turn at a time runs in a project's source root, so there is one file.
pub(super) fn note(data_dir: &Path, project: &str, tree: &ProcessTree) -> Option<Noted> {
    let path = file(data_dir, project);
    std::fs::create_dir_all(path.parent()?).ok()?;
    std::fs::write(&path, stamp(tree.pid())?).ok()?;
    Some(Noted(path))
}

/// Ends the engine an agent that was killed left running in this project's source root, if it still is that one.
pub(super) fn end(data_dir: &Path, project: &str) {
    let path = file(data_dir, project);
    let Ok(noted) = std::fs::read_to_string(&path) else {
        return;
    };
    let pid = noted.split(' ').next().and_then(|p| p.parse::<u32>().ok());
    if let Some(pid) = pid.filter(|p| stamp(*p).as_deref() == Some(noted.as_str())) {
        tracing::info!("{project}: ending the engine a killed agent left in the source root (pid {pid})");
        ProcessTree::end_group(pid, KILL_LIMIT);
    }
    let _ = std::fs::remove_file(&path);
}
