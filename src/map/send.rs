//! Sending the snapshot (docs/specs/app-map.md section 3): the store op `map_put { project, snapshot }`, and the note of which
//! commit was sent last, kept in the project's state folder so a restart does not send the same picture again.
use std::path::Path;

use serde_json::{Value, json};

use super::Snapshot;
use crate::backlog::{BacklogError, Client};

/// The file the last sent commit is kept in.
pub const SENT_FILE: &str = "map-sent.json";

/// The op's args. `proposed` limits ride on the parts only when `with_proposed`.
pub fn args(project: &str, snapshot: &Snapshot, with_proposed: bool) -> Value {
    let mut snap = snapshot.clone();
    if !with_proposed {
        for p in &mut snap.parts {
            p.proposed = None;
        }
    }
    json!({ "project": project, "snapshot": snap })
}

/// `map_put`. A store that does not take the proposed limits gets the snapshot once more without them.
pub async fn put(
    client: &Client,
    repo_id: u64,
    token: &str,
    project: &str,
    snapshot: &Snapshot,
) -> Result<(), BacklogError> {
    let proposals = snapshot.parts.iter().any(|p| p.proposed.is_some());
    match client
        .op_done(repo_id, Some(token), "map_put", args(project, snapshot, true))
        .await
    {
        Err(e) if proposals => {
            tracing::debug!("{project}: map_put with proposed limits refused ({e}); sending it without");
            client
                .op_done(repo_id, Some(token), "map_put", args(project, snapshot, false))
                .await
        }
        other => other,
    }
}

/// What the builder works out, as a number: a snapshot sent by an older builder is sent again for the same commit (2 added
/// `runsOn`), so a new field shows without waiting for the next merge.
pub const BUILDER: u64 = 2;

/// The commit whose snapshot was sent last, by this builder.
pub fn last_sent(dir: &Path) -> Option<String> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(SENT_FILE)).ok()?).ok()?;
    if v.get("builder")?.as_u64()? != BUILDER {
        return None;
    }
    v.get("commit")?.as_str().map(str::to_string)
}

pub fn note_sent(dir: &Path, commit: &str) -> anyhow::Result<()> {
    crate::fs_util::write_json_atomic(
        &dir.join(SENT_FILE),
        &json!({ "commit": commit, "builder": BUILDER }),
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::{Health, Kind, Part, Proposed, Totals};

    fn snap() -> Snapshot {
        Snapshot {
            v: 1,
            commit: "abc".into(),
            at: 5,
            parts: vec![Part {
                id: "src".into(),
                name: "Src".into(),
                about: "No description yet".into(),
                kind: Kind::Library,
                runs_on: None,
                paths: vec!["src".into()],
                lines: 10,
                files: 1,
                deps: 0,
                test_lines: 2,
                budget: None,
                measured: None,
                unused: vec![],
                health: Health::Unbudgeted,
                proposed: Some(Proposed { lines: 12, deps: 0 }),
            }],
            arrows: vec![],
            totals: Totals {
                lines: 10,
                files: 1,
                deps: 0,
            },
        }
    }

    #[test]
    fn the_op_args_are_the_store_shape_in_camel_case() {
        let a = args("o/r", &snap(), false);
        assert_eq!(
            a,
            json!({ "project": "o/r", "snapshot": {
                "v": 1, "commit": "abc", "at": 5,
                "parts": [{
                    "id": "src", "name": "Src", "about": "No description yet", "kind": "library",
                    "paths": ["src"], "lines": 10, "files": 1, "deps": 0, "testLines": 2,
                    "unused": [], "health": "unbudgeted"
                }],
                "arrows": [],
                "totals": { "lines": 10, "files": 1, "deps": 0 }
            }})
        );
        assert_eq!(
            args("o/r", &snap(), true)["snapshot"]["parts"][0]["proposed"],
            json!({ "lines": 12, "deps": 0 })
        );
    }

    #[test]
    fn a_snapshot_sent_by_an_older_builder_is_sent_again() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(SENT_FILE), r#"{"commit":"abc"}"#).unwrap();
        assert_eq!(last_sent(dir.path()), None);
        note_sent(dir.path(), "abc").unwrap();
        assert_eq!(last_sent(dir.path()).as_deref(), Some("abc"));
    }

    #[test]
    fn the_last_sent_commit_is_kept_and_a_missing_note_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(last_sent(dir.path()), None);
        note_sent(dir.path(), "abc123").unwrap();
        assert_eq!(last_sent(dir.path()).as_deref(), Some("abc123"));
    }
}
