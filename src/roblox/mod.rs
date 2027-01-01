//! Roblox projects (docs/specs/agent/roblox-projects.md). `detect` is ported from `src/scan.rs` in
//! `jamez667/roblox`: pure, over the file names at a repo's root.
use std::path::Path;

use crate::config::{CheckConfig, ProjectType};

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
    fn duplicate_file_entries_do_not_duplicate_install_commands() {
        let plan = detect(&[PROJECT_FILE, ROKIT_MANIFEST, ROKIT_MANIFEST]).unwrap();
        assert_eq!(plan.install_commands, vec!["rokit install"]);
    }
}
