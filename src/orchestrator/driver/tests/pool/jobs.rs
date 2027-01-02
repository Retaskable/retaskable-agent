//! Jobs as pool tasks (`driver/job_tasks.rs`): `can` in `health`, a `task.job` run through the host's tools and ended
//! with its raw result, a refusal in words, and the end kept like any other.
use std::collections::BTreeMap;

use futures_util::future::BoxFuture;

use super::*;
use crate::config::DeployTarget;
use crate::jobs::a11y_sweep::{SweepResult, SweepRun};
use crate::jobs::host::{JobHost, JobRole, JobSession, JobSessionConfig};
use crate::jobs::probes::{Method, ProbeResponse, TlsAnswer, TlsVersion};

/// A host whose tools answer at once with a plain page; it records the urls the probes asked for.
#[derive(Default)]
struct Tools {
    asked: Mutex<Vec<String>>,
}

impl JobHost for Tools {
    fn probe_fetch(
        &self,
        url: String,
        _method: Method,
        headers: Vec<(String, String)>,
    ) -> BoxFuture<'static, Result<ProbeResponse, String>> {
        self.asked.lock().unwrap().push(format!("{url} {}", headers.len()));
        Box::pin(async {
            Ok(ProbeResponse {
                status: 200,
                headers: BTreeMap::new(),
                cookies: vec![],
                body: String::new(),
            })
        })
    }

    fn probe_tls(&self, _host: String, _port: u16, _version: Option<TlsVersion>) -> BoxFuture<'static, TlsAnswer> {
        Box::pin(async {
            TlsAnswer::Failed {
                local: true,
                error: "no handshake in a test".into(),
            }
        })
    }

    fn probe_wait(&self, _d: Duration) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn sweep(&self, base: String, routes: Vec<String>, _prefs: Option<Value>) -> BoxFuture<'static, SweepRun> {
        self.asked
            .lock()
            .unwrap()
            .push(format!("sweep {base} {}", routes.join(",")));
        Box::pin(async move {
            SweepRun::Ok {
                result: SweepResult {
                    routes: routes.len(),
                    rules: vec![],
                    checks: vec![],
                    failures: vec![],
                },
                ms: 1,
            }
        })
    }
}

/// A planner session that answers `groups` at once, noting the prompt it was given.
struct Planner {
    config: JobSessionConfig,
    groups: Value,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl JobSession for Planner {
    fn config(&self) -> &JobSessionConfig {
        &self.config
    }

    fn run(
        &self,
        spec: crate::engines::SessionSpec,
    ) -> BoxFuture<'static, anyhow::Result<crate::engines::SessionResult>> {
        self.prompts.lock().unwrap().push(spec.prompt);
        let answer = self.groups.clone();
        Box::pin(async move { Ok(crate::engines::engine::test_result(true, "success", Some(answer), None)) })
    }
}

/// A host whose planner answers `groups` for a `Group` session.
struct Grouping {
    groups: Value,
    prompts: Arc<Mutex<Vec<String>>>,
    roles: Arc<Mutex<Vec<JobRole>>>,
}

impl JobHost for Grouping {
    fn session(
        &self,
        _project: &crate::config::ProjectConfig,
        role: JobRole,
    ) -> BoxFuture<'static, Result<Box<dyn JobSession>, String>> {
        self.roles.lock().unwrap().push(role);
        let planner = Planner {
            config: JobSessionConfig {
                cwd: ".".into(),
                budget_usd: 0.5,
                model: "sonnet".into(),
                engine: None,
                cursor: None,
                sandbox: false,
                shell: true,
            },
            groups: self.groups.clone(),
            prompts: self.prompts.clone(),
        };
        Box::pin(async move { Ok(Box::new(planner) as Box<dyn JobSession>) })
    }
}

/// Changes the project's settings as config.json would have them (the pass rebuilds `project` from `file_project`).
pub(super) fn set(rig: &mut Rig, f: impl Fn(&mut crate::config::ProjectConfig)) {
    f(&mut rig.lp(0).file_project);
    f(&mut rig.lp(0).project);
}

pub(super) fn job_task(id: &str, kind: &str, args: Value) -> Value {
    let mut t = task(id, &format!("job:{kind}"));
    t["job"] = json!({ "kind": kind, "day": "2026-11-17", "args": args });
    t
}

/// Passes until the store has heard `n` task ends (jobs run in their own task), without a fixed wait.
/// A job may do real git or file work on a blocking thread, so each round gives it a moment of real time
/// (a paused clock won't) rather than only yielding, which a loaded machine can burn through.
pub(super) async fn until_ended(rig: &mut Rig, asked: &Asked, n: usize) -> Vec<Value> {
    for _ in 0..2000 {
        rig.lp(0).pool.every = Some(Duration::ZERO);
        rig.machine.pass().await;
        let ends = sent(asked, "task_end");
        if ends.len() >= n {
            return ends;
        }
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("the jobs didn't end: {:?}", sent(asked, "task_end"));
}

#[tokio::test]
async fn health_says_what_this_computer_can_run_only_with_a_job_host() {
    let (mut rig, _fake, asked, _plan) = live(vec![]).await;
    rig.machine.pass().await;
    assert_eq!(sent(&asked, "health")[0]["can"], json!([]), "no host, no jobs");
    rig.machine.jobs = Some(Arc::new(Tools::default()));
    set(&mut rig, |p| p.repo_path = "/work/p".into());
    set(&mut rig, |p| p.scan.probes = true);
    set(&mut rig, |p| {
        p.deploy.staging = Some(serde_json::from_value(json!({ "url": "https://staging.example.com" })).unwrap())
    });
    rig.machine.links.env = Env::from_pairs([("SCAN_TOKEN_STAGING_EXAMPLE_COM", "a-token")]);
    rig.lp(0).pool.every = Some(Duration::ZERO);
    rig.machine.pass().await;
    let can = sent(&asked, "health").last().unwrap()["can"].clone();
    assert_eq!(can, json!(["chrome", "repo", "engine", "scanToken"]));
    assert!(!sent(&asked, "health").last().unwrap().to_string().contains("a-token"));
}

#[tokio::test]
async fn a_probes_job_runs_with_the_saved_token_and_ends_with_its_raw_result_and_no_secret() {
    let tools = Arc::new(Tools::default());
    let tasks = vec![job_task(
        "task-5",
        "probes",
        json!({ "url": "https://staging.example.com" }),
    )];
    let (mut rig, _fake, asked, _plan) = live(tasks).await;
    rig.machine.jobs = Some(tools.clone());
    set(&mut rig, |p| p.repo_path = "/work/p".into());
    set(&mut rig, |p| {
        p.scan = serde_json::from_value(json!({ "probes": true, "signedInPaths": ["/api/me"] })).unwrap()
    });
    set(&mut rig, |p| {
        p.deploy.staging = Some(DeployTarget {
            url: Some("https://staging.example.com".into()),
            ..serde_json::from_value(json!({})).unwrap()
        })
    });
    rig.machine.links.env = Env::from_pairs([("SCAN_TOKEN_STAGING_EXAMPLE_COM", "a-token")]);
    let ends = until_ended(&mut rig, &asked, 1).await;
    assert_eq!(ends[0]["id"], "task-5");
    assert_eq!(ends[0]["ok"], true, "{}", ends[0]);
    assert_eq!(ends[0]["result"]["day"], "2026-11-17");
    assert!(ends[0]["result"]["results"].as_array().is_some_and(|r| !r.is_empty()));
    assert!(
        !ends[0].to_string().contains("a-token"),
        "a secret is never in a result"
    );
    // The signed-in path was read with the token (one header: Authorization), the others without.
    assert!(tools.asked.lock().unwrap().iter().any(|u| u.ends_with("/api/me 1")));
}

#[tokio::test]
async fn the_switches_saved_on_the_site_win_over_config_json() {
    let tasks = vec![
        job_task("task-1", "probes", json!({})),
        job_task("task-2", "lighthouse", json!({})),
    ];
    let (mut rig, _fake, asked, plan) = live(tasks).await;
    rig.machine.jobs = Some(Arc::new(Tools::default()));
    // config.json has the probes off and Lighthouse on; the store says the opposite.
    set(&mut rig, |p| p.lighthouse.enabled = true);
    plan.lock().unwrap().settings = json!({
        "version": 1,
        "values": {
            "scan": { "probes": true },
            "lighthouse": { "enabled": false },
            "deploy": { "staging": { "url": "https://staging.example.com" } },
        },
        "effective": crate::store_effective::StoreEffective::test_json(),
    });
    let ends = until_ended(&mut rig, &asked, 2).await;
    let by = |id: &str| ends.iter().find(|e| e["id"] == id).unwrap().clone();
    assert_eq!(by("task-1")["ok"], true, "{}", by("task-1"));
    assert_eq!(by("task-2")["refused"]["why"], "Lighthouse isn't on for this project.");
}

/// A saved record: these `values`, with the store's numbers.
fn record(version: u64, values: Value) -> Value {
    json!({ "version": version, "values": values, "effective": crate::store_effective::StoreEffective::test_json() })
}

/// The values with both scans' switches at `on`, on a staging site whose production url is `production`.
fn scans(on: bool, production: &str) -> Value {
    json!({
        "scan": { "probes": on, "a11y": on },
        "deploy": { "staging": { "url": "https://staging.example.com" }, "production": { "url": production } },
    })
}

/// Sends a probes and a sweep task and waits for their ends, in that order. `before` task ends are already in.
async fn scan_both(rig: &mut Rig, asked: &Asked, plan: &Arc<Mutex<Plan>>, before: usize) -> [Value; 2] {
    let ids = [format!("probes-{before}"), format!("a11y-{before}")];
    let args = json!({ "url": "https://staging.example.com" });
    plan.lock().unwrap().tasks = vec![
        job_task(&ids[0], "probes", args.clone()),
        job_task(&ids[1], "a11y", args),
    ];
    let ends = until_ended(rig, asked, before + 2).await;
    ids.map(|id| ends.iter().find(|e| e["id"] == id.as_str()).unwrap().clone())
}

#[tokio::test]
async fn both_scans_follow_the_saved_switches_through_a_failed_read_and_never_run_on_production() {
    let tools = Arc::new(Tools::default());
    let (mut rig, _fake, asked, plan) = live(vec![]).await;
    rig.machine.jobs = Some(tools.clone());
    // Nothing about scans in config.json.
    set(&mut rig, |p| p.repo_path = "/work/p".into());
    rig.machine.links.env = Env::from_pairs([("SCAN_TOKEN_STAGING_EXAMPLE_COM", "a-token")]);
    plan.lock().unwrap().settings = record(1, scans(true, "https://example.com"));
    let [probes, a11y] = scan_both(&mut rig, &asked, &plan, 0).await;
    assert_eq!(probes["ok"], true, "{probes}");
    assert!(probes["result"]["results"].as_array().is_some_and(|r| !r.is_empty()));
    assert_eq!(a11y["ok"], true, "{a11y}");
    assert_eq!(a11y["result"]["routes"], 1);
    assert!(
        tools
            .asked
            .lock()
            .unwrap()
            .iter()
            .any(|u| u.starts_with("sweep https://staging.example.com"))
    );
    let can = sent(&asked, "health").last().unwrap()["can"].clone();
    assert!(can.as_array().unwrap().contains(&json!("scanToken")), "{can}");

    plan.lock().unwrap().settings_down = true;
    let [probes, a11y] = scan_both(&mut rig, &asked, &plan, 2).await;
    assert!(!sent(&asked, "settings_down").is_empty(), "the read did fail");
    assert_eq!(
        (&probes["ok"], &a11y["ok"]),
        (&json!(true), &json!(true)),
        "{probes} {a11y}"
    );

    {
        let mut plan = plan.lock().unwrap();
        plan.settings_down = false;
        plan.settings = record(2, scans(false, "https://example.com"));
    }
    let [probes, a11y] = scan_both(&mut rig, &asked, &plan, 4).await;
    assert_eq!(
        probes["refused"]["why"],
        "The security probes aren't on for this project."
    );
    assert_eq!(
        a11y["refused"]["why"],
        "The accessibility sweep isn't on for this project."
    );

    plan.lock().unwrap().settings = record(3, scans(true, "https://staging.example.com"));
    let [probes, a11y] = scan_both(&mut rig, &asked, &plan, 6).await;
    assert_eq!(
        probes["refused"]["why"],
        "The probes run only on staging, and the staging url is production's."
    );
    assert_eq!(
        a11y["refused"]["why"],
        "The accessibility sweep runs only on staging, and the staging url is production's."
    );
}

#[tokio::test]
async fn lighthouse_enabled_only_in_the_store_is_on() {
    let (mut rig, _fake, asked, plan) = live(vec![job_task("task-1", "lighthouse", json!({}))]).await;
    rig.machine.jobs = Some(Arc::new(Tools::default()));
    plan.lock().unwrap().settings = record(1, json!({ "lighthouse": { "enabled": true } }));
    let ends = until_ended(&mut rig, &asked, 1).await;
    // No staging url is saved, so it stops there: past the switch.
    assert_ne!(
        ends[0]["refused"]["why"], "Lighthouse isn't on for this project.",
        "{}",
        ends[0]
    );
}

#[tokio::test]
async fn a_job_the_computer_can_not_run_is_refused_in_words() {
    let tasks = vec![
        job_task("task-6", "lighthouse", json!({})),
        job_task("task-7", "nope", json!({})),
        job_task("task-8", "vet", json!({})),
    ];
    let (mut rig, _fake, asked, _plan) = live(tasks).await;
    rig.machine.jobs = Some(Arc::new(Tools::default()));
    let ends = until_ended(&mut rig, &asked, 3).await;
    let by = |id: &str| ends.iter().find(|e| e["id"] == id).unwrap().clone();
    assert_eq!(by("task-6")["refused"]["why"], "Lighthouse isn't on for this project.");
    assert_eq!(by("task-7")["refused"]["why"], "This computer doesn't run nope jobs.");
    // A session job on a host with no engine fails in words, never silently.
    assert_eq!(by("task-8")["ok"], false);
    assert!(by("task-8")["note"].as_str().unwrap().starts_with("The vet run failed"));
}

#[tokio::test]
async fn a_running_job_is_reported_running_and_its_end_is_kept_until_the_store_takes_it() {
    let tasks = vec![job_task("task-9", "deprecations", json!({}))];
    let (mut rig, _fake, asked, plan) = live(tasks).await;
    rig.machine.jobs = Some(Arc::new(Tools::default()));
    plan.lock().unwrap().end_down = true;
    rig.lp(0).pool.every = Some(Duration::ZERO);
    rig.machine.pass().await;
    for _ in 0..200 {
        rig.machine.pass().await;
        if rig.lp(0).store.task_ends_owed().iter().any(|o| o.end.id == "task-9") {
            break;
        }
        tokio::task::yield_now().await;
    }
    let owed = rig.lp(0).store.task_ends_owed();
    assert_eq!(owed[0].end.id, "task-9");
    assert!(
        owed[0].end.refused.is_some() || owed[0].end.ok,
        "the job's own answer is what is owed"
    );
    assert_eq!(
        sent(&asked, "health").last().unwrap()["running"],
        json!([]),
        "ended jobs aren't running"
    );
    plan.lock().unwrap().end_down = false;
    rig.lp(0).pool.retry_owed_now();
    until_ended(&mut rig, &asked, 2).await;
    assert!(rig.lp(0).store.task_ends_owed().is_empty());
}

#[tokio::test]
async fn a_playtest_group_job_runs_the_planner_over_its_entries_and_answers_the_groups_with_no_lock_or_timer_of_the_agents()
 {
    let entries = json!([
        { "key": "a-1", "itemId": "a", "title": "A", "what": "Look", "steps": ["Open it"] },
        { "key": "b-2", "itemId": "b", "title": "B", "what": "Try", "steps": [] },
    ]);
    let tasks = vec![job_task(
        "task-g",
        "playtest_group",
        json!({ "signature": "a-1|b-2", "entries": entries }),
    )];
    let (mut rig, _fake, asked, _plan) = live(tasks).await;
    let (prompts, roles) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    let groups = json!({ "groups": [{ "title": "Build", "why": "same place", "keys": ["a-1", "b-2"] }] });
    rig.machine.jobs = Some(Arc::new(Grouping {
        groups: groups.clone(),
        prompts: prompts.clone(),
        roles: roles.clone(),
    }));
    set(&mut rig, |p| p.repo_path = "/work/p".into());
    let ends = until_ended(&mut rig, &asked, 1).await;
    assert_eq!(ends[0]["ok"], true, "{}", ends[0]);
    assert_eq!(ends[0]["result"], groups, "the planner's groups, as it gave them");
    assert_eq!(*roles.lock().unwrap(), [JobRole::Group]);
    let prompt = prompts.lock().unwrap()[0].clone();
    assert!(prompt.contains("key: a-1") && prompt.contains("key: b-2"), "{prompt}");
    for op in ["tryouts_list", "tryout_groups", "chore_lock", "lock_take"] {
        assert!(
            sent(&asked, op).is_empty(),
            "the store asked for the grouping; {op} is not the agent's to send"
        );
    }
}
