//! A computer that takes only expert sessions (agent-settings.md section 3.1): every project holds its other work, and
//! an expert session starts and runs all the same.
use super::*;
use crate::expert_only::LiveExpertOnly;

#[tokio::test]
async fn every_project_is_held_while_expert_only_is_on_and_a_session_still_runs() {
    let mut x = ex_projects(2, 2).await;
    assert_eq!(x.rig.machine.paused().await, vec![false, false]);
    x.rig.machine.links.expert_only = LiveExpertOnly::from(true);
    assert_eq!(x.rig.machine.paused().await, vec![true, true]);
    started(&mut x).await;
    assert_eq!(x.detail(ID).as_deref(), Some("expert_idle"));
    assert_eq!(x.jobs().len(), 1);
}
