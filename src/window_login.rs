//! Launch at login for the desktop window's preference (docs/specs/window-prefs.md section 4). What starts at login is the
//! agent (the program beside the window), which opens the window. macOS and Linux use the same login item the tray's Start at
//! login uses (`start_at_login`), so the two never disagree; Windows has a value in the current user's Run key. The texts and
//! the commands are plain functions with tests.
use std::path::Path;

use crate::env::Env;
use crate::start_at_login::StartAtLogin;

/// The name of the Run value on Windows.
pub const RUN_VALUE: &str = "Retaskable";
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// The Run value's text: the program's path, quoted.
pub fn run_value(exe: &str) -> String {
    format!("\"{}\"", exe.replace('"', ""))
}

/// `reg` arguments that add the Run value.
pub fn run_add_args(exe: &str) -> Vec<String> {
    ["add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d"]
        .iter()
        .map(|s| s.to_string())
        .chain([run_value(exe), "/f".to_string()])
        .collect()
}

/// `reg` arguments that remove it.
pub fn run_remove_args() -> Vec<String> {
    ["delete", RUN_KEY, "/v", RUN_VALUE, "/f"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// `reg` arguments that ask whether it is there (success means it is).
pub fn run_query_args() -> Vec<String> {
    ["query", RUN_KEY, "/v", RUN_VALUE]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// The way this computer starts the agent at login.
pub enum Login {
    /// A file: a LaunchAgent plist on macOS, an autostart entry on Linux.
    File(StartAtLogin),
    /// The Run key, naming the agent's program.
    RunKey(String),
}

impl Login {
    pub fn is_on(&self) -> bool {
        match self {
            Login::File(f) => f.is_on(),
            Login::RunKey(_) => reg(&run_query_args()),
        }
    }

    pub fn set(&self, on: bool) -> anyhow::Result<()> {
        match self {
            Login::File(f) => f.set(on),
            Login::RunKey(exe) => {
                let ok = if on {
                    reg(&run_add_args(exe))
                } else {
                    !self.is_on() || reg(&run_remove_args())
                };
                ok.then_some(())
                    .ok_or_else(|| anyhow::anyhow!("the login item could not be changed"))
            }
        }
    }
}

fn reg(args: &[String]) -> bool {
    crate::spawn::command("reg")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The agent's program beside the window's.
pub fn agent_beside(window_exe: &Path) -> Option<std::path::PathBuf> {
    let name = if cfg!(windows) { "retaskable.exe" } else { "retaskable" };
    Some(window_exe.parent()?.join(name))
}

/// This computer's login item, or `None` where there is none to make (a checkout has no `build.json`, so no identity to name
/// the item by, on macOS and Linux; Windows needs only the program).
pub fn detect(window_exe: Option<&Path>, env: &Env) -> Option<Login> {
    let agent = agent_beside(window_exe?)?;
    let agent_text = agent.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        let _ = env;
        Some(Login::RunKey(agent_text))
    }
    #[cfg(not(windows))]
    {
        let build = crate::release::load_build(window_exe?).ok().flatten()?;
        let home = env.get("HOME").unwrap_or_default();
        #[cfg(target_os = "macos")]
        let (file, text) = crate::start_at_login::mac_login_entry(&build, &home, &agent_text);
        #[cfg(not(target_os = "macos"))]
        let (file, text) = crate::start_at_login::login_entry(
            &build,
            env.get("XDG_CONFIG_HOME").as_deref(),
            env.get("APPIMAGE").as_deref(),
            &home,
            &agent_text,
        );
        Some(Login::File(StartAtLogin::new(file, text)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_run_value_names_the_program_in_quotes() {
        assert_eq!(
            run_value(r"C:\Program Files\Retaskable\retaskable.exe"),
            r#""C:\Program Files\Retaskable\retaskable.exe""#
        );
        assert_eq!(run_value(r#"a"b"#), r#""ab""#);
    }

    #[test]
    fn the_reg_commands_are_the_users_run_key_only() {
        let add = run_add_args(r"C:\R\retaskable.exe");
        assert_eq!(
            add,
            [
                "add",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "Retaskable",
                "/t",
                "REG_SZ",
                "/d",
                r#""C:\R\retaskable.exe""#,
                "/f"
            ]
        );
        assert_eq!(run_remove_args()[0], "delete");
        assert_eq!(run_query_args()[0], "query");
        for args in [add, run_remove_args(), run_query_args()] {
            assert!(args[1].starts_with("HKCU"));
        }
    }

    #[test]
    fn the_agent_is_the_program_beside_the_window() {
        let p = agent_beside(Path::new("/x/y/retaskable-window")).unwrap();
        assert_eq!(p.parent().unwrap(), Path::new("/x/y"));
        assert!(p.file_name().unwrap().to_string_lossy().starts_with("retaskable"));
    }

    #[test]
    fn a_checkout_has_no_login_item_on_unix() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("retaskable-window");
        let login = detect(Some(&exe), &Env::empty());
        assert_eq!(login.is_some(), cfg!(windows));
    }

    #[test]
    fn a_file_login_item_comes_and_goes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("LaunchAgents").join("x.plist");
        let login = Login::File(StartAtLogin::new(file.clone(), "text".into()));
        assert!(!login.is_on());
        login.set(true).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "text");
        assert!(login.is_on());
        login.set(false).unwrap();
        assert!(!login.is_on());
    }
}
