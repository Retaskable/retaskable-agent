use super::*;
use crate::backlog::tests::store;

fn owed(by: Option<&str>) -> Owed {
    Owed {
        item: "a".into(),
        remaining: "the rest".into(),
        title: "  Plan title  ".into(),
        by: by.map(str::to_string),
        since: 1,
    }
}

#[tokio::test]
async fn revise_sends_the_plans_id_and_the_trimmed_title_and_reads_what_the_store_did() {
    for (word, want) in [
        ("applied", Revised::Applied),
        ("waiting", Revised::Waiting),
        ("repeat", Revised::Repeat),
    ] {
        let (base, seen) = store(200, json!({ "value": { "revised": word } })).await;
        let got = Client::new(base)
            .revise(1, Some("tok"), "draft-9", &owed(Some("ann")))
            .await
            .unwrap();
        assert_eq!(got, want);
        let body = seen.lock().unwrap()[0].clone();
        assert_eq!(body["op"], "revise");
        assert_eq!(
            body["args"],
            json!({ "id": "a", "remaining": "the rest", "draftId": "draft-9", "title": "Plan title", "by": "ann" })
        );
    }
}

#[tokio::test]
async fn revise_leaves_out_by_when_nobody_asked_and_cuts_a_long_title_at_300_units() {
    let (base, seen) = store(200, json!({ "value": { "revised": "applied" } })).await;
    let mut o = owed(None);
    o.title = "é".repeat(400);
    Client::new(base).revise(1, None, "d", &o).await.unwrap();
    let args = seen.lock().unwrap()[0]["args"].clone();
    assert!(args.get("by").is_none());
    assert_eq!(args["title"].as_str().unwrap().chars().count(), 300);
}

#[tokio::test]
async fn revise_with_an_answer_it_cannot_read_is_an_error_not_a_revision() {
    let (base, _) = store(200, json!({ "value": { "revised": "maybe" } })).await;
    let err = Client::new(base).revise(1, None, "d", &owed(None)).await.unwrap_err();
    assert!(matches!(err, BacklogError::BadAnswer { .. }), "{err:?}");
}

#[tokio::test]
async fn item_is_the_one_listed_or_none_and_a_failure_is_never_none() {
    let (base, seen) = store(200, json!({ "value": [{ "id": "a", "title": "T" }] })).await;
    let item = Client::new(base).item(1, None, "a").await.unwrap().unwrap();
    assert_eq!(item["id"], "a");
    let body = seen.lock().unwrap()[0].clone();
    assert_eq!(
        (body["op"].clone(), body["args"].clone()),
        (json!("list"), json!({ "ids": ["a"] }))
    );

    let (base, _) = store(200, json!({ "value": [] })).await;
    assert!(Client::new(base).item(1, None, "a").await.unwrap().is_none());

    let (base, _) = store(500, json!({ "error": "boom" })).await;
    assert!(Client::new(base).item(1, None, "a").await.is_err());
}

#[tokio::test]
async fn reopen_for_fix_is_true_only_when_the_store_says_reopened() {
    for (reply, want) in [
        (json!({ "reopened": true }), true),
        (json!({ "reopened": false }), false),
        (json!({}), false),
        (json!({ "reopened": "yes" }), false),
    ] {
        let (base, seen) = store(200, json!({ "value": reply })).await;
        let got = Client::new(base)
            .reopen_for_fix(1, None, "a", "  fix it  ", Some("ann"))
            .await
            .unwrap();
        assert_eq!(got, want);
        let body = seen.lock().unwrap()[0].clone();
        assert_eq!(body["op"], "reopen");
        assert_eq!(body["args"], json!({ "id": "a", "notes": "fix it", "by": "ann" }));
    }
}

#[tokio::test]
async fn reopen_for_fix_leaves_out_by_and_cuts_notes_at_4000_units() {
    let (base, seen) = store(200, json!({ "value": { "reopened": true } })).await;
    let notes = "x".repeat(5000);
    Client::new(base)
        .reopen_for_fix(1, None, "a", &notes, None)
        .await
        .unwrap();
    let args = seen.lock().unwrap()[0]["args"].clone();
    assert!(args.get("by").is_none());
    assert_eq!(args["notes"].as_str().unwrap().len(), 4000);
}
