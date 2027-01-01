//! What a Roblox checkout needs before its checks run (docs/specs/agent/roblox-projects.md 4.5):
//! Roblox's type definitions for `luau-lsp`, fetched once and cached in the data folder, and the
//! build outputs kept out of git.
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};

/// The luau-lsp release the definitions come from.
const TAG: &str = "1.71.0";

/// What a run held for a failed fetch says, and how [`crate::checks::CheckRun::computer_fault`] tells it.
pub const NOT_FETCHED: &str = "Couldn't fetch the Roblox type definitions.";

/// Never committed by a session: what the checks and the install write in the checkout.
const EXCLUDED: [&str; 6] = [
    ".roblox/",
    "sourcemap.json",
    "build.rbxl",
    "Packages/",
    "ServerPackages/",
    "DevPackages/",
];

/// Adds the checks' and install's outputs to the checkout's `info/exclude`.
pub fn exclude_outputs(checkout: &Path) {
    if let Err(e) = crate::lanes::exclude_from_git(checkout, &EXCLUDED) {
        tracing::warn!("{}: the Roblox outputs weren't excluded: {e:#}", checkout.display());
    }
}

/// Copies the definitions to `<checkout>/.roblox/globalTypes.d.luau`, fetching them into the data
/// folder's `roblox/` first when they aren't there.
pub fn provide(checkout: &Path) -> Result<()> {
    let env = crate::env::Env::from_process();
    provide_from(checkout, &crate::paths::current_data_dir(&env), download)
}

fn provide_from(checkout: &Path, data_dir: &Path, fetch: impl Fn(&str) -> Result<Vec<u8>>) -> Result<()> {
    let cached = data_dir.join("roblox").join(format!("globalTypes-{TAG}.d.luau"));
    if !cached.is_file() {
        let url = format!("https://raw.githubusercontent.com/JohnnyMorganz/luau-lsp/{TAG}/scripts/globalTypes.d.luau");
        let body = fetch(&url)?;
        if body.is_empty() {
            bail!("{url} was empty");
        }
        // Written beside and renamed, so a half-written file is never taken for the cached one.
        let partial = cached.with_extension(format!("{}.partial", std::process::id()));
        std::fs::create_dir_all(data_dir.join("roblox")).context("making the data folder's roblox/")?;
        std::fs::write(&partial, body).with_context(|| format!("writing {}", partial.display()))?;
        std::fs::rename(&partial, &cached).with_context(|| format!("writing {}", cached.display()))?;
    }
    let dir = checkout.join(".roblox");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    std::fs::copy(&cached, dir.join("globalTypes.d.luau")).context("copying the Roblox type definitions")?;
    Ok(())
}

fn download(url: &str) -> Result<Vec<u8>> {
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()?
        .get(url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .with_context(|| format!("downloading {url}"))?;
    Ok(response.bytes().with_context(|| format!("downloading {url}"))?.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_definitions_are_fetched_once_and_copied_into_each_checkout() {
        let root = tempfile::tempdir().unwrap();
        let (data, one, two) = (
            root.path().join("data"),
            root.path().join("one"),
            root.path().join("two"),
        );
        let calls = std::cell::Cell::new(0);
        let fetch = |url: &str| {
            calls.set(calls.get() + 1);
            assert!(url.contains("/1.71.0/scripts/globalTypes.d.luau"), "{url}");
            Ok(b"declare game: any".to_vec())
        };
        provide_from(&one, &data, fetch).unwrap();
        provide_from(&two, &data, fetch).unwrap();
        assert_eq!(calls.get(), 1);
        let copied = std::fs::read_to_string(two.join(".roblox").join("globalTypes.d.luau")).unwrap();
        assert_eq!(copied, "declare game: any");
    }

    #[test]
    fn a_failed_or_empty_fetch_writes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let (data, checkout) = (root.path().join("data"), root.path().join("checkout"));
        assert!(provide_from(&checkout, &data, |_| bail!("offline")).is_err());
        assert!(provide_from(&checkout, &data, |_| Ok(Vec::new())).is_err());
        assert!(!data.join("roblox").join("globalTypes-1.71.0.d.luau").exists());
        assert!(!checkout.join(".roblox").exists());
    }

    #[test]
    fn the_outputs_never_show_in_git_status() {
        let root = tempfile::tempdir().unwrap();
        let repo = crate::test_support::repo_with_origin(root.path());
        exclude_outputs(&repo);
        exclude_outputs(&repo);
        for name in [".roblox", "Packages", "ServerPackages", "DevPackages"] {
            std::fs::create_dir_all(repo.join(name)).unwrap();
            std::fs::write(repo.join(name).join("x"), "").unwrap();
        }
        std::fs::write(repo.join("sourcemap.json"), "").unwrap();
        std::fs::write(repo.join("build.rbxl"), "").unwrap();
        let status = crate::lanes::git_output_in_worktree(&repo, &["status", "--porcelain"]).unwrap();
        assert_eq!(status, "");
        let file = std::fs::read_to_string(repo.join(".git").join("info").join("exclude")).unwrap();
        assert_eq!(file.lines().filter(|l| *l == "build.rbxl").count(), 1);
    }
}
