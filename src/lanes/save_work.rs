//! What a lane past the computer's count is checked for before its folder is removed at start
//! (docs/specs/agent/04-architecture.md section 4.1, "Changing the pool"): an expert session works in such a lane, and a
//! restart must not take its work with the folder.
use std::path::Path;

use anyhow::{Result, bail};

use super::git_output_in_worktree;

/// What a session's leftover work is committed as.
const LEFT: &str = "wip: saved by Retaskable before removing the lane";

/// Puts on a branch whatever only the lane at `dir` has, so nothing is lost with its folder: uncommitted and untracked
/// files are committed on the branch the lane is on, which [`resume_on_branch`](super::resume_on_branch) carries on from in
/// any lane. Commits on no branch go on the `retaskable/` branch the lane left, when they only add to it, else on a
/// `retaskable/saved-<commit>` of their own. Ignored files (build output) aren't work. An `Err` is a lane that may still
/// hold some.
pub(crate) fn save_work(dir: &Path) -> Result<()> {
    let git = |args: &[&str]| git_output_in_worktree(dir, args).map(|out| out.trim().to_string());
    // Untracked files are listed even when the repo's own settings hide them.
    let uncommitted = || git(&["status", "--porcelain", "--untracked-files=normal"]);
    if !uncommitted()?.is_empty() {
        git(&["add", "-A"])?;
        // A repo made inside the lane is added as a link to it, without its files.
        if git(&["diff", "--cached", "--raw", "HEAD"])?
            .lines()
            .any(|l| l.split(' ').nth(1) == Some("160000"))
        {
            bail!("it has changes in a git repo inside it");
        }
        // No hooks and no signing: either can wait on someone, and the agent is starting.
        git(&["commit", "--quiet", "--no-verify", "--no-gpg-sign", "-m", LEFT])?;
        if !uncommitted()?.is_empty() {
            bail!("it still has uncommitted changes after a commit");
        }
    }
    let on_a_ref = git(&[
        "for-each-ref",
        "--count=1",
        "--contains",
        "HEAD",
        "refs/heads",
        "refs/remotes",
        "refs/tags",
    ])?;
    if !on_a_ref.is_empty() {
        return Ok(());
    }
    if let Some(branch) = branch_left(dir)
        && git(&["merge-base", "--is-ancestor", &branch, "HEAD"]).is_ok()
        && git(&["branch", "--force", &branch, "HEAD"]).is_ok()
    {
        return Ok(());
    }
    let saved = format!("retaskable/saved-{}", git(&["rev-parse", "--short", "HEAD"])?);
    git(&["branch", &saved, "HEAD"])?;
    tracing::warn!(
        "{}: its commits were on no branch; they are on {saved} now",
        dir.display()
    );
    Ok(())
}

/// The `retaskable/` branch a detached lane was last on. Not known during a rebase: git then names the one before it.
fn branch_left(dir: &Path) -> Option<String> {
    let git = |args: &[&str]| git_output_in_worktree(dir, args).ok();
    for rebase in ["rebase-merge", "rebase-apply"] {
        if dir.join(git(&["rev-parse", "--git-path", rebase])?.trim()).exists() {
            return None;
        }
    }
    let name = git(&["rev-parse", "--abbrev-ref", "@{-1}"])?.trim().to_string();
    name.starts_with("retaskable/").then_some(name)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::{Reconciled, ensure, lane_path, prepare, resume_on_branch};
    use super::*;
    use crate::git_bin::test_git_stdout as run_git;

    const A: &str = "retaskable/expert-a";
    const B: &str = "retaskable/expert-b";

    /// A repo with `main` on an `origin`, and session lanes 3 (on [`A`]) and 4 (on [`B`]) past a count of 2.
    fn rig() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "--quiet", "-b", "main"]);
        run_git(&repo, &["config", "user.name", "t"]);
        run_git(&repo, &["config", "user.email", "t@example.com"]);
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "--quiet", "-m", "initial"]);
        run_git(root.path(), &["clone", "--bare", "--quiet", "repo", "origin.git"]);
        let origin = root.path().join("origin.git");
        run_git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
        let trees = root.path().join("trees");
        ensure(&repo, &trees, 2).unwrap();
        prepare(&repo, &trees, 3, A, "main").unwrap();
        prepare(&repo, &trees, 4, B, "main").unwrap();
        (root, repo, trees)
    }

    fn restart(repo: &Path, trees: &Path) -> Reconciled {
        ensure(repo, trees, 2).unwrap()
    }

    fn resume(repo: &Path, trees: &Path, lane: u32, branch: &str) -> PathBuf {
        resume_on_branch(repo, trees, &lane_path(trees, lane), branch, "main", "wip").unwrap()
    }

    fn commit(dir: &Path, file: &str) -> String {
        std::fs::write(dir.join(file), file).unwrap();
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "--quiet", "-m", file]);
        run_git(dir, &["rev-parse", "HEAD"])
    }

    fn saved_branch(repo: &Path) -> String {
        run_git(
            repo,
            &["branch", "--format=%(refname:short)", "--list", "retaskable/saved-*"],
        )
    }

    #[test]
    fn sessions_carry_on_with_uncommitted_work_after_a_restart_whichever_lane_each_gets() {
        let (_root, repo, trees) = rig();
        let (a, b) = (lane_path(&trees, 3), lane_path(&trees, 4));
        run_git(&repo, &["config", "status.showUntrackedFiles", "no"]);
        std::fs::write(a.join("a.txt"), "changed").unwrap();
        std::fs::write(b.join("new.txt"), "untracked").unwrap();

        assert_eq!(restart(&repo, &trees).removed, vec![3, 4]);

        // The other way round, and a new session beside them.
        let b = resume(&repo, &trees, 3, B);
        let new = prepare(&repo, &trees, 4, "retaskable/expert-new", "main").unwrap();
        let a = resume(&repo, &trees, 5, A);
        let text = |dir: &Path| std::fs::read_to_string(dir.join("a.txt")).unwrap();
        assert_eq!(
            (text(&a).as_str(), text(&b).as_str(), text(&new).as_str()),
            ("changed", "a", "a")
        );
        assert!(b.join("new.txt").exists());
        assert!(!a.join("new.txt").exists() && !new.join("new.txt").exists());
    }

    #[test]
    fn commits_on_a_detached_head_go_on_the_branch_it_left() {
        let (_root, repo, trees) = rig();
        let a = lane_path(&trees, 3);
        commit(&a, "one.txt");
        run_git(&a, &["checkout", "--quiet", "--detach"]);
        commit(&a, "two.txt");
        std::fs::write(a.join("three.txt"), "untracked").unwrap();

        assert_eq!(restart(&repo, &trees).removed, vec![3, 4]);

        let a = resume(&repo, &trees, 3, A);
        assert!(["one.txt", "two.txt", "three.txt"].iter().all(|f| a.join(f).exists()));
        assert_eq!(saved_branch(&repo), "");
    }

    #[test]
    fn commits_that_dont_add_to_the_branch_it_left_get_a_branch_of_their_own() {
        let (_root, repo, trees) = rig();
        let a = lane_path(&trees, 3);
        let first = commit(&a, "one.txt");
        run_git(&a, &["checkout", "--quiet", "--detach", "origin/main"]);
        let lone = commit(&a, "two.txt");

        assert_eq!(restart(&repo, &trees).removed, vec![3, 4]);

        assert_eq!(run_git(&repo, &["rev-parse", A]), first);
        assert_eq!(run_git(&repo, &["rev-parse", &saved_branch(&repo)]), lone);
    }

    #[test]
    fn a_rebase_cut_off_half_way_is_saved_and_never_put_on_another_sessions_branch() {
        let (_root, repo, trees) = rig();
        let a = lane_path(&trees, 3);
        // The lane was another session's first: that is the branch git names as left.
        run_git(&a, &["checkout", "--quiet", "-b", "retaskable/expert-old"]);
        let old = run_git(&a, &["rev-parse", "HEAD"]);
        run_git(&a, &["checkout", "--quiet", A]);
        std::fs::write(a.join("a.txt"), "theirs").unwrap();
        let mine = commit(&a, "one.txt");
        std::fs::write(repo.join("a.txt"), "moved on").unwrap();
        commit(&repo, "main.txt");
        assert!(git_output_in_worktree(&a, &["rebase", "main"]).is_err(), "a conflict");
        std::fs::write(a.join("a.txt"), "half resolved").unwrap();

        assert_eq!(restart(&repo, &trees).removed, vec![3, 4]);

        assert_eq!(run_git(&repo, &["rev-parse", "retaskable/expert-old"]), old);
        let shown = format!("{}:a.txt", saved_branch(&repo));
        assert_eq!(run_git(&repo, &["show", &shown]), "half resolved");
        let a = resume(&repo, &trees, 3, A);
        assert_eq!(run_git(&a, &["rev-parse", "HEAD"]), mine);
    }

    #[test]
    fn a_lane_whose_work_cant_be_saved_or_read_is_kept() {
        let (_root, repo, trees) = rig();
        let (a, b) = (lane_path(&trees, 3), lane_path(&trees, 4));
        // A repo of its own inside the lane: a commit here would hold a link to it, not its files.
        let inner = a.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        run_git(&inner, &["init", "--quiet"]);
        run_git(&inner, &["config", "user.name", "t"]);
        run_git(&inner, &["config", "user.email", "t@example.com"]);
        commit(&inner, "deep.txt");
        // A lane git can't read.
        std::fs::write(b.join("b.txt"), "work").unwrap();
        std::fs::write(b.join(".git"), "gitdir: /nowhere\n").unwrap();

        for _ in 0..2 {
            let r = restart(&repo, &trees);
            assert_eq!((r.removed, r.kept), (vec![], vec![3, 4]));
        }
        assert!(inner.join("deep.txt").exists() && b.join("b.txt").exists());
    }

    #[test]
    fn a_clean_lane_goes_and_leaves_no_commit() {
        let (_root, repo, trees) = rig();
        let a = lane_path(&trees, 3);
        std::fs::create_dir_all(a.join("target")).unwrap();
        std::fs::write(a.join("target/out"), "built").unwrap();

        assert_eq!(restart(&repo, &trees).removed, vec![3, 4]);

        assert!(!a.exists());
        assert_eq!(
            run_git(&repo, &["rev-parse", A]),
            run_git(&repo, &["rev-parse", "main"])
        );
        assert_eq!(saved_branch(&repo), "");
    }
}
