//! The builder (docs/specs/app-map.md section 2): a repository checkout in, a [`Snapshot`] out. Files, parts, arrows, unused
//! files and health are worked out by plain code; the names and descriptions are left as folder names and "No description yet"
//! for [`super::label`] to replace. Same checkout, same time, same snapshot.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use super::files::{self, FileInfo};
use super::health::health_of;
use super::imports::{Lang, Resolver, Target};
use super::manifests;
use super::parts::{self, Layout};
use super::{Arrow, BuildOptions, Deadline, Kind, MapError, Part, Snapshot, Totals, UNUSED_DAYS, UNUSED_MAX};

/// File names of a part shown to the model.
pub const SAMPLE_FILES: usize = 8;
pub const NO_WORDS: &str = "No description yet";

fn git_line(root: &Path, args: &[&str]) -> Option<String> {
    let out = crate::git_bin::command(root).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The commit the checkout is at.
pub fn head_of(root: &Path) -> String {
    git_line(root, &["rev-parse", "HEAD"])
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

const ENTRY_STEMS: [&str; 24] = [
    "main",
    "index",
    "lib",
    "mod",
    "__init__",
    "__main__",
    "app",
    "server",
    "cli",
    "setup",
    "conftest",
    "manage",
    "wsgi",
    "asgi",
    "build",
    "page",
    "route",
    "layout",
    "middleware",
    "_app",
    "_document",
    "settings",
    "vite-env",
    "sw",
];
const ENTRY_DIRS: [&str; 15] = [
    "bin",
    "routes",
    "pages",
    "app",
    "api",
    "scripts",
    "migrations",
    "examples",
    "benches",
    "functions",
    "public",
    "workers",
    "stories",
    "management",
    "commands",
];

/// A file that starts something or is found by its place, not by an import: never listed as unused.
pub fn is_entry(path: &str) -> bool {
    let lower = path.to_lowercase();
    let mut segs: Vec<&str> = lower.split('/').collect();
    let name = segs.pop().unwrap_or("");
    let stem = name.split('.').next().unwrap_or(name);
    ENTRY_STEMS.contains(&stem)
        || name.ends_with(".d.ts")
        || name.contains(".config.")
        || name.contains(".stories.")
        || stem.ends_with("config")
        || segs.iter().any(|s| ENTRY_DIRS.contains(s))
}

fn kind_of(dir_name: &str, paths: &[&str]) -> Kind {
    let name = dir_name.to_lowercase();
    let has = |f: &str| {
        paths
            .iter()
            .any(|p| p.rsplit('/').next().is_some_and(|n| n.eq_ignore_ascii_case(f)))
    };
    if matches!(
        name.as_str(),
        "api" | "server" | "backend" | "worker" | "workers" | "service" | "services" | "functions"
    ) {
        Kind::Service
    } else if matches!(name.as_str(), "data" | "db" | "migrations" | "schema" | "seeds") {
        Kind::Data
    } else if [
        "main.rs",
        "main.py",
        "main.ts",
        "main.tsx",
        "app.tsx",
        "app.vue",
        "app.py",
        "index.html",
    ]
    .iter()
    .any(|f| has(f))
    {
        Kind::App
    } else {
        Kind::Library
    }
}

fn folder_name(dir: &str, repo_name: &str) -> String {
    if dir == "." {
        repo_name.to_string()
    } else {
        dir.rsplit('/').next().unwrap_or(dir).to_string()
    }
}

/// The unix time a file was last committed.
fn last_commit_secs(root: &Path, path: &str) -> Option<i64> {
    git_line(root, &["log", "-1", "--format=%ct", "--", path])?.parse().ok()
}

/// What a build gives: the snapshot and, for the model's read, a few of the biggest file names of each part.
#[derive(Debug, Clone)]
pub struct Built {
    pub snapshot: Snapshot,
    pub samples: BTreeMap<String, Vec<String>>,
}

pub fn build(opts: &BuildOptions) -> Result<Snapshot, MapError> {
    build_with_samples(opts).map(|b| b.snapshot)
}

pub fn build_with_samples(opts: &BuildOptions) -> Result<Built, MapError> {
    let deadline = Deadline::after(opts.budget);
    let root = opts.root.as_path();
    if !root.is_dir() {
        return Err(MapError::NoRepo(format!("{} is not a folder", root.display())));
    }
    let paths = files::list_files(root).map_err(MapError::NoRepo)?;
    let infos = files::count_all(root, &paths, &deadline)?;
    let manifests = manifests::find(root, &paths);
    let layout = parts::discover(&infos, &manifests);

    let known: HashSet<String> = infos.iter().map(|f| f.path.clone()).collect();
    let pkgs = manifests::pkgs(&manifests);
    let resolver = Resolver {
        files: &known,
        pkgs: &pkgs,
    };

    // Arrows and who imports what.
    let mut imported: HashSet<String> = HashSet::new();
    let mut crossing: BTreeMap<(usize, usize), u64> = BTreeMap::new();
    let by_path: HashMap<&str, &FileInfo> = infos.iter().map(|f| (f.path.as_str(), f)).collect();
    for (i, f) in infos.iter().enumerate() {
        if i % 256 == 0 && deadline.expired() {
            return Err(MapError::TimedOut);
        }
        let Some(from_part) = layout.part_of(&f.path) else {
            continue;
        };
        let mut seen: BTreeSet<Target> = BTreeSet::new();
        for r in &f.refs {
            seen.extend(resolver.resolve(&f.path, r));
        }
        for t in seen {
            let to_part = match &t {
                Target::File(p) if p == &f.path => continue,
                Target::File(p) => {
                    imported.insert(p.clone());
                    if by_path.get(p.as_str()).is_none_or(|t| t.test) {
                        continue;
                    }
                    layout.part_of(p)
                }
                Target::Pkg(dir) => layout.part_of_dir(dir),
            };
            if let Some(to) = to_part
                && to != from_part
                && !f.test
            {
                *crossing.entry((from_part, to)).or_default() += 1;
            }
        }
    }

    // Unused: nothing imports it, it is not an entry point, and it has sat untouched.
    let mut unused: Vec<Vec<String>> = vec![Vec::new(); layout.parts.len()];
    let cutoff_secs = opts.now_ms / 1000 - UNUSED_DAYS * 86_400;
    for f in infos.iter().filter(|f| !f.test && f.lang != Lang::Other) {
        if deadline.expired() {
            break;
        }
        if imported.contains(&f.path) || is_entry(&f.path) {
            continue;
        }
        let Some(part) = layout.part_of(&f.path) else { continue };
        if unused[part].len() >= UNUSED_MAX {
            continue;
        }
        if last_commit_secs(root, &f.path).is_some_and(|at| at < cutoff_secs) {
            unused[part].push(f.path.clone());
        }
    }

    Ok(assemble(opts, &layout, &infos, crossing, unused))
}

fn assemble(
    opts: &BuildOptions,
    layout: &Layout,
    infos: &[FileInfo],
    crossing: BTreeMap<(usize, usize), u64>,
    mut unused: Vec<Vec<String>>,
) -> Built {
    let repo_name = opts
        .root
        .canonicalize()
        .unwrap_or_else(|_| opts.root.clone())
        .file_name()
        .map_or_else(|| "repository".to_string(), |n| n.to_string_lossy().into_owned());
    let mut owned: Vec<Vec<&str>> = vec![Vec::new(); layout.parts.len()];
    for f in infos {
        if let Some(i) = layout.part_of(&f.path) {
            owned[i].push(f.path.as_str());
        }
    }
    let mut parts: Vec<Part> = layout
        .parts
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let budget = opts.limits.get(&d.id).cloned();
            let measured = opts.measured.get(&d.id).cloned();
            let name = folder_name(&d.paths[0], &repo_name);
            let mut list = std::mem::take(&mut unused[i]);
            list.sort();
            Part {
                kind: kind_of(&name, &owned[i]),
                runs_on: None,
                health: health_of(d.lines, d.files, d.deps, budget.as_ref(), measured.as_ref()),
                id: d.id.clone(),
                name,
                about: NO_WORDS.to_string(),
                paths: d.paths.clone(),
                lines: d.lines,
                files: d.files,
                deps: d.deps,
                test_lines: d.test_lines,
                budget,
                measured,
                unused: list,
                proposed: None,
            }
        })
        .collect();
    let arrows: Vec<Arrow> = {
        let mut a: Vec<Arrow> = crossing
            .into_iter()
            .map(|((from, to), count)| Arrow {
                from: layout.parts[from].id.clone(),
                to: layout.parts[to].id.clone(),
                label: "imports".to_string(),
                count,
            })
            .collect();
        a.sort_by(|x, y| (&x.from, &x.to).cmp(&(&y.from, &y.to)));
        a
    };
    // Before the sort: `owned` is in the parts' order.
    super::runs_on::assign(&mut parts, &arrows, &owned);
    parts.sort_by(|a, b| a.id.cmp(&b.id));
    let totals = Totals {
        lines: parts.iter().map(|p| p.lines).sum(),
        files: parts.iter().map(|p| p.files).sum(),
        deps: parts.iter().map(|p| p.deps).sum(),
    };
    let samples = layout
        .parts
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let mut big: Vec<&FileInfo> = infos
                .iter()
                .filter(|f| !f.test && layout.part_of(&f.path) == Some(i))
                .collect();
            big.sort_by(|a, b| b.lines.cmp(&a.lines).then(a.path.cmp(&b.path)));
            (
                d.id.clone(),
                big.into_iter().take(SAMPLE_FILES).map(|f| f.path.clone()).collect(),
            )
        })
        .collect();
    Built {
        snapshot: Snapshot {
            v: 1,
            commit: head_of(&opts.root),
            at: opts.now_ms,
            parts,
            arrows,
            totals,
        },
        samples,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_points_are_never_unused() {
        for p in [
            "src/main.rs",
            "src/lib.rs",
            "src/index.ts",
            "src/bin/tool.rs",
            "app/(tabs)/home.tsx",
            "vite.config.ts",
            "pkg/__init__.py",
            "scripts/seed.ts",
            "types/global.d.ts",
            "build.rs",
        ] {
            assert!(is_entry(p), "{p}");
        }
        assert!(!is_entry("src/old_helper.ts"));
        assert!(!is_entry("pkg/helpers.py"));
    }

    #[test]
    fn a_part_is_a_service_data_app_or_library_by_its_folder_and_files() {
        assert_eq!(kind_of("api", &[]), Kind::Service);
        assert_eq!(kind_of("db", &[]), Kind::Data);
        assert_eq!(kind_of("core", &["core/src/main.rs"]), Kind::App);
        assert_eq!(kind_of("core", &["core/a.rs"]), Kind::Library);
    }

    #[test]
    fn a_folder_that_is_not_there_is_an_error_not_a_panic() {
        let err = build(&BuildOptions::new("/definitely/not/here")).unwrap_err();
        assert!(matches!(err, MapError::NoRepo(_)));
    }

    #[test]
    fn a_spent_budget_ends_the_build_as_timed_out() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.ts"), "x\n").unwrap();
        let mut o = BuildOptions::new(dir.path());
        o.budget = std::time::Duration::ZERO;
        assert!(matches!(build(&o), Err(MapError::TimedOut)));
    }
}
