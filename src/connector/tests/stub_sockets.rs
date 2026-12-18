//! A project this computer has no checkout of gets its socket once eligible.rs finds it, and loses it when it is gone.
use super::*;
use crate::eligible::Stub;

fn stub(id: &str, repo: &str) -> Stub {
    Stub {
        id: id.into(),
        repo: repo.into(),
        organisation_slug: Some("acme".into()),
        organisation_id: None,
        base_branch: None,
    }
}

#[tokio::test]
async fn a_stub_added_after_start_gets_a_socket_with_a_hello_that_has_no_backlog_path() {
    let (url, _, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let view = view(&["one"]);
    let c = start_connector(&url, store, &view, dir.path());
    let mut first = next(&mut rx).await;
    assert_eq!(first.uri, "/api/agents/connect?project=one");
    read(&mut first).await;

    view.stubs.replace(vec![stub("later", "acme/later")], vec![]);
    let mut late = next(&mut rx).await;
    assert_eq!(late.uri, "/api/agents/connect?project=later");
    let hello = read(&mut late).await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["project"]["githubRepo"], "acme/later");
    assert_eq!(hello["project"]["codeHostRef"], "acme/later");
    assert_eq!(hello["project"]["organisationSlug"], "acme");
    assert!(hello["project"].get("backlogPath").is_none(), "{hello}");
    assert_eq!(read(&mut late).await["type"], "snapshot");
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_stub_that_leaves_the_list_has_its_socket_closed_and_the_connection_count_comes_down() {
    let (url, _, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let view = view(&["one"]);
    view.stubs.replace(vec![stub("later", "acme/later")], vec![]);
    let c = start_connector(&url, store, &view, dir.path());
    let mut first = next(&mut rx).await;
    read(&mut first).await;
    let mut late = next(&mut rx).await;
    assert_eq!(late.uri, "/api/agents/connect?project=later");
    read(&mut late).await;

    view.stubs.replace(vec![], vec![]);
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match late.ws.next().await {
                None | Some(Err(_) | Ok(Message::Close(_))) => return,
                Some(Ok(_)) => {}
            }
        }
    })
    .await;
    assert!(ended.is_ok(), "the stub's socket stays open");
    assert!(
        tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .is_err(),
        "it must not reconnect"
    );
    assert!(view.stubs.get("later").is_none());
    c.stop(Duration::from_secs(1)).await;
}
