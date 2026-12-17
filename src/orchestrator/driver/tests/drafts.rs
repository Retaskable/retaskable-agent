//! The draft step (`driver/drafts.rs`): a fake store and a fake host whose drafter answers are scripted.
use super::*;
use crate::drafts::DrafterResult;
use crate::implementer::publish::Published;
use std::path::{Path, PathBuf};

use crate::config::ProjectConfig;
use crate::orchestrator::driver::{DraftHost, DraftJob};

/// What the fake host was asked, and what it answers.
#[derive(Default)]
pub(super) struct Host {
    pub(super) answers: Mutex<Vec<Value>>,
    /// What each drafter run was told about the item its plan revises.
    pub(super) revising: Mutex<Vec<Option<String>>>,
    pub(super) jobs: Mutex<Vec<(String, bool, String)>>,
    engines: Mutex<Vec<Option<crate::engines::EngineId>>>,
    pub(super) published: Mutex<Vec<(String, String)>>,
    hold: AtomicBool,
    merges: Mutex<u32>,
    /// While its flag is set, `merge` waits (on its blocking thread) before it counts: the press stays uncarried-out.
    merge_gate: (Mutex<bool>, std::sync::Condvar),
    /// What the sort session answers: two ideas (a bug and an idea) when set, else one idea.
    bug: AtomicBool,
    requests: Mutex<Vec<Option<String>>>,
    /// The files the draft changed, for the design review's test (`design_files`).
    pub(super) files: Mutex<Vec<crate::drafts::files::DraftFile>>,
    /// What the layout session answers (a reason when it is an error), and every prompt it was asked.
    pub(super) layout: Mutex<Option<Result<Value, String>>>,
    pub(super) prompts: Mutex<Vec<String>>,
    /// What the session that writes a sentence again answers, and every prompt it was asked.
    pub(super) rewrite: Mutex<Option<Result<Value, String>>>,
    pub(super) rewrites: Mutex<Vec<String>>,
    /// The idea's board the designs are written to.
    pub(super) board: Arc<crate::design_board::socket::fake::Board>,
    /// The worktree `prepare` answers, when a test needs a real one.
    pub(super) worktree: Mutex<Option<PathBuf>>,
    /// Whether the draft changed no file, and whether publishing it fails (as git does with nothing to push).
    pub(super) no_files: AtomicBool,
    pub(super) publish_fails: AtomicBool,
}

impl DraftHost for Host {
    fn prepare(&self, _: &ProjectConfig, id: &str, _: &str) -> Result<PathBuf> {
        if let Some(dir) = self.worktree.lock().unwrap().clone() {
            return Ok(dir);
        }
        Ok(PathBuf::from(format!("draft-{id}")))
    }
    fn run(&self, job: DraftJob) -> BoxFuture<'static, Result<DrafterResult>> {
        self.jobs
            .lock()
            .unwrap()
            .push((job.session_id.clone(), job.resume, job.follow_up.clone()));
        self.engines.lock().unwrap().push(job.engine);
        self.revising.lock().unwrap().push(job.draft.revising.clone());
        self.requests.lock().unwrap().push(job.draft.request);
        let answer = self.answers.lock().unwrap().remove(0);
        let hold = self.hold.load(Ordering::SeqCst);
        async move {
            if hold {
                std::future::pending::<()>().await;
            }
            Ok(serde_json::from_value(answer)?)
        }
        .boxed()
    }
    fn publish(&self, _: &ProjectConfig, _: &Path, _: &str, title: &str, body: &str) -> Result<Published> {
        self.published.lock().unwrap().push((title.into(), body.into()));
        if self.publish_fails.load(Ordering::SeqCst) {
            anyhow::bail!("No commits between main and the branch");
        }
        Ok(Published {
            url: "https://github.com/o/r/pull/9".into(),
            number: 9,
            created: true,
        })
    }
    fn remove(&self, _: &ProjectConfig, _: &str) {}
    fn merge(&self, _: &ProjectConfig, _: u64, _: bool, _: bool) -> Result<()> {
        let (held, released) = &self.merge_gate;
        drop(released.wait_while(held.lock().unwrap(), |held| *held).unwrap());
        *self.merges.lock().unwrap() += 1;
        Ok(())
    }
    fn close(&self, _: &ProjectConfig, _: u64) -> Result<()> {
        Ok(())
    }
    fn rebase(&self, _: &ProjectConfig, _: &str, _: &str) -> Result<bool> {
        Ok(true)
    }
    fn push(&self, _: &ProjectConfig, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
    fn fetch(&self, _: &ProjectConfig) -> Result<()> {
        Ok(())
    }
    fn changed_nothing(&self, _: &ProjectConfig, _: &Path) -> Result<bool> {
        Ok(self.no_files.load(Ordering::SeqCst))
    }
    fn design_files(&self, _: &ProjectConfig, _: &Path) -> Result<Vec<crate::drafts::files::DraftFile>> {
        Ok(self.files.lock().unwrap().clone())
    }
    fn design_layout(
        &self,
        _: &ProjectConfig,
        prompt: String,
    ) -> BoxFuture<'static, Result<Value, crate::design_board::DesignError>> {
        self.prompts.lock().unwrap().push(prompt);
        let answer = self.layout.lock().unwrap().clone();
        async move {
            answer
                .unwrap_or_else(|| Err("Claude is signed out".into()))
                .map_err(crate::design_board::DesignError::conflict)
        }
        .boxed()
    }
    fn design_sentence(
        &self,
        _: &ProjectConfig,
        prompt: String,
    ) -> BoxFuture<'static, Result<Value, crate::design_board::DesignError>> {
        self.rewrites.lock().unwrap().push(prompt);
        let answer = self.rewrite.lock().unwrap().clone();
        async move {
            answer
                .unwrap_or_else(|| Err("Claude is signed out".into()))
                .map_err(crate::design_board::DesignError::conflict)
        }
        .boxed()
    }
    fn board_transport(&self) -> Arc<dyn crate::backlog_socket::Transport> {
        self.board.clone()
    }
    fn sort_idea(
        &self,
        _: &ProjectConfig,
        _: String,
    ) -> BoxFuture<'static, Result<Value, crate::design_board::DesignError>> {
        let two = self.bug.load(Ordering::SeqCst);
        async move {
            let mut ideas = vec![json!({ "title": "Save works", "experience": "Save does nothing", "kind": "bug" })];
            if two {
                ideas.push(json!({ "title": "A dark mode", "experience": "I want it dark", "kind": "idea" }));
            }
            Ok(json!({ "reason": "fits one screen", "ideas": ideas }))
        }
        .boxed()
    }
}

/// A store whose `draft_claim_next` hands out `draft` once; every op is recorded.
/// The op `fail` is refused with a 500.
async fn store_failing(draft: Value, fail: &'static str) -> (String, Asked) {
    let asked: Asked = Default::default();
    let (seen, handed) = (asked.clone(), Arc::new(AtomicBool::new(false)));
    let app = Router::new().route(
        "/v1/repos/{id}/ops",
        post(move |Json(body): Json<Value>| {
            let (seen, handed, draft) = (seen.clone(), handed.clone(), draft.clone());
            async move {
                let op = body["op"].as_str().unwrap_or("").to_string();
                seen.lock().unwrap().push((op.clone(), body["args"].clone()));
                if op == fail {
                    return (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": "boom" })),
                    );
                }
                let value = match op.as_str() {
                    "list" => json!([]),
                    "board_ticket" => json!({ "ticket": "t1" }),
                    "pause_get" => json!({ "paused": null, "log": [] }),
                    "ideas_list" => json!({ "round": null, "ideas": [{
                        "id": "i1", "title": "Save is dead", "state": "waiting", "at": 0, "raw": true,
                        "idea": { "experience": "Looks off" }, "addedBy": { "login": "ann", "at": 1 } }] }),
                    "draft_take" => json!({ "token": "lease-t", "draft": {
                        "id": "d1", "status": "needs_person", "detail": "awaiting_approval",
                        "prUrl": "https://github.com/o/r/pull/9", "branch": "retaskable/spec-d1-charts",
                        "requestedBy": "ada" } }),
                    "draft_claim_next" if !handed.swap(true, Ordering::SeqCst) => {
                        json!({ "draft": draft, "token": "lease-d" })
                    }
                    // The store's decision on a plan's facts (shared/planFacts.ts), as it answers `draft_report`.
                    // The store keeps the read with the idea (`idea_split`, `idea_sort`) and answers it.
                    "idea_sort" | "idea_split" => json!({ "id": body["args"]["id"] }),
                    "draft_report" if body["args"]["plan"].is_object() => decide_plan(&draft, &body["args"]["plan"]),
                    _ => Value::Null,
                };
                (axum::http::StatusCode::OK, Json(json!({ "value": value })))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), asked)
}

/// What the store answers a plan's facts (`planDecided` in shared/backlogDraftOps.ts: `approvesItself`, `needsDesignFrom` and `planTier`, for a project whose `plans` is
/// `risky`): `approve` for a plan someone asked for that is not risky, a trial or on a table and waits for no design review;
/// `needsDesign` for a first-written feature with a safe preview whose title is not a design's.
fn decide_plan(draft: &Value, plan: &Value) -> Value {
    let needs_design = plan["first"] == true
        && !plan["title"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_lowercase()
            .starts_with("design:")
        && plan["itemKinds"]
            .as_array()
            .is_some_and(|k| k.iter().any(|k| k == "feature"))
        && plan["preview"] == true;
    let requested = draft["requestedBy"].as_str().is_some_and(|b| !b.is_empty());
    let approve = requested
        && plan["risk"] == false
        && draft["intake"]["trial"] != true
        && !(plan["itemKinds"]
            .as_array()
            .is_some_and(|k| k.iter().any(|k| k == "feature"))
            && plan["preview"] == true)
        && !needs_design;
    // The store works the tier out (`planTier`); here a feature or a risk takes a person's check first, anything else is routine. A draft
    // marked `fakeNoTier` is answered with none, as an older store would.
    let tiered = plan["itemKinds"]
        .as_array()
        .is_some_and(|k| k.iter().any(|k| k == "feature"))
        || plan["risk"] == true;
    let mut answer =
        json!({ "approve": approve, "needsDesign": needs_design, "table": needs_design && plan["preview"] == true });
    if draft["fakeNoTier"] != true {
        answer["tier"] = json!(if tiered { "tryfirst" } else { "routine" });
        answer["reasons"] = json!(if tiered { vec!["it adds a feature"] } else { vec![] });
    }
    answer
}

fn claimed() -> Value {
    json!({ "id": "d1", "request": "Add charts", "titles": ["Charts"] })
}

pub(super) async fn rig_with(draft: Value, answers: Vec<Value>) -> (Rig, Arc<Host>, Asked) {
    rig_failing(draft, answers, "").await
}

async fn rig_failing(draft: Value, answers: Vec<Value>, fail: &'static str) -> (Rig, Arc<Host>, Asked) {
    let (base, asked) = store_failing(draft, fail).await;
    let mut rig = rig(2, &[&base]);
    rig.go_live();
    let host = Arc::new(Host {
        answers: Mutex::new(answers),
        ..Default::default()
    });
    rig.machine.drafts = Some(host.clone());
    (rig, host, asked)
}

/// Passes until the draft task has sent `n` reports.
pub(super) async fn reports(rig: &mut Rig, asked: &Asked, n: usize) -> Vec<Value> {
    for _ in 0..200 {
        rig.machine.pass().await;
        let sent: Vec<Value> = (asked.lock().unwrap().iter())
            .filter(|(op, _)| op == "draft_report")
            .map(|(_, a)| a.clone())
            .collect();
        if sent.len() >= n {
            return sent;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the draft never reported {n} times");
}

fn claims(asked: &Asked) -> usize {
    ops(asked).iter().filter(|o| *o == "draft_claim_next").count()
}

#[tokio::test]
async fn a_claimed_draft_runs_and_its_pr_is_reported_with_the_link() {
    let answer = json!({"status": "pr_opened", "changeTitle": "Spec: Charts", "changeBody": "Adds charts.",
        "itemIds": ["charts-1", "charts-2"], "summary": "Charts",
        "pieces": [{"title": "Charts", "kind": "feature"}],
        "breakdown": {"build": [{"id": "charts-1", "line": "Draw them", "size": "M"}], "people": []}});
    let (mut rig, host, asked) = rig_with(claimed(), vec![answer]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    assert_eq!(sent[0]["status"], "drafting");
    assert!(sent[0]["sessionId"].as_str().is_some_and(|s| !s.is_empty()));
    let done = &sent[1];
    assert_eq!(
        (done["id"].as_str(), done["token"].as_str()),
        (Some("d1"), Some("lease-d"))
    );
    assert_eq!(done["status"], "needs_person");
    assert_eq!(done["detail"], "awaiting_approval");
    assert_eq!(done["prUrl"], "https://github.com/o/r/pull/9");
    assert_eq!(done["itemIds"], json!(["charts-1", "charts-2"]));
    assert_eq!(done["titles"], json!(["Charts"]));
    assert_eq!(done["breakdown"]["build"][0]["size"], "M");
    assert_eq!(host.published.lock().unwrap()[0].0, "Spec: Charts");
    assert!(!ops(&asked).contains(&"add".to_string()));
}

#[tokio::test]
async fn a_plan_of_fixes_only_ends_merged_naming_the_fixes_it_queued() {
    let answer = json!({"status": "pr_opened", "summary": "Fixes",
        "pieces": [{"title": "Crash", "kind": "fix"}, {"title": "Typo", "kind": "fix"}],
        "fixes": [{ "id": "fix-crash", "title": "Crash", "remaining": "It crashes" },
                  { "id": "fix-typo", "title": "Typo", "remaining": "A typo" }] });
    let (mut rig, _host, asked) = rig_with(claimed(), vec![answer]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    let done = &sent[1];
    assert_eq!(
        (done["status"].as_str(), done["detail"].as_str()),
        (Some("merged"), Some("merged"))
    );
    assert_eq!(done["itemIds"], json!(["fix-crash", "fix-typo"]));
    let added: Vec<_> = (asked.lock().unwrap().iter())
        .filter(|(op, _)| op == "add")
        .map(|(_, a)| a["items"][0]["id"].clone())
        .collect();
    assert_eq!(added, [json!("fix-crash"), json!("fix-typo")]);
}

#[tokio::test]
async fn a_revision_that_names_no_items_leaves_the_earlier_ones() {
    let answer = json!({"status": "pr_opened", "changeTitle": "Spec: Charts", "summary": "Fixed",
        "pieces": [{"title": "Charts", "kind": "tweak"}]});
    let (mut rig, _host, asked) = rig_with(claimed(), vec![answer]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    assert!(sent[1].get("itemIds").is_none());
}

#[tokio::test]
async fn a_second_draft_isnt_claimed_while_one_is_running() {
    let (mut rig, host, asked) = rig_with(claimed(), vec![json!({"status": "failed", "summary": "x"})]).await;
    host.hold.store(true, Ordering::SeqCst);
    reports(&mut rig, &asked, 1).await;
    for _ in 0..5 {
        rig.machine.pass().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(claims(&asked), 1);
    assert_eq!(rig.lp(0).draft.as_ref().map(|d| d.id.as_str()), Some("d1"));
    assert_eq!(rig.live.snapshot().projects["p0"].drafting.as_deref(), Some("d1"));
}

#[tokio::test]
async fn the_next_draft_is_claimed_once_the_one_ahead_has_ended() {
    let (mut rig, _host, asked) = rig_with(claimed(), vec![json!({"status": "failed", "summary": "x"})]).await;
    reports(&mut rig, &asked, 2).await;
    for _ in 0..50 {
        rig.machine.pass().await;
        if claims(&asked) >= 2 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no second claim");
}

#[tokio::test]
async fn questions_are_reported_for_a_person_to_answer() {
    let answer = json!({"status": "needs_clarification", "summary": "Too vague",
        "questions": [{"header": "Who", "question": "Who sees the charts?", "options": ["Everyone", "Admins"]}]});
    let (mut rig, host, asked) = rig_with(claimed(), vec![answer]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    assert_eq!(sent[1]["status"], "needs_person");
    assert_eq!(sent[1]["detail"], "needs_clarification");
    assert_eq!(
        sent[1]["questions"],
        json!([{ "question": "Who sees the charts?", "options": [{ "label": "Everyone" }, { "label": "Admins" }] }])
    );
    assert_eq!(sent[1]["questionContext"], "Too vague");
    assert!(host.published.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_draft_is_reported_failed() {
    let retried = json!({ "id": "d1", "request": "Add charts", "retried": true });
    let (mut rig, host, asked) = rig_with(retried, vec![json!({"status": "failed", "summary": "No luck"})]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    assert_eq!(sent[1]["detail"], "failed");
    assert_eq!(sent[1]["summary"], "No luck");
    assert!(host.published.lock().unwrap().is_empty());
}

#[tokio::test]
async fn all_fixes_are_added_as_items_and_open_no_pr() {
    let answer = json!({"status": "pr_opened", "summary": "Two fixes",
        "fixes": [{"id": "fix-1", "title": "Button is blue", "remaining": "Make it green"}],
        "pieces": [{"title": "Button is blue", "kind": "fix"}]});
    let (mut rig, host, asked) = rig_with(claimed(), vec![answer]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    let add = asked
        .lock()
        .unwrap()
        .iter()
        .find(|(op, _)| op == "add")
        .cloned()
        .unwrap()
        .1;
    assert_eq!(add["via"], "chat");
    assert_eq!(add["items"][0]["id"], "fix-1");
    assert_eq!(add["items"][0]["title"], "Fix: Button is blue");
    assert_eq!(sent[1]["status"], "merged");
    assert!(host.published.lock().unwrap().is_empty(), "no pull request");
}

#[tokio::test]
async fn a_restart_resumes_the_session_that_was_drafting() {
    let draft = json!({"id": "d1", "request": "Add charts", "titles": [], "sessionId": "sess-9", "branch": "retaskable/spec-d1-x"});
    let (mut rig, host, asked) = rig_with(draft, vec![json!({"status": "failed", "summary": "x"})]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    let jobs = host.jobs.lock().unwrap().clone();
    assert_eq!(
        jobs,
        vec![("sess-9".into(), true, "You were interrupted; continue.".into())]
    );
    assert_eq!(sent[0]["sessionId"], "sess-9");
    assert_eq!(sent[0]["branch"], "retaskable/spec-d1-x");
}

#[tokio::test]
async fn nothing_is_claimed_while_paused() {
    let (mut rig, host, asked) = rig_with(claimed(), vec![]).await;
    rig.pause("p0", true);
    for _ in 0..3 {
        rig.machine.pass().await;
    }
    assert_eq!(claims(&asked), 0);
    assert!(host.jobs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_draft_takes_a_session_slot() {
    let (mut rig, host, asked) = rig_with(claimed(), vec![json!({"status": "failed", "summary": "x"})]).await;
    rig.machine.concurrency = 1;
    host.hold.store(true, Ordering::SeqCst);
    reports(&mut rig, &asked, 1).await;
    rig.machine.pass().await;
    assert!(
        !ops(&asked).contains(&"claim_next".to_string()),
        "the only slot is the draft's, so no item is claimed"
    );
}

#[tokio::test]
async fn send_back_notes_resume_the_session_and_the_pr_is_reported_again() {
    let draft = json!({"id": "d1", "request": "Add charts", "titles": ["Charts"], "sessionId": "sess-9",
        "branch": "retaskable/spec-d1-x", "notes": "Shorter, please."});
    let answer = json!({"status": "pr_opened", "changeTitle": "Spec: Charts", "summary": "Shorter"});
    let (mut rig, host, asked) = rig_with(draft, vec![answer]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    let jobs = host.jobs.lock().unwrap().clone();
    assert_eq!(jobs.len(), 1);
    assert_eq!((jobs[0].0.as_str(), jobs[0].1), ("sess-9", true));
    assert!(jobs[0].2.contains("Shorter, please."), "{}", jobs[0].2);
    assert_eq!(sent[1]["detail"], "awaiting_approval");
    assert_eq!(sent[1]["prUrl"], "https://github.com/o/r/pull/9");
    assert!(!ops(&asked).contains(&"draft_answer_taken".to_string()));
}

#[tokio::test]
async fn answers_resume_the_session_and_are_marked_taken() {
    let draft = json!({"id": "d1", "request": "Add charts", "titles": [], "sessionId": "sess-9",
        "answer": {"answers": ["Admins", "Monthly"]}});
    let answer = json!({"status": "pr_opened", "changeTitle": "Spec: Charts", "summary": "Done"});
    let (mut rig, host, asked) = rig_with(draft, vec![answer]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    let jobs = host.jobs.lock().unwrap().clone();
    assert_eq!((jobs[0].0.as_str(), jobs[0].1), ("sess-9", true));
    assert!(jobs[0].2.contains("Admins\nMonthly"), "{}", jobs[0].2);
    assert_eq!(sent[1]["detail"], "awaiting_approval");
    let taken: Vec<Value> = asked
        .lock()
        .unwrap()
        .iter()
        .filter(|(op, _)| op == "draft_answer_taken")
        .map(|(_, a)| a.clone())
        .collect();
    assert_eq!(taken.len(), 1);
    assert_eq!(
        (taken[0]["id"].as_str(), taken[0]["token"].as_str()),
        (Some("d1"), Some("lease-d"))
    );
}

fn pr_opened(risk: Option<&str>) -> Value {
    json!({"status": "pr_opened", "changeTitle": "Spec: Charts", "summary": "Charts", "risk": risk})
}

#[tokio::test]
async fn a_plan_someone_asked_for_merges_on_its_own() {
    let draft = json!({ "id": "d1", "request": "Add charts", "requestedBy": "ada" });
    let (mut rig, host, asked) = rig_with(draft, vec![pr_opened(None)]).await;
    let sent = reports(&mut rig, &asked, 3).await;
    assert_eq!(sent[1]["detail"], "awaiting_approval");
    assert_eq!(sent[2]["status"], "merged");
    assert_eq!(*host.merges.lock().unwrap(), 1);
    // Held when the store said approve: it lands on that lease. `draft_take` refuses a held draft (live, 2026-11-17: "409: ...
    // is held by ...", and the plan stayed held with nobody acting on it).
    assert_eq!(sent[2]["token"], "lease-d");
    let asked_ops = ops(&asked);
    assert!(!asked_ops.contains(&"draft_take".to_string()), "{asked_ops:?}");
    assert!(!asked_ops.contains(&"draft_release".to_string()), "{asked_ops:?}");
}

/// The args of every `draft_release` sent, and how many reports had gone before the first.
fn released(asked: &Asked) -> (Vec<Value>, usize) {
    let all = asked.lock().unwrap();
    let first = all
        .iter()
        .position(|(op, _)| op == "draft_release")
        .unwrap_or(all.len());
    let before = all[..first].iter().filter(|(op, _)| op == "draft_report").count();
    let sent = all.iter().filter(|(op, _)| op == "draft_release");
    (sent.map(|(_, a)| a.clone()).collect(), before)
}

#[tokio::test]
async fn a_plan_that_waits_for_a_person_is_let_go_once_its_report_is_in() {
    let release = json!({ "id": "d1", "request": "Notes", "requestedBy": "ada", "kind": "release" });
    for (draft, risk) in [
        (
            json!({ "id": "d1", "requestedBy": "ada" }),
            Some("It changes how people sign in."),
        ),
        (json!({ "id": "d1" }), None),
        (release, None),
    ] {
        let (mut rig, host, asked) = rig_with(draft, vec![pr_opened(risk)]).await;
        reports(&mut rig, &asked, 2).await;
        for _ in 0..200 {
            // The lease is forgotten once the release is answered, a pass after the store saw it: wait for both.
            if ops(&asked).contains(&"draft_release".to_string()) && rig.lp(0).held.stranded().is_empty() {
                break;
            }
            rig.machine.pass().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Once the plan's report (the second) had reached the store, with the lease the claim handed out.
        let (sent, before) = released(&asked);
        assert_eq!(sent, [json!({ "id": "d1", "token": "lease-d" })]);
        assert_eq!(before, 2);
        assert_eq!(*host.merges.lock().unwrap(), 0);
        assert!(rig.lp(0).held.stranded().is_empty(), "let go, so no longer listed");
    }
}

#[tokio::test]
async fn a_lease_kept_from_before_a_restart_is_let_go_when_nothing_works_on_it() {
    let (mut rig, _host, asked) = rig_with(claimed(), vec![]).await;
    // Paused: nothing is claimed, so no drafter or landing task has the lease the file lists.
    rig.pause("p0", true);
    rig.lp(0).held.keep("d9", "lease-old");
    for _ in 0..200 {
        rig.machine.pass().await;
        if ops(&asked).contains(&"draft_release".to_string()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for _ in 0..5 {
        rig.machine.pass().await;
    }
    let (sent, _) = released(&asked);
    assert_eq!(sent, [json!({ "id": "d9", "token": "lease-old" })], "once");
    assert!(rig.lp(0).held.stranded().is_empty());
    assert!(!ops(&asked).contains(&"draft_take".to_string()));
}

#[tokio::test]
async fn a_plan_that_approves_itself_wakes_the_loop_before_the_press_is_carried_out() {
    use futures_util::FutureExt;
    let draft = json!({ "id": "d1", "request": "Add charts", "requestedBy": "ada" });
    let (mut rig, host, _asked) = rig_with(draft, vec![pr_opened(None)]).await;
    let kick = rig.machine.links.work.kick_handle();
    // The press can be taken by a pass at any await, so the merge is held: a landing can't end (and kick) while it
    // is, and only the queued Approve can have raised the wake.
    *host.merge_gate.0.lock().unwrap() = true;
    let mut woken = false;
    for _ in 0..200 {
        rig.machine.pass().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        if kick.notified().now_or_never().is_some() {
            woken = true;
            break;
        }
    }
    assert_eq!(*host.merges.lock().unwrap(), 0, "nothing was carried out yet");
    *host.merge_gate.0.lock().unwrap() = false;
    host.merge_gate.1.notify_all();
    assert!(woken, "the Approve never woke the loop");
}

#[tokio::test]
async fn a_plan_reports_its_facts_and_a_release_note_reports_none() {
    let draft = json!({ "id": "d1", "request": "Add charts", "requestedBy": "ada" });
    let risk = Some("It changes how people sign in.");
    let (mut rig, _host, asked) = rig_with(draft, vec![pr_opened(risk)]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    let plan = &sent[1]["plan"];
    assert_eq!((&plan["risk"], &plan["first"]), (&json!(true), &json!(true)));
    assert!(
        plan.get("tier").is_none() && plan.get("table").is_none(),
        "the store works them out: {plan}"
    );
    assert_eq!((&plan["pieces"], &plan["people"]), (&json!([]), &json!([])));
    assert!(plan["itemKinds"] == json!([]) && plan["preview"] == false, "{plan}");
    let release = json!({ "id": "d1", "request": "Notes", "requestedBy": "ada", "kind": "release" });
    let (mut rig, _host, asked) = rig_with(release, vec![pr_opened(None)]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    assert_eq!(sent[1]["detail"], "awaiting_approval");
    assert!(
        sent[1].get("plan").is_none(),
        "a release note is no spec draft: no facts, so it waits for a person"
    );
}

#[tokio::test]
async fn a_risky_or_unrequested_plan_waits_for_a_person() {
    for (draft, risk) in [
        (
            json!({ "id": "d1", "requestedBy": "ada" }),
            Some("It changes how people sign in."),
        ),
        (json!({ "id": "d1" }), None),
        (
            json!({ "id": "d1", "requestedBy": "ada", "intake": { "trial": true } }),
            None,
        ),
    ] {
        let (mut rig, host, asked) = rig_with(draft, vec![pr_opened(risk)]).await;
        reports(&mut rig, &asked, 2).await;
        for _ in 0..20 {
            rig.machine.pass().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(*host.merges.lock().unwrap(), 0);
        assert!(!ops(&asked).contains(&"draft_take".to_string()));
    }
}

#[tokio::test]
async fn a_failed_plan_tries_again_once_and_then_waits_for_a_person() {
    let failed = json!({"status": "failed", "summary": "No luck"});
    let (mut rig, _, asked) = rig_with(claimed(), vec![failed.clone()]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    assert_eq!(sent[1]["status"], "queued");
    assert_eq!(sent[1]["retried"], true);
    let again = json!({ "id": "d1", "request": "Add charts", "retried": true });
    let (mut rig, _, asked) = rig_with(again, vec![failed]).await;
    let sent = reports(&mut rig, &asked, 2).await;
    assert_eq!(sent[1]["status"], "needs_person");
    assert_eq!(sent[1]["detail"], "failed");
}

fn out_for(secs: u64) -> std::time::Instant {
    std::time::Instant::now() + Duration::from_secs(secs)
}

/// The engines chosen as `choice`; with `claude_out` Claude is signed out, with `cursor_out`
/// Cursor is at its limit.
fn start_rules(rig: &mut Rig, choice: Value, claude_out: bool, cursor_out: bool) {
    rig.machine.links.engine_choice = serde_json::from_value(choice).unwrap();
    rig.machine.claude_signed_out_until = claude_out.then(|| out_for(600));
    if cursor_out {
        rig.machine
            .engine_limits
            .hit(crate::engines::EngineId::Cursor, out_for(600));
    }
}

fn charts() -> Value {
    json!({"status": "pr_opened", "changeTitle": "Spec: Charts", "changeBody": "Adds charts.",
        "itemIds": ["charts-1"], "summary": "Charts", "pieces": [{"title": "Charts", "kind": "feature"}],
        "breakdown": {"build": [{"id": "charts-1", "line": "Draw them", "size": "M"}], "people": []}})
}

#[tokio::test]
async fn with_claude_signed_out_a_draft_on_cursor_starts() {
    let (mut rig, host, asked) = rig_with(claimed(), vec![charts()]).await;
    start_rules(&mut rig, json!({"roles": {"drafter": "cursor"}}), true, false);
    reports(&mut rig, &asked, 2).await;
    assert_eq!(*host.engines.lock().unwrap(), vec![None]);
}

#[tokio::test]
async fn a_draft_on_claude_with_claude_out_starts_on_cursor_used_here() {
    let (mut rig, host, asked) = rig_with(claimed(), vec![charts()]).await;
    start_rules(&mut rig, json!({"roles": {"planner": "cursor"}}), true, false);
    reports(&mut rig, &asked, 2).await;
    assert_eq!(
        *host.engines.lock().unwrap(),
        vec![Some(crate::engines::EngineId::Cursor)]
    );
}

#[tokio::test]
async fn a_draft_waits_when_no_engine_may_start() {
    let (mut rig, host, asked) = rig_with(claimed(), vec![charts()]).await;
    start_rules(&mut rig, json!({"roles": {"planner": "cursor"}}), true, true);
    for _ in 0..3 {
        rig.machine.pass().await;
    }
    assert_eq!(claims(&asked), 0);
    assert!(host.jobs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_draft_with_a_saved_session_waits_for_its_own_engine_instead_of_moving_to_cursor() {
    let draft = json!({"id": "d1", "request": "Add charts", "titles": [], "sessionId": "sess-9", "branch": "retaskable/spec-d1-x"});
    let (mut rig, host, asked) = rig_with(draft, vec![charts()]).await;
    start_rules(&mut rig, json!({"roles": {"planner": "cursor"}}), true, false);
    for _ in 0..3 {
        rig.machine.pass().await;
    }
    assert!(host.jobs.lock().unwrap().is_empty());
    assert!(ops(&asked).contains(&"draft_release".to_string()), "{:?}", ops(&asked));
}

#[tokio::test]
async fn a_draft_report_the_store_refuses_is_logged_as_a_store_error_for_the_draft() {
    let (mut rig, _host, _asked) = rig_failing(
        claimed(),
        vec![json!({"status": "failed", "summary": "x"})],
        "draft_report",
    )
    .await;
    for _ in 0..40 {
        rig.machine.pass().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let logged: Vec<Value> = (rig.lp(0).events().recent().iter())
        .map(|e| e.to_value())
        .filter(|v| v["kind"] == "store_error" && v["op"] == "draft_report")
        .collect();
    assert!(!logged.is_empty(), "{:?}", rig.lp(0).events().recent());
    assert_eq!(logged[0]["item"], "d1");
    assert_eq!(logged[0]["code"], "boom");
}

/// Claude at its usage limit holds a draft only without the model or sign-in.
#[tokio::test]
async fn at_the_limit_a_draft_starts_with_the_fallback_and_waits_without_it() {
    use crate::local_model::LocalModel;
    for (model, signed_out, starts) in [
        (LocalModel::up(), false, true),
        (LocalModel::off(), false, false),
        (LocalModel::up(), true, false),
    ] {
        let (mut rig, host, _asked) = rig_with(claimed(), vec![charts()]).await;
        start_rules(&mut rig, json!({}), signed_out, false);
        rig.machine.local = model;
        rig.machine
            .engine_limits
            .hit(crate::engines::EngineId::Claude, out_for(600));
        for _ in 0..4 {
            rig.machine.pass().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let case = signed_out;
        assert_eq!(host.engines.lock().unwrap().len(), usize::from(starts), "{case:?}");
    }
}

fn idea_plan() -> Value {
    json!({ "id": "d1", "request": "Add charts", "titles": ["Charts"], "intake": { "kinds": ["feature"] } })
}

/// The first pass of the agent: the raw idea is in the store's list, and no plan has been claimed for it.
async fn split_sent(rig: &mut Rig, asked: &Asked) -> Value {
    for _ in 0..200 {
        rig.machine.pass().await;
        if let Some((_, a)) = asked.lock().unwrap().iter().find(|(op, _)| op == "idea_split") {
            return a.clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the idea was never split");
}

#[tokio::test]
async fn a_raw_idea_with_many_asks_is_split_on_the_agents_pass_without_a_plan_claimed() {
    let (mut rig, host, asked) = rig_with(idea_plan(), vec![json!({"status": "failed", "summary": "x"})]).await;
    host.bug.store(true, Ordering::SeqCst);
    let sent = split_sent(&mut rig, &asked).await;
    let kinds: Vec<&Value> = sent["ideas"].as_array().unwrap().iter().map(|i| &i["kind"]).collect();
    assert_eq!(
        (&sent["id"], kinds),
        (&json!("i1"), vec![&json!("bug"), &json!("idea")])
    );
    assert!(!ops(&asked).contains(&"idea_sort".to_string()), "{:?}", ops(&asked));
    // Whatever the plan does after, its request is the store's to rewrite, not the claimed copy's.
    let order = ops(&asked);
    let at = |name: &str| order.iter().position(|o| o == name).unwrap();
    assert!(at("idea_split") < at("draft_claim_next"), "{order:?}");
}

#[tokio::test]
async fn an_idea_with_one_ask_is_one_idea_and_the_claimed_plan_is_left_as_it_is() {
    let (mut rig, host, asked) = rig_with(idea_plan(), vec![json!({"status": "failed", "summary": "x"})]).await;
    reports(&mut rig, &asked, 2).await;
    let sent = split_sent(&mut rig, &asked).await;
    assert_eq!(sent["ideas"].as_array().unwrap().len(), 1);
    assert_eq!(host.requests.lock().unwrap()[0].as_deref(), Some("Add charts"));
}

#[tokio::test]
async fn in_runs_mode_a_draft_is_claimed_and_run_beside_a_run_that_holds_a_lane() {
    let answer = json!({"status": "pr_opened", "changeTitle": "Spec: Charts", "summary": "Charts",
        "pieces": [{"title": "Charts", "kind": "feature"}]});
    let (mut rig, host, asked) = rig_with(claimed(), vec![answer]).await;
    rig.go_runs();
    let run = Holder::Run {
        project: "p0".into(),
        piece: "piece-1".into(),
    };
    assert!(rig.machine.pool.take(1, run.clone()));
    for _ in 0..200 {
        rig.runs_pass().await;
        if ops(&asked).iter().filter(|o| *o == "draft_report").count() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(host.jobs.lock().unwrap().len(), 1, "the draft ran");
    assert_eq!(rig.machine.pool.holder(1), Some(&run), "and the run kept its lane");
    assert_eq!(rig.machine.pool.held_lanes().count(), 1, "the draft took none");
}

#[tokio::test]
async fn in_runs_mode_nothing_is_claimed_while_paused() {
    let (mut rig, _host, asked) = rig_with(claimed(), vec![]).await;
    rig.go_runs();
    rig.pause("p0", true);
    for _ in 0..5 {
        rig.runs_pass().await;
    }
    assert_eq!(claims(&asked), 0);
}

#[tokio::test]
async fn a_plan_waiting_for_approval_keeps_its_files_for_the_site() {
    use crate::test_support::{git, repo_with_origin, run};
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_origin(root.path());
    run(git(&repo).args(["checkout", "--quiet", "-b", "spec-d1"]));
    std::fs::create_dir_all(repo.join("docs/specs")).unwrap();
    std::fs::write(repo.join("docs/specs/charts.md"), "# Charts\n").unwrap();
    run(git(&repo).args(["add", "-A"]));
    run(git(&repo).args(["commit", "--quiet", "-m", "Spec: Charts"]));
    let answer = json!({"status": "pr_opened", "changeTitle": "Spec: Charts", "changeBody": "Adds charts.",
        "itemIds": ["charts-1"], "summary": "Charts", "pieces": [{"title": "Charts", "kind": "feature"}]});
    let (mut rig, host, asked) = rig_with(claimed(), vec![answer]).await;
    *host.worktree.lock().unwrap() = Some(repo);
    rig.lp(0).project.base_branch = "main".into();
    rig.lp(0).file_project.base_branch = "main".into();
    reports(&mut rig, &asked, 2).await;
    let facts = crate::kept_facts::shared(rig.lp(0).store.dir());
    let files = facts
        .owed("draft_files/d1")
        .unwrap_or_else(|| panic!("owing {:?}", facts.owing()));
    assert_eq!(files[0]["path"], "docs/specs/charts.md");
    assert_eq!(files[0]["content"], "# Charts\n");
    assert_eq!(files[0]["isNew"], true);
}

mod design;

mod plan_items;

mod no_files;
