//! A process tree that dies whole: 07.4's "Process trees die whole"
//! (docs/specs/agent/07.4-stopping-and-restarting.md). A spawned child joins one right after
//! `spawn()`, via [`ProcessTree::join`] — after [`ProcessTree::prepare`] has set the command up
//! for it, which only Linux and macOS need before the child starts. Everything the child spawns
//! while it's running joins the same tree: a Job object with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` on Windows, the child's own process group on Linux and
//! macOS. [`ProcessTree::kill_and_wait`] (or simply dropping the tree, on Windows) takes the
//! whole thing down in one go, not just the direct child.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::process::{Child, Command};

/// How long a graceful stop waits for a tree's kill before giving up on it (07.4's "A graceful
/// stop waits for the kills ... 5 seconds at most per session").
pub const KILL_LIMIT: Duration = Duration::from_secs(5);

/// A killable process tree: everything a spawned child starts, grouped so [`kill_and_wait`] (or
/// a drop, on Windows) takes it down whole.
///
/// [`kill_and_wait`]: ProcessTree::kill_and_wait
pub struct ProcessTree {
    cut: AtomicBool,
    /// The process has exited and been waited for, so its group id may be reused: never signal it.
    done: AtomicBool,
    group: platform::Group,
    pid: u32,
}

/// Every live [`ProcessTree`], so [`cut_all`] can reach them all: each tree adds itself in
/// [`ProcessTree::join`] and is pruned once it's gone, by its own `Drop` or by [`cut_all`]
/// walking the list.
///
/// Each entry also names the thread that joined it. Production ignores that; under test, [`cut_all`] and
/// [`stopping`] act on this thread's trees only, since the tests share one process and a test that cuts every tree
/// would otherwise kill the sessions of whichever others are running (they end `interrupted`).
type Registry = Mutex<Vec<(std::thread::ThreadId, Weak<ProcessTree>)>>;

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

/// Set by [`cut_all`]; read back by [`stopping`]. Per thread under test (see [`registry`]).
#[cfg(not(test))]
static STOPPING: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
thread_local! {
    static STOPPING: AtomicBool = const { AtomicBool::new(false) };
}

pub(crate) fn set_stopping(on: bool) {
    #[cfg(not(test))]
    STOPPING.store(on, Ordering::SeqCst);
    #[cfg(test)]
    STOPPING.with(|s| s.store(on, Ordering::SeqCst));
}

/// Whether a restart or Quit is cutting every session right now. The orchestrator loop checks
/// this so it neither starts nor claims new work once it's true
/// (docs/specs/agent/07.4-stopping-and-restarting.md, `restart-cuts-sessions`).
pub fn stopping() -> bool {
    #[cfg(not(test))]
    return STOPPING.load(Ordering::SeqCst);
    #[cfg(test)]
    STOPPING.with(|s| s.load(Ordering::SeqCst))
}

/// Cuts every live process tree at once: sets [`stopping`], then calls `cut()` on every
/// registered tree and waits for all of them in parallel, [`KILL_LIMIT`] at most each (07.4's
/// "A graceful stop waits for the kills"). Logs the pid of any tree that stayed past the limit.
pub fn cut_all() {
    set_stopping(true);
    let me = std::thread::current().id();
    let trees: Vec<Arc<ProcessTree>> = {
        let mut reg = registry().lock().unwrap();
        reg.retain(|(_, w)| w.strong_count() > 0);
        reg.iter()
            .filter(|(owner, _)| !cfg!(test) || *owner == me)
            .filter_map(|(_, w)| w.upgrade())
            .collect()
    };
    for tree in &trees {
        tree.cut();
    }
    let waits: Vec<_> = trees
        .into_iter()
        .map(|tree| std::thread::spawn(move || (tree.pid, tree.kill_and_wait(KILL_LIMIT))))
        .collect();
    for wait in waits {
        if let Ok((pid, gone)) = wait.join()
            && !gone
        {
            tracing::warn!("process tree {pid} stayed after the kill");
        }
    }
}

type Hook = Box<dyn Fn(Arc<ProcessTree>)>;

thread_local! {
    static HOOK: std::cell::RefCell<Option<Hook>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f` with every [`output_std`] on this thread handing its process tree to `hook`, so a blocking git
/// routine that starts commands itself can still have them cut by a stop.
pub fn with_hook<R>(hook: Hook, f: impl FnOnce() -> R) -> R {
    let before = HOOK.with(|h| h.borrow_mut().replace(hook));
    let out = f();
    HOOK.with(|h| *h.borrow_mut() = before);
    out
}

/// `command.output()`; under [`with_hook`] the child is a registered tree of its own.
pub fn output_std(command: &mut std::process::Command) -> std::io::Result<std::process::Output> {
    if HOOK.with(|h| h.borrow().is_none()) {
        return command.output();
    }
    use std::process::Stdio;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    ProcessTree::prepare_sync(command);
    let child = command.spawn()?;
    let tree = child.id();
    let tree = ProcessTree::join_sync(&child)
        .map(Arc::new)
        .map_err(|e| std::io::Error::other(format!("joining a process tree for pid {tree}: {e:#}")));
    if let Ok(tree) = &tree {
        HOOK.with(|h| h.borrow().as_ref().map(|hook| hook(tree.clone())));
    }
    let out = child.wait_with_output();
    if let Ok(tree) = &tree {
        tree.finished();
    }
    out
}

/// Whether anything is running in a process tree right now: the auto-clone batch restart
/// (`eligible/clone.rs`, docs/specs/agent/07.4-stopping-and-restarting.md) checks this before
/// restarting, so it never cuts a session the way `cut_all` does — it waits for the next pass
/// instead. Prunes dead entries first, same as [`cut_all`]; under test, only this thread's trees
/// count (see [`registry`]).
pub fn any_running() -> bool {
    let me = std::thread::current().id();
    let mut reg = registry().lock().unwrap();
    reg.retain(|(_, w)| w.strong_count() > 0);
    reg.iter()
        .filter(|(owner, _)| !cfg!(test) || *owner == me)
        .any(|(_, w)| w.strong_count() > 0)
}

/// Resets the process-wide flag and registry `cut_all` uses, so a test that exercises it
/// doesn't leave `stopping()` true, or stale entries behind, for whatever runs after it.
#[cfg(test)]
pub(crate) fn reset_for_tests() {
    set_stopping(false);
    let me = std::thread::current().id();
    registry().lock().unwrap().retain(|(owner, _)| *owner != me);
}

/// How many live trees this thread joined that the registry still holds, pruning dead entries first. The registry is
/// one process-wide list the parallel tests all add to and drop from, so a count of every entry moves under a test
/// that only looks at its own trees.
#[cfg(test)]
pub(crate) fn registered_count() -> usize {
    let me = std::thread::current().id();
    let mut reg = registry().lock().unwrap();
    reg.retain(|(_, w)| w.strong_count() > 0);
    reg.iter().filter(|(owner, _)| *owner == me).count()
}

impl ProcessTree {
    /// Sets `command` up so the child it spawns starts its own tree. On Linux and macOS that
    /// means the process group itself (`process_group(0)`); call this before `.spawn()`. Windows
    /// needs nothing here — its tree (a Job object) is created after spawn, in [`join`].
    ///
    /// [`join`]: ProcessTree::join
    pub fn prepare(command: &mut Command) {
        #[cfg(not(windows))]
        command.process_group(0);
        #[cfg(windows)]
        let _ = command;
    }

    /// Puts `child` in a fresh tree, right after it's spawned: a Job object on Windows, assigned
    /// to it now; the process group [`prepare`] already put it in on Linux and macOS. Registers
    /// the tree so [`cut_all`] can reach it for as long as it stays alive.
    ///
    /// [`prepare`]: ProcessTree::prepare
    pub fn join(child: &Child) -> Result<Arc<Self>> {
        let pid = child.id().context("the session has already exited")?;
        let group = platform::Group::join(child)?;
        let tree = Arc::new(Self {
            cut: AtomicBool::new(false),
            done: AtomicBool::new(false),
            group,
            pid,
        });
        Self::register(&tree);
        Ok(tree)
    }

    /// Adds `tree` to the trees [`cut_all`] reaches. [`join`] does it itself; a tree from [`join_sync`] isn't in it
    /// until this is called, so a restart left a check's shell and everything under it running on Linux and macOS,
    /// where a process group outlives the agent (Windows' Job object dies with it). Retaskable.com saw eight runs
    /// of one hung test pile up that way, one per restart (2026-11-15).
    ///
    /// [`join`]: ProcessTree::join
    /// [`join_sync`]: ProcessTree::join_sync
    pub fn register(tree: &Arc<Self>) {
        registry()
            .lock()
            .unwrap()
            .push((std::thread::current().id(), Arc::downgrade(tree)));
    }

    /// The same as [`prepare`], for a plain `std::process::Command` spawned synchronously —
    /// `proc::run_command_with_timeout`'s shell has no Tokio runtime to spawn a [`Command`] into.
    ///
    /// [`prepare`]: ProcessTree::prepare
    pub fn prepare_sync(command: &mut std::process::Command) {
        #[cfg(not(windows))]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(windows)]
        let _ = command;
    }

    /// The same as [`join`], for the `std::process::Child` [`prepare_sync`] set up.
    ///
    /// [`join`]: ProcessTree::join
    /// [`prepare_sync`]: ProcessTree::prepare_sync
    pub fn join_sync(child: &std::process::Child) -> Result<Self> {
        Ok(Self {
            cut: AtomicBool::new(false),
            done: AtomicBool::new(false),
            group: platform::Group::join_sync(child)?,
            pid: child.id(),
        })
    }

    /// Marks this tree as cut by the agent itself (a restart or Quit), not something that died
    /// or crashed on its own — read back by [`was_cut`]. Call before killing it.
    ///
    /// [`was_cut`]: ProcessTree::was_cut
    pub fn cut(&self) {
        self.cut.store(true, Ordering::SeqCst);
    }

    /// Records that the tree's process has exited and been reaped, so a later kill leaves it alone.
    pub fn finished(&self) {
        self.done.store(true, Ordering::SeqCst);
    }

    /// Whether [`cut`] has been called on this tree.
    ///
    /// [`cut`]: ProcessTree::cut
    pub fn was_cut(&self) -> bool {
        self.cut.load(Ordering::SeqCst)
    }

    /// The process the tree was made for.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Kills the group of a process an earlier agent started with [`prepare`], once the caller knows it's still that one.
    /// Nothing on Windows, whose Job object ended it with that agent.
    ///
    /// [`prepare`]: ProcessTree::prepare
    pub fn end_group(pid: u32, limit: Duration) {
        #[cfg(not(windows))]
        platform::Group::of(pid).kill_and_wait(limit);
        #[cfg(windows)]
        let _ = (pid, limit);
    }

    /// Kills everything in the tree and waits for it to be gone, up to `limit`. Returns whether
    /// it went within that time.
    pub fn kill_and_wait(&self, limit: Duration) -> bool {
        if self.done.load(Ordering::SeqCst) {
            return true;
        }
        self.group.kill_and_wait(limit)
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        registry().lock().unwrap().retain(|(_, w)| w.strong_count() > 0);
    }
}

#[cfg(windows)]
mod platform {
    use std::mem::size_of;
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, bail};
    use tokio::process::Child;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_LIMIT_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    };

    /// A Job object the child (and everything it spawns) was assigned to, with
    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` set so closing its last handle — on a drop — kills
    /// whatever is still in it.
    pub(super) struct Group(HANDLE);

    // A job handle is a reference to a kernel object, not something tied to the thread that
    // created it: querying, terminating or closing it from another thread (e.g. inside
    // `spawn_blocking`) is fine.
    unsafe impl Send for Group {}
    unsafe impl Sync for Group {}

    impl Group {
        pub(super) fn join(child: &Child) -> Result<Self> {
            let process = child.raw_handle().context("the session has already exited")? as HANDLE;
            Self::join_handle(process)
        }

        pub(super) fn join_sync(child: &std::process::Child) -> Result<Self> {
            use std::os::windows::io::AsRawHandle;
            Self::join_handle(child.as_raw_handle() as HANDLE)
        }

        /// Creates a Job object, sets its kill-on-close limit, and assigns `process` to it — the
        /// part [`join`] and [`join_sync`] share once each has its own child's raw handle.
        ///
        /// [`join`]: Group::join
        /// [`join_sync`]: Group::join_sync
        fn join_handle(process: HANDLE) -> Result<Self> {
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if job.is_null() {
                bail!("creating the job object: {}", std::io::Error::last_os_error());
            }
            let group = Self(job);

            let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
                BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
                ..Default::default()
            };
            let ok = unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                bail!(
                    "setting the job object's kill-on-close limit: {}",
                    std::io::Error::last_os_error()
                );
            }

            let ok = unsafe { AssignProcessToJobObject(job, process) };
            if ok == 0 {
                bail!(
                    "assigning the session to its job object: {}",
                    std::io::Error::last_os_error()
                );
            }
            Ok(group)
        }

        pub(super) fn kill_and_wait(&self, limit: Duration) -> bool {
            unsafe { TerminateJobObject(self.0, 1) };
            let start = Instant::now();
            loop {
                if self.active_processes() == 0 {
                    return true;
                }
                if start.elapsed() >= limit {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        /// The job's active process count, via `JobObjectBasicAccountingInformation`. A failed
        /// query reports 1 (treated as "still has something in it") rather than 0, so a transient
        /// failure can't be mistaken for the tree already being gone.
        fn active_processes(&self) -> u32 {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as *mut _,
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 { 1 } else { info.ActiveProcesses }
        }
    }

    impl Drop for Group {
        fn drop(&mut self) {
            // `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`: closing the job's last handle terminates
            // whatever is still running in it — this is how dropping the tree takes it with it.
            unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result};
    use tokio::process::Child;

    /// The process group id `ProcessTree::prepare`'s `process_group(0)` put the child in (its
    /// own pid, since `process_group(0)` makes it its own group leader).
    pub(super) struct Group(u32);

    impl Group {
        pub(super) fn join(child: &Child) -> Result<Self> {
            Ok(Self(child.id().context("the session has already exited")?))
        }

        pub(super) fn join_sync(child: &std::process::Child) -> Result<Self> {
            Ok(Self(child.id()))
        }

        pub(super) fn of(pid: u32) -> Self {
            Self(pid)
        }

        pub(super) fn kill_and_wait(&self, limit: Duration) -> bool {
            let start = Instant::now();
            // An engine runs its shell commands in groups of their own, which a signal to its group doesn't reach: they
            // are found by parent while the engine is still there to be one.
            let mut under = crate::lanes::descendants_of(self.0);
            signal(self.0, &under, libc::SIGTERM);
            if wait_until_gone(self.0, &under, start, limit / 2) {
                return true;
            }
            let more = crate::lanes::descendants_of(self.0);
            under.extend(more);
            signal(self.0, &under, libc::SIGKILL);
            wait_until_gone(self.0, &under, start, limit)
        }
    }

    fn signal(pgid: u32, under: &[u32], signal: i32) {
        if let Ok(pgid) = i32::try_from(pgid) {
            let _ = crate::proc_table::signal(-pgid, signal);
        }
        for pid in under.iter().filter_map(|p| i32::try_from(*p).ok()) {
            let _ = crate::proc_table::signal(pid, signal);
        }
    }

    /// Whether anything in `pgid`, or one of `under`, is still actually running. A killed process whose parent never
    /// reaps it (nothing here waits on the grandchildren the direct child spawned, nor, while
    /// this is polling, on the direct child itself) lingers as a zombie: still in the process
    /// table with `pgid` intact, so `kill -0` on the group keeps succeeding forever even once
    /// every process in it is dead. A zombie can't run anything, so it's excluded here by
    /// checking each process's state instead of just whether the group still resolves to one.
    fn alive(pgid: u32, under: &[u32]) -> bool {
        crate::proc_table::all()
            .map(|all| {
                all.iter()
                    .any(|p| (p.pgid == pgid || under.contains(&p.pid)) && p.state != 'Z')
            })
            .unwrap_or(false)
    }

    fn wait_until_gone(pgid: u32, under: &[u32], start: Instant, budget: Duration) -> bool {
        loop {
            if !alive(pgid, under) {
                return true;
            }
            if start.elapsed() >= budget {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use super::*;

    use crate::test_support::wait_for_first_tick;

    /// As an engine's shell tool does: the command gets a process group of its own.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn kill_and_wait_takes_a_command_in_a_group_of_its_own() {
        let mut command = tokio::process::Command::new("sh");
        command
            .args(["-c", "setsid sleep 61.5 & echo started; wait"])
            .stdout(Stdio::piped());
        ProcessTree::prepare(&mut command);
        let child = command.spawn().unwrap();
        let tree = ProcessTree::join(&child).unwrap();
        let running = || {
            let all = crate::proc_table::all().unwrap();
            all.iter().any(|p| p.args == "sleep 61.5" && p.state != 'Z')
        };
        let start = Instant::now();
        while !running() {
            assert!(start.elapsed() < Duration::from_secs(5), "it never started");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(tree.kill_and_wait(Duration::from_secs(5)));
        assert!(!running());
    }

    #[tokio::test]
    async fn kill_and_wait_takes_the_whole_tree_including_a_grandchild_within_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, args, ticks) = crate::test_support::grandchild_tick_command(dir.path());
        let mut cmd = Command::new(bin);
        cmd.args(&args)
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        ProcessTree::prepare(&mut cmd);
        let child = cmd.spawn().unwrap();
        let tree = ProcessTree::join(&child).unwrap();

        wait_for_first_tick(&ticks);
        let size_before_kill = std::fs::metadata(&ticks).unwrap().len();

        let started = Instant::now();
        assert!(tree.kill_and_wait(Duration::from_secs(5)));
        assert!(started.elapsed() < Duration::from_secs(5));

        let size_right_after = std::fs::metadata(&ticks).unwrap().len();
        std::thread::sleep(Duration::from_millis(400));
        let size_later = std::fs::metadata(&ticks).unwrap().len();
        assert!(size_right_after >= size_before_kill);
        assert_eq!(
            size_right_after, size_later,
            "the grandchild kept touching its file after the kill"
        );
    }

    /// A command that exits right away, already joined to a tree: for tests that only care what
    /// happens once a session has ended.
    fn spawn_exited_tree() -> (tempfile::TempDir, tokio::process::Child, Arc<ProcessTree>) {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(if cfg!(windows) { "cmd" } else { "true" });
        if cfg!(windows) {
            cmd.args(["/C", "exit 0"]);
        }
        cmd.current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        ProcessTree::prepare(&mut cmd);
        let child = cmd.spawn().unwrap();
        let tree = ProcessTree::join(&child).unwrap();
        (dir, child, tree)
    }

    #[tokio::test]
    async fn was_cut_is_false_until_cut_is_called() {
        let (_dir, mut child, tree) = spawn_exited_tree();
        let _ = child.wait().await;

        assert!(!tree.was_cut());
        tree.cut();
        assert!(tree.was_cut());
    }

    #[tokio::test]
    async fn cut_all_takes_every_registered_tree_including_grandchildren_and_sets_stopping() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let (bin_a, args_a, ticks_a) = crate::test_support::grandchild_tick_command(dir_a.path());
        let (bin_b, args_b, ticks_b) = crate::test_support::grandchild_tick_command(dir_b.path());

        let mut cmd_a = Command::new(bin_a);
        cmd_a
            .args(&args_a)
            .current_dir(dir_a.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        ProcessTree::prepare(&mut cmd_a);
        let child_a = cmd_a.spawn().unwrap();
        let tree_a = ProcessTree::join(&child_a).unwrap();

        let mut cmd_b = Command::new(bin_b);
        cmd_b
            .args(&args_b)
            .current_dir(dir_b.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        ProcessTree::prepare(&mut cmd_b);
        let child_b = cmd_b.spawn().unwrap();
        let tree_b = ProcessTree::join(&child_b).unwrap();

        wait_for_first_tick(&ticks_a);
        wait_for_first_tick(&ticks_b);

        cut_all();
        assert!(stopping());
        assert!(tree_a.was_cut());
        assert!(tree_b.was_cut());
        // A tick already being written as the job was cut can still land on a busy computer.
        std::thread::sleep(Duration::from_millis(150));

        let size_a_right_after = std::fs::metadata(&ticks_a).unwrap().len();
        let size_b_right_after = std::fs::metadata(&ticks_b).unwrap().len();
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(
            size_a_right_after,
            std::fs::metadata(&ticks_a).unwrap().len(),
            "a's grandchild kept ticking after cut_all"
        );
        assert_eq!(
            size_b_right_after,
            std::fs::metadata(&ticks_b).unwrap().len(),
            "b's grandchild kept ticking after cut_all"
        );

        reset_for_tests();
    }

    /// The tests share one process: a `cut_all` on another test's thread must leave this one's tree running (it used to
    /// end that test's session `interrupted`) and must not make this thread see `stopping()`.
    #[tokio::test]
    async fn a_cut_all_on_another_thread_leaves_this_threads_trees_alone() {
        let (_dir, mut child, tree) = spawn_exited_tree();
        std::thread::spawn(|| {
            cut_all();
            assert!(stopping());
        })
        .join()
        .unwrap();
        assert!(!tree.was_cut());
        assert!(!stopping());
        let _ = child.wait().await;
    }

    #[tokio::test]
    async fn a_tree_that_ended_on_its_own_leaves_the_registry() {
        let (_dir, mut child, tree) = spawn_exited_tree();
        let weak = Arc::downgrade(&tree);
        let _ = child.wait().await;

        let before = registered_count();
        assert!(weak.strong_count() > 0, "the tree is still registered while it's held");
        drop(tree);
        let after = registered_count();

        assert_eq!(weak.strong_count(), 0);
        assert_eq!(
            after,
            before - 1,
            "dropping the tree removed exactly it from the registry"
        );
    }

    /// The registry is shared by every parallel test; another thread joining and dropping trees while this one counts
    /// must not move this thread's count (it made the test above fail now and then).
    #[test]
    fn registered_count_ignores_trees_other_threads_hold() {
        let before = registered_count();
        let (joined_tx, joined_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let other = std::thread::spawn(move || {
            let mut cmd = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" });
            if cfg!(windows) {
                cmd.args(["/C", "exit 0"]);
            }
            cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            ProcessTree::prepare_sync(&mut cmd);
            let mut child = cmd.spawn().unwrap();
            let tree = Arc::new(ProcessTree::join_sync(&child).unwrap());
            ProcessTree::register(&tree);
            joined_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            let _ = child.wait();
            drop(tree);
        });
        joined_rx.recv().unwrap();
        assert_eq!(registered_count(), before, "another thread's tree was counted here");
        release_tx.send(()).unwrap();
        other.join().unwrap();
        assert_eq!(registered_count(), before);
    }
}
