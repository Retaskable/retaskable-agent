//! docs/specs/agent-ci.md section 3.1 (Discovery): does the project have agent CI? `.agent-ci/image` and
//! `.agent-ci/checks.sh` are read from `origin/<baseBranch>` with `git show`, never from a pull request, so a
//! pull request can't change what runs its own CI.
use std::ffi::OsStr;
use std::path::Path;
use std::process::Stdio;

use crate::low_priority::low_priority_tokio;
use crate::text::non_blank;

/// `git <args>` in `repo` at low priority: stdout on success, the trimmed stderr otherwise.
pub async fn git(program: &OsStr, repo: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = low_priority_tokio(program);
    cmd.args(args).current_dir(repo).stdin(Stdio::null()).kill_on_drop(true);
    let out = cmd.output().await.map_err(|e| format!("git didn't start: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// The project's CI image, or why it has no agent CI. One file missing is the reason.
pub async fn discover(program: &OsStr, repo: &Path, base: &str) -> Result<String, String> {
    let show = |file: &'static str| async move {
        git(program, repo, &["show", &format!("origin/{base}:.agent-ci/{file}")])
            .await
            .ok()
    };
    let image = show("image").await.and_then(|s| non_blank(&s).map(String::from));
    let checks = show("checks.sh").await;
    match (image, checks) {
        (Some(image), Some(_)) => Ok(image),
        (None, Some(_)) => Err(format!("No .agent-ci/image on origin/{base}: no agent CI")),
        (_, None) => Err(format!("No .agent-ci/checks.sh on origin/{base}: no agent CI")),
    }
}

/// Whether `origin/<base>` has `.agent-ci/<file>`.
pub async fn has_file(program: &OsStr, repo: &Path, base: &str, file: &str) -> bool {
    git(
        program,
        repo,
        &["cat-file", "-e", &format!("origin/{base}:.agent-ci/{file}")],
    )
    .await
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git, repo_with_origin, run};
    use std::path::PathBuf;

    /// A repo whose `origin/main` holds `.agent-ci/<name>` with `contents` for each file given.
    fn repo_with(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let repo = repo_with_origin(root.path());
        std::fs::create_dir_all(repo.join(".agent-ci")).unwrap();
        for (name, contents) in files {
            std::fs::write(repo.join(".agent-ci").join(name), contents).unwrap();
        }
        run(git(&repo).args(["add", "-A"]));
        run(git(&repo).args(["commit", "--quiet", "--allow-empty", "-m", "ci"]));
        run(git(&repo).args(["push", "--quiet", "origin", "main"]));
        (root, repo)
    }

    fn program() -> std::ffi::OsString {
        "git".into()
    }

    #[tokio::test]
    async fn an_image_and_a_checks_script_make_agent_ci_with_the_image_trimmed() {
        let (_root, repo) = repo_with(&[("image", "  node:22  \n"), ("checks.sh", "npm test\n")]);
        assert_eq!(discover(&program(), &repo, "main").await, Ok("node:22".to_string()));
    }

    #[tokio::test]
    async fn no_checks_script_means_no_agent_ci() {
        let (_root, repo) = repo_with(&[("image", "node:22\n")]);
        assert_eq!(
            discover(&program(), &repo, "main").await,
            Err("No .agent-ci/checks.sh on origin/main: no agent CI".to_string())
        );
    }

    #[tokio::test]
    async fn a_blank_image_means_no_agent_ci() {
        let (_root, repo) = repo_with(&[("image", " \n\n"), ("checks.sh", "true\n")]);
        assert_eq!(
            discover(&program(), &repo, "main").await,
            Err("No .agent-ci/image on origin/main: no agent CI".to_string())
        );
    }

    #[tokio::test]
    async fn only_origins_base_branch_counts_not_the_working_tree() {
        let (_root, repo) = repo_with(&[]);
        // Files that are on disk but not on origin/main don't make agent CI.
        std::fs::create_dir_all(repo.join(".agent-ci")).unwrap();
        std::fs::write(repo.join(".agent-ci/image"), "node:22").unwrap();
        std::fs::write(repo.join(".agent-ci/checks.sh"), "true").unwrap();
        assert!(discover(&program(), &repo, "main").await.is_err());
        assert!(!has_file(&program(), &repo, "main", "image").await);
    }

    #[tokio::test]
    async fn has_file_looks_for_one_file_on_the_base_branch() {
        let (_root, repo) = repo_with(&[("image", "x"), ("warm.sh", "true")]);
        assert!(has_file(&program(), &repo, "main", "warm.sh").await);
        assert!(!has_file(&program(), &repo, "main", "checks.sh").await);
        assert!(!has_file(&program(), &repo, "other", "warm.sh").await);
    }

    #[tokio::test]
    async fn git_gives_trimmed_stderr_when_it_fails() {
        let (_root, repo) = repo_with(&[]);
        let err = super::git(&program(), &repo, &["rev-parse", "origin/nope"])
            .await
            .unwrap_err();
        assert!(!err.is_empty() && !err.ends_with('\n'));
        let missing = super::git(std::ffi::OsStr::new("no-such-git-program"), &repo, &["status"]).await;
        assert!(missing.is_err());
    }
}
