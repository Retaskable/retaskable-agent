//! The link the window passes to the app (docs/specs/one-install.md section 3). A release install that has a window starts the
//! device flow itself whenever its cloud is not linked, without opening a browser, and keeps the waiting code in
//! `pending-link.json` for the window to read. Nothing here takes a command: it only writes a file and starts the flow the tray's
//! **Link** already starts.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::connector::CloudLink;
use crate::link::pending::{Links, StartOpts};

/// The file's name in the data folder.
pub const FILE: &str = "pending-link.json";

/// A new flow is started at most this often, so a cloud that can't be reached is not hammered.
const RESTART_AFTER: Duration = Duration::from_secs(30);
const LOOK_EVERY: Duration = Duration::from_secs(3);

/// Whether the install has a window: `retaskable-window` beside the executable. Only then does an agent link itself for the app to approve.
pub fn has_window(exe: Option<&Path>) -> bool {
    let name = if cfg!(windows) {
        "retaskable-window.exe"
    } else {
        "retaskable-window"
    };
    exe.and_then(Path::parent).is_some_and(|d| d.join(name).is_file())
}

pub fn file_in(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

/// What the file says: the code to approve and this computer's name.
pub fn text(code: &str, machine: &str) -> String {
    serde_json::json!({ "code": code, "machine": machine }).to_string()
}

fn linked(link: CloudLink) -> bool {
    matches!(link, CloudLink::Connected | CloudLink::Offline)
}

/// Writes the file while a code waits for an unlinked cloud, and removes it otherwise.
pub fn keep_file(file: &Path, link: CloudLink, waiting_code: Option<&str>, machine: &str) {
    match (linked(link), waiting_code) {
        (false, Some(code)) => {
            let _ = std::fs::write(file, text(code, machine));
        }
        _ => {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Whether to start a flow now: nothing linked, none under way, and the last start not just now.
pub fn should_start(link: CloudLink, start_allowed: bool, since_last: Option<Duration>) -> bool {
    !linked(link) && start_allowed && since_last.is_none_or(|d| d >= RESTART_AFTER)
}

/// Runs for as long as the agent does.
pub async fn run(
    links: Links,
    url: String,
    file: PathBuf,
    machine: String,
    state: impl Fn() -> CloudLink + Send + 'static,
) {
    let mut last_start: Option<Instant> = None;
    let mut changed = links.subscribe();
    loop {
        let link = state();
        let waiting = links.waiting(&url);
        keep_file(&file, link, waiting.as_ref().map(|w| w.user_code.as_str()), &machine);
        if should_start(link, links.start_allowed(&url), last_start.map(|t| t.elapsed())) {
            last_start = Some(Instant::now());
            links.start_flow(
                &url,
                crate::link::CLOUD_TARGET,
                StartOpts {
                    open_browser: false,
                    then_backlog: None,
                },
            );
        }
        tokio::select! {
            _ = changed.changed() => {}
            _ = tokio::time::sleep(LOOK_EVERY) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_holds_the_code_while_a_cloud_waits_unlinked_and_goes_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let file = file_in(dir.path());
        keep_file(&file, CloudLink::NotLinked, Some("ABCD-2345"), "my mac");
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v["code"], "ABCD-2345");
        assert_eq!(v["machine"], "my mac");
        keep_file(&file, CloudLink::Connected, Some("ABCD-2345"), "my mac");
        assert!(!file.exists(), "linked: nothing to approve");
        keep_file(&file, CloudLink::UnlinkedOnTheWebsite, Some("WXYZ-9999"), "my mac");
        assert!(file.exists(), "unlinked on the website: a new code waits");
        keep_file(&file, CloudLink::NotLinked, None, "my mac");
        assert!(!file.exists(), "no code waiting");
    }

    #[test]
    fn an_install_has_a_window_when_it_sits_beside_the_executable() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("retaskable");
        assert!(!has_window(Some(&exe)));
        assert!(!has_window(None));
        let name = if cfg!(windows) {
            "retaskable-window.exe"
        } else {
            "retaskable-window"
        };
        std::fs::write(dir.path().join(name), "").unwrap();
        assert!(has_window(Some(&exe)));
    }

    #[test]
    fn a_flow_starts_only_when_nothing_is_linked_none_is_under_way_and_the_last_start_is_not_just_now() {
        let secs = |s| Some(Duration::from_secs(s));
        assert!(should_start(CloudLink::NotLinked, true, None));
        assert!(should_start(CloudLink::UnlinkedOnTheWebsite, true, secs(31)));
        assert!(!should_start(CloudLink::NotLinked, true, secs(5)), "not hammered");
        assert!(!should_start(CloudLink::NotLinked, false, None), "one is under way");
        assert!(!should_start(CloudLink::Offline, true, None), "linked, only offline");
        assert!(!should_start(CloudLink::Connected, true, None));
    }
}
