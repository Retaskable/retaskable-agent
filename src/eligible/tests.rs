use std::sync::Mutex;

use super::*;
use crate::github_pick::Out;
use crate::view::ProjectView;

fn project(repo: &str, repo_id: Option<u64>) -> CloudProject {
    CloudProject {
        organisation_slug: "acme".into(),
        organisation_name: "Acme".into(),
        id: 1,
        slug: "p".into(),
        name: "P".into(),
        code_host: "github".into(),
        repo: Some(repo.into()),
        role: "owner".into(),
        repo_id,
        on_cloud: false,
    }
}

/// A `gh` that answers `api repos/<repo>` from a table (repo lowercased, id), failing with `fail` for any other, and
/// records what it was asked.
fn gh(ids: &[(&str, u64)], fail: &'static str) -> (Runner, Arc<Mutex<Vec<String>>>) {
    let table: Vec<(String, u64)> = ids.iter().map(|(r, i)| (r.to_lowercase(), *i)).collect();
    let asked = Arc::new(Mutex::new(vec![]));
    let log = asked.clone();
    let run: Runner = Arc::new(move |args: &[&str]| {
        log.lock().unwrap().push(args.join(" "));
        let repo = args[1].trim_start_matches("repos/").to_lowercase();
        Ok(match table.iter().find(|(r, _)| *r == repo) {
            Some((_, id)) => Out {
                code: 0,
                stdout: format!("{id}\n"),
                stderr: String::new(),
            },
            None => Out {
                code: 1,
                stdout: String::new(),
                stderr: fail.into(),
            },
        })
    });
    (run, asked)
}

const NOT_FOUND: &str = "gh: Not Found (HTTP 404)";

#[test]
fn a_reachable_github_project_becomes_a_stub_with_the_id_its_folder_will_have() {
    let (run, asked) = gh(&[("acme/Retaskable.com", 7), ("acme/game", 8)], NOT_FOUND);
    let listed = [project("acme/Retaskable.com", Some(7)), project("acme/game", None)];
    let (stubs, cant) = check(&listed, &[], &[], &[], &run);
    assert!(cant.is_empty());
    assert_eq!(
        stubs
            .iter()
            .map(|s| (s.id.as_str(), s.repo.as_str()))
            .collect::<Vec<_>>(),
        [("retaskable-com", "acme/Retaskable.com"), ("game", "acme/game")]
    );
    assert_eq!(stubs[0].organisation_slug.as_deref(), Some("acme"));
    // gh runs as an argument list, asked once for each.
    assert_eq!(
        *asked.lock().unwrap(),
        ["api repos/acme/Retaskable.com --jq .id", "api repos/acme/game --jq .id"]
    );
}

#[test]
fn a_repo_whose_id_is_not_the_stores_is_refused() {
    let (run, _) = gh(&[("acme/app", 99)], NOT_FOUND);
    let (stubs, cant) = check(&[project("acme/app", Some(7))], &[], &[], &[], &run);
    assert!(stubs.is_empty());
    assert_eq!(cant.len(), 1);
    assert!(cant[0].why.contains("isn't the repository"), "{}", cant[0].why);
}

#[test]
fn a_project_already_on_this_computer_is_not_a_stub_and_gh_is_not_asked() {
    let (run, asked) = gh(&[("acme/app", 1)], NOT_FOUND);
    let have = [("app".to_string(), "Acme/App".to_string())];
    let (stubs, cant) = check(&[project("acme/app", None)], &have, &[], &[], &run);
    assert!((stubs.is_empty() && cant.is_empty()) && asked.lock().unwrap().is_empty());
}

#[test]
fn an_unreachable_project_is_listed_with_the_reason() {
    let (run, _) = gh(&[], NOT_FOUND);
    let (stubs, cant) = check(&[project("acme/private", None)], &[], &[], &[], &run);
    assert!(stubs.is_empty());
    assert_eq!(cant[0].repo, "acme/private");
    assert!(cant[0].why.contains("can't see acme/private"), "{}", cant[0].why);
}

#[test]
fn a_gh_that_cannot_answer_keeps_a_stub_it_had_and_lists_a_new_one_as_unreachable() {
    let (run, _) = gh(&[], "To get started with GitHub CLI, please run: gh auth login");
    let had = Stub {
        id: "old".into(),
        repo: "acme/old".into(),
        organisation_slug: None,
        organisation_id: None,
        base_branch: None,
    };
    let listed = [project("acme/old", None), project("acme/new", None)];
    let (stubs, cant) = check(&listed, &[], std::slice::from_ref(&had), &[], &run);
    assert_eq!(stubs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["old"]);
    assert_eq!(cant.len(), 1);
    assert_eq!(cant[0].repo, "acme/new");
}

#[test]
fn a_repo_unlinked_by_hand_is_left_out_of_both_ready_and_cant() {
    let (run, asked) = gh(&[("acme/app", 1), ("acme/gone", 2)], NOT_FOUND);
    let listed = [project("acme/app", None), project("acme/gone", None)];
    let (stubs, cant) = check(&listed, &[], &[], &["Acme/App".to_string()], &run);
    // Compared without regard to case, and gh isn't even asked about it.
    assert_eq!(stubs.iter().map(|s| s.repo.as_str()).collect::<Vec<_>>(), ["acme/gone"]);
    assert!(cant.is_empty());
    assert_eq!(*asked.lock().unwrap(), ["api repos/acme/gone --jq .id"]);
}

#[test]
fn other_hosts_are_skipped_and_ids_stay_different() {
    let (run, _) = gh(&[("a/x", 1), ("b/x", 2)], NOT_FOUND);
    let mut gitlab = project("g/y", None);
    gitlab.code_host = "gitlab".into();
    let have = [("x".to_string(), "c/x".to_string())];
    let (stubs, cant) = check(
        &[gitlab, project("a/x", None), project("b/x", None)],
        &have,
        &[],
        &[],
        &run,
    );
    assert!(cant.is_empty());
    assert_eq!(stubs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["x-2", "x-3"]);
}

struct Fixed(Listed);
impl ProjectSource for Fixed {
    fn list(&self) -> futures_util::future::BoxFuture<'static, Listed> {
        let l = self.0.clone();
        Box::pin(async move { l })
    }
}

#[tokio::test]
async fn a_look_keeps_the_stubs_and_a_later_list_without_one_drops_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("stubs.json");
    let mut v = crate::view::AgentView::blank();
    v.stubs = Stubs::persisted(&file);
    let view = Arc::new(v);
    let (run, _) = gh(&[("acme/a", 1), ("acme/b", 2)], NOT_FOUND);
    let both = Listed::Projects(vec![project("acme/a", None), project("acme/b", None)]);
    let source: Source = Arc::new(move || Some(Arc::new(Fixed(both.clone())) as Arc<dyn ProjectSource>));
    assert!(run_once(&view, &source, &run).await);
    assert_eq!(view.stubs.list().len(), 2);
    // Kept across a restart.
    assert_eq!(Stubs::persisted(&file).list(), view.stubs.list());

    let one = Listed::Projects(vec![project("acme/b", None)]);
    let source: Source = Arc::new(move || Some(Arc::new(Fixed(one.clone())) as Arc<dyn ProjectSource>));
    assert!(run_once(&view, &source, &run).await);
    assert_eq!(
        view.stubs.list().iter().map(|s| s.repo.as_str()).collect::<Vec<_>>(),
        ["acme/b"]
    );

    // A list that can't be read changes nothing and says why.
    let down = Listed::Failed("down".into());
    let source: Source = Arc::new(move || Some(Arc::new(Fixed(down.clone())) as Arc<dyn ProjectSource>));
    assert!(!run_once(&view, &source, &run).await);
    assert_eq!(view.stubs.list().len(), 1);
    assert_eq!(view.stubs.note().as_deref(), Some("down"));
}

#[tokio::test]
async fn a_repo_checked_out_again_forgets_its_unlinked_mark() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("stubs.json");
    let stubs = Stubs::persisted(&file);
    stubs.mark_unlinked("acme/back");
    let mut v = crate::view::AgentView::blank();
    v.stubs = stubs;
    v.projects = vec![configured("acme/back", None, None)];
    let view = Arc::new(v);
    let (run, _) = gh(&[], NOT_FOUND);
    let listed = Listed::Projects(vec![]);
    let source: Source = Arc::new(move || Some(Arc::new(Fixed(listed.clone())) as Arc<dyn ProjectSource>));
    assert!(run_once(&view, &source, &run).await);
    // It's already back (in `have`), so the mark is forgotten and doesn't linger.
    assert!(!view.stubs.is_unlinked("acme/back"));
    assert!(!Stubs::persisted(&file).is_unlinked("acme/back"));
}

#[tokio::test]
async fn a_stubs_hello_has_its_repo_and_no_backlog_path() {
    let v = crate::view::AgentView::blank();
    v.stubs.replace(
        vec![Stub {
            id: "later".into(),
            repo: "acme/later".into(),
            organisation_slug: None,
            organisation_id: None,
            base_branch: None,
        }],
        vec![],
    );
    let hello = v.hello_on("later", "http://cloud").await;
    assert_eq!(hello["project"]["githubRepo"], "acme/later");
    assert!(hello["project"].get("backlogPath").is_none());
    // Unknown ids still say no project.
    assert!(v.hello_on("nope", "http://cloud").await["project"].is_null());
}

fn configured(repo: &str, slug: Option<&str>, id: Option<u64>) -> ProjectView {
    ProjectView::from(&crate::config::ProjectConfig {
        github_repo: repo.into(),
        organisation_slug: slug.map(Into::into),
        organisation_id: id,
        ..Default::default()
    })
}

fn in_org(repo: &str, slug: &str) -> CloudProject {
    CloudProject {
        organisation_slug: slug.into(),
        ..project(repo, None)
    }
}

#[test]
fn a_project_naming_no_organisation_takes_the_one_its_repo_is_listed_in() {
    let projects = [
        configured("Retaskable/retaskable-agent", None, None),
        configured("acme/named", Some("acme"), None),
        configured("acme/by-id", None, Some(3)),
        configured("acme/unlisted", None, None),
    ];
    let listed = [
        in_org("retaskable/Retaskable-Agent", "retaskable"),
        in_org("acme/named", "other"),
        in_org("acme/by-id", "other"),
    ];
    assert_eq!(
        organisation::missing(&projects, &listed),
        [("Retaskable/retaskable-agent".to_string(), "retaskable".to_string())]
    );
}

#[test]
fn a_repo_listed_in_two_organisations_or_on_another_host_fills_nothing() {
    let projects = [configured("acme/two", None, None), configured("acme/lab", None, None)];
    let mut lab = in_org("acme/lab", "acme");
    lab.code_host = "gitlab".into();
    let listed = [in_org("acme/two", "a"), in_org("acme/two", "b"), lab];
    assert!(organisation::missing(&projects, &listed).is_empty());
}

#[test]
fn the_slug_is_written_only_into_entries_that_name_no_organisation() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.json");
    std::fs::write(
        &file,
        serde_json::json!({
            "version": 2,
            "keep": true,
            "projects": [
                { "githubRepo": "Retaskable/retaskable-agent", "repoPath": "a" },
                { "githubRepo": "retaskable/retaskable-agent", "repoPath": "b", "organisationId": 1 },
                { "githubRepo": "acme/other", "repoPath": "c" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let fills = [("retaskable/Retaskable-Agent".to_string(), "retaskable".to_string())];
    assert_eq!(organisation::write(dir.path(), &fills).unwrap(), 1);
    let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved["keep"], true);
    assert_eq!(saved["projects"][0]["organisationSlug"], "retaskable");
    assert!(saved["projects"][1].get("organisationSlug").is_none());
    assert!(saved["projects"][2].get("organisationSlug").is_none());
    assert_eq!(
        organisation::write(dir.path(), &fills).unwrap(),
        0,
        "a second look changes nothing"
    );
}
