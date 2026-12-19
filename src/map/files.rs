//! The file walk and the line count (docs/specs/app-map.md section 2.1 and 2.2): `git ls-files` so `.gitignore` is honoured, and
//! the plan budget's counting rule: code only, with tests kept apart and docs, lockfiles, generated and vendored files left out.
use std::collections::BTreeSet;
use std::path::Path;

use super::Deadline;
use super::imports::{self, Lang, Ref};

/// Larger files are skipped: generated or data, not code someone reads.
pub const MAX_BYTES: u64 = 2 * 1024 * 1024;

const VENDORED: [&str; 9] = [
    "node_modules",
    "vendor",
    "third_party",
    "third-party",
    ".yarn",
    "pods",
    "bower_components",
    ".git",
    ".venv",
];
const GENERATED_DIRS: [&str; 11] = [
    "dist",
    "build",
    "target",
    "out",
    ".next",
    "generated",
    "__generated__",
    "coverage",
    "__pycache__",
    ".gradle",
    ".dart_tool",
];
const DOC_DIRS: [&str; 4] = ["docs", "doc", "spec", "specs"];
const TEST_DIRS: [&str; 8] = [
    "test",
    "tests",
    "__tests__",
    "e2e",
    "__mocks__",
    "fixtures",
    "testdata",
    "testing",
];
const CODE_EXT: [&str; 43] = [
    "ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "vue", "svelte", "rs", "py", "go", "java", "kt", "kts",
    "swift", "c", "cc", "cpp", "cxx", "h", "hpp", "cs", "rb", "php", "sh", "bash", "sql", "css", "scss", "less",
    "dart", "lua", "gd", "scala", "ex", "exs", "zig", "m", "mm", "gleam", "hs",
];
const LOCKS: [&str; 11] = [
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "cargo.lock",
    "poetry.lock",
    "pipfile.lock",
    "composer.lock",
    "gemfile.lock",
    "go.sum",
    "bun.lockb",
    "bun.lock",
];

/// What a path is, from its name alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathClass {
    /// Not counted: docs, lockfiles, generated, vendored, not code.
    Skip,
    Code,
    Test,
}

fn segments(path: &str) -> Vec<String> {
    path.split('/').map(str::to_lowercase).collect()
}

/// Whether a folder path is one the walk never counts (vendored, generated, docs): used for manifests too.
pub fn dir_is_noise(dir: &str) -> bool {
    segments(dir).iter().any(|s| {
        VENDORED.contains(&s.as_str()) || GENERATED_DIRS.contains(&s.as_str()) || DOC_DIRS.contains(&s.as_str())
    })
}

pub fn classify_path(path: &str) -> PathClass {
    let segs = segments(path);
    let Some((name, dirs)) = segs.split_last() else {
        return PathClass::Skip;
    };
    if dirs.iter().any(|s| {
        VENDORED.contains(&s.as_str()) || GENERATED_DIRS.contains(&s.as_str()) || DOC_DIRS.contains(&s.as_str())
    }) {
        return PathClass::Skip;
    }
    if LOCKS.contains(&name.as_str()) || name.ends_with(".lock") {
        return PathClass::Skip;
    }
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    if !CODE_EXT.contains(&ext) {
        return PathClass::Skip;
    }
    if name.contains(".min.") || name.contains(".generated.") || name.ends_with(".g.dart") || name.ends_with(".pb.go") {
        return PathClass::Skip;
    }
    if name.ends_with("_pb2.py") || name.ends_with("_pb2_grpc.py") {
        return PathClass::Skip;
    }
    if is_test_name(name) || dirs.iter().any(|s| TEST_DIRS.contains(&s.as_str())) {
        return PathClass::Test;
    }
    PathClass::Code
}

fn is_test_name(name: &str) -> bool {
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    name.contains(".test.")
        || name.contains(".spec.")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem == "tests"
        || stem == "conftest"
        || (name.starts_with("test_") && name.ends_with(".py"))
}

/// What one counted file is.
#[derive(Debug, Clone, PartialEq)]
pub struct FileInfo {
    pub path: String,
    pub lang: Lang,
    pub test: bool,
    /// Counted lines (0 for a test file).
    pub lines: u64,
    pub test_lines: u64,
    pub refs: Vec<Ref>,
}

/// Every file of the checkout git would list (tracked or not yet added, minus the ignored), sorted. Outside a git repository a
/// plain walk that skips `.git`, `node_modules` and `target`.
pub fn list_files(root: &Path) -> Result<Vec<String>, String> {
    let out = crate::git_bin::command(root)
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .output();
    if let Ok(out) = out
        && out.status.success()
    {
        let set: BTreeSet<String> = out
            .stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .filter(|p| root.join(p).is_file())
            .collect();
        return Ok(set.into_iter().collect());
    }
    let mut found = BTreeSet::new();
    walk(root, root, &mut found, 0)?;
    Ok(found.into_iter().collect())
}

fn walk(root: &Path, dir: &Path, found: &mut BTreeSet<String>, depth: usize) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            if depth < 24 && !matches!(name.as_str(), ".git" | "node_modules" | "target") {
                // An unreadable subfolder is left out, not an error.
                let _ = walk(root, &entry.path(), found, depth + 1);
            }
        } else if kind.is_file()
            && let Ok(rel) = entry.path().strip_prefix(root)
        {
            found.insert(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

const GENERATED_MARKS: [&str; 5] = [
    "@generated",
    "do not edit",
    "code generated",
    "auto-generated",
    "automatically generated",
];

/// Reads and counts one file. `None` when it is not counted (skipped by name, binary, too big, unreadable, generated).
pub fn count_file(root: &Path, path: &str) -> Option<FileInfo> {
    let class = classify_path(path);
    if class == PathClass::Skip {
        return None;
    }
    let full = root.join(path);
    let meta = std::fs::metadata(&full).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let bytes = std::fs::read(&full).ok()?;
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let head = crate::text::truncate(&text, 1024).to_lowercase();
    if GENERATED_MARKS.iter().any(|m| head.contains(m)) {
        return None;
    }
    let total = text.lines().count() as u64;
    let lang = Lang::of(path);
    let test = class == PathClass::Test;
    let (lines, test_lines) = if test {
        (0, total)
    } else if lang == Lang::Rust {
        let inline = rust_test_start(&text).map_or(0, |at| total.saturating_sub(at as u64));
        (total - inline, inline)
    } else {
        (total, 0)
    };
    Some(FileInfo {
        path: path.to_string(),
        lang,
        test,
        lines,
        test_lines,
        refs: imports::extract(lang, &text),
    })
}

/// Where a Rust file's own `#[cfg(test)] mod … {` block starts (a line index), which runs to the end of the file by convention.
pub fn rust_test_start(text: &str) -> Option<usize> {
    let lines: Vec<&str> = text.lines().collect();
    for (i, l) in lines.iter().enumerate() {
        if !l.starts_with("#[cfg(test)]") {
            continue;
        }
        let next = lines[i + 1..]
            .iter()
            .map(|l| l.trim())
            .find(|l| !l.is_empty() && !l.starts_with("#["));
        if let Some(n) = next
            && (n.starts_with("mod ") || n.starts_with("pub mod "))
            && !n.trim_end().ends_with(';')
        {
            return Some(i);
        }
    }
    None
}

/// Counts every listed file, in order; `Err` if the deadline passes first.
pub fn count_all(root: &Path, paths: &[String], deadline: &Deadline) -> Result<Vec<FileInfo>, super::MapError> {
    let mut out = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        if i % 64 == 0 && deadline.expired() {
            return Err(super::MapError::TimedOut);
        }
        if let Some(f) = count_file(root, p) {
            out.push(f);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_is_counted_and_docs_locks_generated_and_vendored_are_not() {
        use PathClass::*;
        assert_eq!(classify_path("src/app.ts"), Code);
        assert_eq!(classify_path("src/lib.rs"), Code);
        assert_eq!(classify_path("README.md"), Skip);
        assert_eq!(classify_path("docs/examples/a.ts"), Skip);
        assert_eq!(classify_path("package-lock.json"), Skip);
        assert_eq!(classify_path("Cargo.lock"), Skip);
        assert_eq!(classify_path("web/yarn.lock"), Skip);
        assert_eq!(classify_path("node_modules/x/index.js"), Skip);
        assert_eq!(classify_path("vendor/x.go"), Skip);
        assert_eq!(classify_path("dist/bundle.js"), Skip);
        assert_eq!(classify_path("public/app.min.js"), Skip);
        assert_eq!(classify_path("api/types.generated.ts"), Skip);
        assert_eq!(classify_path("proto/x_pb2.py"), Skip);
        assert_eq!(classify_path("assets/logo.png"), Skip);
        assert_eq!(classify_path("config.json"), Skip);
    }

    #[test]
    fn test_files_are_recognised_by_folder_and_by_name() {
        use PathClass::*;
        for p in [
            "src/a.test.ts",
            "src/a.spec.tsx",
            "tests/it.rs",
            "src/__tests__/a.ts",
            "pkg/test_thing.py",
            "pkg/thing_test.go",
            "src/backlog/tests.rs",
            "src/x_tests.rs",
            "e2e/login.ts",
        ] {
            assert_eq!(classify_path(p), Test, "{p}");
        }
        assert_eq!(classify_path("src/test_support.rs"), Code);
        assert_eq!(classify_path("src/latest.ts"), Code);
    }

    #[test]
    fn an_inline_rust_test_block_is_counted_apart_but_an_external_one_is_not() {
        let src = "fn a() {}\nfn b() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {}\n}\n";
        assert_eq!(rust_test_start(src), Some(3));
        assert_eq!(
            rust_test_start("fn a() {}\n#[cfg(test)]\nmod tests;\nfn b() {}\n"),
            None
        );
        assert_eq!(rust_test_start("#[cfg(test)]\n#[allow(x)]\nmod t {\n}\n"), Some(0));
        assert_eq!(rust_test_start("fn a() {}\n"), None);
    }

    #[test]
    fn binary_huge_bad_utf8_and_generated_files_never_panic() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        std::fs::write(r.join("bin.rs"), [b'f', 0, 1, 2]).unwrap();
        std::fs::write(r.join("bad.py"), [0xff, 0xfe, b'\n', b'x', b'\n']).unwrap();
        std::fs::write(r.join("gen.ts"), "// @generated\nexport const a = 1;\n").unwrap();
        std::fs::write(r.join("ok.ts"), "export const a = 1;\nexport const b = 2;\n").unwrap();
        assert!(count_file(r, "bin.rs").is_none());
        assert!(count_file(r, "gen.ts").is_none());
        assert!(count_file(r, "missing.ts").is_none());
        assert_eq!(count_file(r, "bad.py").unwrap().lines, 2);
        assert_eq!(count_file(r, "ok.ts").unwrap().lines, 2);
    }

    #[test]
    fn a_rust_file_splits_into_code_and_test_lines() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.rs"),
            "fn a() {}\n\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n",
        )
        .unwrap();
        let f = count_file(dir.path(), "a.rs").unwrap();
        assert_eq!((f.lines, f.test_lines), (2, 4));
    }

    #[test]
    fn the_walk_without_git_skips_the_usual_folders() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        std::fs::create_dir_all(r.join("node_modules/x")).unwrap();
        std::fs::create_dir_all(r.join("src")).unwrap();
        std::fs::write(r.join("node_modules/x/i.js"), "x").unwrap();
        std::fs::write(r.join("src/a.ts"), "x").unwrap();
        assert_eq!(list_files(r).unwrap(), vec!["src/a.ts".to_string()]);
    }

    #[test]
    fn a_folder_is_noise_when_any_segment_is_vendored_generated_or_docs() {
        for d in [
            "node_modules",
            "web/Node_Modules/x",
            "a/target",
            "pkg/dist/js",
            "docs",
            "a/specs/b",
        ] {
            assert!(dir_is_noise(d), "{d}");
        }
        for d in ["", "src", "src/documents", "crates/builder", "tests"] {
            assert!(!dir_is_noise(d), "{d}");
        }
    }

    #[test]
    fn generated_file_names_and_any_lock_suffix_are_skipped_whatever_the_case() {
        use PathClass::*;
        assert_eq!(classify_path("lib/model.g.dart"), Skip);
        assert_eq!(classify_path("api/svc.pb.go"), Skip);
        assert_eq!(classify_path("api/svc_pb2_grpc.py"), Skip);
        assert_eq!(classify_path("deps/anything.lock"), Skip);
        assert_eq!(classify_path("SRC/App.TS"), Code);
        assert_eq!(classify_path("Vendor/x.go"), Skip);
        assert_eq!(classify_path(""), Skip);
        assert_eq!(classify_path("Makefile"), Skip);
    }

    #[test]
    fn a_test_file_counts_all_its_lines_as_test_lines() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join("tests/it.rs"), "fn a() {}\nfn b() {}\nfn c() {}\n").unwrap();
        let f = count_file(dir.path(), "tests/it.rs").unwrap();
        assert!(f.test);
        assert_eq!((f.lines, f.test_lines), (0, 3));
    }

    #[test]
    fn a_file_over_the_size_cap_is_not_counted_but_one_at_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let line = "x\n";
        std::fs::write(dir.path().join("at.ts"), line.repeat(MAX_BYTES as usize / line.len())).unwrap();
        std::fs::write(
            dir.path().join("over.ts"),
            line.repeat(MAX_BYTES as usize / line.len() + 1),
        )
        .unwrap();
        assert!(count_file(dir.path(), "at.ts").is_some());
        assert!(count_file(dir.path(), "over.ts").is_none());
    }

    #[test]
    fn count_all_keeps_order_drops_uncounted_files_and_stops_at_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        std::fs::write(r.join("b.ts"), "x\n").unwrap();
        std::fs::write(r.join("a.ts"), "x\ny\n").unwrap();
        let paths: Vec<String> = ["b.ts", "README.md", "a.ts", "gone.ts"].map(String::from).to_vec();
        let live = Deadline::after(std::time::Duration::from_secs(60));
        let got = count_all(r, &paths, &live).unwrap();
        let names: Vec<&str> = got.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(names, ["b.ts", "a.ts"]);
        let past = Deadline::after(std::time::Duration::ZERO);
        assert!(matches!(
            count_all(r, &paths, &past),
            Err(crate::map::MapError::TimedOut)
        ));
        assert!(count_all(r, &[], &past).unwrap().is_empty());
    }
}
