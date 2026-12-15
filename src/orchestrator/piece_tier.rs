//! The real diff's facts for a `build` or `fix` run's `pr_opened` (docs/specs/pieces/03-behavior.md "Approval reuse and tier
//! escalation"; pools-on-server.md section 18.4): once a review approves, what the lane's diff shows (paths and sizes, a
//! migration's added text, new dependencies, the piece's size) goes on the result as `diff`. The store runs the shared tier rule with the
//! project's risk profile and holds the piece for a person's check; the agent decides nothing from them.
use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Value, json};

use crate::lanes::git_output_in_worktree as git;

const DEP_KEYS: [&str; 4] = [
    "dependencies",
    "devDependencies",
    "optionalDependencies",
    "peerDependencies",
];

/// Whether `path` (repo-relative) is a migration file: under a `migration` or `migrations` folder.
fn is_migration(path: &str) -> bool {
    let lower = path.to_lowercase();
    let mut parts: Vec<&str> = lower.split('/').collect();
    parts.pop();
    parts.iter().any(|p| matches!(*p, "migration" | "migrations"))
}

/// A package.json's dependency names at `rev`, each with its kind. An empty set when the file isn't there at that
/// revision (every dependency in the other is new); `None` when it can't be read (counts as a new dependency).
fn dep_names(dir: &Path, rev: &str, file: &str) -> Option<BTreeSet<String>> {
    let Ok(text) = git(dir, &["show", &format!("{rev}:{file}")]) else {
        return Some(BTreeSet::new());
    };
    let json: Value = serde_json::from_str(&text).ok()?;
    let object = json.as_object()?;
    Some(
        DEP_KEYS
            .iter()
            .flat_map(|k| {
                let names = object.get(*k).and_then(Value::as_object);
                names.into_iter().flatten().map(move |(n, _)| format!("{k}:{n}"))
            })
            .collect(),
    )
}

/// `diff` for `pr_opened`: `{ files: [{ path, added, removed, addedText? }], newDependencies, size? }` from the lane's diff against
/// `origin/<base>` (`addedText` only for a migration file, for the store to see a DROP or ALTER), or `{ unreadable: true }` when git
/// can't say: never guessed.
pub(super) fn diff_facts(dir: &Path, base_branch: &str, backlog_path: &str, size: Option<&str>) -> Value {
    let Ok(diff) = crate::scouts::diff_info(dir, base_branch, backlog_path) else {
        return json!({ "unreadable": true });
    };
    let base = format!("origin/{base_branch}");
    let range = format!("{base}...HEAD");
    let files: Vec<Value> = diff
        .files
        .iter()
        .map(|f| {
            let added_text = is_migration(&f.file)
                .then(|| git(dir, &["diff", &range, "--", &f.file]).ok())
                .flatten()
                .map(|patch| {
                    patch
                        .lines()
                        .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
                        .collect::<Vec<_>>()
                        .join("\n")
                });
            let mut file = json!({ "path": f.file, "added": f.lines, "removed": 0 });
            if let Some(text) = added_text {
                file["addedText"] = json!(text);
            }
            file
        })
        .collect();
    let new_dependencies = diff
        .files
        .iter()
        .filter(|f| f.file == "package.json" || f.file.ends_with("/package.json"))
        .any(
            |f| match (dep_names(dir, &base, &f.file), dep_names(dir, "HEAD", &f.file)) {
                (Some(before), Some(after)) => after.iter().any(|n| !before.contains(n)),
                _ => true,
            },
        );
    let mut facts = json!({ "files": files, "newDependencies": new_dependencies });
    if let Some(size) = size.filter(|s| matches!(*s, "S" | "M" | "L" | "XL")) {
        facts["size"] = json!(size);
    }
    facts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_the_files_under_a_migration_folder() {
        assert!(
            is_migration("db/migrations/1.sql") && is_migration("Migration/2.sql") && is_migration("migrations/x.sql")
        );
        assert!(!is_migration("src/migrations.rs") && !is_migration("db/migrate/1.sql") && !is_migration("migrations"));
    }

    #[test]
    fn a_diff_git_cannot_read_is_unreadable_never_guessed() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            diff_facts(dir.path(), "main", "docs/specs/build-order.md", Some("S")),
            json!({ "unreadable": true })
        );
    }

    use crate::test_support::{git as git_cmd, repo_with_origin, run as run_git};

    fn commit(repo: &Path, file: &str, contents: &str) {
        let path = repo.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        run_git(git_cmd(repo).args(["add", file]));
        run_git(git_cmd(repo).args(["commit", "--quiet", "-m", file]));
    }

    fn package(deps: &str) -> String {
        format!(r#"{{"name":"x","dependencies":{{{deps}}},"scripts":{{"build":"b"}}}}"#)
    }

    /// A repo whose `origin/main` has `package.json` as `before`, with `after` committed on top.
    fn repo_with_package(before: &str, after: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let repo = repo_with_origin(root.path());
        commit(&repo, "package.json", before);
        run_git(git_cmd(&repo).args(["push", "--quiet", "origin", "main"]));
        commit(&repo, "package.json", after);
        (root, repo)
    }

    #[test]
    fn only_a_migrations_added_lines_are_sent_as_text_and_a_valid_size_rides_along() {
        let root = tempfile::tempdir().unwrap();
        let repo = repo_with_origin(root.path());
        commit(&repo, "db/migrations/1.sql", "ALTER TABLE a;\nDROP TABLE b;");
        commit(&repo, "src/lib.rs", "fn a() {}");

        let facts = diff_facts(&repo, "main", "docs/backlog.md", Some("M"));

        assert_eq!(facts["size"], "M");
        assert_eq!(facts["newDependencies"], false);
        let files = facts["files"].as_array().unwrap();
        let sql = files.iter().find(|f| f["path"] == "db/migrations/1.sql").unwrap();
        assert_eq!(sql["added"], 2);
        assert_eq!(sql["addedText"], "+ALTER TABLE a;\n+DROP TABLE b;");
        let rs = files.iter().find(|f| f["path"] == "src/lib.rs").unwrap();
        assert!(rs.get("addedText").is_none());
    }

    #[test]
    fn a_size_that_is_not_s_m_l_or_xl_is_left_off() {
        let root = tempfile::tempdir().unwrap();
        let repo = repo_with_origin(root.path());
        commit(&repo, "a.txt", "a");
        for size in [Some("XXL"), Some("m"), Some(""), None] {
            assert!(
                diff_facts(&repo, "main", "b.md", size).get("size").is_none(),
                "{size:?}"
            );
        }
        assert_eq!(diff_facts(&repo, "main", "b.md", Some("XL"))["size"], "XL");
    }

    #[test]
    fn a_dependency_added_to_package_json_is_new() {
        let (_root, repo) = repo_with_package(&package(r#""a":"1""#), &package(r#""a":"1","b":"2""#));
        assert_eq!(diff_facts(&repo, "main", "b.md", None)["newDependencies"], true);
    }

    #[test]
    fn a_version_bump_or_a_removed_dependency_is_not_new() {
        let (_root, repo) = repo_with_package(&package(r#""a":"1","b":"2""#), &package(r#""a":"2""#));
        assert_eq!(diff_facts(&repo, "main", "b.md", None)["newDependencies"], false);
    }

    #[test]
    fn the_same_name_under_another_dependency_kind_is_new() {
        let before = r#"{"dependencies":{"a":"1"}}"#;
        let after = r#"{"devDependencies":{"a":"1"}}"#;
        let (_root, repo) = repo_with_package(before, after);
        assert_eq!(diff_facts(&repo, "main", "b.md", None)["newDependencies"], true);
    }

    #[test]
    fn a_package_json_that_cannot_be_parsed_counts_as_a_new_dependency() {
        let (_root, repo) = repo_with_package(&package(r#""a":"1""#), "{ not json");
        assert_eq!(diff_facts(&repo, "main", "b.md", None)["newDependencies"], true);
    }

    #[test]
    fn a_new_nested_package_json_with_dependencies_is_new_but_an_empty_one_is_not() {
        let root = tempfile::tempdir().unwrap();
        let repo = repo_with_origin(root.path());
        commit(&repo, "web/package.json", &package(""));
        assert_eq!(diff_facts(&repo, "main", "b.md", None)["newDependencies"], false);
        commit(&repo, "app/package.json", &package(r#""a":"1""#));
        assert_eq!(diff_facts(&repo, "main", "b.md", None)["newDependencies"], true);
    }
}
