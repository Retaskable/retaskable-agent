//! The pool of git worktrees ("lanes") a project's sessions work in, one at a time
//! (docs/specs/agent/04-architecture.md section 4.1). A lane is `<worktreesDir>/lane-<k>`
//! (k = 1..=the computer's `lanes`), made once with `git worktree add --detach` and kept
//! between items so its build output stays warm; the orchestrator never makes a fresh worktree
//! per item. `ensure` reconciles the worktrees on disk for one project to the wanted count.
//! `prepare` resets a lane onto a fresh branch from the base (fetch, reset, clean, checkout -B),
//! after stopping anything a previous session left running there, and links sibling path
//! dependencies that climb out of the repo. Which lane is free and who holds it is `lane_pool`.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::repo::git;
use crate::sync::lock;

mod build_output;
mod manifest_scan;
mod on_branch;
mod play_checkout;
pub use build_output::clear_build_output;
use manifest_scan::{file_or_link_values, path_eq_values, strip_line_comments};
pub use on_branch::{ensure_on_branch, prepare_on_branch, resume_on_branch};
pub use play_checkout::{play_path, prepare_play_checkout};

/// How recently a fetch of a repo must have begun for the next lane's prepare to skip its own
/// (section 4.1: every lane shares the one object store).
const FRESH_FETCH: Duration = Duration::from_secs(15);

/// Serialises fetches and branch moves that write the shared object store.
static GIT_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// When each repo's last fetch began, so a prepare within [`FRESH_FETCH`] of it can skip.
static FETCHED_AT: LazyLock<Mutex<HashMap<PathBuf, Instant>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// What `ensure` changed, for logging.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    pub created: Vec<u32>,
    pub removed: Vec<u32>,
}

/// Reconciles `<worktrees_dir>/lane-<k>` for k = 1..=`lane_count` to exist as worktrees of
/// `repo_path`, creating what's missing and removing anything numbered higher than that
/// ("raising lanes adds worktrees on demand. Lowering it removes the highest-numbered lanes once
/// they're free"). A lane folder left behind with no `.git` (a worktree remove that failed
/// part-way, e.g. a locked file on Windows) is deleted before a lane is made there again
/// ("No half-removed lanes"). Safe to call repeatedly: an already-reconciled pool is left as it
/// is.
pub fn ensure(repo_path: &Path, worktrees_dir: &Path, lane_count: u32) -> Result<Reconciled> {
    std::fs::create_dir_all(worktrees_dir).with_context(|| format!("creating {}", worktrees_dir.display()))?;
    let mut result = Reconciled::default();
    for lane in 1..=lane_count {
        let path = lane_path(worktrees_dir, lane);
        if is_worktree(&path) {
            continue;
        }
        if path.exists() {
            let _ = kill_processes_in(&path);
            std::fs::remove_dir_all(&path).with_context(|| format!("removing {}", path.display()))?;
        }
        add_worktree(repo_path, &path)?;
        link_outside_deps(repo_path, worktrees_dir, &path)?;
        result.created.push(lane);
    }
    for lane in existing_lane_numbers(worktrees_dir)? {
        if lane <= lane_count {
            continue;
        }
        let path = lane_path(worktrees_dir, lane);
        if is_worktree(&path) {
            let _ = kill_processes_in(&path);
            if let Err(e) = remove_worktree(repo_path, &path) {
                tracing::warn!("removing lane {lane} at {}: {e:#}", path.display());
                continue;
            }
        } else {
            let _ = kill_processes_in(&path);
            std::fs::remove_dir_all(&path).with_context(|| format!("removing {}", path.display()))?;
        }
        result.removed.push(lane);
    }
    Ok(result)
}

/// Clears whatever a lane's last run left, then resets it onto a fresh `branch` from
/// `origin/<base_branch>`. `clean -fd` without `-x` keeps ignored build output. Fetch is skipped
/// when one of this repo began less than 15 seconds ago. Returns the lane's directory.
pub fn prepare(repo_path: &Path, worktrees_dir: &Path, lane: u32, branch: &str, base_branch: &str) -> Result<PathBuf> {
    let dir = lane_path(worktrees_dir, lane);
    prepare_at(repo_path, worktrees_dir, &dir, branch, &format!("origin/{base_branch}"))
}

/// [`prepare`] for the lane at `dir`, resetting onto `start_point` (a ref such as `origin/<piece branch>`) instead
/// of the base.
pub fn prepare_at(
    repo_path: &Path,
    worktrees_dir: &Path,
    dir: &Path,
    branch: &str,
    start_point: &str,
) -> Result<PathBuf> {
    let dir = dir.to_path_buf();
    ensure_worktree(repo_path, worktrees_dir, &dir)?;
    kill_processes_in(&dir)?;
    {
        let _guard = lock(&GIT_LOCK);
        fetch(repo_path, true)?;
        run(git_in_worktree(&dir).args(["reset", "--hard"]))?;
        run(git_in_worktree(&dir).args(["clean", "-fd"]))?;
        run(git_in_worktree(&dir).args(["checkout", "-B", branch, start_point]))?;
    }
    // Every junction lives in worktrees_dir, outside the lane, so clean -fd never touches them;
    // this is run again because the new base branch may add dependencies the old one didn't have.
    link_outside_deps(repo_path, worktrees_dir, &dir)?;
    Ok(dir)
}

/// `<worktrees_dir>/_planner`: the project's shared base checkout (docs/specs/agent/06.1
/// "Planner (retired)"), detached at `origin/<base_branch>`. Play main, the baseline and
/// the minute sync each hold it through [`crate::base_hold`], one at a time; a caller of
/// [`prepare_base_checkout`] for anything else (phone builds) holds it alone until that takes the lock too.
pub fn base_checkout_path(worktrees_dir: &Path) -> PathBuf {
    worktrees_dir.join("_planner")
}

/// Resets the base checkout ([`base_checkout_path`]) onto `origin/<base_branch>`, detached, the
/// same way [`prepare`] resets a lane onto a branch.
pub fn prepare_base_checkout(repo_path: &Path, worktrees_dir: &Path, base_branch: &str) -> Result<PathBuf> {
    let dir = base_checkout_path(worktrees_dir);
    ensure_worktree(repo_path, worktrees_dir, &dir)?;
    kill_processes_in(&dir)?;
    {
        let _guard = lock(&GIT_LOCK);
        fetch(repo_path, true)?;
        run(git_in_worktree(&dir).args(["reset", "--hard"]))?;
        run(git_in_worktree(&dir).args(["clean", "-fd"]))?;
        let start_point = format!("origin/{base_branch}");
        run(git_in_worktree(&dir).args(["checkout", "--detach", &start_point]))?;
    }
    link_outside_deps(repo_path, worktrees_dir, &dir)?;
    Ok(dir)
}

/// The base checkout's current commit (`git rev-parse HEAD`), trimmed.
pub fn head_sha(dir: &Path) -> Result<String> {
    Ok(git_output_in_worktree(dir, &["rev-parse", "HEAD"])?.trim().to_string())
}

/// The commit `reference` (e.g. `origin/main`) points at, seen from `dir`.
pub fn ref_sha(dir: &Path, reference: &str) -> Result<String> {
    Ok(git_output_in_worktree(dir, &["rev-parse", reference])?
        .trim()
        .to_string())
}

/// `<worktrees_dir>/smoke`: the post-merge staging smoke's own checkout
/// (docs/specs/agent/06.3-review.md, "Run it in its own worktree"), reused between runs so its
/// `node_modules` stays warm, the same way the base checkout is.
pub fn smoke_path(worktrees_dir: &Path) -> PathBuf {
    worktrees_dir.join("smoke")
}

/// Resets the smoke worktree ([`smoke_path`]) onto `sha`, detached, the same way
/// [`prepare_base_checkout`] resets the base checkout — except at a specific commit rather than
/// the base branch's current head, since a later merge must not move a smoke run already under
/// way out from under it ("one at a time per project, newest only").
pub fn prepare_smoke_checkout(repo_path: &Path, worktrees_dir: &Path, sha: &str) -> Result<PathBuf> {
    let dir = smoke_path(worktrees_dir);
    ensure_worktree(repo_path, worktrees_dir, &dir)?;
    kill_processes_in(&dir)?;
    {
        let _guard = lock(&GIT_LOCK);
        fetch(repo_path, true)?;
        run(git_in_worktree(&dir).args(["reset", "--hard"]))?;
        run(git_in_worktree(&dir).args(["clean", "-fd"]))?;
        run(git_in_worktree(&dir).args(["checkout", "--detach", sha]))?;
    }
    link_outside_deps(repo_path, worktrees_dir, &dir)?;
    Ok(dir)
}

/// Something just changed origin without a fetch here (a PR merged on GitHub): the next lane
/// fetches again.
pub fn fetch_is_stale(repo_path: &Path) {
    let key = std::fs::canonicalize(repo_path).unwrap_or_else(|_| repo_path.to_path_buf());
    lock(&FETCHED_AT).remove(&key);
}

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

/// Relative dependency paths in a Cargo.toml or package.json that climb out of the file's folder
/// (`path = "../…"`, `"file:../…"`, `"link:../…"`).
pub fn outside_paths(manifest: &str) -> Vec<String> {
    let manifest = strip_line_comments(manifest);
    let mut found = Vec::new();
    for path in path_eq_values(&manifest)
        .into_iter()
        .chain(file_or_link_values(&manifest))
    {
        let climbs = path.split(['/', '\\']).next() == Some("..");
        if climbs && !Path::new(&path).is_absolute() && !found.iter().any(|p| p == &path) {
            found.push(path);
        }
    }
    found
}

/// `<worktrees_dir>/lane-<lane>`.
pub fn lane_path(worktrees_dir: &Path, lane: u32) -> PathBuf {
    worktrees_dir.join(format!("lane-{lane}"))
}

/// The `k` of a `lane-<k>` folder.
pub fn lane_number(dir: &Path) -> Option<u32> {
    parse_lane_name(dir.file_name()?.to_str()?)
}

/// The `k` of a folder name that is exactly what [`lane_path`] writes: `lane-` and plain digits, no
/// `+` sign and no leading zero (`lane-+1` and `lane-01` aren't lane 1's folder, and `parse` alone takes both).
pub(crate) fn parse_lane_name(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("lane-")?;
    if digits.starts_with('0') && digits.len() > 1 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn ensure_worktree(repo_path: &Path, worktrees_dir: &Path, dir: &Path) -> Result<()> {
    if !is_worktree(dir) {
        if dir.exists() {
            let _ = kill_processes_in(dir);
            std::fs::remove_dir_all(dir).with_context(|| format!("removing {}", dir.display()))?;
        }
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        add_worktree(repo_path, dir)?;
    }
    link_outside_deps(repo_path, worktrees_dir, dir)?;
    Ok(())
}

/// Repos often point at siblings (`path = "../void-engine"`). From a lane those relative paths
/// land next to the lane; this adds a directory junction (Windows) or symlink (Unix) where the
/// lane expects each one, pointing at the real folder. Links are only created under
/// `worktrees_dir` itself (04-architecture.md section 4.1: "It only creates links under the
/// worktrees root"), so a manifest that climbs out further than one sibling level can't place a
/// link outside it.
fn link_outside_deps(repo_path: &Path, worktrees_dir: &Path, dir: &Path) -> Result<()> {
    let repo = PathBuf::from(norm_path(
        &std::fs::canonicalize(repo_path).unwrap_or_else(|_| repo_path.to_path_buf()),
    ));
    let root = PathBuf::from(norm_path(
        &std::fs::canonicalize(worktrees_dir).unwrap_or_else(|_| worktrees_dir.to_path_buf()),
    ));
    // Canonicalized so it matches `root` on macOS, where /var is a symlink to /private/var: an
    // uncanonicalized lane dir would never compare as under a canonicalized root.
    let lane_dir = PathBuf::from(norm_path(
        &std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()),
    ));
    let listed = git_output_in_worktree(
        dir,
        &[
            "ls-files",
            "--",
            "Cargo.toml",
            "*/Cargo.toml",
            "package.json",
            "*/package.json",
        ],
    )?;
    for file in listed.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if file.contains("node_modules/") {
            continue;
        }
        let manifest_path = file.split('/').fold(dir.to_path_buf(), |p, part| p.join(part));
        let Ok(text) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        for rel in outside_paths(&text) {
            let file_dir = Path::new(file).parent().unwrap_or_else(|| Path::new(""));
            let target_raw = PathBuf::from(norm_path(&repo)).join(file_dir).join(&rel);
            let target = PathBuf::from(norm_path(
                &std::fs::canonicalize(&target_raw).unwrap_or_else(|_| target_raw.clone()),
            ));
            // Only siblings outside the repo; skip missing targets and anything inside it.
            if target == repo || is_under(&target, &repo) || !target.exists() {
                continue;
            }
            // The link's own leaf doesn't exist yet (that's what's being created), so it can't be
            // canonicalized like `target`; fold `..`/`.` lexically instead of relying on
            // `std::path::absolute`, which leaves `..` components unresolved on POSIX.
            let link = lexically_normalize(&lane_dir.join(file_dir).join(&rel));
            if !is_under(&link, &root) || std::fs::symlink_metadata(&link).is_ok() {
                continue;
            }
            if let Some(parent) = link.parent() {
                std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
            }
            junction_or_symlink(&target, &link)?;
        }
    }
    Ok(())
}

/// Resolves `.` and `..` components syntactically, with no filesystem access: unlike
/// `std::fs::canonicalize` this works on a path whose leaf doesn't exist yet, and unlike
/// `std::path::absolute` it actually pops on `..` (which `absolute` leaves in place on POSIX).
fn lexically_normalize(path: &Path) -> PathBuf {
    let mut stack: Vec<std::path::Component> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if matches!(stack.last(), Some(std::path::Component::Normal(_))) {
                    stack.pop();
                } else {
                    stack.push(component);
                }
            }
            other => stack.push(other),
        }
    }
    stack.into_iter().collect()
}

fn is_under(path: &Path, root: &Path) -> bool {
    let path = norm_path(path);
    let root = norm_path(root);
    #[cfg(windows)]
    let (path, root) = (path.to_lowercase(), root.to_lowercase());
    let path = Path::new(&path);
    let root = Path::new(&root);
    match path.strip_prefix(root) {
        Ok(rest) => !rest.as_os_str().is_empty(),
        Err(_) => false,
    }
}

/// Drop Windows `\\?\` / `\\?\UNC\` prefixes so canonicalize'd paths compare and match process
/// command lines (which never carry them).
fn norm_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        s.strip_prefix(r"\\?\UNC\")
            .map(|r| format!(r"\\{r}"))
            .unwrap_or_else(|| s.strip_prefix(r"\\?\").unwrap_or(&s).to_string())
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}

pub(crate) fn junction_or_symlink(target: &Path, link: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        // A directory junction needs no elevation (unlike a directory symlink). mklink wants
        // ordinary paths, not the `\\?\` form canonicalize returns.
        let link = norm_path(link);
        let target = norm_path(target);
        let status = crate::spawn::command("cmd")
            .args(["/C", "mklink", "/J", &link, &target])
            .output()
            .context("creating directory junction")?;
        if !status.status.success() {
            bail!("mklink /J failed: {}", String::from_utf8_lossy(&status.stderr).trim());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::os::unix::fs::symlink(target, link)
            .with_context(|| format!("symlink {} -> {}", link.display(), target.display()))
    }
}

fn fetch(repo_path: &Path, unless_fresh: bool) -> Result<bool> {
    fetch_with(&crate::git_bin::command, repo_path, unless_fresh)
}

fn fetch_with(git: &dyn Fn(&Path) -> Command, repo_path: &Path, unless_fresh: bool) -> Result<bool> {
    let key = std::fs::canonicalize(repo_path).unwrap_or_else(|_| repo_path.to_path_buf());
    if unless_fresh {
        let map = lock(&FETCHED_AT);
        if let Some(at) = map.get(&key)
            && at.elapsed() < FRESH_FETCH
        {
            return Ok(false);
        }
    }
    let started = Instant::now();
    run(git(repo_path).args(["fetch", "--prune", "origin"]))?;
    lock(&FETCHED_AT).insert(key, started);
    Ok(true)
}

/// Fetches `repo_path` under [`GIT_LOCK`], unless another fetch of it began within
/// [`FRESH_FETCH`]: the locked, deduped fetch every caller outside this module needs before
/// reading `origin/*` (docs/specs/agent/06.3-review.md's post-merge smoke is the first of those).
pub(crate) fn fetch_latest(repo_path: &Path) -> Result<bool> {
    fetch_latest_with(&crate::git_bin::command, repo_path)
}

/// [`fetch_latest`] without the freshness skip, for a decision that must read origin as it is now (a promote's push).
pub(crate) fn fetch_now(repo_path: &Path) -> Result<()> {
    let _guard = lock(&GIT_LOCK);
    fetch_with(&crate::git_bin::command, repo_path, false).map(|_| ())
}

/// [`fetch_latest`] starting git with `git` (a test passes plain `git`).
pub(crate) fn fetch_latest_with(git: &dyn Fn(&Path) -> Command, repo_path: &Path) -> Result<bool> {
    let _guard = lock(&GIT_LOCK);
    fetch_with(git, repo_path, true)
}

pub(crate) fn is_worktree(path: &Path) -> bool {
    path.join(".git").exists()
}

pub(crate) fn existing_lane_numbers(worktrees_dir: &Path) -> Result<Vec<u32>> {
    let mut found = Vec::new();
    let entries = match std::fs::read_dir(worktrees_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(e) => return Err(e).with_context(|| format!("reading {}", worktrees_dir.display())),
    };
    for entry in entries {
        let entry = entry?;
        if let Some(lane) = entry.file_name().to_str().and_then(parse_lane_name) {
            found.push(lane);
        }
    }
    found.sort_unstable();
    Ok(found)
}

/// A git call inside `<worktreesDir>` (a lane, in this module). These worktrees share the
/// project's object store, which keeps its own upkeep, so the agent's own calls here skip
/// `maintenance run --auto` (section 4.1.1: "one more process each time, to decide there's
/// nothing to do").
fn git_in_worktree(dir: &Path) -> Command {
    let mut cmd = git(dir);
    cmd.args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"]);
    cmd
}

fn run(cmd: &mut Command) -> Result<()> {
    let output = crate::process_tree::output_std(cmd).context("running git")?;
    if !output.status.success() {
        bail!("git failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

/// A git call inside a lane whose output the caller wants back, e.g. stage 1's `diff --stat`
/// and `diff --name-only` (docs/specs/agent/06.3-review.md), as well as this module's own use.
pub(crate) fn git_output_in_worktree(dir: &Path, args: &[&str]) -> Result<String> {
    let output = git_in_worktree(dir).args(args).output().context("running git")?;
    if !output.status.success() {
        bail!("git failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn add_worktree(repo_path: &Path, lane_path: &Path) -> Result<()> {
    run(git(repo_path).args(["worktree", "add", "--detach"]).arg(lane_path))
}

pub(crate) fn remove_worktree(repo_path: &Path, lane_path: &Path) -> Result<()> {
    run(git(repo_path).args(["worktree", "remove", "--force"]).arg(lane_path))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A bare repo with one commit, so `git worktree add` has a HEAD to check out.
    fn init_repo(dir: &Path) {
        run(git(dir).args(["init", "--quiet"])).unwrap();
        run(git(dir).args(["config", "user.email", "test@example.com"])).unwrap();
        run(git(dir).args(["config", "user.name", "Test"])).unwrap();
        // Default branch name so origin/<base> matches across git versions.
        run(git(dir).args(["checkout", "-b", "main"])).unwrap();
        std::fs::write(dir.join("README.md"), "hello").unwrap();
        run(git(dir).args(["add", "README.md"])).unwrap();
        run(git(dir).args(["commit", "--quiet", "-m", "initial"])).unwrap();
    }

    /// Repo with an `origin` remote so prepare can fetch and check out `origin/main`.
    fn init_repo_with_origin(root: &Path) -> PathBuf {
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        let origin = root.join("origin.git");
        run(git(root).args(["clone", "--bare", "--quiet"]).arg(&repo).arg(&origin)).unwrap();
        run(git(&repo).args(["remote", "add", "origin"]).arg(&origin)).unwrap();
        run(git(&repo).args(["push", "-u", "--quiet", "origin", "main"])).unwrap();
        repo
    }

    fn worktree_list(repo: &Path) -> String {
        let output = git(repo).args(["worktree", "list"]).output().unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn branch_of(dir: &Path) -> String {
        git_output_in_worktree(dir, &["branch", "--show-current"])
            .unwrap()
            .trim()
            .to_string()
    }

    #[test]
    fn ensure_creates_the_wanted_number_of_lanes() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let worktrees = tempfile::tempdir().unwrap();

        let result = ensure(repo.path(), worktrees.path(), 3).unwrap();

        assert_eq!(result.created, vec![1, 2, 3]);
        assert!(result.removed.is_empty());
        for lane in 1..=3 {
            assert!(is_worktree(&lane_path(worktrees.path(), lane)));
        }
        assert_eq!(worktree_list(repo.path()).lines().count(), 4); // the repo itself plus 3 lanes
    }

    #[test]
    fn ensure_is_a_no_op_once_the_pool_already_matches() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let worktrees = tempfile::tempdir().unwrap();
        ensure(repo.path(), worktrees.path(), 2).unwrap();

        let second = ensure(repo.path(), worktrees.path(), 2).unwrap();

        assert_eq!(second, Reconciled::default());
    }

    #[test]
    fn lowering_the_count_removes_the_highest_numbered_lanes_once_theyre_free() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let worktrees = tempfile::tempdir().unwrap();
        ensure(repo.path(), worktrees.path(), 4).unwrap();

        let result = ensure(repo.path(), worktrees.path(), 2).unwrap();

        assert_eq!(result.removed, vec![3, 4]);
        assert!(!lane_path(worktrees.path(), 3).exists());
        assert!(!lane_path(worktrees.path(), 4).exists());
        assert!(lane_path(worktrees.path(), 1).exists());
        assert!(lane_path(worktrees.path(), 2).exists());
    }

    #[test]
    fn raising_the_count_again_recreates_the_lanes_it_had_removed() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let worktrees = tempfile::tempdir().unwrap();
        ensure(repo.path(), worktrees.path(), 3).unwrap();
        ensure(repo.path(), worktrees.path(), 1).unwrap();

        let result = ensure(repo.path(), worktrees.path(), 3).unwrap();

        assert_eq!(result.created, vec![2, 3]);
        assert!(is_worktree(&lane_path(worktrees.path(), 2)));
        assert!(is_worktree(&lane_path(worktrees.path(), 3)));
    }

    #[test]
    fn a_half_removed_lane_folder_is_deleted_before_its_lane_is_made_again() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let worktrees = tempfile::tempdir().unwrap();
        let stray = lane_path(worktrees.path(), 2);
        std::fs::create_dir_all(&stray).unwrap();
        std::fs::write(stray.join("leftover.txt"), "junk").unwrap();

        let result = ensure(repo.path(), worktrees.path(), 2).unwrap();

        assert_eq!(result.created, vec![1, 2]);
        assert!(is_worktree(&stray));
        assert!(!stray.join("leftover.txt").exists());
    }

    #[test]
    fn a_zero_count_removes_every_lane() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let worktrees = tempfile::tempdir().unwrap();
        ensure(repo.path(), worktrees.path(), 2).unwrap();

        let result = ensure(repo.path(), worktrees.path(), 0).unwrap();

        assert_eq!(result.removed, vec![1, 2]);
        assert_eq!(worktree_list(repo.path()).lines().count(), 1);
    }

    #[test]
    fn outside_paths_finds_dependency_paths_that_climb_out_of_the_repo() {
        let cargo = "[dependencies]\nvoid_engine = { path = \"../void-engine\" }\nlocal = { path = \"crates/local\" }\nserde = \"1\"";
        assert_eq!(outside_paths(cargo), vec!["../void-engine"]);
        let pkg =
            r#"{"dependencies": {"a": "file:../lib-a", "b": "link:../../b", "c": "^1.0.0", "d": "file:./inside"}}"#;
        assert_eq!(outside_paths(pkg), vec!["../lib-a", "../../b"]);
        // A multi-byte character before the dependency must not panic (byte vs. char indexing).
        let non_ascii =
            "[package]\nauthors = [\"José 🚀\"]\n\n[dependencies]\nvoid_engine = { path = \"../void-engine\" }\n";
        assert_eq!(outside_paths(non_ascii), vec!["../void-engine"]);
    }

    #[test]
    fn outside_paths_needs_a_real_parent_component_not_just_a_dotdot_prefix() {
        // `..hidden` is an ordinary folder name inside the repo, not a climb out of it.
        let cargo = "a = { path = \"..hidden/x\" }\nb = { path = \"..\\\\win\" }\nc = { path = \"..\" }\n";
        assert_eq!(outside_paths(cargo), vec!["..\\\\win", ".."]);
    }

    #[test]
    fn outside_paths_ignores_a_commented_out_dependency() {
        let cargo = "[dependencies]\n# void_engine = { path = \"../void-engine\" }\nserde = \"1\" # path = \"../x\"\n";
        assert_eq!(outside_paths(cargo), Vec::<String>::new());
    }

    #[test]
    fn outside_paths_comment_stripping_follows_escaped_and_literal_strings() {
        let escaped = "a = \"x\\\"y\" # path = \"../x\"\n";
        assert_eq!(outside_paths(escaped), Vec::<String>::new());
        let literal = "a = 'it\"s' # path = \"../y\"\n";
        assert_eq!(outside_paths(literal), Vec::<String>::new());
    }

    #[test]
    fn lexically_normalize_folds_parent_dir_components_with_no_filesystem_access() {
        // The POSIX bug this guards against: `std::path::absolute` leaves `..` in place, so a
        // path through a lane that climbs out must be folded by hand instead.
        assert_eq!(
            lexically_normalize(Path::new("/worktrees/lane-1/../void-engine")),
            Path::new("/worktrees/void-engine")
        );
        assert_eq!(
            lexically_normalize(Path::new("/worktrees/lane-1/../../too-far")),
            Path::new("/too-far")
        );
        // `.` components are dropped, and a leaf that doesn't exist on disk is still folded.
        assert_eq!(
            lexically_normalize(Path::new("/a/./b/../c/does-not-exist")),
            Path::new("/a/c/does-not-exist")
        );
    }

    #[test]
    fn prepare_resets_a_lane_onto_a_fresh_branch_from_the_base() {
        let root = tempfile::tempdir().unwrap();
        let repo = init_repo_with_origin(root.path());
        let worktrees = root.path().join("worktrees");
        ensure(&repo, &worktrees, 1).unwrap();
        // Dirt the lane so prepare has something to clean.
        let lane = lane_path(&worktrees, 1);
        std::fs::write(lane.join("dirt.txt"), "gone").unwrap();
        std::fs::write(lane.join("README.md"), "edited").unwrap();

        let dir = prepare(&repo, &worktrees, 1, "retaskable/item-slug-s1", "main").unwrap();

        assert_eq!(dir, lane);
        assert_eq!(branch_of(&lane), "retaskable/item-slug-s1");
        assert!(!lane.join("dirt.txt").exists());
        assert_eq!(std::fs::read_to_string(lane.join("README.md")).unwrap(), "hello");
    }

    #[test]
    fn prepare_smoke_checkout_reuses_the_worktree_and_checks_out_the_given_commit() {
        let root = tempfile::tempdir().unwrap();
        let repo = init_repo_with_origin(root.path());
        let worktrees = root.path().join("worktrees");
        let first_sha = git_output_in_worktree(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let dir = prepare_smoke_checkout(&repo, &worktrees, &first_sha).unwrap();

        assert_eq!(dir, smoke_path(&worktrees));
        assert_eq!(head_sha(&dir).unwrap(), first_sha);

        // Dirt the checkout and add a second commit on main; a later call reuses the same
        // worktree, cleans it and lands on the newly given commit.
        std::fs::write(dir.join("dirt.txt"), "gone").unwrap();
        std::fs::write(repo.join("README.md"), "second").unwrap();
        run(git(&repo).args(["add", "README.md"])).unwrap();
        run(git(&repo).args(["commit", "--quiet", "-m", "second"])).unwrap();
        run(git(&repo).args(["push", "--quiet", "origin", "main"])).unwrap();
        let second_sha = git_output_in_worktree(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let dir_again = prepare_smoke_checkout(&repo, &worktrees, &second_sha).unwrap();

        assert_eq!(dir_again, dir);
        assert_eq!(head_sha(&dir).unwrap(), second_sha);
        assert!(!dir.join("dirt.txt").exists());
    }

    #[test]
    fn prepare_adds_a_junction_for_a_sibling_path_dependency() {
        let root = tempfile::tempdir().unwrap();
        let sibling = root.path().join("void-engine");
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("lib.rs"), "// engine").unwrap();
        let repo = init_repo_with_origin(root.path());
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nvoid_engine = { path = \"../void-engine\" }\n",
        )
        .unwrap();
        run(git(&repo).args(["add", "Cargo.toml"])).unwrap();
        run(git(&repo).args(["commit", "--quiet", "-m", "dep"])).unwrap();
        run(git(&repo).args(["push", "--quiet", "origin", "main"])).unwrap();
        let worktrees = root.path().join("worktrees");

        prepare(&repo, &worktrees, 1, "retaskable/dep-s1", "main").unwrap();

        let link = worktrees.join("void-engine");
        assert!(link.exists(), "junction/symlink at {}", link.display());
        assert!(link.join("lib.rs").exists(), "link should resolve to the real sibling");
    }

    #[test]
    fn a_dependency_that_climbs_out_past_the_worktrees_root_gets_no_link() {
        // "It only creates links under the worktrees root" (04-architecture.md section 4.1): a
        // manifest that climbs out by more than one sibling level would, without that boundary,
        // land its junction next to the worktrees root instead of inside it.
        let outer = tempfile::tempdir().unwrap();
        let proj = outer.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let too_far = outer.path().join("too-far-sibling");
        std::fs::create_dir_all(&too_far).unwrap();
        std::fs::write(too_far.join("lib.rs"), "// too far").unwrap();
        let repo = init_repo_with_origin(&proj);
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ntoo_far = { path = \"../../too-far-sibling\" }\n",
        )
        .unwrap();
        run(git(&repo).args(["add", "Cargo.toml"])).unwrap();
        run(git(&repo).args(["commit", "--quiet", "-m", "dep"])).unwrap();
        run(git(&repo).args(["push", "--quiet", "origin", "main"])).unwrap();
        let worktrees = proj.join("worktrees");

        prepare(&repo, &worktrees, 1, "retaskable/far-s1", "main").unwrap();

        assert!(
            !proj.join("too-far-sibling").exists(),
            "no junction should land next to the worktrees root"
        );
        assert!(!worktrees.join("too-far-sibling").exists());
    }

    #[test]
    fn a_process_left_running_from_inside_a_lane_is_stopped_and_one_outside_it_isnt() {
        let root = tempfile::tempdir().unwrap();
        let lane = root.path().join("lane-1");
        // lane-10's path string starts with lane-1's; matching must use a trailing separator.
        let other = root.path().join("lane-10");
        std::fs::create_dir_all(&lane).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        let mut in_lane = crate::test_support::hold_process(&lane);
        let mut outside = crate::test_support::hold_process(&other);
        // Wait until the OS lists the in-lane process (CIM can lag on a busy machine).
        let deadline = Instant::now() + Duration::from_secs(10);
        while processes_in(&lane).unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the in-lane process to appear in the process list"
            );
            std::thread::sleep(Duration::from_millis(200));
        }

        let stopped = kill_processes_in(&lane).unwrap();
        assert!(stopped >= 1, "expected to stop the in-lane process, stopped {stopped}");
        let _ = in_lane.wait();
        assert!(outside.try_wait().unwrap().is_none(), "lane-10 keeps running");
        let _ = outside.kill();
        let _ = outside.wait();
    }

    #[test]
    fn a_lane_folders_number_is_read_from_its_name() {
        assert_eq!(lane_number(Path::new("worktrees/lane-3")), Some(3));
        assert_eq!(lane_number(Path::new("lane-12")), Some(12));
        assert_eq!(lane_number(Path::new("worktrees/smoke")), None);
        assert_eq!(lane_number(Path::new("lane-")), None);
        assert_eq!(lane_number(Path::new("lane-+1")), None);
        assert_eq!(lane_number(Path::new("lane-01")), None);
        assert_eq!(lane_number(Path::new("lane-0")), Some(0));
        assert_eq!(lane_number(Path::new("lane-12")), Some(12));
        assert_eq!(lane_number(Path::new("lane-x")), None);
        assert_eq!(lane_number(Path::new("lane--1")), None);
        assert_eq!(lane_number(Path::new("")), None);
    }

    #[test]
    fn is_under_is_true_only_for_a_path_strictly_inside_the_root() {
        let root = Path::new("worktrees").join("root");
        assert!(is_under(&root.join("lane-1"), &root));
        assert!(is_under(&root.join("a").join("b"), &root));
        // The root itself isn't under itself.
        assert!(!is_under(&root, &root));
        // A sibling that merely shares the root's name as a prefix isn't inside it.
        assert!(!is_under(
            Path::new("worktrees").join("root-2").join("x").as_path(),
            &root
        ));
        assert!(!is_under(Path::new("worktrees"), &root));
    }

    #[test]
    fn lane_path_and_lane_number_round_trip() {
        let dir = Path::new("worktrees");
        for lane in [0, 1, 9, 10, 123] {
            assert_eq!(lane_number(&lane_path(dir, lane)), Some(lane));
        }
        assert_eq!(lane_path(dir, 2), dir.join("lane-2"));
    }
}
