//! Cloning every current stub by itself, in a batch (agent-settings.md section 4.9): `mod.rs`'s `run_once` calls
//! [`pass`] after each list read that succeeds. Each stub is cloned one at a time through the same one-add-at-a-time
//! lock a manual resume or an expert start uses (`add_project::promote`), so a concurrent one simply wins the slot —
//! that stub is skipped here, not failed, and tried again at the next pass. At most one restart covers the whole
//! pass, never one per project, and only once nothing is running (`process_tree::any_running`,
//! docs/specs/agent/07.4-stopping-and-restarting.md point 23): when something is, the restart stays owed into the
//! next pass, even one that clones nothing new itself.
use std::sync::Arc;

use crate::add_project::promote;
use crate::process_tree;
use crate::view::AgentView;

/// Clones every stub this pass found, one at a time. A failed clone stays a stub, marked by [`promote::finish`]
/// ("Can't clone: <why>") and tried again next pass; it never stops the rest of the batch. Returns whether at
/// least one stub cloned successfully.
async fn clone_all(view: &Arc<AgentView>) -> bool {
    let mut any = false;
    for stub in view.stubs.list() {
        let started = match promote::start(view, &stub.id) {
            Ok(started) => started,
            // Someone else's slot (a manual resume or expert start), or it's gone already: next pass tries again.
            Err(_why) => continue,
        };
        if promote::finish(view, &stub.id, started).await.is_ok() {
            view.stubs.remove(&stub.id);
            any = true;
        }
    }
    any
}

/// One batch pass: clones every current stub, then asks for the restart this pass or an earlier deferred one
/// owes. Returns whether a restart is still owed afterwards (something was still running).
pub async fn pass(view: &Arc<AgentView>, owed_before: bool) -> bool {
    let cloned = clone_all(view).await;
    let owed = owed_before || cloned;
    if !owed {
        return false;
    }
    if process_tree::any_running() {
        return true;
    }
    if let Some(adder) = view.add_project.get() {
        adder.restart_now();
    }
    false
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::add_project::AddProject;
    use crate::add_project::tests::{LEAKY, make_repo};
    use crate::eligible::Stub;
    use crate::env::Env;
    use crate::repo::RepoSummary;
    use crate::repo_picker::RepoPicker;
    use crate::view::AgentView;

    type Jobs = Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>>;

    /// A minimal rig for the batch: an `AddProject` whose clone either always works or always fails, with its jobs
    /// run by hand so a test sees the stub still "working" before it lands, and a view with the given stubs.
    struct Rig {
        dir: tempfile::TempDir,
        add: Arc<AddProject>,
        restarts: Arc<AtomicUsize>,
        jobs: Jobs,
    }

    impl Rig {
        fn new(clone_fails: bool) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("data")).unwrap();
            let restarts = Arc::new(AtomicUsize::new(0));
            let jobs: Jobs = Arc::default();
            let (r, j) = (restarts.clone(), jobs.clone());
            // HOME, so the very first clone (nothing in config.json yet to clone beside) has somewhere real to land;
            // every stub after the first clones beside the one before it instead (`add_project::clone_dir`).
            let home = dir.path().join("home");
            std::fs::create_dir_all(&home).unwrap();
            let add = AddProject::with(
                dir.path().join("data"),
                Env::from_pairs([("GH_TOKEN", LEAKY), ("HOME", home.to_string_lossy().as_ref())]),
                RepoPicker::with(
                    Box::new(|| Ok(vec!["Org".into()])),
                    Box::new(|owner| {
                        Ok(vec![RepoSummary {
                            name_with_owner: format!("{owner}/app"),
                            description: None,
                            visibility: "PRIVATE".into(),
                            is_fork: false,
                        }])
                    }),
                    Box::new(std::time::Instant::now),
                ),
                Box::new(move |repo, dest| {
                    if clone_fails {
                        anyhow::bail!("Couldn't clone {repo}: remote: Repository not found.");
                    }
                    make_repo(dest, None);
                    Ok(())
                }),
                Box::new(|_| Some("trunk".to_string())),
                Box::new(move |job| j.lock().unwrap().push(job)),
                Box::new(move || {
                    r.fetch_add(1, Ordering::SeqCst);
                }),
            );
            Self {
                dir,
                add,
                restarts,
                jobs,
            }
        }

        fn config(&self) -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(self.dir.path().join("data/config.json")).unwrap()).unwrap()
        }

        /// Runs every job the add hands over, as its own thread would, for as long as the test runs: `clone_all`
        /// queues one stub's job at a time and waits for it before starting the next, so a single one-shot drain
        /// (as `promote.rs`'s own tests use for a single stub) isn't enough for a batch of several.
        fn keep_running_jobs(&self) {
            let jobs = self.jobs.clone();
            tokio::spawn(async move {
                loop {
                    let ready: Vec<_> = jobs.lock().unwrap().drain(..).collect();
                    for job in ready {
                        job();
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            });
        }
    }

    fn stub(id: &str, repo: &str) -> Stub {
        Stub {
            id: id.into(),
            repo: repo.into(),
            organisation_slug: None,
            organisation_id: None,
            base_branch: None,
        }
    }

    fn view_with(rig: &Rig, stubs: Vec<Stub>) -> Arc<AgentView> {
        let v = AgentView::blank();
        v.add_project.set(rig.add.clone());
        v.stubs.replace(stubs, vec![]);
        Arc::new(v)
    }

    #[tokio::test]
    async fn clone_all_clones_every_stub_and_removes_each_one_it_lands() {
        let rig = Rig::new(false);
        rig.keep_running_jobs();
        let view = view_with(&rig, vec![stub("app", "Org/app"), stub("other", "Org/other")]);
        assert!(clone_all(&view).await);
        assert!(view.stubs.list().is_empty());
        let cfg = rig.config();
        let repos: Vec<_> = cfg["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["githubRepo"].clone())
            .collect();
        assert_eq!(repos, vec!["Org/app", "Org/other"]);
        assert_eq!(
            rig.restarts.load(Ordering::SeqCst),
            0,
            "clone_all never restarts by itself"
        );
    }

    #[tokio::test]
    async fn a_failed_clone_is_kept_as_a_stub_with_why_and_does_not_stop_the_rest_of_the_batch() {
        let rig = Rig::new(true);
        rig.keep_running_jobs();
        let view = view_with(&rig, vec![stub("app", "Org/app")]);
        assert!(!clone_all(&view).await);
        assert!(view.stubs.get("app").is_some(), "kept, to try again next pass");
        assert!(
            view.stubs
                .clone_failure("app")
                .unwrap()
                .contains("Repository not found")
        );
    }

    #[tokio::test]
    async fn a_stub_someone_else_is_already_cloning_is_skipped_not_failed() {
        let rig = Rig::new(false);
        let view = view_with(&rig, vec![stub("app", "Org/app"), stub("busy", "Org/busy")]);
        // Takes the one slot by hand, as a concurrent manual resume would (never drained: it stays mid-clone).
        assert_eq!(view.add_project.get().unwrap().start("Org/taken"), Ok(()));
        let any = clone_all(&view).await;
        assert!(!any, "the slot was taken, so nothing in this pass landed");
        assert!(view.stubs.get("app").is_some());
        assert!(view.stubs.get("busy").is_some());
    }

    #[tokio::test]
    async fn pass_restarts_once_for_the_whole_batch_not_once_per_project() {
        let rig = Rig::new(false);
        rig.keep_running_jobs();
        let view = view_with(&rig, vec![stub("app", "Org/app"), stub("other", "Org/other")]);
        assert!(!pass(&view, false).await);
        assert_eq!(rig.restarts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn pass_asks_for_no_restart_when_nothing_cloned_and_nothing_was_owed() {
        let rig = Rig::new(false);
        let view = view_with(&rig, vec![]);
        let owed = pass(&view, false).await;
        assert!(!owed);
        assert_eq!(rig.restarts.load(Ordering::SeqCst), 0);
    }

    /// A process that stays up for a few seconds, joined to a tree exactly as a real session's would be, so
    /// `any_running()` answers true while it's held.
    async fn spawn_running_tree() -> (tokio::process::Child, Arc<process_tree::ProcessTree>) {
        let mut cmd = tokio::process::Command::new(if cfg!(windows) { "ping" } else { "sleep" });
        if cfg!(windows) {
            cmd.args(["-n", "6", "127.0.0.1"]);
        } else {
            cmd.arg("5");
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        process_tree::ProcessTree::prepare(&mut cmd);
        let child = cmd.spawn().unwrap();
        let tree = process_tree::ProcessTree::join(&child).unwrap();
        (child, tree)
    }

    #[tokio::test]
    async fn a_restart_deferred_while_something_runs_stays_owed_and_fires_on_a_later_pass() {
        process_tree::reset_for_tests();
        let rig = Rig::new(false);
        rig.keep_running_jobs();
        let view = view_with(&rig, vec![stub("app", "Org/app")]);
        let (mut child, tree) = spawn_running_tree().await;
        assert!(process_tree::any_running());

        let owed = pass(&view, false).await;
        assert!(owed, "something cloned, but the restart waits for the running tree");
        assert_eq!(rig.restarts.load(Ordering::SeqCst), 0);
        assert!(
            view.stubs.list().is_empty(),
            "the clone itself isn't held back, only the restart"
        );

        tree.kill_and_wait(std::time::Duration::from_secs(5));
        let _ = child.wait().await;
        process_tree::reset_for_tests();
        assert!(!process_tree::any_running());

        // A later pass with nothing new to clone still fires the restart it was owed.
        let owed = pass(&view, owed).await;
        assert!(!owed);
        assert_eq!(rig.restarts.load(Ordering::SeqCst), 1);
    }
}
