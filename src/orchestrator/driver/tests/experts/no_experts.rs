//! A computer that takes no expert sessions (agent-settings.md section 3.1): a start is refused, a session already here
//! carries on.
use super::*;
use crate::expert_only::LiveExpertOnly;

#[tokio::test]
async fn a_start_is_refused_while_no_experts_is_on_and_a_session_already_here_still_takes_a_message() {
    let mut x = ex().await;
    started(&mut x).await;
    let jobs = x.jobs().len();
    let mut cfg = crate::config::ConfigFile::default();
    cfg.machine.no_experts = Some(true);
    x.rig.machine.links.expert_only = LiveExpertOnly::from_config(&cfg, &crate::env::Env::empty());
    x.start("s2", "Another");
    let a = x.answer("s2").await;
    assert_eq!(a["type"], "nack", "{a}");
    assert_eq!(
        a["reason"],
        "This computer takes no expert sessions: start it on your expert computer."
    );
    x.say("m1", ID, "More", false);
    let a = x.answer("m1").await;
    assert_eq!(a["type"], "ack", "{a}");
    x.until("the message's turn", |x| x.jobs().len() > jobs).await;
}
