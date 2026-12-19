//! Manifests (docs/specs/app-map.md section 2.3 and 2.5): the folders that are packages of their own, and how many libraries
//! each declares. Read with plain patterns, so a manifest that is odd reads as fewer libraries, never as an error.
use std::path::Path;

use super::files::dir_is_noise;
use super::imports::{Pkg, PkgKind};

/// One manifest found in the checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// Its folder, `""` for the root.
    pub dir: String,
    pub kind: PkgKind,
    pub name: Option<String>,
    /// Libraries it declares.
    pub deps: u64,
    /// A package of its own (not only a workspace list).
    pub package: bool,
}

const DEEPEST: usize = 4;

/// The manifests among `paths`, read from `root`; sorted by folder.
pub fn find(root: &Path, paths: &[String]) -> Vec<Manifest> {
    let mut out: Vec<Manifest> = Vec::new();
    for p in paths {
        let (dir, file) = p.rsplit_once('/').unwrap_or(("", p.as_str()));
        if dir.split('/').filter(|s| !s.is_empty()).count() > DEEPEST || (!dir.is_empty() && dir_is_noise(dir)) {
            continue;
        }
        if !matches!(
            file,
            "Cargo.toml" | "package.json" | "pyproject.toml" | "go.mod" | "requirements.txt"
        ) {
            continue;
        }
        // A fixture's manifest is not a part of the application.
        if dir.split('/').any(|s| {
            matches!(
                s.to_lowercase().as_str(),
                "tests" | "test" | "__tests__" | "fixtures" | "testdata"
            )
        }) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(root.join(p)) else {
            continue;
        };
        if meta.len() > 1024 * 1024 {
            continue;
        }
        let Ok(bytes) = std::fs::read(root.join(p)) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let found = match file {
            "Cargo.toml" => Some(cargo(dir, &text)),
            "package.json" => package_json(dir, &text),
            "pyproject.toml" => Some(pyproject(dir, &text)),
            "go.mod" => Some(go_mod(dir, &text)),
            _ => Some(Manifest {
                dir: dir.to_string(),
                kind: PkgKind::Python,
                name: None,
                deps: requirements(&text),
                package: false,
            }),
        };
        out.extend(found);
    }
    out.sort_by(|a, b| (&a.dir, a.kind as u8, &a.name).cmp(&(&b.dir, b.kind as u8, &b.name)));
    out
}

/// The packages the import readers can name.
pub fn pkgs(manifests: &[Manifest]) -> Vec<Pkg> {
    manifests
        .iter()
        .filter(|m| m.package)
        .map(|m| Pkg {
            dir: m.dir.clone(),
            name: m.name.clone(),
            kind: m.kind,
        })
        .collect()
}

fn quoted(line: &str) -> Option<String> {
    let start = line.find('"')? + 1;
    let end = line[start..].find('"')? + start;
    Some(line[start..end].to_string())
}

fn cargo(dir: &str, text: &str) -> Manifest {
    let (mut section, mut name, mut package, mut deps) = (String::new(), None, false, 0u64);
    let mut depth = 0i32;
    for raw in text.lines() {
        let line = raw.trim();
        if depth > 0 {
            depth += brackets(line);
            continue;
        }
        if line.starts_with('[') && !line.starts_with("[[") {
            section = line.trim_matches(|c| c == '[' || c == ']').trim().to_string();
            if section == "package" {
                package = true;
            }
            // `[dependencies.foo]` is one library.
            if let Some((head, _)) = section.rsplit_once('.')
                && is_deps_table(head)
            {
                deps += 1;
            }
            continue;
        }
        if section == "package" && name.is_none() && line.starts_with("name") {
            name = quoted(line);
            continue;
        }
        if is_deps_table(&section) && !line.is_empty() && !line.starts_with('#') && line.contains('=') {
            deps += 1;
            depth = brackets(line.split_once('=').map_or("", |(_, v)| v)).max(0);
        }
    }
    Manifest {
        dir: dir.to_string(),
        kind: PkgKind::Cargo,
        name,
        deps,
        package,
    }
}

/// How many more brackets and braces a value opens than closes.
fn brackets(s: &str) -> i32 {
    let mut d = 0;
    let mut in_str = false;
    for c in s.chars() {
        match c {
            '"' => in_str = !in_str,
            '{' | '[' if !in_str => d += 1,
            '}' | ']' if !in_str => d -= 1,
            '#' if !in_str => break,
            _ => {}
        }
    }
    d
}

fn is_deps_table(section: &str) -> bool {
    let last = section.rsplit('.').next().unwrap_or(section);
    matches!(last, "dependencies" | "dev-dependencies" | "build-dependencies")
        && (section == last || section.starts_with("target.") || section == "workspace.dependencies")
}

fn package_json(dir: &str, text: &str) -> Option<Manifest> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let count = |k: &str| v.get(k).and_then(|d| d.as_object()).map_or(0, |d| d.len() as u64);
    let name = v.get("name").and_then(|n| n.as_str()).map(str::to_string);
    Some(Manifest {
        dir: dir.to_string(),
        kind: PkgKind::Node,
        package: name.is_some() || !dir.is_empty(),
        name,
        deps: count("dependencies") + count("devDependencies"),
    })
}

fn pyproject(dir: &str, text: &str) -> Manifest {
    let (mut section, mut name, mut deps, mut in_array) = (String::new(), None, 0u64, false);
    for raw in text.lines() {
        let line = raw.trim();
        if in_array {
            deps += line.matches('"').count() as u64 / 2 + line.matches('\'').count() as u64 / 2;
            if line.contains(']') {
                in_array = false;
            }
            continue;
        }
        if line.starts_with('[') {
            section = line.trim_matches(|c| c == '[' || c == ']').to_string();
            continue;
        }
        if matches!(section.as_str(), "project" | "tool.poetry") && name.is_none() && line.starts_with("name") {
            name = quoted(line);
        }
        if section == "project" && line.starts_with("dependencies") && line.contains('[') {
            let rest = line.split_once('[').map_or("", |(_, r)| r);
            deps += rest.matches('"').count() as u64 / 2;
            in_array = !rest.contains(']');
        }
        if section == "tool.poetry.dependencies"
            && line.contains('=')
            && !line.starts_with("python")
            && !line.starts_with('#')
        {
            deps += 1;
        }
    }
    Manifest {
        dir: dir.to_string(),
        kind: PkgKind::Python,
        name,
        deps,
        package: true,
    }
}

fn requirements(text: &str) -> u64 {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('-'))
        .count() as u64
}

fn go_mod(dir: &str, text: &str) -> Manifest {
    let (mut name, mut deps, mut block) = (None, 0u64, false);
    for raw in text.lines() {
        let line = raw.trim();
        if block {
            if line.starts_with(')') {
                block = false;
            } else if !line.is_empty() && !line.starts_with("//") {
                deps += 1;
            }
        } else if let Some(m) = line.strip_prefix("module ") {
            name = Some(m.trim().to_string());
        } else if line.starts_with("require (") {
            block = true;
        } else if line.starts_with("require ") {
            deps += 1;
        }
    }
    Manifest {
        dir: dir.to_string(),
        kind: PkgKind::Go,
        name,
        deps,
        package: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_counts_every_dependency_table_and_skips_inline_table_bodies() {
        let toml = "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[features]\nwindow = [\"dep:wry\"]\n\n[dependencies]\nanyhow = \"1\"\nserde = { version = \"1\", features = [\"derive\"] }\nbig = { version = \"1\",\n  features = [\n    \"a\",\n    \"b\",\n  ] }\nrand.workspace = true\n\n[dev-dependencies]\ntempfile = \"3\"\n\n[target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\n\n[dependencies.extra]\nversion = \"1\"\n";
        let m = cargo("", toml);
        assert_eq!(m.name.as_deref(), Some("my-app"));
        assert!(m.package);
        assert_eq!(m.deps, 7);
    }

    #[test]
    fn a_virtual_workspace_manifest_is_not_a_package() {
        let m = cargo(
            "",
            "[workspace]\nmembers = [\"a\", \"b\"]\n[workspace.dependencies]\nx = \"1\"\n",
        );
        assert!(!m.package);
        assert_eq!(m.deps, 1);
    }

    #[test]
    fn package_json_counts_dependencies_and_dev_dependencies() {
        let m = package_json(
            "web",
            r#"{"name":"@o/web","dependencies":{"a":"1","b":"1"},"devDependencies":{"c":"1"}}"#,
        )
        .unwrap();
        assert_eq!((m.name.as_deref(), m.deps, m.package), (Some("@o/web"), 3, true));
        assert!(package_json("", "not json").is_none());
        assert!(!package_json("", r#"{"workspaces":["a"]}"#).unwrap().package);
    }

    #[test]
    fn pyproject_go_mod_and_requirements_count_their_libraries() {
        let m = pyproject(
            "",
            "[project]\nname = \"svc\"\ndependencies = [\n  \"requests\",\n  \"click>=8\",\n]\n",
        );
        assert_eq!((m.name.as_deref(), m.deps), (Some("svc"), 2));
        let p = pyproject(
            "",
            "[tool.poetry]\nname = \"p\"\n[tool.poetry.dependencies]\npython = \"^3.11\"\nflask = \"^3\"\n",
        );
        assert_eq!(p.deps, 1);
        let g = go_mod(
            "",
            "module example.com/m\n\ngo 1.22\n\nrequire (\n\ta v1\n\tb v2 // indirect\n)\nrequire c v3\n",
        );
        assert_eq!((g.name.as_deref(), g.deps), (Some("example.com/m"), 3));
        assert_eq!(requirements("# c\nflask==2\n\n-r other.txt\nrequests\n"), 2);
    }

    #[test]
    fn manifests_in_vendored_or_fixture_folders_are_ignored_and_the_result_is_sorted() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        for (p, t) in [
            ("b/package.json", "{\"name\":\"b\"}"),
            ("a/package.json", "{\"name\":\"a\"}"),
            ("node_modules/x/package.json", "{\"name\":\"x\"}"),
            ("tests/fixtures/package.json", "{\"name\":\"f\"}"),
        ] {
            std::fs::create_dir_all(r.join(p).parent().unwrap()).unwrap();
            std::fs::write(r.join(p), t).unwrap();
        }
        let paths: Vec<String> = [
            "b/package.json",
            "a/package.json",
            "node_modules/x/package.json",
            "tests/fixtures/package.json",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let got: Vec<_> = find(r, &paths).into_iter().map(|m| m.dir).collect();
        assert_eq!(got, vec!["a", "b"]);
    }
}
