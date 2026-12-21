//! Part discovery (docs/specs/app-map.md section 2.3): the folders of the manifests and the top-level folders, a part over 40%
//! of the code split into its subfolders, a part under 1% merged into its parent. Plain code over sizes, nothing else.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::files::FileInfo;
use super::manifests::Manifest;

/// A part over this share of the code (percent) is split.
pub const SPLIT_PCT: u64 = 40;
/// A part under this share of the code (percent) is merged.
pub const MERGE_PCT: u64 = 1;
const SPLIT_ROUNDS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PartDraft {
    pub id: String,
    /// Its own folder first (`.` for the root part), then the folders merged into it.
    pub paths: Vec<String>,
    pub lines: u64,
    pub test_lines: u64,
    pub files: u64,
    pub deps: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Layout {
    pub parts: Vec<PartDraft>,
    /// Each folder a part owns (its own and the merged ones) and the part's place in `parts`.
    dirs: HashMap<String, usize>,
    root: Option<usize>,
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// The deepest root at or above the folder of `path`; `.` when none.
fn owner_dir(path: &str, roots: &BTreeSet<String>) -> String {
    let mut d = parent(path);
    loop {
        if d.is_empty() {
            return ".".to_string();
        }
        if roots.contains(d) {
            return d.to_string();
        }
        d = parent(d);
    }
}

#[derive(Default, Clone, Copy)]
struct Agg {
    lines: u64,
    test_lines: u64,
    /// Counted code files, tests not among them.
    files: u64,
    /// Every file, tests too: whether the folder holds anything.
    all: u64,
}

fn aggregate(files: &[FileInfo], roots: &BTreeSet<String>) -> BTreeMap<String, Agg> {
    let mut out: BTreeMap<String, Agg> = BTreeMap::new();
    for f in files {
        let a = out.entry(owner_dir(&f.path, roots)).or_default();
        a.lines += f.lines;
        a.test_lines += f.test_lines;
        a.all += 1;
        a.files += u64::from(!f.test);
    }
    out
}

/// `src/app` to `src-app`; `.` is `root`.
pub fn slug(path: &str) -> String {
    let mut out = String::new();
    for c in path.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() { "root".to_string() } else { out }
}

fn under(path: &str, dir: &str) -> bool {
    dir == "." || path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

pub fn discover(files: &[FileInfo], manifests: &[Manifest]) -> Layout {
    let manifest_dirs: BTreeSet<String> = manifests
        .iter()
        .filter(|m| m.package && !m.dir.is_empty())
        .map(|m| m.dir.clone())
        .collect();
    let mut roots: BTreeSet<String> = BTreeSet::new();
    roots.insert(".".to_string());
    roots.extend(manifest_dirs.iter().cloned());
    for f in files {
        if let Some((top, _)) = f.path.split_once('/') {
            roots.insert(top.to_string());
        }
    }
    let total: u64 = files.iter().map(|f| f.lines).sum();

    // Split what holds too much, into its subfolders (its own files stay with it).
    for _ in 0..SPLIT_ROUNDS {
        let agg = aggregate(files, &roots);
        let mut added = BTreeSet::new();
        for (dir, a) in &agg {
            if dir == "." || a.lines * 100 <= total * SPLIT_PCT {
                continue;
            }
            for f in files
                .iter()
                .filter(|f| under(&f.path, dir) && owner_dir(&f.path, &roots) == *dir)
            {
                if let Some((seg, _)) = f.path[dir.len() + 1..].split_once('/') {
                    added.insert(format!("{dir}/{seg}"));
                }
            }
        }
        if added.is_empty() {
            break;
        }
        roots.extend(added);
    }

    // Merge what is small into its parent part (not a package of its own, not the root).
    let mut order: Vec<String> = roots
        .iter()
        .filter(|d| *d != "." && !manifest_dirs.contains(*d))
        .cloned()
        .collect();
    order.sort_by(|a, b| b.matches('/').count().cmp(&a.matches('/').count()).then(a.cmp(b)));
    let mut merged: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for dir in order {
        let agg = aggregate(files, &roots);
        let a = agg.get(&dir).copied().unwrap_or_default();
        let small = total > 0 && a.lines * 100 < total * MERGE_PCT;
        if a.all > 0 && !small {
            continue;
        }
        roots.remove(&dir);
        let mut carried = merged.remove(&dir).unwrap_or_default();
        if a.all > 0 {
            carried.push(dir.clone());
        }
        if !carried.is_empty() {
            let heir = owner_dir(&format!("{dir}/x"), &roots);
            merged.entry(heir).or_default().extend(carried);
        }
    }

    // The parts: roots that hold files (a split parent with none left is gone).
    let agg = aggregate(files, &roots);
    let mut layout = Layout::default();
    let mut used: BTreeSet<String> = BTreeSet::new();
    for dir in &roots {
        let a = agg.get(dir).copied().unwrap_or_default();
        let carried = merged.get(dir).cloned().unwrap_or_default();
        if a.all == 0 && carried.is_empty() {
            continue;
        }
        let mut id = slug(dir);
        let base = id.clone();
        let mut n = 2;
        while !used.insert(id.clone()) {
            id = format!("{base}-{n}");
            n += 1;
        }
        let mut paths = vec![dir.clone()];
        let mut rest = carried;
        rest.sort();
        rest.dedup();
        paths.extend(rest);
        let idx = layout.parts.len();
        for p in &paths {
            layout.dirs.insert(p.clone(), idx);
        }
        if dir == "." {
            layout.root = Some(idx);
        }
        layout.parts.push(PartDraft {
            id,
            paths,
            lines: a.lines,
            test_lines: a.test_lines,
            files: a.files,
            deps: 0,
        });
    }

    // Libraries: a manifest's count goes to its own part; the root manifest's to the largest part with no manifest.
    for m in manifests.iter().filter(|m| m.deps > 0) {
        let idx = if m.dir.is_empty() {
            default_home(&layout, &manifest_dirs)
        } else if let Some(i) = layout.dirs.get(&m.dir).copied() {
            Some(i)
        } else {
            // Its own part was split away: the biggest piece under it.
            layout
                .parts
                .iter()
                .enumerate()
                .filter(|(_, p)| under(&p.paths[0], &m.dir))
                .max_by_key(|(_, p)| (p.lines, std::cmp::Reverse(p.id.clone())))
                .map(|(i, _)| i)
                .or_else(|| default_home(&layout, &manifest_dirs))
        };
        if let Some(i) = idx {
            layout.parts[i].deps += m.deps;
        }
    }
    layout
}

fn default_home(layout: &Layout, manifest_dirs: &BTreeSet<String>) -> Option<usize> {
    let plain = |p: &PartDraft| !manifest_dirs.contains(&p.paths[0]);
    layout
        .parts
        .iter()
        .enumerate()
        .filter(|(_, p)| plain(p))
        .max_by_key(|(_, p)| (p.paths[0] == "src", p.lines, std::cmp::Reverse(p.id.clone())))
        .map(|(i, _)| i)
        .or_else(|| {
            layout
                .parts
                .iter()
                .enumerate()
                .max_by_key(|(_, p)| (p.lines, std::cmp::Reverse(p.id.clone())))
                .map(|(i, _)| i)
        })
}

impl Layout {
    /// The part (its place in `parts`) a file belongs to.
    pub fn part_of(&self, path: &str) -> Option<usize> {
        let mut d = parent(path);
        loop {
            if let Some(i) = self.dirs.get(d) {
                return Some(*i);
            }
            if d.is_empty() {
                return self.root;
            }
            d = parent(d);
        }
    }

    /// The part a folder (a package's) belongs to.
    pub fn part_of_dir(&self, dir: &str) -> Option<usize> {
        self.part_of(&format!("{dir}/x"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::imports::{Lang, PkgKind};

    fn file(path: &str, lines: u64) -> FileInfo {
        FileInfo {
            path: path.to_string(),
            lang: Lang::Other,
            test: false,
            lines,
            test_lines: 0,
            refs: vec![],
        }
    }

    fn pkg(dir: &str, deps: u64) -> Manifest {
        Manifest {
            dir: dir.to_string(),
            kind: PkgKind::Node,
            name: Some(dir.to_string()),
            deps,
            package: true,
        }
    }

    fn names(l: &Layout) -> Vec<(String, u64)> {
        l.parts.iter().map(|p| (p.paths[0].clone(), p.lines)).collect()
    }

    #[test]
    fn top_level_folders_are_parts_and_root_files_form_the_root_part() {
        let files = vec![file("a/x.ts", 40), file("b/y.ts", 40), file("main.ts", 20)];
        let l = discover(&files, &[]);
        assert_eq!(names(&l), vec![(".".into(), 20), ("a".into(), 40), ("b".into(), 40)]);
        assert_eq!(l.parts[0].id, "root");
        assert_eq!(l.part_of("a/x.ts"), Some(1));
        assert_eq!(l.part_of("main.ts"), Some(0));
    }

    #[test]
    fn a_part_over_forty_percent_with_subfolders_is_split_and_keeps_its_own_files() {
        let files = vec![
            file("src/lib.rs", 10),
            file("src/a/x.rs", 200),
            file("src/b/y.rs", 190),
            file("web/w.ts", 100),
        ];
        let l = discover(&files, &[]);
        let n = names(&l);
        assert!(n.contains(&("src".into(), 10)), "{n:?}");
        assert!(n.contains(&("src/a".into(), 200)));
        assert!(n.contains(&("src/b".into(), 190)));
        assert!(n.contains(&("web".into(), 100)));
        assert_eq!(
            l.part_of("src/a/x.rs").map(|i| l.parts[i].id.clone()).as_deref(),
            Some("src-a")
        );
    }

    #[test]
    fn a_split_parent_with_no_files_of_its_own_disappears() {
        let files = vec![file("src/a/x.rs", 200), file("src/b/y.rs", 190), file("web/w.ts", 100)];
        let ids: Vec<String> = discover(&files, &[]).parts.into_iter().map(|p| p.id).collect();
        assert_eq!(ids, vec!["src-a", "src-b", "web"]);
    }

    #[test]
    fn a_part_under_one_percent_merges_into_its_parent_or_the_root() {
        let files = vec![
            file("src/a/x.rs", 300),
            file("src/b/y.rs", 300),
            file("src/tiny/z.rs", 2),
            file("scripts/s.sh", 3),
            file("app/m.ts", 400),
        ];
        let l = discover(&files, &[]);
        let src_tiny = l.part_of("src/tiny/z.rs").unwrap();
        // `src` has no files of its own and takes the tiny one in; both are small, so they land in the root part with `scripts`.
        assert_eq!(l.parts[src_tiny].id, "root");
        assert_eq!(l.parts[src_tiny].lines, 5);
        assert_eq!(l.parts[src_tiny].paths, vec![".", "scripts", "src", "src/tiny"]);
        assert_eq!(l.part_of("scripts/s.sh"), Some(src_tiny));
    }

    #[test]
    fn a_small_folder_merges_into_a_surviving_parent_part() {
        let files = vec![
            file("src/lib.rs", 100),
            file("src/a/x.rs", 450),
            file("src/tiny/z.rs", 3),
            file("web/w.ts", 100),
        ];
        let l = discover(&files, &[]);
        let src = l.part_of("src/lib.rs").unwrap();
        assert_eq!(l.part_of("src/tiny/z.rs"), Some(src));
        assert_eq!(l.parts[src].lines, 103);
        assert_eq!(l.parts[src].paths, vec!["src", "src/tiny"]);
    }

    #[test]
    fn a_package_is_never_merged_and_its_libraries_are_its_own() {
        let files = vec![file("big/a.ts", 1000), file("tiny/b.ts", 2)];
        let l = discover(&files, &[pkg("tiny", 3)]);
        let tiny = l.part_of("tiny/b.ts").unwrap();
        assert_eq!(l.parts[tiny].id, "tiny");
        assert_eq!(l.parts[tiny].deps, 3);
    }

    #[test]
    fn the_root_manifests_libraries_go_to_the_largest_part_without_a_manifest_preferring_src() {
        let files = vec![file("src/a.rs", 300), file("other/b.rs", 400), file("pkg/c.ts", 500)];
        let mut root = pkg("", 7);
        root.package = true;
        let l = discover(&files, &[root, pkg("pkg", 2)]);
        let at = |p: &str| l.parts[l.part_of(p).unwrap()].deps;
        assert_eq!((at("src/a.rs"), at("other/b.rs"), at("pkg/c.ts")), (7, 0, 2));
    }

    #[test]
    fn ids_are_stable_slugs_and_unique() {
        assert_eq!(slug("src/App Core"), "src-app-core");
        assert_eq!(slug("."), "root");
        let files = vec![file("a-b/x.ts", 50), file("a/b/y.ts", 50)];
        let ids: Vec<String> = discover(&files, &[pkg("a/b", 0)])
            .parts
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
    }

    #[test]
    fn no_code_means_no_parts() {
        assert!(discover(&[], &[]).parts.is_empty());
    }

    #[test]
    fn test_only_folders_fold_into_the_root_part_with_their_test_lines() {
        let mut t = file("tests/it.rs", 0);
        t.test = true;
        t.test_lines = 30;
        let files = vec![file("src/a.rs", 500), t];
        let l = discover(&files, &[]);
        let root = l.part_of("tests/it.rs").unwrap();
        assert_eq!(l.parts[root].test_lines, 30);
    }

    #[test]
    fn a_package_folder_belongs_to_the_part_that_holds_it() {
        let files = vec![
            file("a/x.ts", 40),
            file("a/deep/er/y.ts", 10),
            file("b/z.ts", 400),
            file("main.ts", 20),
        ];
        let l = discover(&files, &[]);
        let a = l.part_of("a/x.ts");
        assert_eq!(l.part_of_dir("a"), a);
        assert_eq!(l.part_of_dir("a/deep/er"), a, "a folder under a part is that part's");
        assert_eq!(l.part_of_dir("b"), l.part_of("b/z.ts"));
        assert_ne!(l.part_of_dir("a"), l.part_of_dir("b"));
        assert_eq!(
            l.part_of_dir("nowhere"),
            l.part_of("main.ts"),
            "an unknown folder falls to the root part"
        );
    }
}
