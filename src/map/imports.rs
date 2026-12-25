//! The import readers (docs/specs/app-map.md section 2.4): what a file asks of other files, read from its text with plain
//! patterns for TypeScript and JavaScript, Rust and Python, and worked out to the file (or the package) it lands on. A language
//! the reader does not know gives nothing.
use std::collections::{BTreeSet, HashSet};
use std::sync::LazyLock;

use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Js,
    Rust,
    Python,
    Other,
}

impl Lang {
    pub fn of(path: &str) -> Lang {
        match path.rsplit_once('.').map(|(_, e)| e.to_lowercase()).as_deref() {
            Some("ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte") => Lang::Js,
            Some("rs") => Lang::Rust,
            Some("py") => Lang::Python,
            _ => Lang::Other,
        }
    }
}

/// One thing a file asks for, before it is worked out to a file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ref {
    /// A TypeScript or JavaScript module specifier as written.
    Js(String),
    /// Rust `mod name;`.
    RsMod(String),
    /// A Rust path as written, from its first segment (`crate`, or a crate's name).
    RsPath(Vec<String>),
    /// Python: leading dots, the dotted module, the names imported from it.
    Py {
        level: usize,
        module: String,
        names: Vec<String>,
    },
}

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

static JS_FROM: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?:import|export)\s+(?:[^'"`;]*?\s+from\s+)?['"]([^'"\n]+)['"]"#));
static JS_REQUIRE: LazyLock<Regex> = LazyLock::new(|| re(r#"(?:require|import)\s*\(\s*['"]([^'"\n]+)['"]\s*\)"#));
static RS_MOD: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;"));
static RS_USE: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([^;]+);"));
static RS_INLINE: LazyLock<Regex> = LazyLock::new(|| re(r"\bcrate((?:::[A-Za-z_]\w*)+)"));
static PY_IMPORT: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*import\s+([\w.,\s]+?)(?:\s+as\s+\w+)?\s*(?:#.*)?$"));
static PY_FROM: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*from\s+(\.*)([\w.]*)\s+import\s+(.+)$"));

/// What `text` asks for, sorted and without repeats.
pub fn extract(lang: Lang, text: &str) -> Vec<Ref> {
    let mut out: BTreeSet<Ref> = BTreeSet::new();
    match lang {
        Lang::Js => {
            for c in JS_FROM.captures_iter(text).chain(JS_REQUIRE.captures_iter(text)) {
                out.insert(Ref::Js(c[1].to_string()));
            }
        }
        Lang::Rust => {
            for c in RS_MOD.captures_iter(text) {
                out.insert(Ref::RsMod(c[1].to_string()));
            }
            for c in RS_USE.captures_iter(text) {
                for path in expand_use(&c[1]) {
                    let first = path.first().map(String::as_str).unwrap_or("");
                    if !path.is_empty() && !matches!(first, "std" | "core" | "alloc" | "self" | "super") {
                        out.insert(Ref::RsPath(path));
                    }
                }
            }
            for line in text.lines().filter(|l| !l.trim_start().starts_with("//")) {
                for c in RS_INLINE.captures_iter(line) {
                    let mut path = vec!["crate".to_string()];
                    path.extend(c[1].split("::").filter(|s| !s.is_empty()).map(str::to_string));
                    out.insert(Ref::RsPath(path));
                }
            }
        }
        Lang::Python => {
            for line in text.lines() {
                if let Some(c) = PY_FROM.captures(line) {
                    let names = c[3]
                        .split('#')
                        .next()
                        .unwrap_or("")
                        .replace(['(', ')'], " ")
                        .split(',')
                        .filter_map(|n| n.split_whitespace().next().map(str::to_string))
                        .filter(|n| n != "*")
                        .collect();
                    out.insert(Ref::Py {
                        level: c[1].len(),
                        module: c[2].to_string(),
                        names,
                    });
                } else if let Some(c) = PY_IMPORT.captures(line) {
                    for m in c[1].split(',') {
                        if let Some(m) = m.split_whitespace().next() {
                            out.insert(Ref::Py {
                                level: 0,
                                module: m.to_string(),
                                names: Vec::new(),
                            });
                        }
                    }
                }
            }
        }
        Lang::Other => {}
    }
    out.into_iter().collect()
}

/// A `use` tree as the paths it names: `crate::{a::b, c as d}` is `crate::a::b` and `crate::c`.
pub fn expand_use(s: &str) -> Vec<Vec<String>> {
    let s = s.trim();
    let Some(open) = s.find('{') else {
        return vec![clean_path(s)];
    };
    let prefix = clean_path(&s[..open]);
    let mut depth = 0;
    let mut close = s.len();
    for (i, ch) in s.char_indices().skip_while(|(i, _)| *i < open) {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    close = i;
                    break;
                }
            }
            _ => {}
        }
    }
    let inner = &s[open + 1..close.max(open + 1)];
    let (mut parts, mut depth, mut start) = (Vec::new(), 0, 0);
    for (i, ch) in inner.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    let mut out = Vec::new();
    for p in parts.into_iter().filter(|p| !crate::text::is_blank(p)) {
        for tail in expand_use(p) {
            let mut v = prefix.clone();
            v.extend(tail);
            out.push(v);
        }
    }
    out
}

fn clean_path(s: &str) -> Vec<String> {
    let s = s.split(" as ").next().unwrap_or("");
    s.split("::")
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "self" && *p != "*")
        .map(str::to_string)
        .collect()
}

/// One package (a manifest's folder) the resolver knows: its folder (`""` for the root) and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pkg {
    pub dir: String,
    pub name: Option<String>,
    pub kind: PkgKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PkgKind {
    Cargo,
    Node,
    Python,
    Go,
}

/// Where an import lands.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    File(String),
    /// A whole package, by its folder, when no file inside it could be named.
    Pkg(String),
}

pub struct Resolver<'a> {
    pub files: &'a HashSet<String>,
    pub pkgs: &'a [Pkg],
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn join(dir: &str, rest: &str) -> String {
    let mut out: Vec<&str> = if dir.is_empty() {
        vec![]
    } else {
        dir.split('/').collect()
    };
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

fn under(path: &str, dir: &str) -> bool {
    dir.is_empty() || path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

const JS_EXT: [&str; 10] = [
    ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".vue", ".svelte", ".mts", ".cts",
];

impl Resolver<'_> {
    /// The nearest package of `kind` around `path` (the deepest manifest folder it is under).
    fn pkg_of(&self, path: &str, kind: PkgKind) -> Option<&Pkg> {
        self.pkgs
            .iter()
            .filter(|p| p.kind == kind && under(path, &p.dir))
            .max_by_key(|p| p.dir.len())
    }

    fn js_file(&self, base: &str) -> Option<String> {
        if self.files.contains(base) {
            return Some(base.to_string());
        }
        for ext in JS_EXT {
            let c = format!("{base}{ext}");
            if self.files.contains(&c) {
                return Some(c);
            }
        }
        // TypeScript writes `./a.js` for `./a.ts`.
        if let Some((stem, ext)) = base.rsplit_once('.')
            && matches!(ext, "js" | "jsx" | "mjs" | "cjs")
        {
            for e in ["ts", "tsx", "mts", "cts"] {
                let c = format!("{stem}.{e}");
                if self.files.contains(&c) {
                    return Some(c);
                }
            }
        }
        for ext in JS_EXT {
            let c = format!("{base}/index{ext}");
            if self.files.contains(&c) {
                return Some(c);
            }
        }
        None
    }

    fn js(&self, from: &str, spec: &str) -> Option<Target> {
        let dir = parent(from);
        if spec == "." || spec == ".." || spec.starts_with("./") || spec.starts_with("../") {
            return self.js_file(&join(dir, spec)).map(Target::File);
        }
        if let Some(rest) = spec.strip_prefix("@/").or_else(|| spec.strip_prefix("~/")) {
            let root = self.pkg_of(from, PkgKind::Node).map_or("", |p| p.dir.as_str());
            return [join(root, &format!("src/{rest}")), join(root, rest)]
                .iter()
                .find_map(|b| self.js_file(b))
                .map(Target::File);
        }
        let pkg = self.pkgs.iter().filter(|p| p.kind == PkgKind::Node).find(|p| {
            p.name
                .as_deref()
                .is_some_and(|n| spec == n || spec.strip_prefix(n).is_some_and(|r| r.starts_with('/')))
        })?;
        let sub = spec[pkg.name.as_deref()?.len()..].trim_start_matches('/');
        if !sub.is_empty()
            && let Some(f) = [join(&pkg.dir, &format!("src/{sub}")), join(&pkg.dir, sub)]
                .iter()
                .find_map(|b| self.js_file(b))
        {
            return Some(Target::File(f));
        }
        Some(Target::Pkg(pkg.dir.clone()))
    }

    /// The crate a Rust file belongs to and its source folder.
    fn crate_src(&self, from: &str) -> String {
        let dir = self.pkg_of(from, PkgKind::Cargo).map_or("", |p| p.dir.as_str());
        join(dir, "src")
    }

    fn rs_module(&self, base: &str) -> Option<String> {
        [format!("{base}.rs"), format!("{base}/mod.rs")]
            .into_iter()
            .find(|c| self.files.contains(c))
    }

    fn rs_mod(&self, from: &str, name: &str) -> Option<Target> {
        let file = from.rsplit('/').next().unwrap_or(from);
        let dir = parent(from);
        let base = if matches!(file, "mod.rs" | "lib.rs" | "main.rs") {
            dir.to_string()
        } else {
            join(dir, file.trim_end_matches(".rs"))
        };
        self.rs_module(&join(&base, name)).map(Target::File)
    }

    fn rs_path(&self, from: &str, path: &[String]) -> Option<Target> {
        let (src, own) = if path.first().map(String::as_str) == Some("crate") {
            (self.crate_src(from), true)
        } else {
            let name = path.first()?;
            let pkg = self.pkgs.iter().filter(|p| p.kind == PkgKind::Cargo).find(|p| {
                p.name
                    .as_deref()
                    .is_some_and(|n| n.replace('-', "_") == name.replace('-', "_"))
            })?;
            let own = self.pkg_of(from, PkgKind::Cargo).is_some_and(|o| o.dir == pkg.dir);
            (join(&pkg.dir, "src"), own)
        };
        let rest = &path[1..];
        for k in (1..=rest.len()).rev() {
            if let Some(f) = self.rs_module(&join(&src, &rest[..k].join("/"))) {
                return Some(Target::File(f));
            }
        }
        for root in ["lib.rs", "main.rs"] {
            let f = join(&src, root);
            if self.files.contains(&f) {
                return Some(Target::File(f));
            }
        }
        (!own).then(|| Target::Pkg(parent(&src).to_string()))
    }

    fn py_module(&self, base: &str) -> Option<String> {
        [format!("{base}.py"), format!("{base}/__init__.py")]
            .into_iter()
            .find(|c| self.files.contains(c))
    }

    fn py(&self, from: &str, level: usize, module: &str, names: &[String]) -> Vec<Target> {
        let rel = module.replace('.', "/");
        let mut roots: Vec<String> = Vec::new();
        if level > 0 {
            let mut d = parent(from);
            for _ in 1..level {
                d = parent(d);
            }
            roots.push(d.to_string());
        } else {
            let pkg = self.pkg_of(from, PkgKind::Python).map_or("", |p| p.dir.as_str());
            for r in [
                String::new(),
                pkg.to_string(),
                join(pkg, "src"),
                "src".to_string(),
                parent(from).to_string(),
            ] {
                if !roots.contains(&r) {
                    roots.push(r);
                }
            }
        }
        let mut out = BTreeSet::new();
        for root in &roots {
            let base = join(root, &rel);
            let mut hit = false;
            if !module.is_empty()
                && let Some(f) = self.py_module(&base)
            {
                out.insert(Target::File(f));
                hit = true;
            }
            for n in names {
                if let Some(f) = self.py_module(&join(&base, n)) {
                    out.insert(Target::File(f));
                    hit = true;
                }
            }
            if hit {
                break;
            }
        }
        out.into_iter().collect()
    }

    /// The files and packages `r`, written in `from`, lands on.
    pub fn resolve(&self, from: &str, r: &Ref) -> Vec<Target> {
        let one = |t: Option<Target>| t.into_iter().collect::<Vec<_>>();
        match r {
            Ref::Js(s) => one(self.js(from, s)),
            Ref::RsMod(n) => one(self.rs_mod(from, n)),
            Ref::RsPath(p) => one(self.rs_path(from, p)),
            Ref::Py { level, module, names } => self.py(from, *level, module, names),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn typescript_imports_requires_reexports_and_dynamic_imports_are_read() {
        let src = "import a from './a';\nimport { b } from \"../b\";\nimport type { C } from '@/c';\nimport './side';\nexport * from './re';\nexport { x } from './x';\nconst d = require('./d');\nconst e = await import('./e');\nimport {\n  q,\n} from './multi';\nexport const s = 'not an import';\n";
        let got: Vec<String> = extract(Lang::Js, src)
            .into_iter()
            .map(|r| match r {
                Ref::Js(s) => s,
                _ => unreachable!(),
            })
            .collect();
        for want in ["./a", "../b", "@/c", "./side", "./re", "./x", "./d", "./e", "./multi"] {
            assert!(got.contains(&want.to_string()), "{want} in {got:?}");
        }
        assert_eq!(got.len(), 9, "{got:?}");
    }

    #[test]
    fn rust_mod_use_and_inline_crate_paths_are_read() {
        let src = "mod a;\npub mod b;\npub(crate) mod c;\nmod inline { }\nuse crate::x::y::Z;\nuse crate::{p::q, r as s, t::{u, v}};\nuse std::fmt;\nuse serde::Serialize;\nuse mycrate::m::n;\n// crate::commented::out\nfn f() { crate::text::truncate(); }\n";
        let got = extract(Lang::Rust, src);
        let mods: Vec<_> = got
            .iter()
            .filter_map(|r| if let Ref::RsMod(m) = r { Some(m.as_str()) } else { None })
            .collect();
        assert_eq!(mods, vec!["a", "b", "c"]);
        let paths: Vec<String> = got
            .iter()
            .filter_map(|r| {
                if let Ref::RsPath(p) = r {
                    Some(p.join("::"))
                } else {
                    None
                }
            })
            .collect();
        for want in [
            "crate::x::y::Z",
            "crate::p::q",
            "crate::r",
            "crate::t::u",
            "crate::t::v",
            "crate::text::truncate",
            "serde::Serialize",
            "mycrate::m::n",
        ] {
            assert!(paths.contains(&want.to_string()), "{want} in {paths:?}");
        }
        assert!(!paths.iter().any(|p| p.starts_with("std") || p.contains("commented")));
    }

    #[test]
    fn use_trees_expand_with_self_globs_and_renames() {
        let got: Vec<String> = expand_use("crate::a::{self, b::*, c as d}")
            .into_iter()
            .map(|p| p.join("::"))
            .collect();
        assert_eq!(got, vec!["crate::a", "crate::a::b", "crate::a::c"]);
    }

    #[test]
    fn python_imports_and_from_imports_are_read() {
        let src = "import os, sys\nimport a.b.c as abc\nfrom pkg.mod import x, y as z  # note\nfrom . import sib\nfrom ..up import (one,\n    two)\nfrom pkg import *\n    import indented\n";
        let got = extract(Lang::Python, src);
        assert!(got.contains(&Ref::Py {
            level: 0,
            module: "os".into(),
            names: vec![]
        }));
        assert!(got.contains(&Ref::Py {
            level: 0,
            module: "a.b.c".into(),
            names: vec![]
        }));
        assert!(got.contains(&Ref::Py {
            level: 0,
            module: "pkg.mod".into(),
            names: vec!["x".into(), "y".into()]
        }));
        assert!(got.contains(&Ref::Py {
            level: 1,
            module: "".into(),
            names: vec!["sib".into()]
        }));
        assert!(got.contains(&Ref::Py {
            level: 2,
            module: "up".into(),
            names: vec!["one".into()]
        }));
        assert!(got.contains(&Ref::Py {
            level: 0,
            module: "indented".into(),
            names: vec![]
        }));
    }

    #[test]
    fn an_unknown_language_reads_nothing() {
        assert!(extract(Lang::Other, "import x from 'y'").is_empty());
    }

    #[test]
    fn typescript_specifiers_land_on_files_with_extensions_index_and_js_for_ts() {
        let files = set(&[
            "src/a.ts",
            "src/b/index.tsx",
            "src/c.ts",
            "web/src/d.ts",
            "web/src/e.ts",
        ]);
        let pkgs = vec![
            Pkg {
                dir: "web".into(),
                name: Some("@org/web".into()),
                kind: PkgKind::Node,
            },
            Pkg {
                dir: "".into(),
                name: Some("root".into()),
                kind: PkgKind::Node,
            },
        ];
        let r = Resolver {
            files: &files,
            pkgs: &pkgs,
        };
        let f = |t: &str| vec![Target::File(t.to_string())];
        assert_eq!(r.resolve("src/x.ts", &Ref::Js("./a".into())), f("src/a.ts"));
        assert_eq!(r.resolve("src/x.ts", &Ref::Js("./b".into())), f("src/b/index.tsx"));
        assert_eq!(r.resolve("src/b/y.ts", &Ref::Js("../c.js".into())), f("src/c.ts"));
        assert_eq!(r.resolve("web/src/x.ts", &Ref::Js("@/d".into())), f("web/src/d.ts"));
        assert_eq!(r.resolve("src/x.ts", &Ref::Js("@org/web/e".into())), f("web/src/e.ts"));
        assert_eq!(
            r.resolve("src/x.ts", &Ref::Js("@org/web".into())),
            vec![Target::Pkg("web".into())]
        );
        assert!(r.resolve("src/x.ts", &Ref::Js("react".into())).is_empty());
        assert!(r.resolve("src/x.ts", &Ref::Js("./missing".into())).is_empty());
    }

    #[test]
    fn rust_paths_land_on_module_files_and_sibling_crates() {
        let files = set(&[
            "src/lib.rs",
            "src/a.rs",
            "src/a/b.rs",
            "src/c/mod.rs",
            "src/c/d.rs",
            "core/src/lib.rs",
            "core/src/m.rs",
        ]);
        let pkgs = vec![
            Pkg {
                dir: "".into(),
                name: Some("my-app".into()),
                kind: PkgKind::Cargo,
            },
            Pkg {
                dir: "core".into(),
                name: Some("my-core".into()),
                kind: PkgKind::Cargo,
            },
        ];
        let r = Resolver {
            files: &files,
            pkgs: &pkgs,
        };
        let f = |t: &str| vec![Target::File(t.to_string())];
        let p = |s: &str| Ref::RsPath(s.split("::").map(String::from).collect());
        assert_eq!(r.resolve("src/lib.rs", &Ref::RsMod("a".into())), f("src/a.rs"));
        assert_eq!(r.resolve("src/a.rs", &Ref::RsMod("b".into())), f("src/a/b.rs"));
        assert_eq!(r.resolve("src/c/mod.rs", &Ref::RsMod("d".into())), f("src/c/d.rs"));
        assert_eq!(r.resolve("src/x.rs", &p("crate::a::b::Thing")), f("src/a/b.rs"));
        assert_eq!(r.resolve("src/x.rs", &p("crate::c::d")), f("src/c/d.rs"));
        assert_eq!(r.resolve("src/x.rs", &p("crate::c::Thing")), f("src/c/mod.rs"));
        assert_eq!(r.resolve("src/x.rs", &p("crate::Top")), f("src/lib.rs"));
        assert_eq!(r.resolve("src/x.rs", &p("my_core::m::f")), f("core/src/m.rs"));
        assert_eq!(r.resolve("core/src/m.rs", &p("crate::m")), f("core/src/m.rs"));
        assert_eq!(r.resolve("src/main.rs", &p("my_app::a")), f("src/a.rs"));
        assert!(r.resolve("src/x.rs", &p("serde::Serialize")).is_empty());
    }

    #[test]
    fn python_modules_land_on_files_packages_and_relative_siblings() {
        let files = set(&[
            "app/__init__.py",
            "app/util.py",
            "app/sub/__init__.py",
            "app/sub/leaf.py",
            "tool.py",
        ]);
        let pkgs = vec![Pkg {
            dir: "".into(),
            name: None,
            kind: PkgKind::Python,
        }];
        let r = Resolver {
            files: &files,
            pkgs: &pkgs,
        };
        let py = |level, module: &str, names: &[&str]| Ref::Py {
            level,
            module: module.into(),
            names: names.iter().map(|s| s.to_string()).collect(),
        };
        let f = |t: &str| Target::File(t.to_string());
        assert_eq!(r.resolve("tool.py", &py(0, "app.util", &[])), vec![f("app/util.py")]);
        assert_eq!(
            r.resolve("tool.py", &py(0, "app", &["util"])),
            vec![f("app/__init__.py"), f("app/util.py")]
        );
        assert_eq!(
            r.resolve("app/sub/leaf.py", &py(1, "", &["leaf"])),
            vec![f("app/sub/leaf.py")]
        );
        assert_eq!(
            r.resolve("app/sub/leaf.py", &py(2, "util", &[])),
            vec![f("app/util.py")]
        );
        assert!(r.resolve("tool.py", &py(0, "os.path", &[])).is_empty());
    }
}
