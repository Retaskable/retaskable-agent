//! The stubs' sockets: a project this computer has no checkout of still has a hub, opened as soon as eligible.rs finds it
//! and closed when the project leaves the list. Each one is the same [`run`] a project's connection is.
use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::watch;
use tokio::task::JoinSet;

use super::{Cloud, run};

/// Keeps one connection per stub, for as long as it runs: those already kept at start (waiting for the first project to
/// connect, as the other projects do), then each one that appears, and the closing of one that is gone.
pub(super) async fn follow(cloud: Arc<Cloud>, mut first_opened: watch::Receiver<bool>) {
    let mut stubs = cloud.view.stubs.subscribe();
    let _ = first_opened.wait_for(|o| *o).await;
    let mut tasks = JoinSet::new(); // dropped with this task, which closes them all
    let mut live: HashMap<String, tokio::task::AbortHandle> = HashMap::new();
    loop {
        let wanted: Vec<String> = stubs
            .borrow_and_update()
            .iter()
            .map(|s| s.id.clone())
            // A project with a checkout has its own connection.
            .filter(|id| !cloud.view.projects.iter().any(|p| &p.id == id))
            .collect();
        live.retain(|id, task| {
            let keep = wanted.contains(id);
            if !keep {
                task.abort();
                tracing::info!("{}: {id}: no longer one of the owner's projects: closed", cloud.label);
            }
            keep
        });
        for id in wanted {
            if !live.contains_key(&id) {
                let task = tasks.spawn(run(cloud.clone(), id.clone(), None));
                live.insert(id, task);
            }
        }
        if stubs.changed().await.is_err() {
            return;
        }
    }
}
