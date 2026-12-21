//! Finding the binary for each engine: `claude`, `cursor-agent`, `pi` and `codex`. One leaf module
//! (it reads only [`crate::env_path`]), so `setup_check` and the engines both depend on it and it
//! depends on neither. Each `resolve_*` takes the environment, the platform and the `PATH`
//! directories as arguments so it can be tested; each `resolve_*_on_path` reads them itself.
use crate::env::Env;
use std::path::PathBuf;

use anyhow::Result;

/// `resolveClaude()`: finds the real `claude` binary to run, following docs/specs/agent/
/// 04-architecture.md's "Finding Claude" — on Windows the `claude` on PATH is an npm shim batch
/// file, so this looks behind it for the `claude.exe` it wraps, since spawning a `.cmd` directly
/// from a piped child process is unreliable. `RETASKABLE_CLAUDE` always wins when set.
pub fn resolve_claude(env: &Env, windows: bool, path_dirs: &[PathBuf]) -> Result<PathBuf> {
    if let Some(over) = env.get("RETASKABLE_CLAUDE") {
        return Ok(PathBuf::from(over));
    }
    if !windows {
        return Ok(PathBuf::from("claude"));
    }
    for dir in path_dirs {
        let exe = dir.join("claude.exe");
        if exe.is_file() {
            return Ok(exe);
        }
        let shim = dir.join("claude.cmd");
        if shim.is_file() {
            let behind = dir
                .join("node_modules")
                .join("@anthropic-ai")
                .join("claude-code")
                .join("bin")
                .join("claude.exe");
            if behind.is_file() {
                return Ok(behind);
            }
        }
    }
    anyhow::bail!("claude.exe wasn't found on PATH behind the npm shim. Set RETASKABLE_CLAUDE to its full path.")
}

/// `resolve_claude`, reading PATH itself the way the real agent does.
pub fn resolve_claude_on_path(env: &Env) -> Result<PathBuf> {
    let dirs = crate::env_path::path_dirs(env);
    resolve_claude(env, cfg!(windows), &dirs)
}

/// `resolveCodex()`: `RETASKABLE_CODEX` always wins; otherwise the first `codex[.exe]` on `PATH`,
/// falling back to the bare name so a missing Codex is reported by the spawn itself.
pub fn resolve_codex(env: &Env, windows: bool, path_dirs: &[PathBuf]) -> PathBuf {
    if let Some(over) = env.get("RETASKABLE_CODEX") {
        return PathBuf::from(over);
    }
    let name = if windows { "codex.exe" } else { "codex" };
    for dir in path_dirs {
        let exe = dir.join(name);
        if exe.is_file() {
            return exe;
        }
    }
    PathBuf::from(name)
}

/// `resolve_codex`, reading `PATH` itself the way the real agent does.
pub fn resolve_codex_on_path(env: &Env) -> PathBuf {
    let dirs = crate::env_path::path_dirs(env);
    resolve_codex(env, cfg!(windows), &dirs)
}

/// `resolvePi()`: `RETASKABLE_PI` always wins; otherwise the first `pi[.exe]` on `PATH`. Never
/// errors (unlike `resolve_claude`): a missing pi isn't fatal, so this falls back to the bare name
/// and lets the spawn itself report "not installed".
pub fn resolve_pi(env: &Env, windows: bool, path_dirs: &[PathBuf]) -> PathBuf {
    if let Some(over) = env.get("RETASKABLE_PI") {
        return PathBuf::from(over);
    }
    let name = if windows { "pi.exe" } else { "pi" };
    for dir in path_dirs {
        let exe = dir.join(name);
        if exe.is_file() {
            return exe;
        }
    }
    PathBuf::from(name)
}

/// Whether pi is there to probe: `RETASKABLE_PI` names it, or `pi[.exe]` is a file in a `PATH` directory.
pub fn pi_found(env: &Env, windows: bool, path_dirs: &[PathBuf]) -> bool {
    found(env, "RETASKABLE_PI", if windows { "pi.exe" } else { "pi" }, path_dirs)
}

/// Whether Codex is there to probe: `RETASKABLE_CODEX` names it, or `codex[.exe]` is on `PATH`.
pub fn codex_found(env: &Env, windows: bool, path_dirs: &[PathBuf]) -> bool {
    found(
        env,
        "RETASKABLE_CODEX",
        if windows { "codex.exe" } else { "codex" },
        path_dirs,
    )
}

fn found(env: &Env, var: &str, name: &str, path_dirs: &[PathBuf]) -> bool {
    env.get(var).is_some() || path_dirs.iter().any(|d| d.join(name).is_file())
}

/// `resolve_pi`, reading `PATH` itself the way the real agent does.
pub fn resolve_pi_on_path(env: &Env) -> PathBuf {
    let dirs = crate::env_path::path_dirs(env);
    resolve_pi(env, cfg!(windows), &dirs)
}

/// `resolveCursor()` (`agent/src/engines/cursor.ts`): `RETASKABLE_CURSOR` always wins; otherwise
/// the first `cursor-agent[.exe]` (or, on Windows, `cursor-agent.cmd`) on PATH, then
/// `~/.local/bin`. Never errors (unlike `resolve_claude`): a missing Cursor isn't fatal, so this
/// falls back to the bare name and lets the spawn itself report "not installed".
pub fn resolve_cursor(env: &Env, windows: bool, path_dirs: &[PathBuf], home: Option<PathBuf>) -> PathBuf {
    if let Some(over) = env.get("RETASKABLE_CURSOR") {
        return PathBuf::from(over);
    }
    let name = if windows { "cursor-agent.exe" } else { "cursor-agent" };
    for dir in path_dirs {
        let exe = dir.join(name);
        if exe.is_file() {
            return exe;
        }
        if windows {
            let shim = dir.join("cursor-agent.cmd");
            if shim.is_file() {
                return shim;
            }
        }
    }
    if let Some(home) = home {
        let fallback = home.join(".local").join("bin").join(name);
        if fallback.is_file() {
            return fallback;
        }
    }
    PathBuf::from(name)
}

/// `resolve_cursor`, reading PATH and the home directory itself the way the real agent does.
pub fn resolve_cursor_on_path(env: &Env) -> PathBuf {
    let dirs = crate::env_path::path_dirs(env);
    let home = env.get("HOME").or_else(|| env.get("USERPROFILE")).map(PathBuf::from);
    resolve_cursor(env, cfg!(windows), &dirs, home)
}

/// `resolveSmartCoder()`: the user's own local-model coding tool (docs/specs/engines/
/// 15-the-smart-coder-engine.md). `RETASKABLE_SMART_CODER` always wins; otherwise the first
/// `smart-coder[.exe]` on `PATH`. Never errors (unlike `resolve_claude`): smart-coder is expert-only, never a
/// machine-wide default, so a computer without it just doesn't offer it (`expert::engines::installed`) and a
/// pick made anyway is reported by the spawn itself.
pub fn resolve_smart_coder(env: &Env, windows: bool, path_dirs: &[PathBuf]) -> PathBuf {
    if let Some(over) = env.get("RETASKABLE_SMART_CODER") {
        return PathBuf::from(over);
    }
    let name = if windows { "smart-coder.exe" } else { "smart-coder" };
    for dir in path_dirs {
        let exe = dir.join(name);
        if exe.is_file() {
            return exe;
        }
    }
    PathBuf::from(name)
}

/// `resolve_smart_coder`, reading `PATH` itself the way the real agent does.
pub fn resolve_smart_coder_on_path(env: &Env) -> PathBuf {
    let dirs = crate::env_path::path_dirs(env);
    resolve_smart_coder(env, cfg!(windows), &dirs)
}

/// `resolveOpenCode()` (docs/specs/engines/16-the-opencode-engine.md): on Windows, the npm shim
/// (`opencode.cmd`/`opencode.ps1`) runs a JS launcher that locates a platform-specific native binary
/// (`opencode-windows-<arch>` or its `-baseline` build) under `opencode-ai`'s own `node_modules`; this looks
/// behind the shim for that binary directly, the same reason `resolve_claude` bypasses `claude.cmd` —
/// spawning a `.cmd`/`.ps1` directly from a piped child process is unreliable. It prefers the `-baseline`
/// build (no AVX2 required) over the faster one: there's no way to probe the CPU's own features from here,
/// and picking wrong would crash with an illegal instruction rather than fail cleanly. `RETASKABLE_OPENCODE`
/// always wins; off Windows the npm-installed `opencode` is itself a directly runnable (`#!/usr/bin/env node`)
/// script, so the bare name is used as-is, same as `resolve_claude` off Windows.
pub fn resolve_opencode(env: &Env, windows: bool, path_dirs: &[PathBuf]) -> Result<PathBuf> {
    if let Some(over) = env.get("RETASKABLE_OPENCODE") {
        return Ok(PathBuf::from(over));
    }
    if !windows {
        return Ok(PathBuf::from("opencode"));
    }
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let candidates = [
        format!("opencode-windows-{arch}-baseline"),
        format!("opencode-windows-{arch}"),
    ];
    for dir in path_dirs {
        let exe = dir.join("opencode.exe");
        if exe.is_file() {
            return Ok(exe);
        }
        let shim_present = dir.join("opencode.cmd").is_file() || dir.join("opencode.ps1").is_file();
        if shim_present {
            for candidate in &candidates {
                let behind = dir
                    .join("node_modules")
                    .join("opencode-ai")
                    .join("node_modules")
                    .join(candidate)
                    .join("bin")
                    .join("opencode.exe");
                if behind.is_file() {
                    return Ok(behind);
                }
            }
        }
    }
    anyhow::bail!("opencode.exe wasn't found on PATH behind the npm shim. Set RETASKABLE_OPENCODE to its full path.")
}

/// `resolve_opencode`, reading PATH itself the way the real agent does.
pub fn resolve_opencode_on_path(env: &Env) -> Result<PathBuf> {
    let dirs = crate::env_path::path_dirs(env);
    resolve_opencode(env, cfg!(windows), &dirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_claude_prefers_the_env_override_on_any_platform() {
        let env = Env::from_pairs([("RETASKABLE_CLAUDE", "C:/custom/claude.exe")]);
        assert_eq!(
            resolve_claude(&env, true, &[]).unwrap(),
            PathBuf::from("C:/custom/claude.exe")
        );
        assert_eq!(
            resolve_claude(&env, false, &[]).unwrap(),
            PathBuf::from("C:/custom/claude.exe")
        );
    }

    #[test]
    fn resolve_claude_is_plain_claude_off_windows() {
        let no_env = Env::empty();
        assert_eq!(resolve_claude(&no_env, false, &[]).unwrap(), PathBuf::from("claude"));
    }

    #[test]
    fn resolve_claude_finds_claude_exe_directly_on_the_path_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("claude.exe"), "").unwrap();
        let no_env = Env::empty();
        let got = resolve_claude(&no_env, true, &[dir.path().to_path_buf()]).unwrap();
        assert_eq!(got, dir.path().join("claude.exe"));
    }

    #[test]
    fn resolve_claude_goes_behind_the_npm_shim_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("claude.cmd"), "").unwrap();
        let behind = dir
            .path()
            .join("node_modules")
            .join("@anthropic-ai")
            .join("claude-code")
            .join("bin");
        std::fs::create_dir_all(&behind).unwrap();
        std::fs::write(behind.join("claude.exe"), "").unwrap();
        let no_env = Env::empty();
        let got = resolve_claude(&no_env, true, &[dir.path().to_path_buf()]).unwrap();
        assert_eq!(got, behind.join("claude.exe"));
    }

    #[test]
    fn resolve_claude_fails_naming_the_fix_when_nothing_matches_on_windows() {
        let no_env = Env::empty();
        let err = resolve_claude(&no_env, true, &[]).unwrap_err();
        assert!(err.to_string().contains("RETASKABLE_CLAUDE"));
    }

    #[test]
    fn resolve_claude_on_path_reads_dirs_from_the_path_env_on_windows() {
        if !cfg!(windows) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("claude.exe"), "").unwrap();
        let path_value = dir.path().to_string_lossy().into_owned();
        let env = Env::from_pairs([("PATH", path_value)]);
        assert_eq!(resolve_claude_on_path(&env).unwrap(), dir.path().join("claude.exe"));
    }

    #[test]
    fn resolve_codex_prefers_the_env_then_the_path_then_the_bare_name() {
        let env = Env::from_pairs([("RETASKABLE_CODEX", "C:/custom/codex.exe")]);
        assert_eq!(resolve_codex(&env, false, &[]), PathBuf::from("C:/custom/codex.exe"));
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("codex"), "").unwrap();
        let none = Env::empty();
        assert_eq!(
            resolve_codex(&none, false, &[dir.path().to_path_buf()]),
            dir.path().join("codex")
        );
        assert_eq!(resolve_codex(&none, false, &[]), PathBuf::from("codex"));
        assert_eq!(resolve_codex(&none, true, &[]), PathBuf::from("codex.exe"));
    }

    #[test]
    fn pi_and_codex_are_found_only_by_the_env_or_a_file_on_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = [dir.path().to_path_buf()];
        let none = Env::empty();
        assert!(!pi_found(&none, false, &dirs) && !codex_found(&none, false, &dirs));
        std::fs::write(dir.path().join("pi"), "").unwrap();
        std::fs::write(dir.path().join("codex.exe"), "").unwrap();
        assert!(pi_found(&none, false, &dirs));
        assert!(!codex_found(&none, false, &dirs) && codex_found(&none, true, &dirs));
        let named = Env::from_pairs([("RETASKABLE_PI", "/nope/pi"), ("RETASKABLE_CODEX", "/nope/codex")]);
        assert!(pi_found(&named, false, &[]) && codex_found(&named, false, &[]));
    }

    #[test]
    fn resolve_pi_prefers_the_env_override_on_any_platform() {
        let env = Env::from_pairs([("RETASKABLE_PI", "C:/custom/pi.exe")]);
        assert_eq!(resolve_pi(&env, true, &[]), PathBuf::from("C:/custom/pi.exe"));
        assert_eq!(resolve_pi(&env, false, &[]), PathBuf::from("C:/custom/pi.exe"));
    }

    #[test]
    fn resolve_pi_finds_it_on_the_path_or_falls_back_to_the_bare_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pi"), "").unwrap();
        let no_env = Env::empty();
        assert_eq!(
            resolve_pi(&no_env, false, &[dir.path().to_path_buf()]),
            dir.path().join("pi")
        );
        assert_eq!(resolve_pi(&no_env, false, &[]), PathBuf::from("pi"));
        assert_eq!(resolve_pi(&no_env, true, &[]), PathBuf::from("pi.exe"));
    }

    #[test]
    fn resolve_pi_on_path_reads_dirs_from_the_path_env() {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "pi.exe" } else { "pi" };
        std::fs::write(dir.path().join(name), "").unwrap();
        let path_value = dir.path().to_string_lossy().into_owned();
        let env = Env::from_pairs([("PATH", path_value)]);
        assert_eq!(resolve_pi_on_path(&env), dir.path().join(name));
    }

    #[test]
    fn resolve_cursor_prefers_the_env_override_on_any_platform() {
        let env = Env::from_pairs([("RETASKABLE_CURSOR", "C:/custom/cursor-agent.exe")]);
        assert_eq!(
            resolve_cursor(&env, true, &[], None),
            PathBuf::from("C:/custom/cursor-agent.exe")
        );
        assert_eq!(
            resolve_cursor(&env, false, &[], None),
            PathBuf::from("C:/custom/cursor-agent.exe")
        );
    }

    #[test]
    fn resolve_cursor_finds_cursor_agent_directly_on_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) {
            "cursor-agent.exe"
        } else {
            "cursor-agent"
        };
        std::fs::write(dir.path().join(name), "").unwrap();
        let no_env = Env::empty();
        let got = resolve_cursor(&no_env, cfg!(windows), &[dir.path().to_path_buf()], None);
        assert_eq!(got, dir.path().join(name));
    }

    #[test]
    fn resolve_cursor_falls_back_to_the_cmd_shim_on_windows() {
        if !cfg!(windows) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("cursor-agent.cmd"), "").unwrap();
        let no_env = Env::empty();
        let got = resolve_cursor(&no_env, true, &[dir.path().to_path_buf()], None);
        assert_eq!(got, dir.path().join("cursor-agent.cmd"));
    }

    #[test]
    fn resolve_cursor_falls_back_to_home_local_bin() {
        let home = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) {
            "cursor-agent.exe"
        } else {
            "cursor-agent"
        };
        let bin_dir = home.path().join(".local").join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(bin_dir.join(name), "").unwrap();
        let no_env = Env::empty();
        let got = resolve_cursor(&no_env, cfg!(windows), &[], Some(home.path().to_path_buf()));
        assert_eq!(got, bin_dir.join(name));
    }

    #[test]
    fn resolve_cursor_falls_back_to_the_bare_name_when_nothing_matches() {
        let no_env = Env::empty();
        let name = if cfg!(windows) {
            "cursor-agent.exe"
        } else {
            "cursor-agent"
        };
        assert_eq!(resolve_cursor(&no_env, cfg!(windows), &[], None), PathBuf::from(name));
    }

    #[test]
    fn resolve_cursor_on_path_reads_dirs_from_the_path_env() {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) {
            "cursor-agent.exe"
        } else {
            "cursor-agent"
        };
        std::fs::write(dir.path().join(name), "").unwrap();
        let path_value = dir.path().to_string_lossy().into_owned();
        let env = Env::from_pairs([("PATH", path_value)]);
        assert_eq!(resolve_cursor_on_path(&env), dir.path().join(name));
    }

    #[test]
    fn resolve_smart_coder_prefers_the_env_override_on_any_platform() {
        let env = Env::from_pairs([("RETASKABLE_SMART_CODER", "C:/custom/smart-coder.exe")]);
        assert_eq!(
            resolve_smart_coder(&env, true, &[]),
            PathBuf::from("C:/custom/smart-coder.exe")
        );
        assert_eq!(
            resolve_smart_coder(&env, false, &[]),
            PathBuf::from("C:/custom/smart-coder.exe")
        );
    }

    #[test]
    fn resolve_smart_coder_finds_it_on_the_path_or_falls_back_to_the_bare_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("smart-coder"), "").unwrap();
        let no_env = Env::empty();
        assert_eq!(
            resolve_smart_coder(&no_env, false, &[dir.path().to_path_buf()]),
            dir.path().join("smart-coder")
        );
        assert_eq!(resolve_smart_coder(&no_env, false, &[]), PathBuf::from("smart-coder"));
        assert_eq!(
            resolve_smart_coder(&no_env, true, &[]),
            PathBuf::from("smart-coder.exe")
        );
    }

    #[test]
    fn resolve_smart_coder_on_path_reads_dirs_from_the_path_env() {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) {
            "smart-coder.exe"
        } else {
            "smart-coder"
        };
        std::fs::write(dir.path().join(name), "").unwrap();
        let path_value = dir.path().to_string_lossy().into_owned();
        let env = Env::from_pairs([("PATH", path_value)]);
        assert_eq!(resolve_smart_coder_on_path(&env), dir.path().join(name));
    }

    #[test]
    fn resolve_opencode_prefers_the_env_override_on_any_platform() {
        let env = Env::from_pairs([("RETASKABLE_OPENCODE", "C:/custom/opencode.exe")]);
        assert_eq!(
            resolve_opencode(&env, true, &[]).unwrap(),
            PathBuf::from("C:/custom/opencode.exe")
        );
        assert_eq!(
            resolve_opencode(&env, false, &[]).unwrap(),
            PathBuf::from("C:/custom/opencode.exe")
        );
    }

    #[test]
    fn resolve_opencode_is_plain_opencode_off_windows() {
        let no_env = Env::empty();
        assert_eq!(
            resolve_opencode(&no_env, false, &[]).unwrap(),
            PathBuf::from("opencode")
        );
    }

    #[test]
    fn resolve_opencode_finds_opencode_exe_directly_on_the_path_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("opencode.exe"), "").unwrap();
        let no_env = Env::empty();
        let got = resolve_opencode(&no_env, true, &[dir.path().to_path_buf()]).unwrap();
        assert_eq!(got, dir.path().join("opencode.exe"));
    }

    #[test]
    fn resolve_opencode_goes_behind_the_npm_shim_preferring_the_baseline_build_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("opencode.cmd"), "").unwrap();
        let npm_modules = dir.path().join("node_modules").join("opencode-ai").join("node_modules");
        for candidate in ["opencode-windows-x64", "opencode-windows-x64-baseline"] {
            let bin = npm_modules.join(candidate).join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(bin.join("opencode.exe"), "").unwrap();
        }
        let no_env = Env::empty();
        let got = resolve_opencode(&no_env, true, &[dir.path().to_path_buf()]).unwrap();
        assert_eq!(
            got,
            npm_modules
                .join("opencode-windows-x64-baseline")
                .join("bin")
                .join("opencode.exe"),
            "the baseline build is preferred since the CPU's own features can't be probed from here"
        );
    }

    #[test]
    fn resolve_opencode_falls_back_to_the_non_baseline_build_when_thats_all_that_is_there() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("opencode.cmd"), "").unwrap();
        let bin = dir
            .path()
            .join("node_modules")
            .join("opencode-ai")
            .join("node_modules")
            .join("opencode-windows-x64")
            .join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("opencode.exe"), "").unwrap();
        let no_env = Env::empty();
        let got = resolve_opencode(&no_env, true, &[dir.path().to_path_buf()]).unwrap();
        assert_eq!(got, bin.join("opencode.exe"));
    }

    #[test]
    fn resolve_opencode_fails_naming_the_fix_when_nothing_matches_on_windows() {
        let no_env = Env::empty();
        let err = resolve_opencode(&no_env, true, &[]).unwrap_err();
        assert!(err.to_string().contains("RETASKABLE_OPENCODE"));
    }

    #[test]
    fn resolve_opencode_on_path_reads_dirs_from_the_path_env() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("opencode.exe"), "").unwrap();
        let path_value = dir.path().to_string_lossy().into_owned();
        let env = Env::from_pairs([("PATH", path_value)]);
        if cfg!(windows) {
            assert_eq!(resolve_opencode_on_path(&env).unwrap(), dir.path().join("opencode.exe"));
        }
    }
}
