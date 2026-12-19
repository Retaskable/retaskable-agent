use super::*;

fn draft(id: &str, status: &str) -> Draft {
    Draft {
        id: id.into(),
        status: Some(status.into()),
        ..Default::default()
    }
}

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn folder_id_strips_exactly_one_prefix() {
    assert_eq!(folder_id("draft-12"), Some("12"));
    assert_eq!(folder_id("draft-draft-abc"), Some("draft-abc"));
    assert_eq!(folder_id("draft-"), None);
    assert_eq!(folder_id("lane-1"), None);
    assert_eq!(folder_id("_planner"), None);
}

#[test]
fn only_finished_or_unlisted_drafts_not_running_go() {
    let folders = names(&[
        "draft-1",
        "draft-2",
        "draft-3",
        "draft-4",
        "draft-5",
        "draft-6",
        "draft-draft-u",
        "lane-1",
        "_planner",
    ]);
    let drafts = [
        draft("1", "merged"),
        draft("2", "discarded"),
        draft("3", "needs_person"),
        draft("4", "queued"),
        draft("5", "merged"),
        draft("draft-u", "merged"),
        Draft {
            id: "6".into(),
            ..Default::default()
        },
    ];
    let running = names(&["5"]);
    // 6 is listed with no status, so it stays; 5 is finished but running here; the lane and planner folders are never named.
    assert_eq!(leftover_ids(&folders, &drafts, &running), names(&["1", "2", "draft-u"]));
}

#[test]
fn a_draft_the_store_does_not_list_goes() {
    let folders = names(&["draft-old", "draft-3"]);
    assert_eq!(leftover_ids(&folders, &[draft("3", "drafting")], &[]), names(&["old"]));
}

#[test]
fn branches_match_only_this_drafts_prefix() {
    let all = names(&[
        "retaskable/spec-12-add-thing",
        "retaskable/spec-123-other",
        "retaskable/spec-12",
        "retaskable/spec-12-b-slug",
        "main",
    ]);
    assert_eq!(
        branches_of("12", &all, &[]),
        names(&["retaskable/spec-12-add-thing", "retaskable/spec-12-b-slug"])
    );
    // Draft `12-b` is another's: its branch stays with it.
    assert_eq!(
        branches_of("12", &all, &names(&["12-b", "12"])),
        names(&["retaskable/spec-12-add-thing"])
    );
}

#[test]
fn sweep_removes_the_worktree_then_the_branch_and_leaves_the_rest() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let sh = |args: &[&str]| draft_worktree::git(&repo, args).unwrap();
    sh(&["init", "--quiet", "-b", "main"]);
    sh(&["config", "user.email", "t@example.com"]);
    sh(&["config", "user.name", "T"]);
    std::fs::write(repo.join("a"), "a").unwrap();
    sh(&["add", "a"]);
    sh(&["commit", "--quiet", "-m", "i"]);
    let wd = root.path().join("wt");
    std::fs::create_dir_all(&wd).unwrap();
    for (id, slug) in [("1", "done"), ("2", "waiting")] {
        let dir = draft_worktree::path(&wd, id);
        let branch = draft_worktree::branch_name(id, slug);
        sh(&["worktree", "add", "-b", &branch, &dir.to_string_lossy(), "main"]);
    }
    std::fs::create_dir_all(wd.join("lane-1")).unwrap();
    assert_eq!(draft_folders(&wd).len(), 2);

    let gone = sweep(&repo, &wd, &names(&["1"]), &names(&["2"]));
    assert_eq!(gone, names(&["1"]));
    assert!(!wd.join("draft-1").exists());
    assert!(wd.join("draft-2").exists() && wd.join("lane-1").exists());
    let branches = sh(&["branch", "--format=%(refname:short)"]);
    assert!(!branches.contains("spec-1-done"));
    assert!(branches.contains("spec-2-waiting"));
}
