//! Landing an approved draft (docs/specs/agent/06.5-spec-drafts.md step 3, github-workflow.md section 9):
//! who merges under the project's GitHub workflow, and the `gh` merge and `git` rebase it takes.
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::config::ProjectConfig;
use crate::implementer::publish::run;

/// What the project's `github` settings say about landing a draft's pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workflow {
    /// The project's `land` as written: `retaskable` (the default), `person`, `auto_merge` or `queue`.
    pub land: String,
    /// `land` is `retaskable` (the default): **Approve** merges the pull request itself.
    pub we_merge: bool,
    /// The protected branch a person's **Merge into main** squash-merges into: only when `land` is `person` and
    /// the base branch is the protected one.
    pub person_merges_into: Option<String>,
    /// `gh pr merge`'s flag for the project's merge method (squash unless it says `merge` or `rebase`).
    pub method_flag: &'static str,
    pub delete_branch: bool,
}

pub fn workflow(project: &ProjectConfig) -> Workflow {
    let text = |key: &str| {
        let value = project.github.as_ref()?.get(key)?.as_str()?.trim();
        (!value.is_empty()).then_some(value)
    };
    let land = text("land").unwrap_or("retaskable");
    let protected = text("protectedBranch").unwrap_or("main");
    Workflow {
        land: land.to_string(),
        we_merge: land == "retaskable",
        person_merges_into: (land == "person" && project.base_branch == protected).then(|| protected.to_string()),
        method_flag: match text("mergeMethod") {
            Some("merge") => "--merge",
            Some("rebase") => "--rebase",
            _ => "--squash",
        },
        delete_branch: project
            .github
            .as_ref()
            .and_then(|g| g.get("deleteBranch")?.as_bool())
            .unwrap_or(true),
    }
}

/// The pull request number at the end of its URL.
pub fn pr_number(url: &str) -> Option<u64> {
    url.trim_end_matches('/').rsplit('/').next()?.parse().ok()
}

/// A draft's own branch (`retaskable/…`) is the only one a merge deletes.
pub fn deletes_head(branch: &str) -> bool {
    branch.starts_with("retaskable/")
}

/// What a merge that named the head it was checked at says when GitHub refused because the head moved.
pub const HEAD_MOVED: &str = "The pull request changed since it was checked; look again, then merge.";

/// The head commit of `pr` now (`gh pr view --json headRefOid`), which a person's merge is matched to.
pub fn pr_head(gh: &Path, dir: &Path, pr: u64) -> Result<String> {
    let number = pr.to_string();
    let args = ["pr", "view", &number, "--json", "headRefOid"];
    crate::host_call::guard("gh", dir, &args)?;
    let mut cmd = crate::spawn::command(gh);
    cmd.current_dir(dir).args(args);
    let out = run(cmd, None, &format!("gh pr view {pr}"))?;
    #[derive(serde::Deserialize)]
    struct View {
        #[serde(rename = "headRefOid", default)]
        head: String,
    }
    let view: View = serde_json::from_str(out.trim()).context("reading gh pr view's answer")?;
    anyhow::ensure!(!view.head.is_empty(), "gh pr view named no head commit for #{pr}");
    Ok(view.head)
}

/// Where a pull request stands on the code host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrState {
    Open,
    Merged,
    /// Closed without merging.
    Closed,
}

/// The state of `pr` now (`gh pr view --json state`): a plan's pull request merged or closed by a person on the code
/// host while the plan waited for approval (`driver::land`, the TS agent's `draftsLanded`).
pub fn pr_state(gh: &Path, dir: &Path, pr: u64) -> Result<PrState> {
    let number = pr.to_string();
    let args = ["pr", "view", &number, "--json", "state"];
    crate::host_call::guard("gh", dir, &args)?;
    let mut cmd = crate::spawn::command(gh);
    cmd.current_dir(dir).args(args);
    let out = run(cmd, None, &format!("gh pr view {pr}"))?;
    #[derive(serde::Deserialize)]
    struct View {
        #[serde(default)]
        state: String,
    }
    let view: View = serde_json::from_str(out.trim()).context("reading gh pr view's answer")?;
    match view.state.to_ascii_uppercase().as_str() {
        "OPEN" => Ok(PrState::Open),
        "MERGED" => Ok(PrState::Merged),
        "CLOSED" => Ok(PrState::Closed),
        other => bail!("gh pr view named no state for #{pr} (it said {other:?})"),
    }
}

/// Whether `branch` is gone from the code host (`git ls-remote --heads origin refs/heads/<branch>`; blank means gone):
/// a plan whose drafter never opened a pull request, abandoned by hand rather than through a press
/// (`driver::land::settle_branch_gone`).
pub fn branch_gone(git: &Path, dir: &Path, branch: &str) -> Result<bool> {
    let mut listed = crate::spawn::command(git);
    listed
        .current_dir(dir)
        .args(["ls-remote", "--heads", "origin", &format!("refs/heads/{branch}")]);
    Ok(crate::text::is_blank(&run(listed, None, "git ls-remote")?))
}

/// The arguments that delete `branch` on the code host (`gh api -X DELETE repos/{owner}/{repo}/git/refs/heads/<branch>`;
/// gh fills the placeholders in from the checkout it runs in). `gh pr merge --delete-branch` is never used: it also
/// deletes the local branch, which fails when a lane's worktree has it checked out, after the merge has already landed.
pub fn delete_remote_branch_args(branch: &str) -> Vec<String> {
    let path = format!("repos/{{owner}}/{{repo}}/git/refs/heads/{branch}");
    ["api", "-X", "DELETE", &path].map(String::from).into()
}

/// Deletes Retaskable's own `branch` on the code host. Never fails a merge: the caller logs the reason.
pub fn delete_remote_branch(gh: &Path, dir: &Path, branch: &str) -> Result<()> {
    if !deletes_head(branch) {
        return Ok(());
    }
    let args = delete_remote_branch_args(branch);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    crate::host_call::guard("gh", dir, &refs)?;
    let mut cmd = crate::spawn::command(gh);
    cmd.current_dir(dir).args(refs);
    run(cmd, None, &format!("deleting {branch} on the code host")).map(|_| ())
}

/// The name of `pr`'s head branch now (`gh pr view --json headRefName`).
pub fn pr_head_ref(gh: &Path, dir: &Path, pr: u64) -> Result<String> {
    let number = pr.to_string();
    let args = ["pr", "view", &number, "--json", "headRefName"];
    crate::host_call::guard("gh", dir, &args)?;
    let mut cmd = crate::spawn::command(gh);
    cmd.current_dir(dir).args(args);
    let out = run(cmd, None, &format!("gh pr view {pr}"))?;
    #[derive(serde::Deserialize)]
    struct View {
        #[serde(rename = "headRefName", default)]
        name: String,
    }
    let view: View = serde_json::from_str(out.trim()).context("reading gh pr view's answer")?;
    anyhow::ensure!(!view.name.is_empty(), "gh pr view named no head branch for #{pr}");
    Ok(view.name)
}

/// `gh pr merge <pr> --squash [--match-head-commit <head>]`, run in the project's checkout, then (with `delete_branch`)
/// the head branch deleted on the code host. With a `head`, a push since it was read fails the merge ([`HEAD_MOVED`])
/// rather than landing commits nobody looked at. A merge that errors but shows `MERGED` afterwards is a merge.
pub fn merge_pr(
    gh: &Path,
    dir: &Path,
    pr: u64,
    method_flag: &str,
    delete_branch: bool,
    head: Option<&str>,
) -> Result<()> {
    let number = pr.to_string();
    crate::host_call::guard("gh", dir, &["pr", "merge", &number, method_flag])?;
    let branch = if delete_branch {
        pr_head_ref(gh, dir, pr).ok()
    } else {
        None
    };
    let mut cmd = crate::spawn::command(gh);
    cmd.current_dir(dir).args(["pr", "merge", &number, method_flag]);
    if let Some(head) = head {
        cmd.args(["--match-head-commit", head]);
    }
    if let Err(e) = run(cmd, None, &format!("gh pr merge {pr}")) {
        // Whatever the error was, a change that shows merged has landed.
        if !pr_state(gh, dir, pr).is_ok_and(|s| s == PrState::Merged) {
            let said = format!("{e:#}").to_lowercase();
            return Err(if head.is_some() && said.contains("head branch was modified") {
                anyhow::anyhow!(HEAD_MOVED)
            } else {
                e
            });
        }
        tracing::warn!("gh pr merge {pr} failed but the pull request is merged: {e:#}");
    }
    if let Some(branch) = branch
        && let Err(e) = delete_remote_branch(gh, dir, &branch)
    {
        tracing::warn!("{branch} stays on the code host: {e:#}");
    }
    Ok(())
}

/// Force-pushes (with lease) the branch checked out in `dir`, after a rebase rewrote it.
pub fn push_rebased(git: &Path, dir: &Path, branch: &str) -> Result<()> {
    let mut cmd = crate::spawn::command(git);
    cmd.current_dir(dir).args([
        "push",
        "--force-with-lease",
        "origin",
        &format!("HEAD:refs/heads/{branch}"),
    ]);
    run(cmd, None, "git push").map(|_| ())
}

/// `gh pr close <pr>`, run in the project's checkout, then the head branch deleted on the code host (not with
/// `--delete-branch`, which also tries the local branch).
pub fn close_pr(gh: &Path, dir: &Path, pr: u64) -> Result<()> {
    let number = pr.to_string();
    let branch = pr_head_ref(gh, dir, pr).ok();
    let mut cmd = crate::spawn::command(gh);
    cmd.current_dir(dir).args(["pr", "close", &number]);
    run(cmd, None, &format!("gh pr close {pr}"))?;
    if let Some(branch) = branch
        && let Err(e) = delete_remote_branch(gh, dir, &branch)
    {
        tracing::warn!("{branch} stays on the code host: {e:#}");
    }
    Ok(())
}

/// Rebases the draft's branch (checked out in `dir`) onto `origin/<base>`, and force-pushes it with lease.
/// False, with nothing changed, when the rebase conflicts.
pub fn rebase(git: &Path, dir: &Path, branch: &str, base: &str) -> Result<bool> {
    let git_in = |args: &[&str]| {
        let mut cmd = crate::spawn::command(git);
        cmd.current_dir(dir).args(args);
        cmd
    };
    run(git_in(&["fetch", "origin"]), None, "git fetch")?;
    run(
        git_in(&["reset", "--hard", &format!("origin/{branch}")]),
        None,
        "git reset",
    )?;
    let mut rebase = git_in(&["rebase", &format!("origin/{base}")]);
    let out = rebase.output().context("running git rebase")?;
    if !out.status.success() {
        if git_in(&["rebase", "--abort"]).output().is_err() {
            bail!("git rebase --abort didn't run");
        }
        return Ok(false);
    }
    run(
        git_in(&[
            "push",
            "--force-with-lease",
            "origin",
            &format!("HEAD:refs/heads/{branch}"),
        ]),
        None,
        "git push",
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project(github: Option<serde_json::Value>) -> ProjectConfig {
        ProjectConfig {
            base_branch: "main".into(),
            github,
            ..Default::default()
        }
    }

    #[test]
    fn no_settings_means_retaskable_merges_and_squashes() {
        let w = workflow(&project(None));
        assert!(w.we_merge && w.delete_branch);
        assert_eq!((w.method_flag, w.person_merges_into), ("--squash", None));
    }

    #[test]
    fn a_person_lands_it_on_the_protected_base_only() {
        let g = json!({ "land": "person", "protectedBranch": "main" });
        let w = workflow(&project(Some(g.clone())));
        assert!(!w.we_merge);
        assert_eq!(w.person_merges_into.as_deref(), Some("main"));
        let mut other = project(Some(g));
        other.base_branch = "develop".into();
        assert_eq!(workflow(&other).person_merges_into, None);
    }

    #[test]
    fn a_rebased_branch_is_force_pushed_with_lease() {
        use crate::test_support::{git, repo_with_origin, run};
        let root = tempfile::tempdir().unwrap();
        let repo = repo_with_origin(root.path());
        run(git(&repo).args(["checkout", "--quiet", "-b", "b"]));
        std::fs::write(repo.join("a.txt"), "1").unwrap();
        run(git(&repo).args(["add", "-A"]));
        run(git(&repo).args(["commit", "--quiet", "-m", "one"]));
        run(git(&repo).args(["push", "--quiet", "origin", "b"]));
        run(git(&repo).args(["fetch", "--quiet", "origin"]));
        // Rewrite the pushed commit: a plain push would be rejected.
        run(git(&repo).args(["commit", "--quiet", "--amend", "-m", "rewritten"]));
        push_rebased(Path::new("git"), &repo, "b").unwrap();
    }

    #[test]
    fn a_branch_is_gone_only_once_its_remote_ref_is_deleted() {
        use crate::test_support::{git, repo_with_origin, run};
        let root = tempfile::tempdir().unwrap();
        let repo = repo_with_origin(root.path());
        run(git(&repo).args(["checkout", "--quiet", "-b", "retaskable/x"]));
        std::fs::write(repo.join("a.txt"), "1").unwrap();
        run(git(&repo).args(["add", "-A"]));
        run(git(&repo).args(["commit", "--quiet", "-m", "one"]));
        run(git(&repo).args(["push", "--quiet", "origin", "retaskable/x"]));
        assert!(!branch_gone(crate::git_bin::program(), &repo, "retaskable/x").unwrap());
        assert!(
            branch_gone(crate::git_bin::program(), &repo, "never-existed").unwrap(),
            "a branch never pushed is gone too"
        );
        run(git(&repo).args(["push", "--quiet", "origin", "--delete", "retaskable/x"]));
        assert!(branch_gone(crate::git_bin::program(), &repo, "retaskable/x").unwrap());
    }

    #[test]
    fn a_merge_with_an_undefined_argument_is_refused_and_recorded_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let (gh, ran) = crate::test_support::fake_gh_that_marks(dir.path());
        let err = merge_pr(&gh, dir.path(), 7, "", true, None).unwrap_err();
        assert!(err.to_string().contains("was not run"), "{err}");
        assert!(!ran.exists());
        let got = crate::host_call::refusals_in(dir.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].cmd, "gh");
        assert_eq!(got[0].args[..3], ["pr", "merge", "7"]);
    }

    /// A fake `gh` that logs its arguments, answers `pr view` with `view` and fails `pr merge` with `merge_err` (if any).
    #[cfg(unix)]
    fn logging_gh(dir: &Path, view: &str, merge_err: &str) -> std::path::PathBuf {
        let gh = dir.join("gh.sh");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{log}'\ncase \"$1 $2\" in\n\"pr view\") echo '{view}';;\n\"pr merge\") if [ -n '{merge_err}' ]; then echo '{merge_err}' >&2; exit 1; fi;;\nesac\n",
            log = dir.join("gh.log").display()
        );
        crate::test_support::write_executable(&gh, &script);
        let _ = std::fs::remove_file(dir.join("gh.log"));
        gh
    }

    #[cfg(unix)]
    fn gh_log(dir: &Path) -> Vec<String> {
        let text = std::fs::read_to_string(dir.join("gh.log")).unwrap_or_default();
        text.lines().map(str::to_string).collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_pull_requests_state_is_read_from_gh_view() {
        let dir = tempfile::tempdir().unwrap();
        for (said, want) in [
            ("OPEN", PrState::Open),
            ("MERGED", PrState::Merged),
            ("CLOSED", PrState::Closed),
        ] {
            let gh = logging_gh(dir.path(), &format!(r#"{{"state":"{said}"}}"#), "");
            assert_eq!(pr_state(&gh, dir.path(), 9).unwrap(), want);
        }
        assert_eq!(gh_log(dir.path()), ["pr view 9 --json state"]);
        let gh = logging_gh(dir.path(), "{}", "");
        assert!(
            pr_state(&gh, dir.path(), 9).is_err(),
            "no state is an error, not an open pull request"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_merge_given_a_head_matches_it_and_reads_it_from_gh_view() {
        let dir = tempfile::tempdir().unwrap();
        let gh = logging_gh(dir.path(), r#"{"headRefOid":"abc123"}"#, "");
        let head = pr_head(&gh, dir.path(), 9).unwrap();
        assert_eq!(head, "abc123");
        merge_pr(&gh, dir.path(), 9, "--squash", true, Some(&head)).unwrap();
        assert_eq!(
            gh_log(dir.path()),
            [
                "pr view 9 --json headRefOid",
                "pr view 9 --json headRefName",
                "pr merge 9 --squash --match-head-commit abc123"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_head_that_moved_is_refused_in_plain_words_and_only_when_a_head_was_named() {
        let dir = tempfile::tempdir().unwrap();
        let gh = logging_gh(
            dir.path(),
            "{}",
            "GraphQL: Head branch was modified. Review and try the merge again. (mergePullRequest)",
        );
        let moved = merge_pr(&gh, dir.path(), 9, "--squash", false, Some("abc123")).unwrap_err();
        assert_eq!(moved.to_string(), HEAD_MOVED);
        let other = merge_pr(&gh, dir.path(), 9, "--squash", false, None).unwrap_err();
        assert!(other.to_string().contains("Head branch was modified"), "{other}");
    }

    #[cfg(unix)]
    #[test]
    fn a_merge_that_errors_but_shows_merged_is_a_merge_and_never_asks_gh_to_delete_the_local_branch() {
        let dir = tempfile::tempdir().unwrap();
        let view = r#"{"state":"MERGED","headRefName":"retaskable/x"}"#;
        let gh = logging_gh(dir.path(), view, "failed to delete local branch");
        merge_pr(&gh, dir.path(), 9, "--squash", true, None).unwrap();
        let log = gh_log(dir.path());
        assert!(log.iter().all(|c| !c.contains("--delete-branch")), "{log:?}");
        assert_eq!(
            log.last().unwrap(),
            "api -X DELETE repos/{owner}/{repo}/git/refs/heads/retaskable/x"
        );
        let open = logging_gh(dir.path(), r#"{"state":"OPEN"}"#, "failed to delete local branch");
        assert!(merge_pr(&open, dir.path(), 9, "--squash", false, None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_view_with_no_head_is_an_error_not_an_unmatched_merge() {
        let dir = tempfile::tempdir().unwrap();
        let gh = logging_gh(dir.path(), "{}", "");
        assert!(pr_head(&gh, dir.path(), 9).is_err());
    }

    #[test]
    fn the_pr_number_ends_the_url() {
        assert_eq!(pr_number("https://github.com/o/r/pull/12"), Some(12));
        assert_eq!(pr_number("https://github.com/o/r"), None);
    }

    #[test]
    fn only_a_retaskable_branch_is_deleted_on_the_code_host() {
        assert!(deletes_head("retaskable/task-9-x"));
        for own in ["main", "develop", "feature/retaskable/x", "retaskable", "Retaskable/x"] {
            assert!(!deletes_head(own), "{own}");
        }
    }

    #[test]
    fn deleting_a_branch_is_one_api_call_on_its_ref() {
        assert_eq!(
            delete_remote_branch_args("retaskable/x"),
            [
                "api",
                "-X",
                "DELETE",
                "repos/{owner}/{repo}/git/refs/heads/retaskable/x"
            ]
        );
    }

    #[test]
    fn a_branch_that_is_not_ours_is_left_alone_without_calling_gh() {
        let dir = tempfile::tempdir().unwrap();
        let (gh, ran) = crate::test_support::fake_gh_that_marks(dir.path());
        delete_remote_branch(&gh, dir.path(), "main").unwrap();
        assert!(!ran.exists());
    }
}
