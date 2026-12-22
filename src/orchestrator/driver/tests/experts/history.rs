//! What the loop leaves in the live snapshot for `session_history`, which is answered off the loop: whether a turn is
//! running and who started the session.
use super::*;
use crate::expert::history::Held;

fn held(x: &Ex, item: &str) -> Option<Held> {
    let live = x.rig.live.snapshot();
    let items = &live.projects.get("p0")?.items;
    items.iter().find(|i| i.id == item)?.held.clone()
}

#[tokio::test]
async fn the_snapshot_says_who_started_a_session_and_whether_its_turn_is_running() {
    let mut x = ex().await;
    x.host.hold.store(true, Ordering::SeqCst);
    x.start("s1", "fix it");
    x.answer("s1").await;
    x.until("running", |x| x.jobs().len() == 1).await;
    let of = |running| {
        Some(Held {
            started_by: "ada".into(),
            running,
        })
    };
    assert_eq!(held(&x, ID), of(true));
    x.host.go.notify_one();
    x.until("idle", |x| x.detail(ID).as_deref() == Some("expert_idle"))
        .await;
    assert_eq!(held(&x, ID), of(false));
}
