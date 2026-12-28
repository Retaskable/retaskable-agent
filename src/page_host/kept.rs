//! Sign-ins kept across a restart (docs/specs/agent-settings.md section 4.2). Linking a project and changing the engine
//! restart the agent, and a page signed out by that can't finish setup. `page-sessions-<port>.json` in the program's
//! folder holds, for each sign-in, the SHA-256 of its cookie (never the cookie), its CSRF token and its end, readable by
//! this user only.
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::auth::{SESSION_TTL_SECS, Session};

/// What a sign-in is kept under, in memory and in the file.
pub(super) fn id_of(cookie: &str) -> String {
    Sha256::digest(cookie.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn file(dir: &Path, port: u16) -> PathBuf {
    dir.join(format!("page-sessions-{port}.json"))
}

/// The sign-ins still good at `now`. A missing or unreadable file is nobody signed in, and none outlives a new one's end.
pub(super) fn load(dir: &Path, port: u16, now: u64) -> HashMap<String, Session> {
    let mut kept: HashMap<String, Session> = std::fs::read(file(dir, port))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default();
    kept.retain(|_, s| s.expires_at > now && s.expires_at <= now.saturating_add(SESSION_TTL_SECS));
    kept
}

/// Written whole beside the old one and moved over it, so it is never readable by others or half there.
pub(super) fn save(dir: &Path, port: u16, sessions: &HashMap<String, Session>) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let to = file(dir, port);
    let temp = to.with_extension("json.tmp");
    // Made anew each time, so it has this mode even where an old one was left behind.
    if let Err(e) = std::fs::remove_file(&temp)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e);
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&temp)?.write_all(&serde_json::to_vec(sessions)?)?;
    std::fs::rename(&temp, &to)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(expires_at: u64) -> Session {
        Session {
            csrf: "c".into(),
            expires_at,
        }
    }

    #[test]
    fn a_sign_in_outlives_a_restart_but_not_its_end_and_the_cookie_is_not_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let far = 100 + SESSION_TTL_SECS;
        let all = [("good", far), ("over", 100), ("forged", far + 1)].map(|(c, end)| (id_of(c), session(end)));
        save(dir.path(), 1, &all.into_iter().collect()).unwrap();
        let kept = load(dir.path(), 1, 100);
        assert_eq!(kept.keys().collect::<Vec<_>>(), vec![&id_of("good")]);
        assert!(load(dir.path(), 2, 100).is_empty(), "another page's");
        let text = std::fs::read_to_string(file(dir.path(), 1)).unwrap();
        assert!(!text.contains("good"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(file(dir.path(), 1)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(file(dir.path(), 1), "nope").unwrap();
        assert!(load(dir.path(), 1, 100).is_empty());
    }
}
