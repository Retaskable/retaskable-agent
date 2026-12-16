//! The implementer's kept answer: saved when the change opens, read back by the review and the merge.
use super::answer::*;
use crate::implementer::ImplementerResult;

fn result(json: serde_json::Value) -> ImplementerResult {
    serde_json::from_value(json).unwrap()
}

#[test]
fn the_answer_is_kept_beside_the_projects_state() {
    let p = path(std::path::Path::new("data"), "proj", "item-1");
    assert_eq!(
        p,
        std::path::Path::new("data")
            .join("projects")
            .join("proj")
            .join("answers")
            .join("item-1.json")
    );
}

#[test]
fn a_saved_answer_reads_back_with_its_description_playtest_and_item_state() {
    let dir = tempfile::tempdir().unwrap();
    let r = result(serde_json::json!({
        "status": "pr_opened",
        "summary": "Did it",
        "sliceDescription": "The slice",
        "itemDone": false,
        "remaining": "the rest",
        "playtest": {"what": "the page", "steps": ["open it", "click"]},
    }));
    save(dir.path(), "proj", "item-1", &r);
    let a = load(dir.path(), "proj", "item-1").unwrap();
    assert_eq!(a.summary, "Did it");
    assert_eq!(a.slice_description, "The slice");
    assert_eq!(a.item_done, Some(false));
    assert_eq!(a.remaining.as_deref(), Some("the rest"));
    let t = a.playtest.unwrap();
    assert_eq!(t.what, "the page");
    assert_eq!(t.steps, ["open it", "click"]);
}

#[test]
fn an_answer_without_a_playtest_reads_back_without_one() {
    let dir = tempfile::tempdir().unwrap();
    save(
        dir.path(),
        "proj",
        "item-1",
        &result(serde_json::json!({"status": "pr_opened", "summary": "s"})),
    );
    let a = load(dir.path(), "proj", "item-1").unwrap();
    assert_eq!(a.playtest, None);
    assert_eq!(a.item_done, None);
    assert_eq!(a.slice_description, "");
}

#[test]
fn a_later_answer_replaces_the_earlier_and_items_keep_their_own() {
    let dir = tempfile::tempdir().unwrap();
    let mk = |s: &str| result(serde_json::json!({"status": "pr_opened", "summary": s}));
    save(dir.path(), "proj", "a", &mk("first"));
    save(dir.path(), "proj", "b", &mk("other"));
    save(dir.path(), "proj", "a", &mk("second"));
    assert_eq!(load(dir.path(), "proj", "a").unwrap().summary, "second");
    assert_eq!(load(dir.path(), "proj", "b").unwrap().summary, "other");
}

#[test]
fn an_answer_never_kept_or_unreadable_loads_as_none() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load(dir.path(), "proj", "missing"), None);
    let file = path(dir.path(), "proj", "bad");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{not json").unwrap();
    assert_eq!(load(dir.path(), "proj", "bad"), None);
}
