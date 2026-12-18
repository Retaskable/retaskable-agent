//! The Map's builder on a real repository made in a temp folder (docs/specs/app-map.md section 2): a TypeScript app with a shared
//! folder, a Rust library and a Rust binary that uses it, a Python service, a test file, ignored and generated files, and old
//! files nothing imports, with their commits back-dated.
use std::path::Path;
use std::process::Command;

use retaskable_agent::map::{BuildOptions, Health, Kind, Limits, build};

fn lines(prefix: &str, n: usize) -> String {
    (0..n).map(|i| format!("{prefix} {i}\n")).collect()
}

fn put(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, text).unwrap();
}

fn git(root: &Path, date: Option<&str>, args: &[&str]) {
    let mut c = Command::new("git");
    c.current_dir(root)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args);
    if let Some(d) = date {
        c.env("GIT_AUTHOR_DATE", d).env("GIT_COMMITTER_DATE", d);
    }
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `n` lines of TypeScript: the first ones are `head`, the rest are filler.
fn ts(head: &str, n: usize) -> String {
    let filler = n - head.lines().count();
    format!("{head}{}", lines("export const filler =", filler))
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    git(r, None, &["init", "-q", "-b", "main"]);
    put(r, ".gitignore", "web/dist/\n");
    put(r, "README.md", "# docs\n");
    put(r, "package-lock.json", "{}\n");
    // web: a TypeScript package, 85 counted lines, 12 test lines
    put(
        r,
        "web/package.json",
        r#"{"name":"web","dependencies":{"a":"1","b":"1"}}"#,
    );
    put(r, "web/src/index.ts", &ts("import { util } from './util';\n", 30));
    put(
        r,
        "web/src/util.ts",
        &ts("import { fmt } from '../../shared/format';\n", 30),
    );
    put(r, "web/src/dead.ts", &ts("export const dead = 1;\n", 20));
    put(r, "web/src/util.test.ts", &ts("import { util } from './util';\n", 12));
    // shared: 40 lines
    put(r, "shared/format.ts", &ts("export const fmt = 1;\n", 40));
    // core: a Rust library, 20 code lines + 5 inline test lines, 30 in engine.rs, 10 in old.rs
    let lib = format!(
        "pub mod engine;\n{}#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{}}\n}}\n",
        lines("// pad", 19)
    );
    put(
        r,
        "core/Cargo.toml",
        "[package]\nname = \"engine-core\"\n\n[dependencies]\nserde = \"1\"\nregex = \"1\"\n",
    );
    put(r, "core/src/lib.rs", &lib);
    put(r, "core/src/engine.rs", &lines("// engine", 30));
    put(r, "core/src/old.rs", &lines("// old", 10));
    // cli: a Rust binary that uses core, 15 lines
    put(
        r,
        "cli/Cargo.toml",
        "[package]\nname = \"cli\"\n\n[dependencies]\nengine-core = { path = \"../core\" }\n",
    );
    put(
        r,
        "cli/src/main.rs",
        &format!("use engine_core::engine::run;\n{}", lines("// main", 14)),
    );
    // svc: a Python service, 55 lines
    put(
        r,
        "svc/pyproject.toml",
        "[project]\nname = \"svc\"\ndependencies = [\"requests\"]\n",
    );
    put(
        r,
        "svc/main.py",
        &format!("from svc.helpers import h\n{}", lines("# main", 24)),
    );
    put(r, "svc/helpers.py", &lines("# helpers", 20));
    put(r, "svc/legacy.py", &lines("# legacy", 10));
    git(r, None, &["add", "-A"]);
    let long_ago = {
        let secs = chrono::Utc::now().timestamp() - 200 * 86_400;
        format!("{secs} +0000")
    };
    git(r, Some(&long_ago), &["commit", "-q", "-m", "long ago"]);

    // Newer: an unused file that is young, generated and binary and odd files, an ignored build output.
    put(r, "web/src/fresh_unused.ts", &ts("export const fresh = 1;\n", 5));
    put(r, "web/src/gen.ts", "// @generated\nexport const g = 1;\n");
    put(r, "web/dist/bundle.js", "ignored\n");
    std::fs::write(r.join("web/src/blob.ts"), [b'x', 0, 0, 1]).unwrap();
    std::fs::write(r.join("svc/bad.py"), [0xffu8, 0xfe, b'\n']).unwrap();
    // Untracked files count too, so a developer sees their work; these two are added and committed.
    git(r, None, &["add", "-A"]);
    git(r, None, &["commit", "-q", "-m", "now"]);
    dir
}

#[test]
fn the_fixture_repository_gives_the_parts_sizes_arrows_and_unused_files() {
    let dir = fixture();
    let snap = build(&BuildOptions::new(dir.path())).unwrap();

    let ids: Vec<&str> = snap.parts.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, vec!["cli", "core", "shared", "svc", "web"]);
    let part = |id: &str| snap.parts.iter().find(|p| p.id == id).unwrap();

    let web = part("web");
    assert_eq!((web.lines, web.files, web.test_lines, web.deps), (85, 4, 12, 2));
    assert_eq!(web.paths, vec!["web"]);
    assert_eq!(web.kind, Kind::Library);
    let core = part("core");
    assert_eq!((core.lines, core.files, core.test_lines, core.deps), (60, 3, 5, 2));
    let cli = part("cli");
    assert_eq!((cli.lines, cli.files, cli.deps, cli.kind), (15, 1, 1, Kind::App));
    let svc = part("svc");
    // main.py 25, helpers 20, legacy 10, bad.py 1 (not valid text, still a line)
    assert_eq!((svc.lines, svc.files, svc.deps), (56, 4, 1));
    assert_eq!(part("shared").lines, 40);
    assert_eq!(snap.totals.lines, 85 + 60 + 15 + 56 + 40);
    assert_eq!(snap.totals.deps, 2 + 2 + 1 + 1);

    // Arrows: web uses shared once, cli uses core once; imports inside a part are not arrows, and neither are tests'.
    let arrows: Vec<(&str, &str, u64)> = snap
        .arrows
        .iter()
        .map(|a| (a.from.as_str(), a.to.as_str(), a.count))
        .collect();
    assert_eq!(arrows, vec![("cli", "core", 1), ("web", "shared", 1)]);

    // Unused: old and imported by nobody; not the young one, not entry points, not tests, not what a `mod` or import reaches.
    assert_eq!(web.unused, vec!["web/src/dead.ts"]);
    assert_eq!(core.unused, vec!["core/src/old.rs"]);
    assert_eq!(svc.unused, vec!["svc/legacy.py"]);
    assert!(part("shared").unused.is_empty() && cli.unused.is_empty());

    // Nothing has a limit.
    assert!(
        snap.parts
            .iter()
            .all(|p| p.health == Health::Unbudgeted && p.budget.is_none())
    );
    assert_eq!(snap.v, 1);
    assert_eq!(snap.commit.len(), 40);
}

#[test]
fn ignored_generated_binary_and_doc_files_are_not_counted() {
    let dir = fixture();
    let snap = build(&BuildOptions::new(dir.path())).unwrap();
    let web = snap.parts.iter().find(|p| p.id == "web").unwrap();
    // 85 counted lines: dist/bundle.js (ignored), gen.ts (generated), blob.ts (binary) and the lockfile and README add nothing.
    assert_eq!(web.lines, 85);
    assert_eq!(web.files, 4);
}

#[test]
fn the_same_checkout_and_time_give_the_same_json() {
    let dir = fixture();
    let opts = BuildOptions::new(dir.path());
    let a = serde_json::to_string(&build(&opts).unwrap()).unwrap();
    let b = serde_json::to_string(&build(&opts).unwrap()).unwrap();
    assert_eq!(a, b);
}

#[test]
fn health_follows_the_limits_it_is_given() {
    let dir = fixture();
    let mut opts = BuildOptions::new(dir.path());
    let lim = |lines| Limits {
        lines: Some(lines),
        ..Default::default()
    };
    opts.limits.insert("web".into(), lim(90)); // 85 of 90: near
    opts.limits.insert("core".into(), lim(50)); // 60 of 50: over
    opts.limits.insert("svc".into(), lim(1000)); // ok
    let snap = build(&opts).unwrap();
    let health = |id: &str| snap.parts.iter().find(|p| p.id == id).unwrap().health;
    assert_eq!(health("web"), Health::Near);
    assert_eq!(health("core"), Health::Over);
    assert_eq!(health("svc"), Health::Ok);
    assert_eq!(health("cli"), Health::Unbudgeted);
    assert_eq!(
        snap.parts
            .iter()
            .find(|p| p.id == "core")
            .unwrap()
            .budget
            .as_ref()
            .unwrap()
            .lines,
        Some(50)
    );
}

#[test]
fn the_command_prints_the_snapshot_as_json_and_writes_the_picture() {
    let dir = fixture();
    let svg = dir.path().join("out.svg");
    let out = Command::new(env!("CARGO_BIN_EXE_retaskable"))
        .args(["map", "--json", "--svg"])
        .arg(&svg)
        .arg("--repo")
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["v"], 1);
    assert_eq!(json["parts"].as_array().unwrap().len(), 5);
    assert_eq!(json["totals"]["lines"], 256);
    let picture = std::fs::read_to_string(&svg).unwrap();
    assert!(picture.starts_with("<svg") && picture.contains("web"));
}

#[test]
fn a_folder_that_is_not_a_repository_is_walked_and_untracked_files_count() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "a/x.ts", &lines("export const x =", 10));
    put(dir.path(), "node_modules/dep/i.js", "x\n");
    let snap = build(&BuildOptions::new(dir.path())).unwrap();
    assert_eq!(snap.totals.lines, 10);
    assert_eq!(snap.commit, "unknown");
}
