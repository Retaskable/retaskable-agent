//! New dependencies, from the manifests a change touches (spec 06.11, "Measuring"): the names in the manifest now
//! that the manifest at the merge base did not have. Plain line reading, no TOML or YAML library.
use std::collections::BTreeSet;

use serde_json::Value;

/// Whether `path` is a manifest the budget reads.
pub fn is_manifest(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let name = path.rsplit('/').next().unwrap_or("");
    let requirements = name.starts_with("requirements") && name.ends_with(".txt");
    requirements
        || matches!(
            name,
            "Cargo.toml" | "package.json" | "go.mod" | "pyproject.toml" | "Gemfile" | "composer.json"
        )
}

/// The dependency names the manifest at `path` lists.
pub fn names(path: &str, text: &str) -> BTreeSet<String> {
    let path = path.replace('\\', "/");
    let name = path.rsplit('/').next().unwrap_or("");
    match name {
        "Cargo.toml" => cargo(text),
        "package.json" => json_keys(
            text,
            &[
                "dependencies",
                "devDependencies",
                "peerDependencies",
                "optionalDependencies",
            ],
        ),
        "composer.json" => json_keys(text, &["require", "require-dev"])
            .into_iter()
            .filter(|n| n != "php" && !n.starts_with("ext-"))
            .collect(),
        "go.mod" => go_mod(text),
        "pyproject.toml" => pyproject(text),
        "Gemfile" => gemfile(text),
        n if n.starts_with("requirements") => requirements(text),
        _ => BTreeSet::new(),
    }
}

/// How many dependencies `new` has that `old` did not (a new manifest has an empty `old`).
pub fn new_deps(path: &str, old: &str, new: &str) -> usize {
    let before = names(path, old);
    names(path, new).difference(&before).count()
}

fn json_keys(text: &str, sections: &[&str]) -> BTreeSet<String> {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return BTreeSet::new();
    };
    sections
        .iter()
        .filter_map(|s| v.get(*s)?.as_object())
        .flat_map(|o| o.keys().cloned())
        .collect()
}

fn strip_comment(line: &str) -> &str {
    line.split('#').next().unwrap_or("").trim()
}

fn is_dep_section(name: &str) -> bool {
    ["dependencies", "dev-dependencies", "build-dependencies"]
        .iter()
        .any(|s| name == *s || name.ends_with(&format!(".{s}")))
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches(|c| c == '"' || c == '\'').to_string()
}

/// Cargo.toml: a key of a `[dependencies]`-like table (also `[target.'cfg(..)'.dependencies]` and
/// `[workspace.dependencies]`), and a `[dependencies.name]` table.
fn cargo(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut in_deps = false;
    for line in text.lines() {
        let line = strip_comment(line);
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let header = header.trim_matches(|c| c == '[' || c == ']').trim();
            in_deps = is_dep_section(header);
            // `[dependencies.serde]`: the table is the dependency.
            for s in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some((_, name)) = header.split_once(&format!("{s}.")) {
                    out.insert(unquote(name));
                }
            }
            continue;
        }
        if in_deps && let Some((key, _)) = line.split_once('=') {
            let key = unquote(key.split('.').next().unwrap_or(key));
            if !key.is_empty() {
                out.insert(key);
            }
        }
    }
    out
}

/// go.mod: `require x v1` and the lines of a `require ( ... )` block, leaving out `// indirect` ones.
fn go_mod(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut block = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("require (") {
            block = true;
            continue;
        }
        if block && line == ")" {
            block = false;
            continue;
        }
        let body = if block {
            Some(line)
        } else {
            line.strip_prefix("require ")
        };
        if let Some(body) = body.filter(|b| !b.contains("// indirect"))
            && let Some(name) = body.split_whitespace().next().filter(|n| !n.starts_with("//"))
        {
            out.insert(name.to_string());
        }
    }
    out
}

fn requirement_name(spec: &str) -> Option<String> {
    let name: String = spec
        .trim()
        .chars()
        .take_while(|c| !matches!(c, '=' | '<' | '>' | '!' | '~' | ';' | '[' | ' ' | '@' | '(' | ','))
        .collect();
    (!name.is_empty()).then(|| name.to_ascii_lowercase().replace('_', "-"))
}

/// requirements*.txt: one requirement a line, no options or includes.
fn requirements(text: &str) -> BTreeSet<String> {
    text.lines()
        .map(strip_comment)
        .filter(|l| !l.is_empty() && !l.starts_with('-'))
        .filter_map(requirement_name)
        .collect()
}

/// pyproject.toml: the strings of `[project] dependencies = [...]` (also `optional-dependencies` tables) and the keys
/// of `[tool.poetry.dependencies]` (and its groups), without `python`.
fn pyproject(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut section = String::new();
    let mut array = false;
    for raw in text.lines() {
        let line = strip_comment(raw);
        if !array && let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = header.trim().to_string();
            continue;
        }
        let in_project = section == "project" || section == "project.optional-dependencies";
        let in_poetry = section.starts_with("tool.poetry") && section.ends_with("dependencies");
        if in_project && (array || line.starts_with("dependencies") || section.ends_with("optional-dependencies")) {
            let rest = if array {
                line
            } else {
                line.split_once('=').map_or(line, |(_, r)| r)
            };
            if !array && !rest.trim().starts_with('[') && section == "project" {
                continue;
            }
            if rest.contains('[') {
                array = true;
            }
            for part in rest.split('"').skip(1).step_by(2) {
                out.extend(requirement_name(part));
            }
            if rest.contains(']') {
                array = false;
            }
        } else if in_poetry && let Some((key, _)) = line.split_once('=') {
            let key = unquote(key);
            if !key.is_empty() && key != "python" {
                out.insert(key.to_ascii_lowercase());
            }
        }
    }
    out
}

/// Gemfile: `gem "name"`.
fn gemfile(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|l| {
            let rest = strip_comment(l).strip_prefix("gem ")?;
            let quote = rest.trim_start().chars().next().filter(|c| *c == '"' || *c == '\'')?;
            rest.trim_start()[1..].split(quote).next().map(str::to_string)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn manifests_are_known_by_file_name() {
        for p in [
            "Cargo.toml",
            "app/package.json",
            "go.mod",
            "requirements.txt",
            "requirements-dev.txt",
            "pyproject.toml",
            "Gemfile",
            "composer.json",
            "sub\\Cargo.toml",
        ] {
            assert!(is_manifest(p), "{p}");
        }
        for p in ["Cargo.lock", "notes.txt", "src/main.rs", "tsconfig.json"] {
            assert!(!is_manifest(p), "{p}");
        }
    }

    #[test]
    fn cargo_tables_and_inline_forms() {
        let text = "[package]\nname = \"x\"\n[dependencies]\nserde = \"1\"\ntokio = { version = \"1\" } # runtime\nlocal.workspace = true\n[dev-dependencies]\ntempfile = \"3\"\n[target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\n[dependencies.regex]\nversion = \"1\"\n[features]\nwindow = [\"dep:wry\"]\n";
        assert_eq!(
            names("Cargo.toml", text),
            set(&["serde", "tokio", "local", "tempfile", "libc", "regex"])
        );
        let new = format!("{text}[build-dependencies]\ncc = \"1\"\n");
        assert_eq!(new_deps("Cargo.toml", text, &new), 1);
        // A version bump or a dependency that moved tables is not new.
        assert_eq!(
            new_deps("Cargo.toml", text, &text.replace("serde = \"1\"", "serde = \"2\"")),
            0
        );
        assert_eq!(new_deps("Cargo.toml", "", text), 6);
    }

    #[test]
    fn package_json_all_four_sections() {
        let text = r#"{"name":"x","dependencies":{"a":"1"},"devDependencies":{"b":"1"},"peerDependencies":{"c":"1"},"optionalDependencies":{"d":"1"},"scripts":{"e":"x"}}"#;
        assert_eq!(names("web/package.json", text), set(&["a", "b", "c", "d"]));
        assert_eq!(new_deps("package.json", r#"{"dependencies":{"a":"1"}}"#, text), 3);
        assert!(names("package.json", "not json").is_empty());
    }

    #[test]
    fn requirements_files_ignore_options_comments_and_versions() {
        let text = "# tools\nrequests>=2.0\nFlask_Login==0.6 ; python_version>'3'\n-r base.txt\n--index-url http://x\nnumpy[extra]\n\n";
        assert_eq!(
            names("requirements.txt", text),
            set(&["requests", "flask-login", "numpy"])
        );
        assert_eq!(new_deps("requirements.txt", "requests\n", text), 2);
    }

    #[test]
    fn go_mod_single_and_block_requires_without_indirect() {
        let text = "module m\n\ngo 1.22\n\nrequire github.com/a/b v1.0.0\n\nrequire (\n\tgithub.com/c/d v1.2.3\n\tgithub.com/e/f v0.1.0 // indirect\n)\n";
        assert_eq!(names("go.mod", text), set(&["github.com/a/b", "github.com/c/d"]));
    }

    #[test]
    fn pyproject_project_and_poetry_dependencies() {
        let text = "[project]\nname = \"x\"\ndependencies = [\n  \"httpx>=0.2\",\n  \"rich\",\n]\n\n[tool.poetry.dependencies]\npython = \"^3.11\"\nclick = \"^8\"\n[tool.poetry.group.dev.dependencies]\npytest = \"^8\"\n[tool.other]\ndependencies = \"nope\"\n";
        assert_eq!(
            names("pyproject.toml", text),
            set(&["httpx", "rich", "click", "pytest"])
        );
        let one = "[project]\ndependencies = [\"a\", \"b>=1\"]\n";
        assert_eq!(names("pyproject.toml", one), set(&["a", "b"]));
    }

    #[test]
    fn gemfile_and_composer() {
        assert_eq!(
            names(
                "Gemfile",
                "source 'https://x'\ngem 'rails', '~> 7'\ngem \"puma\"\n# gem 'old'\n"
            ),
            set(&["rails", "puma"])
        );
        let composer = r#"{"require":{"php":">=8","ext-json":"*","a/b":"1"},"require-dev":{"c/d":"1"}}"#;
        assert_eq!(names("composer.json", composer), set(&["a/b", "c/d"]));
    }
}
