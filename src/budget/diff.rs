//! Counting a change's size from `git diff --numstat` against the merge base (spec 06.11, "Measuring"): net lines
//! added, lines changed, new files and new dependencies, never counting tests, docs, lockfiles, generated files or
//! vendored directories.
use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use super::deps;

/// One line of `git diff --numstat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numstat {
    pub added: u64,
    pub removed: u64,
    pub path: String,
}

/// The rows of `git diff --numstat`. A binary file (`-` for both counts) counts no lines; a rename (`a => b`,
/// `src/{a => b}/x`) is its new path.
pub fn parse_numstat(text: &str) -> Vec<Numstat> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let (added, removed, path) = (parts.next()?, parts.next()?, parts.next()?);
            Some(Numstat {
                added: added.parse().unwrap_or(0),
                removed: removed.parse().unwrap_or(0),
                path: renamed_to(path.trim()),
            })
        })
        .collect()
}

/// The new path of a numstat path: `a => b` is `b`, `src/{a => b}/x` is `src/b/x`.
pub fn renamed_to(path: &str) -> String {
    let Some((head, rest)) = path.split_once('{') else {
        return path.rsplit_once(" => ").map_or(path, |(_, to)| to).to_string();
    };
    let Some((inner, tail)) = rest.split_once('}') else {
        return path.to_string();
    };
    let to = inner.rsplit_once(" => ").map_or(inner, |(_, to)| to);
    format!("{head}{to}{tail}").replace("//", "/")
}

/// The paths `git diff --name-status` lists as added (`A`), a rename's new name aside.
pub fn parse_added(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let (status, path) = line.split_once('\t')?;
            (status.trim() == "A").then(|| path.trim().to_string())
        })
        .collect()
}

const DOC_EXT: [&str; 6] = ["md", "mdx", "rst", "adoc", "txt", "svg"];
const LOCK_NAMES: [&str; 10] = [
    "Cargo.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "poetry.lock",
    "Gemfile.lock",
    "go.sum",
    "composer.lock",
    "Pipfile.lock",
    "bun.lockb",
];
const VENDORED_DIRS: [&str; 7] = [
    "vendor",
    "node_modules",
    "third_party",
    "thirdparty",
    ".yarn",
    "Pods",
    "bower_components",
];
const GENERATED_DIRS: [&str; 4] = ["generated", "__generated__", "dist", "target"];
const TEST_DIRS: [&str; 7] = [
    "tests",
    "test",
    "__tests__",
    "spec",
    "specs",
    "__snapshots__",
    "fixtures",
];
const DOC_DIRS: [&str; 2] = ["docs", "doc"];

/// Whether a changed file counts toward the budget: false for tests, docs, lockfiles, generated files and
/// vendored directories.
pub fn is_counted(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let mut parts: Vec<&str> = path.split('/').collect();
    let name = parts.pop().unwrap_or("");
    let lower = name.to_ascii_lowercase();
    if parts.iter().any(|d| {
        VENDORED_DIRS.contains(d) || GENERATED_DIRS.contains(d) || TEST_DIRS.contains(d) || DOC_DIRS.contains(d)
    }) {
        return false;
    }
    let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
    let stem = lower.rsplit_once('.').map_or(lower.as_str(), |(s, _)| s);
    let test_named = stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem == "tests"
        || stem == "test"
        || stem.starts_with("test_")
        || stem.ends_with(".test")
        || stem.ends_with(".spec")
        || stem == "conftest"
        || lower.ends_with(".snap");
    let generated = lower.contains(".generated.")
        || stem.ends_with("_generated")
        || stem.ends_with(".min")
        || stem.ends_with(".g")
        || lower.ends_with(".pb.go")
        || lower.ends_with(".pb.rs")
        || ext == "map";
    let lock = LOCK_NAMES.contains(&name) || ext == "lock";
    !(test_named || generated || lock || DOC_EXT.contains(&ext))
}

/// What a change measures, from the diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// Net lines: added minus removed in counted files, never below 0.
    pub lines: u64,
    /// Added plus removed in counted files.
    pub lines_changed: u64,
    /// New counted files.
    pub files: u64,
    /// New dependencies in the manifests.
    pub deps: u64,
}

impl Counts {
    /// The measured numbers by key, for the result.
    pub fn measured(&self) -> BTreeMap<String, f64> {
        [
            ("lines", self.lines),
            ("linesChanged", self.lines_changed),
            ("files", self.files),
            ("deps", self.deps),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v as f64))
        .collect()
    }
}

/// Lines and files from the numstat rows and the added paths; `deps` is filled by the caller.
pub fn count(rows: &[Numstat], added: &[String]) -> Counts {
    let (mut plus, mut minus) = (0u64, 0u64);
    for r in rows.iter().filter(|r| is_counted(&r.path)) {
        plus += r.added;
        minus += r.removed;
    }
    Counts {
        lines: plus.saturating_sub(minus),
        lines_changed: plus + minus,
        files: added.iter().filter(|p| is_counted(p)).count() as u64,
        deps: 0,
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = crate::spawn::command(crate::git_bin::program())
        .current_dir(dir)
        .args(["-c", "core.quotepath=false"])
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    anyhow::ensure!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Measures the lane's change against the merge base with `origin/<base_branch>`: lines, files and new dependencies.
pub fn measure(dir: &Path, base_branch: &str) -> Result<Counts> {
    let base = git(dir, &["merge-base", &format!("origin/{base_branch}"), "HEAD"])?
        .trim()
        .to_string();
    let rows = parse_numstat(&git(dir, &["diff", "--numstat", "-M", &base])?);
    let added = parse_added(&git(dir, &["diff", "--name-status", "-M", &base])?);
    let mut counts = count(&rows, &added);
    for row in rows
        .iter()
        .filter(|r| deps::is_manifest(&r.path) && is_vendor_free(&r.path))
    {
        let old = git(dir, &["show", &format!("{base}:{}", row.path)]).unwrap_or_default();
        let new = std::fs::read_to_string(dir.join(&row.path)).unwrap_or_default();
        counts.deps += deps::new_deps(&row.path, &old, &new) as u64;
    }
    Ok(counts)
}

fn is_vendor_free(path: &str) -> bool {
    !path
        .replace('\\', "/")
        .split('/')
        .any(|d| VENDORED_DIRS.contains(&d) || GENERATED_DIRS.contains(&d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numstat_rows_parse_with_binary_and_renames() {
        let text =
            "10\t2\tsrc/a.rs\n-\t-\tassets/logo.png\n3\t0\tsrc/{old => new}/b.rs\n1\t1\tx.rs => y.rs\nnot a row\n";
        let rows = parse_numstat(text);
        assert_eq!(
            rows,
            vec![
                Numstat {
                    added: 10,
                    removed: 2,
                    path: "src/a.rs".into()
                },
                Numstat {
                    added: 0,
                    removed: 0,
                    path: "assets/logo.png".into()
                },
                Numstat {
                    added: 3,
                    removed: 0,
                    path: "src/new/b.rs".into()
                },
                Numstat {
                    added: 1,
                    removed: 1,
                    path: "y.rs".into()
                },
            ]
        );
        assert_eq!(renamed_to("{ => sub}/f.rs"), "sub/f.rs");
        assert_eq!(renamed_to("src/{a => }/f.rs"), "src/f.rs");
    }

    #[test]
    fn added_files_come_from_name_status() {
        let text = "A\tsrc/new.rs\nM\tsrc/old.rs\nR100\ta.rs\tb.rs\nA\ttests/t.rs\n";
        assert_eq!(parse_added(text), vec!["src/new.rs", "tests/t.rs"]);
    }

    #[test]
    fn tests_docs_lockfiles_generated_and_vendored_files_are_not_counted() {
        for path in [
            "tests/a.rs",
            "src/foo_test.go",
            "src/foo_tests.rs",
            "src/tests.rs",
            "web/App.test.tsx",
            "web/App.spec.ts",
            "pkg/test_util.py",
            "pkg/conftest.py",
            "docs/specs/a.md",
            "README.md",
            "notes.txt",
            "Cargo.lock",
            "web/package-lock.json",
            "go.sum",
            "x/y.lock",
            "vendor/lib/a.go",
            "web/node_modules/a/index.js",
            "src/api.generated.ts",
            "src/generated/api.rs",
            "proto/a.pb.go",
            "public/app.min.js",
            "target/debug/x.rs",
            "web/__snapshots__/a.snap",
            "src\\tests\\win.rs",
        ] {
            assert!(!is_counted(path), "{path} should not count");
        }
        for path in [
            "src/main.rs",
            "web/App.tsx",
            "Cargo.toml",
            "package.json",
            "src/contest.rs",
            "src/latest.rs",
            "scripts/build.sh",
        ] {
            assert!(is_counted(path), "{path} should count");
        }
    }

    #[test]
    fn counts_are_net_lines_changed_lines_and_new_counted_files() {
        let rows = vec![
            Numstat {
                added: 100,
                removed: 30,
                path: "src/a.rs".into(),
            },
            Numstat {
                added: 5,
                removed: 50,
                path: "src/b.rs".into(),
            },
            Numstat {
                added: 400,
                removed: 0,
                path: "src/a_test.rs".into(),
            },
            Numstat {
                added: 900,
                removed: 0,
                path: "Cargo.lock".into(),
            },
        ];
        let added = vec![
            "src/a.rs".to_string(),
            "src/a_test.rs".to_string(),
            "docs/x.md".to_string(),
        ];
        let c = count(&rows, &added);
        assert_eq!((c.lines, c.lines_changed, c.files), (25, 185, 1));
        // Removing more than was added is a net 0, never negative.
        let c = count(
            &[Numstat {
                added: 1,
                removed: 9,
                path: "a.rs".into(),
            }],
            &[],
        );
        assert_eq!((c.lines, c.lines_changed), (0, 10));
        assert_eq!(c.measured().get("linesChanged"), Some(&10.0));
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        assert!(
            crate::spawn::command("git")
                .current_dir(dir)
                .args(["-c", "user.email=a@b", "-c", "user.name=t"])
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }

    /// A real repository: the base has one file; the branch adds code, a test, a lockfile and a dependency.
    #[test]
    fn a_real_diff_is_measured_from_the_merge_base() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git_ok(p, &["init", "-q", "-b", "main"]);
        std::fs::write(p.join("a.rs"), "one\ntwo\n").unwrap();
        std::fs::write(p.join("package.json"), r#"{"dependencies":{"left":"1"}}"#).unwrap();
        git_ok(p, &["add", "-A"]);
        git_ok(p, &["commit", "-q", "-m", "base"]);
        git_ok(p, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        std::fs::write(p.join("a.rs"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
        std::fs::write(p.join("b.rs"), "x\ny\n").unwrap();
        std::fs::write(p.join("b_test.rs"), "t\n".repeat(50)).unwrap();
        std::fs::write(p.join("Cargo.lock"), "l\n".repeat(80)).unwrap();
        std::fs::write(p.join("package.json"), r#"{"dependencies":{"left":"1","right":"2"}}"#).unwrap();
        git_ok(p, &["add", "-A"]);
        git_ok(p, &["commit", "-q", "-m", "work"]);
        let c = measure(p, "main").unwrap();
        assert_eq!((c.files, c.deps), (1, 1), "{c:?}");
        // a.rs +3, b.rs +2, package.json +1 -1 (the line changed): net 5, changed 7.
        assert_eq!((c.lines, c.lines_changed), (5, 7), "{c:?}");
    }
}
