//! The stubs' sockets: a project this computer has no checkout of still has a hub, opened as soon as eligible.rs finds it
//! and closed when the project leaves the list. Each one is the same [`run`] a project's connection is.
use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::watch;
use tokio::task::JoinSet;

use super::{Cloud, run};

/// Keeps one connection per stub, for as long as it runs: those already kept at start (waiting for the first project to
/// connect, as the other projects do), then each one that appears, and the closing of one that is gone.
///
/// A computer with no checkouts has no first project: the agent's own hub is the projectless connection (`""`) while it
/// has no stubs, and a stub's once it has some (the site gives the agent's own hub to its first project). Both at once
/// would share that hub and each would keep replacing the other.
pub(super) async fn follow(cloud: Arc<Cloud>, mut first_opened: watch::Receiver<bool>) {
    let mut stubs = cloud.view.stubs.subscribe();
    let own = cloud.view.projects.is_empty();
    if !own {
        let _ = first_opened.wait_for(|o| *o).await;
    }
    let mut tasks = JoinSet::new(); // dropped with this task, which closes them all
    let mut live: HashMap<String, tokio::task::AbortHandle> = HashMap::new();
    loop {
        let mut wanted: Vec<String> = stubs
            .borrow_and_update()
            .iter()
            .map(|s| s.id.clone())
            // A project with a checkout has its own connection.
            .filter(|id| !cloud.view.projects.iter().any(|p| &p.id == id))
            .collect();
        if own && wanted.is_empty() {
            wanted.push(String::new());
        }
        live.retain(|id, task| {
            let keep = wanted.contains(id);
            if !keep {
                task.abort();
                if id.is_empty() {
                    tracing::info!(
                        "{}: closed: the owner's projects have the agent's own hub now",
                        cloud.label
                    );
                } else {
                    tracing::info!("{}: {id}: no longer one of the owner's projects: closed", cloud.label);
                }
            }
            keep
        });
        for id in wanted {
            live.entry(id.clone())
                .or_insert_with(|| tasks.spawn(run(cloud.clone(), id, None)));
        }
        if stubs.changed().await.is_err() {
            return;
        }
    }
}
