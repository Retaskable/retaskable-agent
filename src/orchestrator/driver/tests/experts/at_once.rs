//! An expert command that comes in while a lap runs is carried out between its steps (`Machine::hear_experts`).
use super::*;

#[tokio::test]
async fn a_command_is_carried_out_without_a_lap() {
    let mut x = ex().await;
    x.start("s1", "Fix it");
    assert_eq!(x.answer("s1").await["type"], "ack");
    x.until("the turn", |x| x.detail(ID).as_deref() == Some("expert_idle"))
        .await;
    let reads = x.st.count("list");
    x.end("e1", ID, "discard");
    x.rig.machine.hear_experts().await;
    x.drain();
    assert!(x.heard.iter().any(|a| a["id"] == "e1" && a["type"] == "ack"));
    assert_eq!(x.st.count("list"), reads, "no poll came first");
    // With no command waiting it asks the store nothing.
    let asked = x.st.ops.lock().unwrap().len();
    x.rig.machine.hear_experts().await;
    assert_eq!(x.st.ops.lock().unwrap().len(), asked);
}

#[tokio::test]
async fn a_command_before_the_first_read_waits_for_it() {
    let mut x = ex().await;
    x.start("s1", "Fix it");
    x.rig.machine.hear_experts().await;
    x.drain();
    assert!(x.heard.is_empty() && x.st.count("add") == 0);
    assert_eq!(x.answer("s1").await["type"], "ack");
}

#[tokio::test]
async fn a_command_that_comes_in_mid_lap_is_answered_in_that_lap() {
    let mut x = ex_projects(2, 2).await;
    x.start("s1", "Fix it");
    x.answer("s1").await;
    x.until("the turn", |x| x.detail(ID).as_deref() == Some("expert_idle"))
        .await;
    // Pressed while the first project reports, when the lap's own look at the expert sessions is over.
    let commands = x.rig.machine.links.item_commands.clone();
    *x.st.on_health.lock().unwrap() = Some(Box::new(move || {
        commands.push_expert(ExpertCommand {
            project: "p0".into(),
            command_id: "e1".into(),
            by: "ada".into(),
            action: ExpertAction::End {
                item: ID.into(),
                outcome: "discard".into(),
            },
        });
    }));
    x.rig.machine.pass().await;
    x.drain();
    assert!(x.st.on_health.lock().unwrap().is_none(), "pressed in this lap");
    assert!(x.heard.iter().any(|a| a["id"] == "e1" && a["type"] == "ack"));
}
