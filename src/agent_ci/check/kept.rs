//! A `ci_finish` the store hasn't taken, kept in the CI runner's own data folder (`<data>/ci_finish/`, one small file
//! per record, so checks that end together never share a writer) so a restart sends it again (the owner's outage rule,
//! 2026-11-16: "it should be able to finish what it's doing but it can't pick up the next thing till the store is
//! back."). It is written before the first send and removed when the store answers.
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The folder in the runner's data folder.
const DIR: &str = "ci_finish";

/// What the store is owed: the repo and the `ci_finish` arguments, and when they were first kept (epoch seconds).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub repo: String,
    pub args: Value,
    pub since: i64,
}

impl Record {
    /// How long it has been owed.
    pub fn age(&self) -> Duration {
        Duration::from_secs(crate::owed_file::now_secs().saturating_sub(self.since).max(0) as u64)
    }
}

/// One record's file.
#[derive(Debug, Clone)]
pub struct Kept(PathBuf);

fn word(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

impl Kept {
    /// The file of the record for `repo` and `args` (its commit, context, event and pull request name it).
    pub fn of(data_dir: &Path, repo: &str, args: &Value) -> Self {
        let part = |k: &str| match &args[k] {
            Value::String(s) => word(s),
            Value::Null => String::new(),
            other => word(&other.to_string()),
        };
        let name = format!(
            "{}.{}.{}.{}.{}.json",
            word(repo),
            part("sha"),
            part("context"),
            part("event"),
            part("pr")
        );
        Self(data_dir.join(DIR).join(name))
    }

    /// Lists the record, keeping the time it was first kept, before it is sent.
    pub fn save(&self, repo: &str, args: &Value) -> Record {
        let since = self.read().map_or_else(crate::owed_file::now_secs, |r| r.since);
        let record = Record {
            repo: repo.into(),
            args: args.clone(),
            since,
        };
        let value = serde_json::to_value(&record).unwrap_or_default();
        if let Err(e) = crate::fs_util::write_json_atomic(&self.0, &value, false) {
            tracing::warn!("agent CI: saving the run record owed to the store failed: {e:#}");
        }
        record
    }

    /// The store answered: it is no longer owed.
    pub fn remove(&self) {
        let _ = std::fs::remove_file(&self.0);
    }

    fn read(&self) -> Option<Record> {
        serde_json::from_str(&std::fs::read_to_string(&self.0).ok()?).ok()
    }

    /// Every record owed in `data_dir`; a file that can't be read is removed.
    pub fn all(data_dir: &Path) -> Vec<(Kept, Record)> {
        let Ok(entries) = std::fs::read_dir(data_dir.join(DIR)) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let kept = Kept(path);
            match kept.read() {
                Some(record) => found.push((kept, record)),
                None => kept.remove(),
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(pr: u64) -> Value {
        json!({ "sha": "abc123", "context": "ci/test", "event": "pull_request", "pr": pr })
    }

    fn name(kept: &Kept) -> String {
        kept.0.file_name().unwrap().to_string_lossy().into_owned()
    }

    #[test]
    fn the_file_name_holds_the_repo_commit_context_event_and_pull_request_with_odd_characters_made_safe() {
        let dir = tempfile::tempdir().unwrap();
        let kept = Kept::of(dir.path(), "o/p", &args(7));
        assert_eq!(name(&kept), "o_p.abc123.ci_test.pull_request.7.json");
        assert_eq!(kept.0.parent().unwrap(), dir.path().join(DIR));
    }

    #[test]
    fn a_missing_part_is_empty_in_the_name_and_a_non_string_part_is_written_out() {
        let dir = tempfile::tempdir().unwrap();
        let kept = Kept::of(dir.path(), "o/p", &json!({ "sha": "abc", "pr": 1.5 }));
        assert_eq!(name(&kept), "o_p.abc...1_5.json");
    }

    #[test]
    fn the_same_record_is_one_file_and_another_pull_request_or_repo_is_another() {
        let dir = tempfile::tempdir().unwrap();
        let a = Kept::of(dir.path(), "o/p", &args(7));
        assert_eq!(a.0, Kept::of(dir.path(), "o/p", &args(7)).0);
        assert_ne!(a.0, Kept::of(dir.path(), "o/p", &args(8)).0);
        assert_ne!(a.0, Kept::of(dir.path(), "o/q", &args(7)).0);
    }

    #[test]
    fn saving_again_keeps_the_time_it_was_first_owed_and_the_new_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let kept = Kept::of(dir.path(), "o/p", &args(7));
        std::fs::create_dir_all(kept.0.parent().unwrap()).unwrap();
        let old = Record {
            repo: "o/p".into(),
            args: args(7),
            since: 1_000,
        };
        std::fs::write(&kept.0, serde_json::to_string(&old).unwrap()).unwrap();
        let mut again = args(7);
        again["state"] = json!("failure");
        let saved = kept.save("o/p", &again);
        assert_eq!(saved.since, 1_000);
        assert_eq!(saved.args, again);
        assert_eq!(kept.read(), Some(saved));
    }

    #[test]
    fn a_first_save_is_stamped_now_and_remove_forgets_it() {
        let dir = tempfile::tempdir().unwrap();
        let kept = Kept::of(dir.path(), "o/p", &args(7));
        let before = crate::owed_file::now_secs();
        let saved = kept.save("o/p", &args(7));
        assert!(saved.since >= before);
        assert!(saved.age() <= Duration::from_secs(1));
        kept.remove();
        assert!(kept.read().is_none());
        kept.remove(); // removing what isn't there is fine
    }

    #[test]
    fn a_record_is_older_the_longer_ago_it_was_first_kept_and_never_negative() {
        let now = crate::owed_file::now_secs();
        let owed = |since| Record {
            repo: "o/p".into(),
            args: Value::Null,
            since,
        };
        assert!(owed(now - 3_600).age() >= Duration::from_secs(3_600));
        assert_eq!(owed(now + 3_600).age(), Duration::ZERO);
    }

    #[test]
    fn all_lists_the_records_skips_other_files_and_removes_an_unreadable_one() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Kept::all(dir.path()).is_empty()); // no folder yet
        let good = Kept::of(dir.path(), "o/p", &args(7));
        good.save("o/p", &args(7));
        let folder = dir.path().join(DIR);
        std::fs::write(folder.join("notes.txt"), "keep me").unwrap();
        let broken = folder.join("o_p.bad.json");
        std::fs::write(&broken, "{ not json").unwrap();

        let found = Kept::all(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.args, args(7));
        assert!(!broken.exists());
        assert!(folder.join("notes.txt").exists());
    }
}
