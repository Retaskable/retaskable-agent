//! The rollout loop against fakes of the store, the shell, git and the clock (tokio's paused time).
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::backlog::{Item, ItemStatus};
use crate::config::{DeployConfig, DeployTarget, RolloutConfig};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

#[derive(Default)]
struct State {
    answers: VecDeque<Result<Value, String>>,
    polled: Vec<Option<Value>>,
    ran: Vec<String>,
    outs: VecDeque<Cmd>,
    run_for: Duration,
    beats: usize,
    beat_held: bool,
    reports: Vec<Value>,
    git_fails: bool,
    items: Vec<Item>,
    ancestors: Vec<(String, String)>,
    served: Option<String>,
    production_served: Option<String>,
    /// `gh api` answers by path suffix; a path with none is an error.
    gh: Vec<(String, Value)>,
    gh_paths: Vec<String>,
    log: String,
    /// The commits promote was asked for, and who pressed it on the website, if anyone.
    promoted: Vec<(String, Option<String>)>,
    /// The words a promote refuses with; none: it pushes.
    promote_refusal: Option<String>,
    /// The deploy settings the report was last pointed at (`retarget`).
    deploy: Option<DeployConfig>,
    /// How many times the dependencies were checked, and the reason the install fails with, if it does.
    installs: usize,
    install_fails: Option<String>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);

impl Deps for Fake {
    fn retarget(&mut self, deploy: &DeployConfig) {
        self.0.lock().unwrap().deploy = Some(deploy.clone());
    }
    async fn poll(&self, result: Option<Value>) -> Result<Value, String> {
        let mut s = self.0.lock().unwrap();
        s.polled.push(result);
        s.answers.pop_front().unwrap_or(Ok(json!({ "idle": true })))
    }
    async fn beat(&self, _: Value) -> Result<Value, String> {
        let mut s = self.0.lock().unwrap();
        s.beats += 1;
        Ok(json!({ "held": s.beat_held }))
    }
    async fn report(&self, report: Value) -> Result<(), String> {
        self.0.lock().unwrap().reports.push(report);
        Ok(())
    }
    async fn run(&self, command: String, _: Duration) -> Cmd {
        let (wait, out) = {
            let mut s = self.0.lock().unwrap();
            s.ran.push(command);
            (s.run_for, s.outs.pop_front().unwrap_or_default())
        };
        tokio::time::sleep(wait).await;
        out
    }
    async fn install_deps(&self) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
        s.installs += 1;
        s.install_fails.clone().map_or(Ok(()), Err)
    }
    async fn fetch(&self) -> Result<(), String> {
        Ok(())
    }
    async fn git(&self, args: Vec<String>) -> Result<String, String> {
        let s = self.0.lock().unwrap();
        if s.git_fails {
            return Err("git failed".into());
        }
        Ok(match args[0].as_str() {
            "rev-parse" => "p".repeat(40),
            _ => (0..250).map(|i| format!("{i:040x} {}\n", 1000 + i)).collect(),
        })
    }
    async fn is_ancestor(&self, a: String, b: String) -> Result<bool, String> {
        Ok(a == b || self.0.lock().unwrap().ancestors.contains(&(a, b)))
    }
    async fn items(&self) -> Result<Vec<Item>, String> {
        Ok(self.0.lock().unwrap().items.clone())
    }
    async fn staging_served(&self) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().served.clone())
    }
    async fn production_served(&self) -> Result<String, String> {
        self.0
            .lock()
            .unwrap()
            .production_served
            .clone()
            .ok_or("no address".into())
    }
    async fn promote(&self, sha: String, by: Option<String>) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
        s.promoted.push((sha, by));
        s.promote_refusal.clone().map_or(Ok(()), Err)
    }
    async fn gh_api(&self, path: String) -> Result<Value, String> {
        let mut s = self.0.lock().unwrap();
        s.gh_paths.push(path.clone());
        s.gh.iter()
            .find(|(p, _)| *p == path)
            .map(|(_, v)| v.clone())
            .ok_or("403".into())
    }
}

fn cfg(staging: bool, rollout: Option<(&str, &str)>) -> ProjectConfig {
    let target = |branch: &str| DeployTarget {
        branch: branch.into(),
        url: None,
        smoke: None,
        version_path: None,
        rollout: rollout.map(|(t, h)| RolloutConfig {
            traffic: Some(t.into()),
            health: Some(h.into()),
        }),
    };
    ProjectConfig {
        deploy: DeployConfig {
            staging: staging.then(|| target("staging")),
            production: Some(target("main")),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn rollout(fake: &Fake) -> Rollout<Fake> {
    let log = fake.0.clone();
    Rollout::new(
        fake.clone(),
        &cfg(true, Some(("t", "h"))),
        Box::new(move |l| {
            let mut s = log.lock().unwrap();
            s.log.push_str(l);
            s.log.push('\n');
        }),
    )
    .unwrap()
}

fn tell(fake: &Fake, answer: Value) {
    fake.0.lock().unwrap().answers.push_back(Ok(answer));
}

fn order(id: &str, command: &str, sha: &str, percent: Option<u64>) -> Value {
    json!({ "do": { "id": id, "command": command, "sha": sha, "percent": percent }, "afterMs": 0 })
}

#[tokio::test(start_paused = true)]
async fn idles_and_logs_why_once() {
    let f = Fake::default();
    let mut r = rollout(&f);
    for _ in 0..2 {
        tell(&f, json!({ "idle": true, "why": "no report yet", "afterMs": 2000 }));
        assert_eq!(r.step().await, Duration::from_secs(2));
    }
    assert_eq!(f.0.lock().unwrap().log, "idle: no report yet\n");
    assert!(f.0.lock().unwrap().ran.is_empty());
}

#[tokio::test(start_paused = true)]
async fn traffic_runs_once_and_the_result_goes_on_the_next_poll() {
    let f = Fake::default();
    let mut r = rollout(&f);
    tell(&f, order("a", "traffic", SHA, Some(25)));
    assert_eq!(r.step().await, Duration::ZERO);
    tell(&f, order("a", "traffic", SHA, Some(25)));
    assert_eq!(r.step().await, WAIT);
    let s = f.0.lock().unwrap();
    assert_eq!(s.ran, ["t 25"]);
    assert_eq!(s.polled[1], Some(json!({ "id": "a", "ok": true })));
    assert!(s.log.contains("told to traffic 25 012345678\ntraffic 012345678: ok\n"));
}

#[tokio::test(start_paused = true)]
async fn bad_sha_and_bad_percent_fail_without_running() {
    let f = Fake::default();
    let mut r = rollout(&f);
    tell(&f, order("a", "traffic", "abc", Some(25)));
    r.step().await;
    assert_eq!(r.kept.as_ref().unwrap().1["why"], "that isn't a commit");
    tell(&f, order("b", "traffic", SHA, Some(101)));
    r.step().await;
    assert_eq!(
        r.kept.as_ref().unwrap().1["why"],
        "no traffic command, or a bad percent"
    );
    tell(&f, order("c", "dance", SHA, None));
    r.step().await;
    assert_eq!(r.kept.as_ref().unwrap().1["why"], "unknown instruction dance");
    assert!(f.0.lock().unwrap().ran.is_empty());
}

fn promote_order(id: &str, by: Option<&str>) -> Value {
    json!({ "do": { "id": id, "command": "promote", "sha": SHA, "by": by }, "afterMs": 0 })
}

#[tokio::test(start_paused = true)]
async fn promote_runs_the_promote_and_keeps_its_result_for_the_next_poll() {
    let f = Fake::default();
    let mut r = rollout(&f);
    tell(&f, promote_order("p", None));
    assert_eq!(r.step().await, Duration::ZERO);
    assert_eq!(r.kept.as_ref().unwrap().1, json!({ "id": "p", "ok": true }));
    tell(&f, promote_order("p", None));
    r.step().await;
    let s = f.0.lock().unwrap();
    assert_eq!(s.promoted, [(SHA.to_string(), None)], "one instruction, one push");
    assert!(s.ran.is_empty(), "no shell command runs for it");
    assert_eq!(s.polled[1], Some(json!({ "id": "p", "ok": true })));
    assert!(s.log.contains("told to promote 012345678\npromote 012345678: ok\n"));
}

#[tokio::test(start_paused = true)]
async fn a_website_promote_carries_who_pressed_it() {
    let f = Fake::default();
    let mut r = rollout(&f);
    tell(&f, promote_order("p", Some("ann")));
    r.step().await;
    assert_eq!(
        f.0.lock().unwrap().promoted,
        [(SHA.to_string(), Some("ann".to_string()))]
    );
    // An empty `by` is no one: the rollout's own promote.
    tell(&f, promote_order("q", Some("")));
    r.step().await;
    assert_eq!(f.0.lock().unwrap().promoted[1], (SHA.to_string(), None));
}

#[tokio::test(start_paused = true)]
async fn a_refused_promote_fails_with_its_whole_words_cut_to_300() {
    let f = Fake::default();
    let mut r = rollout(&f);
    f.0.lock().unwrap().promote_refusal = Some("GitHub refused the push: remote: no\nrejected".into());
    tell(&f, promote_order("p", None));
    r.step().await;
    assert_eq!(
        r.kept.as_ref().unwrap().1,
        json!({ "id": "p", "ok": false, "why": "GitHub refused the push: remote: no\nrejected" })
    );
    f.0.lock().unwrap().promote_refusal = Some("x".repeat(400));
    tell(&f, promote_order("q", None));
    r.step().await;
    assert_eq!(r.kept.as_ref().unwrap().1["why"].as_str().unwrap().len(), 300);
}

#[tokio::test(start_paused = true)]
async fn a_bad_sha_never_reaches_the_promote() {
    let f = Fake::default();
    let mut r = rollout(&f);
    tell(&f, order("p", "promote", "abc", None));
    r.step().await;
    assert_eq!(r.kept.as_ref().unwrap().1["why"], "that isn't a commit");
    assert!(f.0.lock().unwrap().promoted.is_empty());
}

#[tokio::test(start_paused = true)]
async fn health_sends_its_last_line_and_is_rate_limited() {
    let f = Fake::default();
    f.0.lock()
        .unwrap()
        .outs
        .push_back(Cmd::ran(0, "x\nall well\n\n".into(), false));
    let mut r = rollout(&f);
    tell(&f, order("a", "health", SHA, None));
    r.step().await;
    assert_eq!(
        r.kept.as_ref().unwrap().1,
        json!({ "id": "a", "ok": true, "line": "all well" })
    );
    tokio::time::sleep(Duration::from_secs(4)).await;
    tell(&f, order("b", "health", SHA, None));
    let wait = r.step().await;
    assert_eq!(wait, Duration::from_secs(6));
    assert_eq!(f.0.lock().unwrap().ran.len(), 1);
    assert!(
        f.0.lock()
            .unwrap()
            .log
            .contains("health asked again too soon, waits 7s")
    );
    tokio::time::sleep(wait).await;
    tell(&f, order("b", "health", SHA, None));
    r.step().await;
    assert_eq!(f.0.lock().unwrap().ran.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_failure_says_the_last_line_or_the_exit_code() {
    let f = Fake::default();
    f.0.lock().unwrap().outs.extend([
        Cmd::ran(2, "boom\n".into(), false),
        Cmd::ran(3, String::new(), false),
        Cmd::ran(-1, String::new(), true),
    ]);
    let mut r = rollout(&f);
    for (id, why) in [("a", "boom"), ("b", "exit 3"), ("c", "timed out")] {
        tell(&f, order(id, "traffic", SHA, Some(0)));
        r.step().await;
        let kept = &r.kept.as_ref().unwrap().1;
        assert_eq!(kept["why"], why);
        assert!(
            kept.get("fault").is_none(),
            "a genuine failure is never a runner fault: {kept}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_beat_that_says_not_held_drops_the_result() {
    let f = Fake::default();
    f.0.lock().unwrap().run_for = Duration::from_secs(40);
    let mut r = rollout(&f);
    tell(&f, order("a", "traffic", SHA, Some(5)));
    assert_eq!(r.step().await, WAIT);
    assert!(r.kept.is_none());
    assert_eq!(f.0.lock().unwrap().beats, 1);
    assert!(f.0.lock().unwrap().log.contains("no longer the runner, result dropped"));
}

#[tokio::test(start_paused = true)]
async fn a_long_command_beats_every_fifteen_seconds() {
    let f = Fake::default();
    {
        let mut s = f.0.lock().unwrap();
        s.run_for = Duration::from_secs(41);
        s.beat_held = true;
    }
    let mut r = rollout(&f);
    tell(&f, order("a", "traffic", SHA, Some(5)));
    r.step().await;
    assert_eq!(f.0.lock().unwrap().beats, 3); // at 10, 25 and 40 seconds
    assert!(r.kept.is_some());
}

#[tokio::test(start_paused = true)]
async fn a_store_error_or_not_held_runs_nothing() {
    let f = Fake::default();
    let mut r = rollout(&f);
    f.0.lock().unwrap().answers.push_back(Err("down".into()));
    assert_eq!(r.step().await, WAIT);
    tell(&f, json!({ "held": false }));
    assert_eq!(r.step().await, WAIT);
    let s = f.0.lock().unwrap();
    assert!(s.ran.is_empty());
    assert_eq!(
        s.log,
        "poll error: down (1 in a row, trying again in 5s)\nanother computer runs the rollout\n"
    );
}

#[tokio::test(start_paused = true)]
async fn failed_polls_back_off_from_5_seconds_to_5_minutes_and_a_good_answer_starts_over() {
    let f = Fake::default();
    let mut r = rollout(&f);
    let mut waits = Vec::new();
    for _ in 0..8 {
        f.0.lock().unwrap().answers.push_back(Err("down".into()));
        waits.push(r.step().await.as_secs());
    }
    assert_eq!(waits, [5, 10, 20, 40, 80, 160, 300, 300]);
    tell(&f, json!({ "held": false }));
    assert_eq!(r.step().await, WAIT);
    f.0.lock().unwrap().answers.push_back(Err("down".into()));
    assert_eq!(r.step().await.as_secs(), 5, "a good answer starts it over");
    // Said on the first failure, the third and every 20th, not every time.
    let said = f.0.lock().unwrap().log.matches("poll error").count();
    assert_eq!(said, 3, "failures 1, 3 and (after the reset) 1");
}

#[tokio::test(start_paused = true)]
async fn a_fetch_that_moved_main_makes_the_report_due_at_once() {
    let f = Fake::default();
    let mut r = rollout(&f);
    r.last_report = Some(Instant::now());
    r.report_soon();
    assert!(r.last_report.is_none());
}

#[test]
fn it_applies_only_with_both_commands_and_a_branch() {
    assert!(uses_store(&cfg(true, Some(("t", "h")))).is_ok());
    assert!(uses_store(&cfg(false, Some(("t", "h")))).is_ok());
    assert!(uses_store(&cfg(true, Some(("t", " ")))).is_err());
    assert!(uses_store(&cfg(true, None)).is_err());
    let site: ProjectConfig = serde_json::from_value(json!({
        "deploy": { "production": { "branch": "main", "rollout": { "site": true } } }
    }))
    .unwrap();
    assert!(uses_store(&site).is_err());
}

fn item(id: &str, status: ItemStatus, merge: &str) -> Item {
    Item {
        id: id.into(),
        status,
        merge_commit: Some(merge.into()),
        ..Default::default()
    }
}

#[tokio::test(start_paused = true)]
async fn the_report_cuts_at_200_and_names_items_and_served() {
    let f = Fake::default();
    let newest = format!("{:040x}", 0);
    let older = format!("{:040x}", 1);
    {
        let mut s = f.0.lock().unwrap();
        s.items = vec![
            item("one", ItemStatus::OnBranch, &older),
            item("two", ItemStatus::Todo, &newest),
        ];
        s.ancestors.push((older.clone(), newest.clone()));
        s.served = Some(older.clone());
        s.ancestors.push((older.clone(), format!("{:040x}", 5)));
    }
    let report = report::build(&f, "main", Some("staging")).await.unwrap();
    let commits = report["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 200);
    assert_eq!(report["production"], "p".repeat(40));
    assert_eq!(
        commits[0],
        json!({ "sha": newest, "at": 1_000_000, "items": ["one"], "served": false })
    );
    assert_eq!(commits[1]["served"], true);
}

#[tokio::test(start_paused = true)]
async fn the_report_is_sent_when_it_changes_and_not_when_git_fails() {
    let f = Fake::default();
    let mut r = rollout(&f);
    f.0.lock().unwrap().git_fails = true;
    r.cycle().await;
    assert!(f.0.lock().unwrap().reports.is_empty());
    assert!(f.0.lock().unwrap().log.contains("nothing reported: git failed"));
    f.0.lock().unwrap().git_fails = false;
    tokio::time::sleep(REPORT_EVERY).await;
    r.cycle().await;
    tokio::time::sleep(REPORT_EVERY).await;
    r.cycle().await;
    assert_eq!(f.0.lock().unwrap().reports.len(), 1);
}

fn runs(conclusions: &[(&str, Option<&str>)]) -> Value {
    json!({ "check_runs": conclusions.iter().map(|(s, c)| json!({ "status": s, "conclusion": c })).collect::<Vec<_>>() })
}

fn production_only(f: &Fake) -> Rollout<Fake> {
    let log = f.0.clone();
    Rollout::new(
        f.clone(),
        &cfg(false, Some(("t", "h"))),
        Box::new(move |l| log.lock().unwrap().log.push_str(&format!("{l}\n"))),
    )
    .unwrap()
}

#[tokio::test(start_paused = true)]
async fn production_only_serves_up_to_the_newest_passing_commit() {
    let f = Fake::default();
    let sha = |i: usize| format!("{i:040x}");
    {
        let mut s = f.0.lock().unwrap();
        s.production_served = Some("a".repeat(40));
        s.gh = vec![
            (format!("commits/{}/check-runs", sha(0)), runs(&[("in_progress", None)])),
            (
                format!("commits/{}/check-runs", sha(1)),
                runs(&[("completed", Some("success")), ("queued", None)]),
            ),
            (
                format!("commits/{}/check-runs", sha(2)),
                runs(&[("completed", Some("success"))]),
            ),
        ];
        s.served = Some(sha(0)); // a leftover smoke is not read
    }
    let report = report::build(&f, "main", None).await.unwrap();
    assert_eq!(report["production"], "a".repeat(40));
    let commits = report["commits"].as_array().unwrap();
    let served: Vec<_> = commits.iter().take(4).map(|c| c["served"].clone()).collect();
    assert_eq!(served, [json!(false), json!(false), json!(true), json!(true)]);
    assert!(f.0.lock().unwrap().gh_paths.iter().all(|p| p.ends_with("check-runs")));
}

#[tokio::test(start_paused = true)]
async fn production_only_reads_statuses_only_when_check_runs_cant_be_read() {
    let f = Fake::default();
    {
        let mut s = f.0.lock().unwrap();
        s.production_served = Some("a".repeat(40));
        s.gh = vec![(
            format!("commits/{:040x}/status", 0),
            json!({ "state": "success", "statuses": [{ "state": "success" }] }),
        )];
    }
    let report = report::build(&f, "main", None).await.unwrap();
    assert_eq!(report["commits"][0]["served"], true);
    let paths = f.0.lock().unwrap().gh_paths.clone();
    assert_eq!(paths[0], format!("commits/{:040x}/check-runs", 0));
    assert_eq!(paths[1], format!("commits/{:040x}/status", 0));
    // Nothing is reported while production's commit can't be read, and a commit with no checks serves nothing.
    f.0.lock().unwrap().production_served = None;
    assert!(report::build(&f, "main", None).await.is_err());
    f.0.lock().unwrap().production_served = Some("a".repeat(40));
    f.0.lock().unwrap().gh = vec![(format!("commits/{:040x}/check-runs", 0), runs(&[]))];
    let report = report::build(&f, "main", None).await.unwrap();
    assert!(
        report["commits"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["served"] == false)
    );
}

#[tokio::test(start_paused = true)]
async fn production_only_promote_succeeds_and_runs_nothing() {
    let f = Fake::default();
    let mut r = production_only(&f);
    tell(&f, order("a", "promote", SHA, None));
    r.step().await;
    assert_eq!(r.kept.as_ref().unwrap().1, json!({ "id": "a", "ok": true }));
    assert!(f.0.lock().unwrap().ran.is_empty());
    assert!(
        f.0.lock().unwrap().promoted.is_empty(),
        "the merge is the release: nothing is pushed"
    );
}

#[test]
fn the_agent_keeps_no_rollout_of_its_own() {
    fn walk(dir: &std::path::Path, found: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, found);
            } else if p.extension().is_some_and(|x| x == "rs") && !p.ends_with("rollout/tests.rs") {
                let text = std::fs::read_to_string(&p).unwrap();
                for word in ["step_index", "hold_until", "release_resume", "rollout_stop"] {
                    if text.contains(word) {
                        found.push(format!("{}: {word}", p.display()));
                    }
                }
            }
        }
    }
    let mut found = Vec::new();
    walk(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn the_report_summary_names_production_waiting_served_and_distinct_items() {
    let report = json!({
        "production": "0123456789abcdef",
        "commits": [
            { "sha": "c3", "items": ["a", "b"], "served": true },
            { "sha": "c2", "items": ["a"], "served": true },
            { "sha": "c1", "items": [], "served": false },
        ],
    });
    // Production is cut to 9 characters; item "a" is on two commits but counts once.
    assert_eq!(
        report::summary(&report),
        "reported production 012345678, 3 waiting, 2 served, 2 items"
    );
}

#[test]
fn the_report_summary_copes_with_a_short_or_missing_report() {
    assert_eq!(
        report::summary(&json!({ "production": "abc", "commits": [] })),
        "reported production abc, 0 waiting, 0 served, 0 items"
    );
    assert_eq!(
        report::summary(&json!({})),
        "reported production , 0 waiting, 0 served, 0 items"
    );
}

mod runner;

/// Live 2026-11-18: the report kept reading config.json's deploy (no staging target) after the store's settings gave
/// one, and said "nothing reported: no staging branch". The deploy settings it runs with reach the report, at start
/// and on every change.
#[test]
fn the_report_reads_the_deploy_settings_the_rollout_runs_with() {
    let fake = Fake::default();
    let mut r = rollout(&fake);
    assert!(
        fake.0
            .lock()
            .unwrap()
            .deploy
            .as_ref()
            .is_some_and(|d| d.production.is_some()),
        "at start"
    );
    r.apply(&cfg(true, Some(("t2", "h2"))));
    let deploy = fake.0.lock().unwrap().deploy.clone().unwrap();
    assert_eq!(
        deploy.staging.map(|s| s.branch),
        Some("staging".to_string()),
        "a staging target the change added"
    );
}

#[tokio::test(start_paused = true)]
async fn dependencies_are_checked_before_traffic_and_health_but_not_a_promote() {
    let f = Fake::default();
    let mut r = rollout(&f);
    for (id, command) in [("a", "traffic"), ("b", "health")] {
        tell(&f, order(id, command, SHA, Some(5)));
        r.step().await;
    }
    assert_eq!(f.0.lock().unwrap().installs, 2);
    tell(&f, promote_order("c", None));
    r.step().await;
    assert_eq!(f.0.lock().unwrap().installs, 2);
}

#[tokio::test(start_paused = true)]
async fn a_failed_install_is_the_steps_failure_and_the_command_never_runs() {
    let f = Fake::default();
    f.0.lock().unwrap().install_fails = Some("`npm ci` failed (1): ENOTFOUND".into());
    let mut r = rollout(&f);
    tell(&f, order("a", "traffic", SHA, Some(25)));
    r.step().await;
    // This computer's own dependencies, not the site: 2027-01-01, tagged so the store releases its lease instead of
    // counting it toward "couldn't be read N times" (a computer without `npm ci`'s prerequisites must not stop the
    // rollout for everyone).
    assert_eq!(
        r.kept.as_ref().unwrap().1,
        json!({ "id": "a", "ok": false, "why": "`npm ci` failed (1): ENOTFOUND", "fault": "runner" })
    );
    assert!(f.0.lock().unwrap().ran.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_spawn_failure_is_tagged_as_this_computers_own_fault() {
    // `deps::Live::run` builds this from a command that never spawned, or whose task panicked or was cancelled
    // (`Cmd::runner_failed`): this computer's own side broke, the site was never asked.
    let f = Fake::default();
    f.0.lock()
        .unwrap()
        .outs
        .push_back(Cmd::runner_failed("program not found: ENOENT"));
    let mut r = rollout(&f);
    tell(&f, order("a", "health", SHA, None));
    r.step().await;
    assert_eq!(
        r.kept.as_ref().unwrap().1,
        json!({ "id": "a", "ok": false, "why": "program not found: ENOENT", "fault": "runner" })
    );
}

#[tokio::test(start_paused = true)]
async fn a_missing_program_reported_as_a_plain_exit_is_still_this_computers_fault() {
    // Some shells report a missing program as an ordinary nonzero exit with their own words, not a spawn error
    // `deps::Live::run` can catch itself (Windows' cmd.exe is one): the exit code alone can't tell that from the
    // site answering unhealthy, so `act` reads the words (`crashed_before_asking`).
    let f = Fake::default();
    f.0.lock().unwrap().outs.push_back(Cmd::ran(
        1,
        "'tsx' is not recognized as an internal or external command,\noperable program or batch file.\n".into(),
        false,
    ));
    let mut r = rollout(&f);
    tell(&f, order("a", "traffic", SHA, Some(10)));
    r.step().await;
    assert_eq!(
        r.kept.as_ref().unwrap().1,
        json!({
            "id": "a",
            "ok": false,
            "why": "operable program or batch file.",
            "fault": "runner",
        })
    );
}

#[tokio::test(start_paused = true)]
async fn cloudflare_refusing_the_token_is_this_computers_own_fault() {
    // `cloud/scripts/rollout.ts`'s own wording for Cloudflare's Workers API refusing the call: this computer's
    // credentials, not the site being unhealthy (2027-01-02).
    let f = Fake::default();
    f.0.lock().unwrap().outs.push_back(Cmd::ran(
        1,
        "rollout: Cloudflare answered 401: Authentication error\n".into(),
        false,
    ));
    let mut r = rollout(&f);
    tell(&f, order("a", "health", SHA, None));
    r.step().await;
    assert_eq!(
        r.kept.as_ref().unwrap().1,
        json!({
            "id": "a",
            "ok": false,
            "why": "rollout: Cloudflare answered 401: Authentication error",
            "fault": "runner",
        })
    );
}

#[tokio::test(start_paused = true)]
async fn cloudflare_refusing_the_tokens_permission_is_also_this_computers_own_fault() {
    let f = Fake::default();
    f.0.lock().unwrap().outs.push_back(Cmd::ran(
        1,
        "Cloudflare answered 403: Invalid API Token\n".into(),
        false,
    ));
    let mut r = rollout(&f);
    tell(&f, order("a", "traffic", SHA, Some(10)));
    r.step().await;
    assert_eq!(
        r.kept.as_ref().unwrap().1,
        json!({ "id": "a", "ok": false, "why": "Cloudflare answered 403: Invalid API Token", "fault": "runner" })
    );
}

#[tokio::test(start_paused = true)]
async fn a_missing_cloudflare_token_is_this_computers_own_fault() {
    // `rollout.ts`'s `apiFromEnv`: the command never reaches Cloudflare at all because the token isn't set.
    let f = Fake::default();
    f.0.lock().unwrap().outs.push_back(Cmd::ran(
        1,
        "Set CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_API_TOKEN in this machine's environment.\n".into(),
        false,
    ));
    let mut r = rollout(&f);
    tell(&f, order("a", "health", SHA, None));
    r.step().await;
    assert_eq!(r.kept.as_ref().unwrap().1["fault"], json!("runner"));
}

#[tokio::test(start_paused = true)]
async fn wrangler_asking_for_a_token_it_was_not_given_is_this_computers_own_fault() {
    // Wrangler's own words for a missing token where nobody can log in, which none of the other signs match.
    let f = Fake::default();
    f.0.lock().unwrap().outs.push_back(Cmd::ran(
        1,
        "In a non-interactive environment, it's necessary to set a CLOUDFLARE_API_TOKEN environment variable for wrangler to work.\n".into(),
        false,
    ));
    let mut r = rollout(&f);
    tell(&f, order("a", "traffic", SHA, Some(10)));
    r.step().await;
    assert_eq!(r.kept.as_ref().unwrap().1["fault"], json!("runner"));
}

#[tokio::test(start_paused = true)]
async fn wranglers_own_not_authenticated_preflight_is_this_computers_own_fault() {
    let f = Fake::default();
    f.0.lock().unwrap().outs.push_back(Cmd::ran(
        1,
        "You are not authenticated. Please run `wrangler login`.\n".into(),
        false,
    ));
    let mut r = rollout(&f);
    tell(&f, order("a", "traffic", SHA, Some(10)));
    r.step().await;
    assert_eq!(r.kept.as_ref().unwrap().1["fault"], json!("runner"));
}

#[tokio::test(start_paused = true)]
async fn a_genuine_5xx_from_the_site_is_never_a_runner_fault() {
    // Matched precisely, not broadly: a server error answering the health or traffic command itself (not Cloudflare
    // refusing the call) is a genuine failure and still stops the rollout as before.
    let f = Fake::default();
    f.0.lock().unwrap().outs.push_back(Cmd::ran(
        1,
        "Error: request failed with status code 503\n".into(),
        false,
    ));
    let mut r = rollout(&f);
    tell(&f, order("a", "health", SHA, None));
    r.step().await;
    let kept = &r.kept.as_ref().unwrap().1;
    assert_eq!(kept["why"], "Error: request failed with status code 503");
    assert!(
        kept.get("fault").is_none(),
        "a site-side 5xx is never a runner fault: {kept}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_401_unauthorized_from_the_site_is_never_a_runner_fault() {
    // The site's own health answer can say `401 Unauthorized`; only Cloudflare's own wording (answered 401/403,
    // `Authentication error`, ...) is this computer's credentials.
    let f = Fake::default();
    f.0.lock().unwrap().outs.push_back(Cmd::ran(
        1,
        "Error: request failed with status code 401 Unauthorized\n".into(),
        false,
    ));
    let mut r = rollout(&f);
    tell(&f, order("a", "health", SHA, None));
    r.step().await;
    let kept = &r.kept.as_ref().unwrap().1;
    assert!(
        kept.get("fault").is_none(),
        "a site-side 401 is never a runner fault: {kept}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_unrelated_cloudflare_error_is_never_a_runner_fault() {
    // A genuine Cloudflare-side problem (rate limited, an internal error) is not about this computer's credentials,
    // so it still stops the rollout as a real failure.
    let f = Fake::default();
    f.0.lock().unwrap().outs.push_back(Cmd::ran(
        1,
        "Cloudflare answered 500: Internal Server Error\n".into(),
        false,
    ));
    let mut r = rollout(&f);
    tell(&f, order("a", "traffic", SHA, Some(10)));
    r.step().await;
    let kept = &r.kept.as_ref().unwrap().1;
    assert!(
        kept.get("fault").is_none(),
        "a non-auth Cloudflare error is never a runner fault: {kept}"
    );
}

#[test]
fn the_report_summary_does_not_panic_on_a_production_that_is_not_ascii() {
    let report = json!({ "production": "abcdefgh\u{e9}\u{e9}zz", "commits": [] });
    assert_eq!(
        report::summary(&report),
        "reported production abcdefgh\u{e9}, 0 waiting, 0 served, 0 items"
    );
}

#[tokio::test(start_paused = true)]
async fn an_order_with_a_sha_that_is_not_ascii_is_refused_not_a_panic() {
    let f = Fake::default();
    let mut r = rollout(&f);
    tell(&f, order("a", "traffic", "abcdefgh\u{e9}\u{e9}zz", Some(25)));
    r.step().await;
    assert_eq!(r.kept.as_ref().unwrap().1["why"], "that isn't a commit");
    assert!(f.0.lock().unwrap().ran.is_empty());
    assert!(f.0.lock().unwrap().log.contains("traffic abcdefgh\u{e9}: failed"));
}

fn instruction(timeout_ms: Value) -> Instruction {
    serde_json::from_value(json!({ "id": "a", "command": "x", "timeoutMs": timeout_ms })).unwrap()
}

#[test]
fn an_instruction_timeout_is_its_positive_whole_milliseconds_else_the_default() {
    assert_eq!(instruction(json!(1500)).timeout(), Duration::from_millis(1500));
    for bad in [json!(0), json!(-5), json!(1.5), json!("1000"), json!(null)] {
        assert_eq!(instruction(bad.clone()).timeout(), DEFAULT_TIMEOUT, "{bad}");
    }
    let none: Instruction = serde_json::from_value(json!({ "id": 1, "command": "x" })).unwrap();
    assert_eq!(none.timeout(), DEFAULT_TIMEOUT);
}

#[test]
fn a_sha_is_exactly_forty_hex_digits() {
    assert!(is_sha(&json!(SHA)));
    assert!(is_sha(&json!(SHA.to_uppercase())));
    for bad in [
        json!(&SHA[..39]),
        json!(format!("{SHA}0")),
        json!(format!("g{}", &SHA[1..])),
        json!(""),
        json!(null),
        json!(12),
    ] {
        assert!(!is_sha(&bad), "{bad}");
    }
}

#[test]
fn last_line_is_the_last_non_blank_line_cut_to_its_tail() {
    assert_eq!(last_line("one\n two \n\n  \n", 50).as_deref(), Some("two"));
    assert_eq!(last_line("abcdef", 3).as_deref(), Some("def"));
    assert_eq!(last_line("héllo wörld", 5).as_deref(), Some("wörld"));
    assert_eq!(last_line("", 5), None);
    assert_eq!(last_line(" \n\t\n", 5), None);
}

#[test]
fn a_result_carries_why_and_line_only_when_given() {
    assert_eq!(result(&json!("a"), true, None, None), json!({ "id": "a", "ok": true }));
    assert_eq!(
        result(&json!(2), false, Some("no".into()), Some("l".into())),
        json!({ "id": 2, "ok": false, "why": "no", "line": "l" })
    );
    assert_eq!(
        failed(&json!("a"), "bad"),
        json!({ "id": "a", "ok": false, "why": "bad" })
    );
}
