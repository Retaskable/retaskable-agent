//! Roblox projects (docs/specs/agent/roblox-projects.md). `detect` is ported from `src/scan.rs` in
//! `jamez667/roblox`: pure, over the file names at a repo's root.
use std::path::Path;

pub mod definitions;
pub mod play;

use crate::config::{CheckConfig, ProjectType};
use crate::env::Env;
use std::path::PathBuf;

const PROJECT_FILE: &str = "default.project.json";
const ROKIT_MANIFEST: &str = "rokit.toml";
const WALLY_MANIFEST: &str = "wally.toml";

/// The Play command: Rojo's own server.
const PLAY_COMMAND: &str = "rojo serve";

/// The five checks in the spec's order: name, command, blocking, timeout in seconds.
const SUGGESTED_CHECKS: [(&str, &str, bool, u64); 5] = [
    ("stylua", "stylua --check src", false, 120),
    ("selene", "selene src", false, 300),
    (
        "types",
        "rojo sourcemap default.project.json -o sourcemap.json && luau-lsp analyze --sourcemap sourcemap.json --definitions .roblox/globalTypes.d.luau src",
        true,
        900,
    ),
    ("test", "lune run test", true, 600),
    ("build", "rojo build -o build.rbxl", true, 600),
];

/// What the scan suggests for a Roblox project. The install commands run first, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct RobloxProject {
    pub project_type: ProjectType,
    pub install_commands: Vec<&'static str>,
    pub suggested_checks: Vec<CheckConfig>,
    pub play_command: &'static str,
}

/// A Roblox project has `default.project.json` with `rokit.toml` or `wally.toml`. Names are matched
/// exactly (case-sensitive).
pub fn detect(files: &[&str]) -> Option<RobloxProject> {
    let has = |name: &str| files.contains(&name);
    if !has(PROJECT_FILE) || !(has(ROKIT_MANIFEST) || has(WALLY_MANIFEST)) {
        return None;
    }

    // Rokit before Wally, whatever the listing order.
    let mut install_commands = Vec::new();
    if has(ROKIT_MANIFEST) {
        install_commands.push("rokit install");
    }
    if has(WALLY_MANIFEST) {
        install_commands.push("wally install");
    }

    let suggested_checks = SUGGESTED_CHECKS
        .iter()
        .map(|&(name, command, blocking, timeout_sec)| CheckConfig {
            name: name.to_string(),
            command: command.to_string(),
            blocking,
            timeout_sec,
        })
        .collect();

    Some(RobloxProject {
        project_type: ProjectType::Game,
        install_commands,
        suggested_checks,
        play_command: PLAY_COMMAND,
    })
}

/// [`detect`] over what is at `repo`'s root. It lists the folder rather than asking whether a path
/// exists, which ignores case on Windows and macOS.
pub fn detect_in(repo: &Path) -> Option<RobloxProject> {
    let names: Vec<String> = std::fs::read_dir(repo)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    detect(&names.iter().map(String::as_str).collect::<Vec<_>>())
}

/// Whether `dir` is a Roblox checkout (roblox-projects.md 4.4).
pub fn is_roblox(dir: &Path) -> bool {
    detect_in(dir).is_some()
}

/// The install commands for `dir`, in order: `rokit install` then `wally install`, each only when
/// its manifest is present. Empty for a non-Roblox checkout.
pub fn install_commands(dir: &Path) -> Vec<&'static str> {
    detect_in(dir).map(|p| p.install_commands).unwrap_or_default()
}

/// `~/.rokit/bin` for the home in `env` (`HOME`, or `USERPROFILE` on Windows), where Rokit puts
/// the tools it installs (roblox-projects.md 4.3).
pub fn rokit_bin_dir(env: &Env) -> Option<PathBuf> {
    crate::engines::resolve::home(env).map(|h| h.join(".rokit").join("bin"))
}

/// `path` with `~/.rokit/bin` first, for a Roblox checkout: Rokit then picks the version
/// `rokit.toml` pins (roblox-projects.md 4.3). Unchanged when there's no home or no Roblox
/// checkout.
pub fn path_with_rokit(path: &str, dir: &Path, env: &Env) -> String {
    let Some(bin) = rokit_bin_dir(env) else {
        return path.to_string();
    };
    if !is_roblox(dir) {
        return path.to_string();
    }
    let entries = std::iter::once(bin).chain(std::env::split_paths(path));
    std::env::join_paths(entries)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string())
}

/// Whether any Roblox checkout sits under `root`, looking at most four levels deep (a project's
/// worktrees). Used by the setup check, which only shows the Rokit line when missing for a
/// computer that actually has a Roblox project (roblox-projects.md 4.6).
pub fn any_roblox_checkout(root: &Path) -> bool {
    fn walk(dir: &Path, depth: u32) -> bool {
        if depth == 0 {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && (is_roblox(&path) || walk(&path, depth - 1)) {
                return true;
            }
        }
        false
    }
    walk(root, 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_file_plus_rokit_is_detected() {
        let plan = detect(&[PROJECT_FILE, ROKIT_MANIFEST]).expect("detected");
        assert_eq!(plan.project_type, ProjectType::Game);
        assert_eq!(plan.install_commands, vec!["rokit install"]);
        assert_eq!(plan.suggested_checks.len(), 5);
    }

    #[test]
    fn project_file_plus_wally_is_detected() {
        let plan = detect(&[WALLY_MANIFEST, PROJECT_FILE]).expect("detected");
        assert_eq!(plan.install_commands, vec!["wally install"]);
    }

    #[test]
    fn both_manifests_install_rokit_then_wally() {
        let plan = detect(&[WALLY_MANIFEST, ROKIT_MANIFEST, PROJECT_FILE]).unwrap();
        assert_eq!(plan.install_commands, vec!["rokit install", "wally install"]);
    }

    #[test]
    fn project_file_alone_is_not_detected() {
        assert_eq!(detect(&[PROJECT_FILE]), None);
    }

    #[test]
    fn manifest_alone_is_not_detected() {
        assert_eq!(detect(&[ROKIT_MANIFEST]), None);
        assert_eq!(detect(&[WALLY_MANIFEST]), None);
        assert_eq!(detect(&[ROKIT_MANIFEST, WALLY_MANIFEST]), None);
    }

    #[test]
    fn empty_and_unrelated_directories_are_not_detected() {
        assert_eq!(detect(&[]), None);
        assert_eq!(detect(&["Cargo.toml", "README.md", "src"]), None);
    }

    #[test]
    fn unrelated_files_do_not_affect_detection() {
        let plan = detect(&[".gitignore", PROJECT_FILE, "AGENTS.md", WALLY_MANIFEST]).unwrap();
        assert_eq!(plan.install_commands, vec!["wally install"]);
    }

    #[test]
    fn file_names_are_case_sensitive() {
        assert_eq!(detect(&["Default.project.json", ROKIT_MANIFEST]), None);
        assert_eq!(detect(&[PROJECT_FILE, "Rokit.toml"]), None);
        assert_eq!(detect(&[PROJECT_FILE, "WALLY.TOML"]), None);
    }

    #[test]
    fn suggested_checks_are_in_spec_order() {
        let plan = detect(&[PROJECT_FILE, ROKIT_MANIFEST]).unwrap();
        let names: Vec<&str> = plan.suggested_checks.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["stylua", "selene", "types", "test", "build"]);
        let blocking: Vec<bool> = plan.suggested_checks.iter().map(|c| c.blocking).collect();
        assert_eq!(blocking, vec![false, false, true, true, true]);
    }

    #[test]
    fn install_commands_for_a_dir_follow_its_manifests() {
        let dir = tempfile::tempdir().unwrap();
        assert!(install_commands(dir.path()).is_empty());
        std::fs::write(dir.path().join("default.project.json"), "{}").unwrap();
        assert!(install_commands(dir.path()).is_empty());
        std::fs::write(dir.path().join("wally.toml"), "").unwrap();
        assert_eq!(install_commands(dir.path()), vec!["wally install"]);
        std::fs::write(dir.path().join("rokit.toml"), "").unwrap();
        assert_eq!(install_commands(dir.path()), vec!["rokit install", "wally install"]);
    }

    #[test]
    fn rokit_bin_dir_is_under_the_home() {
        let env = Env::from_pairs([("HOME", "/home/x")]);
        assert_eq!(rokit_bin_dir(&env), Some(PathBuf::from("/home/x/.rokit/bin")));
        let env = Env::from_pairs([("USERPROFILE", "C:/Users/x")]);
        assert_eq!(rokit_bin_dir(&env), Some(PathBuf::from("C:/Users/x/.rokit/bin")));
        assert_eq!(rokit_bin_dir(&Env::empty()), None);
    }

    #[test]
    fn path_with_rokit_puts_the_rokit_bin_first_only_for_a_roblox_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let env = Env::from_pairs([("HOME", "/home/x"), ("PATH", "/usr/bin")]);
        assert_eq!(path_with_rokit("/usr/bin", dir.path(), &env), "/usr/bin");
        std::fs::write(dir.path().join("default.project.json"), "{}").unwrap();
        std::fs::write(dir.path().join("rokit.toml"), "").unwrap();
        let joined = path_with_rokit("/usr/bin", dir.path(), &env);
        // Compare parsed entries, not the raw string: `PathBuf::join` normalizes separators to
        // the platform's own (`\` on Windows), so the joined string isn't plain `/`-delimited.
        let entries: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(
            entries,
            vec![
                PathBuf::from("/home/x").join(".rokit").join("bin"),
                PathBuf::from("/usr/bin")
            ],
            "{joined}"
        );
    }

    #[test]
    fn any_roblox_checkout_finds_a_nested_checkout_only() {
        let root = tempfile::tempdir().unwrap();
        assert!(!any_roblox_checkout(root.path()));
        let nested = root.path().join("projects").join("p").join("worktrees").join("lane");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("default.project.json"), "{}").unwrap();
        assert!(!any_roblox_checkout(root.path()));
        std::fs::write(nested.join("wally.toml"), "").unwrap();
        assert!(any_roblox_checkout(root.path()));
    }

    #[test]
    fn duplicate_file_entries_do_not_duplicate_install_commands() {
        let plan = detect(&[PROJECT_FILE, ROKIT_MANIFEST, ROKIT_MANIFEST]).unwrap();
        assert_eq!(plan.install_commands, vec!["rokit install"]);
    }
}
