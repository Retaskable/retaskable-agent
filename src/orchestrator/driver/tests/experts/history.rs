//! What the loop leaves in the live snapshot for `session_history`, which is answered off the loop: whether a turn is
//! running, who started the session and the Claude Code session it continues.
use super::*;
use crate::expert::claude_sessions::Continued;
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
            continues: None,
        })
    };
    assert_eq!(held(&x, ID), of(true));
    x.host.go.notify_one();
    x.until("idle", |x| x.detail(ID).as_deref() == Some("expert_idle"))
        .await;
    assert_eq!(held(&x, ID), of(false));
}

#[tokio::test]
async fn the_snapshot_says_which_claude_code_session_is_continued() {
    let mut x = ex().await;
    x.host.claude.lock().unwrap().insert(
        "7f3a-session".into(),
        Continued {
            session_id: "7f3a-session".into(),
            file: "unused".into(),
            title: "Fix the login".into(),
            folder: "/work/login".into(),
            branch: None,
        },
    );
    x.send(
        "s1",
        "ada",
        ExpertAction::Start {
            request: "carry on".into(),
            continue_from: Some("7f3a-session".into()),
            engine: crate::engines::EngineId::Claude,
            model: None,
        },
    );
    x.answer("s1").await;
    let id = "expert-fix-the-login";
    x.until("idle", |x| x.detail(id).as_deref() == Some("expert_idle"))
        .await;
    assert_eq!(held(&x, id).unwrap().continues.as_deref(), Some("7f3a-session"));
}
