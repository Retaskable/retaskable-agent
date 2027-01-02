//! The draft step of a project's loop (docs/specs/agent/06.5-spec-drafts.md steps 1, 2 and 4): while the
//! project has no draft running and isn't paused, asks the store for the next draft (`draft_claim_next`),
//! makes its docs-only worktree, runs the drafter, and reports how it ended with `draft_report`. The
//! loop keeps only the running draft's id and session id, in memory: the store has the draft, and a
//! claim that comes back with a session id resumes that session, so a restart carries on. What a person
//! does with the draft afterwards is mostly not here: Edit is the `draft_edit` command (`drafts::actions`); Approve, Merge into main and Discard are carried out by `driver::land`. A claim that carries send-back notes or answers resumes the session with them, and answers are acknowledged with `draft_answer_taken`.
use crate::text::is_blank;
use std::path::{Path, PathBuf};

use anyhow::Result;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

pub(super) mod asked;
mod held_plan;
mod live;
mod no_files;

use super::Shared;
use super::draft_owed::{Kept, Sender};
use super::project::ProjectLoop;
use super::signed_out::signed_out;
use super::start_gate::StartGate;
use crate::backlog::drafts::{
    ClaimedDraft, DraftReport, FactPiece, FixItem, PeopleBlocks, PlanDecision, PlanFacts, Remaining, TakenDraft,
};
use crate::backlog::{BacklogError, ClaimNextAgent, Client};
use crate::config::ProjectConfig;
use crate::draft_worktree::{branch_name, slug};
use crate::drafts::failure::{NO_REASON, RETRY_PREFIX, error_reason, reason_or};
use crate::drafts::items::{
    PlanItem, checked_items, item_problems, kinds_of, open_items_text, with_derived_checking, with_milestones,
};
use crate::drafts::model::{Question, checked_breakdown};
use crate::drafts::revision::{Revised, revises_of, revision_text, to_revision};
use crate::drafts::session::{Outcome, sort_fixes};
use crate::drafts::spec_kinds::{item_kinds, plan_items};
use crate::drafts::{DrafterResult, DrafterStatus};
use crate::engines::Role;
use crate::ideas::Ideas;
use crate::ideas::bug_sort::sort_raw;
use crate::implementer::Interrupted;
use crate::implementer::publish::Published;
use crate::implementer::session::new_session_id;
use crate::view::DraftCommand;

/// What a drafter session needs.
pub struct DraftJob {
    pub project: ProjectConfig,
    pub draft: ClaimedDraft,
    /// The draft's worktree.
    pub dir: PathBuf,
    pub branch: String,
    /// The id the session runs under, or the saved one to resume.
    pub session_id: String,
    /// Resume `session_id` with `follow_up` rather than start it.
    pub resume: bool,
    pub follow_up: String,
    /// The project's latest `state.usage` reading, for the drafter's model tier.
    pub usage: Option<Value>,
    /// The engine to start on when it isn't the drafter's chosen one.
    pub engine: Option<crate::engines::EngineId>,
    /// The sessions running now: this one is listed while it runs.
    pub sessions: crate::orchestrator::live::sessions::Sessions,
}

/// The parts of a draft that touch the machine: git, the code host and the engine. Faked in tests.
pub trait DraftHost: Send + Sync {
    /// Makes (or reuses) the draft's worktree on `branch`.
    fn prepare(&self, project: &ProjectConfig, id: &str, branch: &str) -> Result<PathBuf>;
    /// Runs the drafter. An error that downcasts to [`Interrupted`] is a restart or Quit cutting it.
    fn run(&self, job: DraftJob) -> BoxFuture<'static, Result<DrafterResult>>;
    /// Pushes the branch and opens the PR (or finds the open one).
    fn publish(&self, project: &ProjectConfig, dir: &Path, branch: &str, title: &str, body: &str) -> Result<Published>;
    /// Removes the worktree; the branch stays for the PR.
    fn remove(&self, project: &ProjectConfig, id: &str);
    /// `gh pr merge`, as the project's merge method says, or `--squash` when `squash` (a person's Merge into main).
    fn merge(&self, project: &ProjectConfig, pr: u64, delete_branch: bool, squash: bool) -> Result<()>;
    /// Closes the pull request and deletes its branch, with `gh pr close --delete-branch`.
    fn close(&self, project: &ProjectConfig, pr: u64) -> Result<()>;
    /// Rebases the draft's pushed branch onto the base branch in its worktree and force-pushes with lease. False
    /// when it conflicts.
    fn rebase(&self, project: &ProjectConfig, id: &str, branch: &str) -> Result<bool>;
    /// Force-pushes with lease the branch the drafter rebased in the draft's worktree.
    fn push(&self, project: &ProjectConfig, id: &str, branch: &str) -> Result<()>;
    /// Where the pull request stands on the code host (`gh pr view --json state`), for a plan a person merged or closed
    /// there while it waited for approval. A host that can't tell says so, and the plan stays as it is.
    fn pr_state(&self, _project: &ProjectConfig, _pr: u64) -> Result<crate::drafts::land::PrState> {
        anyhow::bail!("this host can't read a pull request's state")
    }
    /// Whether `branch` is gone from the code host (`git ls-remote`), for a plan waiting for approval with no pull
    /// request ever recorded (`driver::land::settle_branch_gone`). A host that can't tell says so, so nothing is
    /// discarded on a guess.
    fn branch_gone(&self, _project: &ProjectConfig, _branch: &str) -> Result<bool> {
        anyhow::bail!("this host can't tell whether a branch is gone")
    }
    /// Fetches the project's remote, so the merge is seen.
    fn fetch(&self, project: &ProjectConfig) -> Result<()>;
    /// The commit `origin/<default>` is at in the clone (no network), to see a fetch move it; none: only the timed look happens.
    fn main_head(&self, _project: &ProjectConfig) -> Option<String> {
        None
    }
    /// The files the draft changed, read in its worktree before it goes (for the kinds and paths of the items the plan adds).
    /// A host that can't read them says none.
    fn changed_files(&self, _project: &ProjectConfig, _dir: &Path) -> Result<Vec<crate::drafts::files::DraftFile>> {
        Ok(Vec::new())
    }
    /// Whether the draft's worktree changed no file against the base (TS `noFiles`); a host that can't tell says some changed.
    fn changed_nothing(&self, _project: &ProjectConfig, _dir: &Path) -> Result<bool> {
        Ok(false)
    }
    /// Asks the sort session (`ideas::sort_idea`, one read-only Haiku call) for a person's idea: its prompt in, its structured answer
    /// out, or the reason there is none (which sorts the idea later).
    fn sort_idea(
        &self,
        _project: &ProjectConfig,
        _prompt: String,
    ) -> BoxFuture<'static, Result<Value, crate::ideas::ask_error::AskError>> {
        Box::pin(async {
            Err(crate::ideas::ask_error::AskError::conflict(
                "this host can't sort ideas",
            ))
        })
    }
    /// Asks the Map's naming session (`map::label`, one read-only Haiku call): its prompt in, its structured answer out. A host that
    /// can't leaves the parts with their folder names.
    fn map_label(
        &self,
        _project: &ProjectConfig,
        _prompt: String,
    ) -> BoxFuture<'static, Result<Value, crate::ideas::ask_error::AskError>> {
        Box::pin(async {
            Err(crate::ideas::ask_error::AskError::conflict(
                "this host can't name the Map's parts",
            ))
        })
    }
}

/// The draft this project is drafting: only ids, never the draft itself.
pub(super) struct RunningDraft {
    pub id: String,
    /// Ends with whether the store refused the draft's first report as not held (409).
    task: JoinHandle<bool>,
}

const INTERRUPTED: &str = "You were interrupted; continue.";

/// What the resumed session is told: the person's answers, their send-back notes, a rebase request, or
/// that it was interrupted.
fn follow_up(d: &ClaimedDraft) -> String {
    if let Some(a) = &d.answer {
        format!(
            "The person answered your questions, in order:\n{}",
            a.answers.join("\n")
        )
    } else if let Some(n) = d.notes.as_deref().filter(|n| !is_blank(n)) {
        format!("The person sent the draft back with these notes:\n{n}")
    } else if let Some(r) = &d.rebase_reason {
        rebase_request(r)
    } else {
        INTERRUPTED.to_string()
    }
}

/// The follow-up that hands a conflicted branch back to the drafter.
pub(super) fn rebase_request(reason: &str) -> String {
    format!("Rebase the branch onto the base branch and resolve the conflicts, keeping both sides: {reason}")
}

impl ProjectLoop {
    /// Whether a draft is running here now; a finished one is forgotten.
    pub(super) fn drafting(&mut self) -> bool {
        self.drain_failures();
        if self.draft.as_ref().is_some_and(|d| d.task.is_finished())
            && let Some(done) = self.draft.take()
        {
            {
                match futures_util::FutureExt::now_or_never(done.task) {
                    Some(Ok(true)) => {
                        self.draft_backoff.refused(std::time::Instant::now());
                        self.cant_start(format!(
                            "the backlog store keeps refusing draft {} as not held ({} times); waiting before trying again",
                            done.id,
                            self.draft_backoff.count()
                        ));
                    }
                    Some(Ok(false)) => self.draft_backoff.clear(),
                    _ => {}
                }
            }
        }
        self.draft.is_some()
    }

    /// Understands the project's raw ideas (idea-plan-done.md section 8.3 rule 2): each is read and answered with `idea_split`, with no
    /// plan claimed first. It runs on every pass, a draft running or not and a slot free or not: the person's typed words must be
    /// replaced soon, and the read is a session of its own with no tools (at most 3 a pass, none twice within 10 minutes).
    pub(super) async fn understand_pass(&mut self, host: &std::sync::Arc<dyn DraftHost>, shared: &Shared<'_>) {
        if shared.stopping || signed_out(shared) {
            return;
        }
        let Some(repo) = self.repo else { return };
        let Ok(Some(token)) = shared.links.store_token().await else {
            return;
        };
        let ideas = Ideas {
            client: &self.client,
            repo_id: repo,
            token: Some(&token),
        };
        let project = self.project.clone();
        let host = host.clone();
        sort_raw(&ideas, &mut self.sort_tries, |prompt| host.sort_idea(&project, prompt)).await;
    }

    /// Claims and starts the next draft when none runs here and `slots` has room (a draft jumps the
    /// queue but counts toward `concurrency`). Never while paused or stopping: the caller doesn't ask.
    pub(super) async fn draft_pass(
        &mut self,
        slots: &mut u32,
        host: &std::sync::Arc<dyn DraftHost>,
        shared: &Shared<'_>,
        lanes: u32,
    ) {
        // A final report kept from before a start goes first: a draft that moved is not taken again meanwhile.
        if self.drafting() || *slots == 0 || shared.stopping || self.final_reports_owed() {
            return;
        }
        if self.draft_backoff.waiting(std::time::Instant::now()) {
            return;
        }
        let gate = StartGate::for_lanes(self, lanes, shared);
        let Some(engine) = gate.role_start(self, shared, Role::Drafter, true) else {
            return;
        };
        let Some(repo) = self.repo else { return };
        let token = match shared.links.store_token().await {
            Ok(Some(token)) => token,
            Ok(None) => return,
            Err(e) => return self.cant_start(format!("reading the backlog link: {e:#}")),
        };
        let mut agent = claim_agent(shared.links, &self.project);
        agent.week = self.week_use();
        let claim = match self.client.draft_claim_next(repo, Some(&token), &agent, &[]).await {
            Ok(Some(claim)) => claim,
            Ok(None) => return,
            Err(e) => return self.store_error("draft_claim_next", &e),
        };
        let resume = claim.draft.session_id.is_some();
        // A resume keeps the engine its session ran on: it waits while that one is out, whatever else may start.
        let engine = if resume { None } else { engine };
        if resume && gate.role_start(self, shared, Role::Drafter, false).is_none() {
            let released = self
                .client
                .draft_release(repo, Some(&token), &claim.draft.id, &claim.token);
            if let Err(e) = released.await {
                tracing::warn!("{}: couldn't let go of draft {}: {e}", self.id, claim.draft.id);
                self.store_failure("draft_release", &claim.draft.id, &e).await;
            }
            return;
        }
        *slots -= 1;
        let session_id = claim.draft.session_id.clone().unwrap_or_else(new_session_id);
        let ctx = Ctx {
            client: self.client.clone(),
            repo,
            token,
            lease: claim.token,
            failures: self.failures.clone(),
            kept: self.drafts_owed.clone(),
            held: self.held.clone(),
            checking: self.plan_checking.clone(),
            items: self.plan_items.clone(),
            project: self.project.clone(),
            usage: self.store.usage(),
            host: host.clone(),
            approve: Approve {
                commands: shared.links.item_commands.clone(),
                project: self.id.clone(),
                kick: shared.links.work.kick_handle(),
            },
            sessions: self.live.sessions().clone(),
            facts: crate::kept_facts::shared(self.store.dir()),
            engine,
            retried: claim.draft.other.get("retried").and_then(Value::as_bool) == Some(true),
            asked: self.draft_asked.clone(),
            runs: self.store.dir().to_path_buf(),
        };
        let id = claim.draft.id.clone();

        let sid = session_id.clone();
        tracing::info!("{}: drafting {id} (session {session_id})", self.id);
        let task = tokio::spawn(async move {
            match work(ctx, claim.draft, sid, resume).await {
                Ok(()) => false,
                Err(e) => {
                    tracing::warn!("a draft's report didn't reach the store: {e}");
                    matches!(e, BacklogError::BadAnswer { status: 409, .. })
                }
            }
        });
        self.draft = Some(RunningDraft { id, task });
    }
}

/// Where a plan that approves itself queues its Approve, as if a person had pressed it.
struct Approve {
    commands: crate::view::ItemCommands,
    project: String,
    /// The project loop's wake: the land step takes the Approve at once, not at the next beat.
    kick: std::sync::Arc<tokio::sync::Notify>,
}

/// Who this computer is to the store, for taking or claiming a draft.
pub(super) fn claim_agent(links: &super::Links, project: &ProjectConfig) -> ClaimNextAgent {
    ClaimNextAgent {
        machine: links.machine.clone(),
        environment: links.environment.clone(),
        base_branch: project.base_branch.clone(),
        tags: links.tags.get(),
        week: None,
    }
}

impl ProjectLoop {
    /// This computer's Claude week as the store takes it, from the project's last usage readings
    /// (backlog/06.6 section 6.6.5); `None` when there's no reading or the week has reset.
    pub(super) fn week_use(&self) -> Option<crate::backlog::week::WeekUse> {
        let readings = [self.store.usage(), self.store.week_usage()];
        crate::backlog::week::WeekUse::of(readings.iter().flatten(), crate::telemetry::now_secs())
    }
}

/// The wait between sends of a final report the store didn't take.
const FINAL_RETRY: std::time::Duration = super::draft_owed::RETRY;

struct Ctx {
    client: std::sync::Arc<Client>,
    repo: u64,
    token: String,
    lease: String,
    failures: crate::backlog::failures::Failures,
    kept: Kept,
    /// The lease on a plan that waits for a person: let go once it is reported, or kept for the Approve (`held_drafts.rs`).
    held: super::held_drafts::Held,
    /// Items a person checks first, by id, with why: written when a plan is reported, carried by the Items headers that add them.
    checking: crate::owed_file::OwedFile<String>,
    /// The items each plan adds, kept with it until the store holds them once it merges (`plan_items.rs`).
    items: super::plan_items::Kept,
    project: ProjectConfig,
    usage: Option<Value>,
    host: std::sync::Arc<dyn DraftHost>,
    /// The draft already went back to the queue once by itself.
    retried: bool,
    engine: Option<crate::engines::EngineId>,
    approve: Approve,
    sessions: crate::orchestrator::live::sessions::Sessions,
    /// What the drafter asked and a person answered, so a question asked again goes back with its answer (`asked.rs`).
    asked: asked::Kept,
    /// The project's own folder: the drafter's transcript is under `runs/<draft>/` (`live.rs`).
    runs: PathBuf,
    /// The facts this project keeps for the site: the plan's files, once it waits for approval.
    facts: crate::kept_facts::KeptFacts,
}

impl Ctx {
    /// [`Self::report`] of a plan ready for approval, with the facts the store decides from and its answer: whether the plan goes
    /// ahead . `None` when the store gave none, and the plan then waits for a person.
    async fn report_plan(&self, id: &str, report: DraftReport) -> Result<Option<PlanDecision>, BacklogError> {
        let sent = (self.client)
            .draft_report_decided(self.repo, Some(&self.token), id, &self.lease, &report)
            .await;
        if let Err(e) = &sent {
            self.failures.add("draft_report", id, e);
        }
        sent
    }

    async fn report(&self, id: &str, report: DraftReport) -> Result<(), BacklogError> {
        let sent = (self.client)
            .draft_report(self.repo, Some(&self.token), id, &self.lease, &report)
            .await;
        if let Err(e) = &sent {
            self.failures.add("draft_report", id, e);
        }
        sent
    }

    /// The `merged` report of a plan whose items were all queued as fixes: the work is done, so it is kept in the
    /// project's folder and sent again every [`FINAL_RETRY`] while the store can't be reached or answers 5xx, also
    /// after a restart, for up to a day (the owner's outage rule, 2026-11-16: "it should be able to finish what it's
    /// doing but it can't pick up the next thing till the store is back."). A refusal that names a code (the draft
    /// moved on) ends it (`draft_owed.rs`). The TS agent sends once.
    async fn report_final(&self, id: &str, report: DraftReport) -> Result<(), BacklogError> {
        let sender = Sender {
            client: &self.client,
            repo: self.repo,
            token: &self.token,
            failures: &self.failures,
            kept: &self.kept,
            wait: FINAL_RETRY,
        };
        sender.send(id, &self.lease, &report, None).await
    }

    /// A failed draft: a first failure goes back to the queue by itself, once (simple-flow.md section 6); one that
    /// failed on its retry waits for a person as `failed`.
    async fn failed(&self, id: &str, report: DraftReport) -> Result<(), BacklogError> {
        let report = DraftReport {
            summary: Some(reason_or(report.summary.as_deref().unwrap_or(""), NO_REASON)),
            ..report
        };
        let summary = report.summary.clone().unwrap_or_default();
        if self.retried {
            return self.needs_person(id, "failed", report).await;
        }
        self.report(
            id,
            DraftReport {
                status: Some("queued".into()),
                summary: Some(format!("{RETRY_PREFIX}{summary}")),
                retried: Some(true),
                ..Default::default()
            },
        )
        .await
    }

    /// A plan that named items (`itemId`/`itemIds`, or `items`) none of which checked out: no pull request ever opens
    /// for it, since its entries would only go nowhere (backlog.md section 5). Goes back to the queue by itself once,
    /// told `why`, the same as [`Self::failed`]; one that still names nothing usable is reported `needs_clarification`
    /// with `why`, for a person to fix the request or the specs it points at.
    async fn unusable_items(&self, id: &str, why: String) -> Result<(), BacklogError> {
        if self.retried {
            return self
                .needs_person(
                    id,
                    "needs_clarification",
                    DraftReport {
                        summary: Some(why.clone()),
                        questions: Some(crate::runs::questions_json(&[Question {
                            question: why.clone(),
                            ..Default::default()
                        }])),
                        question_context: Some(json!(question_context(&why))),
                        ..Default::default()
                    },
                )
                .await;
        }
        self.report(
            id,
            DraftReport {
                status: Some("queued".into()),
                summary: Some(format!("{RETRY_PREFIX}{why}")),
                retried: Some(true),
                ..Default::default()
            },
        )
        .await
    }

    /// An end that needs a person: waiting on them (`needs_person`) with the holder's exact state.
    async fn needs_person(&self, id: &str, detail: &str, report: DraftReport) -> Result<(), BacklogError> {
        self.report(
            id,
            DraftReport {
                status: Some("needs_person".into()),
                detail: Some(detail.into()),
                ..report
            },
        )
        .await
    }

    /// Lets go of the draft (`draft_release`) now that what it waits for a person on has reached the store: whichever computer
    /// the Approve, Discard or Plan-this press lands on takes it (`draft_take`), this one included.
    async fn let_go(&self, id: &str) {
        let (client, failures) = (&self.client, &self.failures);
        (self.held)
            .release(client, self.repo, &self.token, id, &self.lease, failures)
            .await;
    }

    /// [`Self::needs_person`] for a plan ready for approval, answering the store's decision on its facts.
    async fn plan_ready(&self, id: &str, report: DraftReport) -> Result<Option<PlanDecision>, BacklogError> {
        self.report_plan(
            id,
            DraftReport {
                status: Some("needs_person".into()),
                detail: Some("awaiting_approval".into()),
                ..report
            },
        )
        .await
    }
}

/// One draft from claim to report. An `Err` is a report the store didn't take (fail closed: the draft
/// stays leased to this computer, and nothing else is claimed until it ends).
async fn work(ctx: Ctx, draft: ClaimedDraft, session_id: String, resume: bool) -> Result<(), BacklogError> {
    let id = draft.id.clone();
    let branch = draft.branch.clone().unwrap_or_else(|| {
        let from = draft
            .titles
            .first()
            .or(draft.request.as_ref())
            .map_or("", String::as_str);
        branch_name(&id, &slug(from))
    });
    ctx.report(
        &id,
        DraftReport {
            status: Some("drafting".into()),
            session_id: Some(session_id.clone()),
            branch: Some(branch.clone()),
            ..Default::default()
        },
    )
    .await?;
    let failed = |why: String| DraftReport {
        summary: Some(error_reason(&why, "error")),
        ..Default::default()
    };
    let prepared = {
        let (host, project, id, branch) = (ctx.host.clone(), ctx.project.clone(), id.clone(), branch.clone());
        tokio::task::spawn_blocking(move || host.prepare(&project, &id, &branch)).await
    };
    let dir = match prepared {
        Ok(Ok(dir)) => dir,
        Ok(Err(e)) => return ctx.failed(&id, failed(format!("{e:#}"))).await,
        Err(e) => return ctx.failed(&id, failed(e.to_string())).await,
    };
    // The session now has the person's answers: the store clears them, and keeps them off the next claim.
    if let Some(answer) = &draft.answer {
        asked::answered(&ctx.asked, &id, &answer.answers);
        let taken = (ctx.client)
            .draft_answer_taken(ctx.repo, Some(&ctx.token), &id, &ctx.lease)
            .await;
        if let Err(e) = &taken {
            ctx.failures.add("draft_answer_taken", &id, e);
        }
        taken?;
    }
    // A fresh plan that revises an item is told about it. A store that can't be asked fails the plan: it never goes
    // ahead blind to its item (backlog.md section 8.1).
    let mut draft = draft;
    if !resume && let Some(item) = revises_of(&draft.other) {
        match ctx.client.item(ctx.repo, Some(&ctx.token), &item).await {
            Ok(found) => draft.revising = found.map(|f| revision_text(&f, &id)),
            Err(e) => {
                let why = format!("couldn't read item {item}, which this plan revises: {e}");
                return ctx.failed(&id, failed(why)).await;
            }
        }
    }
    // A fresh plan is shown the backlog's open items, to depend on and keep its ids apart from (backlog.md section 5). A store that
    // can't be asked fails the plan: it never plans blind to the items.
    if !resume {
        match ctx.client.list(ctx.repo, Some(&ctx.token)).await {
            Ok(items) => draft.open_items = Some(open_items_text(&items)).filter(|t| !t.is_empty()),
            Err(e) => {
                return ctx
                    .failed(&id, failed(format!("couldn't read the backlog's items: {e}")))
                    .await;
            }
        }
    }
    let job_session = session_id.clone();
    let job_for = |session_id: String, resume: bool, follow_up: String| DraftJob {
        project: ctx.project.clone(),
        follow_up,
        draft: draft.clone(),
        dir: dir.clone(),
        branch: branch.clone(),
        session_id,
        resume,
        usage: ctx.usage.clone(),
        engine: ctx.engine,
        sessions: ctx.sessions.clone(),
    };
    let details = live::Details {
        client: &ctx.client,
        repo: ctx.repo,
        token: &ctx.token,
        id: &id,
        lease: &ctx.lease,
        transcript: ctx.runs.join("runs").join(&id).join("drafter.jsonl"),
    };
    let first = live::watched(&details, ctx.host.run(job_for(session_id, resume, follow_up(&draft))));
    let result = match first.await {
        Ok(result) => result,
        // Cut by a restart or Quit: left as it is, to be claimed and resumed by its session id.
        Err(e) if e.downcast_ref::<Interrupted>().is_some() => return Ok(()),
        Err(e) => return ctx.failed(&id, failed(format!("{e:#}"))).await,
    };
    // A Cursor draft's chat id is the one the session reported, kept so a revision's `--resume` is that chat.
    if let Some(chat) = result.session_id.as_deref().filter(|c| *c != job_session) {
        ctx.report(
            &id,
            DraftReport {
                session_id: Some(chat.to_string()),
                ..Default::default()
            },
        )
        .await?;
    }
    // A question a person already answered goes back to the drafter with its answer, not to the person (`asked.rs`).
    let now_session = result.session_id.clone().unwrap_or_else(|| job_session.clone());
    let result = match asked::settle(&ctx, &id, result, &now_session, |s, f| {
        ctx.host.run(job_for(s, true, f))
    })
    .await
    {
        asked::Drafted::Done(result) => *result,
        asked::Drafted::Ended(end) => return end,
    };
    let sorted = sort_fixes(&result);
    // The questions with their options, as `draft_report` keeps them in the draft's details so the app shows buttons.
    let ask = |qs: &[Question]| -> Value {
        match qs {
            [] => crate::runs::questions_json(&[Question {
                question: result.summary.clone(),
                ..Default::default()
            }]),
            qs => crate::runs::questions_json(qs),
        }
    };
    let questions = match (&sorted.outcome, &result.status) {
        (Outcome::Ask(qs), _) => Some(ask(qs)),
        (_, DrafterStatus::NeedsClarification) => Some(ask(&result.questions)),
        _ => None,
    };
    match (questions, &result.status) {
        (Some(questions), _) => {
            ctx.needs_person(
                &id,
                "needs_clarification",
                DraftReport {
                    summary: Some(result.summary.clone()),
                    questions: Some(questions),
                    question_context: Some(json!(question_context(&result.summary))),
                    ..Default::default()
                },
            )
            .await?;
            Ok(())
        }
        (None, DrafterStatus::Failed) => {
            let why = reason_or(&result.summary, "The drafter stopped without giving a reason.");
            ctx.failed(&id, failed(why)).await
        }
        (None, _) => {
            let outcome = sorted.outcome;
            // A fix asked on a card reopens the card's item when it can, once (card-revisions.md section 3.7).
            let revises = revises_of(&draft.other);
            let mut reopened = false;
            // The ids of the fixes added as items of their own, which the final report names (06.5-spec-drafts.md).
            let mut queued: Vec<String> = Vec::new();
            for fix in &sorted.fix_items {
                if let (Some(item), false) = (&revises, reopened) {
                    let by = draft.other.get("requestedBy").and_then(Value::as_str);
                    match (ctx.client)
                        .reopen_for_fix(ctx.repo, Some(&ctx.token), item, &fix.remaining, by)
                        .await
                    {
                        Ok(true) => {
                            reopened = true;
                            continue;
                        }
                        Ok(false) => {}
                        // A store that can't be reached: the fix isn't added as an item of its own instead.
                        Err(e) if e.code().is_none() => return ctx.failed(&id, failed(format!("{e}"))).await,
                        Err(_) => {}
                    }
                }
                let item = FixItem::new(&fix.id, &fix.title, &fix.remaining);
                let item = FixItem {
                    spec_refs: fix.spec_refs.clone(),
                    ..item
                };
                if let Err(e) = ctx.client.add_fix(ctx.repo, Some(&ctx.token), &item).await
                    && e.code() != Some("conflict")
                {
                    return Err(e);
                }
                if !queued.contains(&fix.id) {
                    queued.push(fix.id.clone());
                }
            }
            if outcome == Outcome::QueuedFixes {
                ctx.host.remove(&ctx.project, &id);
                return ctx
                    .report_final(
                        &id,
                        DraftReport {
                            status: Some("merged".into()),
                            detail: Some("merged".into()),
                            summary: Some(result.summary.clone()),
                            item_ids: (!queued.is_empty()).then_some(queued),
                            ..Default::default()
                        },
                    )
                    .await;
            }
            // A plan that changed no file has no pull request to open: its items go straight to the backlog (TS `noFiles`).
            if let Some(ended) = no_files::straight_to_backlog(&ctx, &id, &draft, &dir, &result).await {
                return ended;
            }
            // What the claim didn't have yet, for an Approve that goes ahead on this lease.
            let drafted = ClaimedDraft {
                branch: Some(branch.clone()),
                session_id: Some(result.session_id.clone().unwrap_or(job_session)),
                ..draft
            };
            open_pr(&ctx, &id, &drafted, &dir, &branch, &result).await
        }
    }
}

/// Lists the draft's changed files for the site. Files git can't list are not kept (the site then asks a computer).
async fn keep_files(ctx: &Ctx, id: &str, dir: &Path) {
    let (dir, base) = (dir.to_path_buf(), ctx.project.base_branch.clone());
    match tokio::task::spawn_blocking(move || crate::drafts::files::draft_files(&dir, &base)).await {
        Ok(Ok(files)) => ctx.facts.keep_drafted_files(id, &files),
        Ok(Err(e)) => tracing::warn!("{id}: not keeping the plan's files for the site: {e:#}"),
        Err(e) => tracing::warn!("{id}: not keeping the plan's files for the site: {e}"),
    }
}

/// Pushes the branch, opens the PR and reports the draft as waiting for approval. A revision that
/// names no items keeps the earlier ones (`itemIds` left out).
async fn open_pr(
    ctx: &Ctx,
    id: &str,
    draft: &ClaimedDraft,
    dir: &Path,
    branch: &str,
    r: &DrafterResult,
) -> Result<(), BacklogError> {
    let revises = revises_of(&draft.other);
    // The items it adds, which the store gets once it merges (backlog.md section 5). No spec carries an `Items:` header any
    // more, so a checked item is the only way anything reaches the store, and the checked ids are the only ones ever
    // reported (`itemIds`). A plan that named items (`itemId`/`itemIds`, or `items`) of which none checked out would
    // otherwise show entries that silently never arrive (live, 2027-01-01: jamez667/roblox-2,
    // draft-a202b3f1-0758-4b61-b3e1-138936ae3d6b): no pull request opens for it.
    let checked = checked_items(&r.items, revises.as_deref(), true);
    if checked.is_empty() {
        let named = r.entry_ids(revises.as_deref());
        if !r.items.is_empty() || !named.is_empty() {
            let why = if r.items.is_empty() {
                format!("It named {} but returned no `items` for them.", named.join(", "))
            } else {
                format!(
                    "None of its items checked out: {}.",
                    item_problems(&r.items, revises.as_deref()).join("; ")
                )
            };
            return ctx.unusable_items(id, why).await;
        }
    }
    let title = r
        .change_title
        .clone()
        .filter(|t| !is_blank(t))
        .unwrap_or_else(|| format!("Spec: {}", r.title.clone().unwrap_or_else(|| id.to_string())));
    let body = r
        .change_body
        .clone()
        .filter(|b| !is_blank(b))
        .unwrap_or_else(|| r.summary.clone());
    let published = {
        let (host, project, dir, branch) = (
            ctx.host.clone(),
            ctx.project.clone(),
            dir.to_path_buf(),
            branch.to_string(),
        );
        let title = title.clone();
        tokio::task::spawn_blocking(move || host.publish(&project, &dir, &branch, &title, &body)).await
    };
    let published = match published {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            if no_files::changed_nothing(ctx, dir).await {
                return no_files::nothing_to_approve(ctx, id).await;
            }
            let why = format!(
                "The spec is committed but couldn't be published: {}",
                reason_or(&format!("{e:#}"), "no reason given")
            );
            return ctx
                .failed(
                    id,
                    DraftReport {
                        summary: Some(why),
                        ..Default::default()
                    },
                )
                .await;
        }
        Err(e) => {
            return ctx
                .failed(
                    id,
                    DraftReport {
                        summary: Some(e.to_string()),
                        ..Default::default()
                    },
                )
                .await;
        }
    };
    // Empty only for a revision that named nothing new, keeping the item's earlier entries (`itemIds` left out below).
    // `withMilestones` only enriches each item, never drops one.
    let planned = {
        let dir = dir.to_path_buf();
        tokio::task::spawn_blocking(move || with_milestones(checked, &dir))
            .await
            .unwrap_or_default()
    };
    let ids: Vec<String> = planned.iter().map(|i| i.id.clone()).collect();
    // A release note is no spec draft: it is reported with no facts and waits for a person.
    let release = draft.other.get("kind").and_then(Value::as_str) == Some("release");
    let seen = plan_files(ctx, draft, dir, r, &ids, &planned).await;
    // The plan's files go to the site as a fact while the worktree is still here (`keepDraftFiles` in `drafts.ts`).
    keep_files(ctx, id, dir).await;
    ctx.host.remove(&ctx.project, id);
    let titles = if r.pieces.is_empty() {
        vec![title]
    } else {
        r.pieces.iter().map(|p| p.title.clone()).collect()
    };
    // The item a revision changes may have a build line too, with its new size.
    let revised = revises.as_deref().map(|item| to_revision(r.revision.as_ref(), item));
    let mut shown = ids.clone();
    if let (Some(item), Some(Revised::Keeps { .. })) = (&revises, &revised) {
        shown.push(item.clone());
    }
    let checked = checked_breakdown(r.breakdown.as_ref(), &shown);
    let build_steps = checked.as_ref().map_or(0, |b| b.build.len());
    let breakdown = checked.as_ref().map(|b| {
        json!({
            "build": b.build.iter().map(|p| kinded(json!({"id": p.id, "line": p.line, "size": p.size}), &p.step_kind)).collect::<Vec<_>>(),
            "people": b.people.iter().map(|p| kinded(json!({"step": p.step, "who": p.who, "waitOn": p.wait_on}), &p.step_kind)).collect::<Vec<_>>(),
        })
    });
    // The facts the store works the tier, a drafting table and the decision out from: the breakdown's build steps (each with its item's
    // kind), its people steps, and the files the plan and its items list. This agent works out none of them.
    let facts = (!release).then(|| PlanFacts {
        risk: r.risk.as_deref().is_some_and(|t| !is_blank(t)),
        pieces: (checked.as_ref().into_iter().flat_map(|b| &b.build))
            .map(|p| FactPiece {
                size: p.size.clone(),
                kind: seen.kinds.get(&p.id).cloned(),
                checking: planned.iter().find(|i| i.id == p.id).and_then(|i| i.checking.clone()),
                step_kind: p.step_kind.clone(),
            })
            .collect(),
        people: (checked.as_ref().into_iter().flat_map(|b| &b.people))
            .map(|p| PeopleBlocks {
                blocks: !p.wait_on.is_empty(),
                step_kind: p.step_kind.clone(),
            })
            .collect(),
        paths: seen.paths.clone(),
        build: build_steps,
        title: seen.title,
        item_kinds: seen.item_kinds,
        preview: false,
        first: draft.pr_url.is_none(),
        touches: crate::drafts::model::plan_touches(&r.touches),
        requirement: r.requirement.clone(),
        reverses_locked_in: r.reverses_locked_in,
    });
    // The size budget the drafter proposed, checked against the envelope the store handed over; kept so the build's checks
    // measure against it (`budget::check`). A plan that builds no code and proposed none has none.
    let sizes: Vec<&str> = (checked.as_ref().into_iter().flat_map(|b| &b.build))
        .map(|p| p.size.as_str())
        .collect();
    let budget = (!release)
        .then(|| {
            crate::budget::model::propose(
                r.budget.as_ref(),
                &crate::budget::model::envelope_of(&draft.other),
                &sizes,
            )
        })
        .flatten();
    if let Some(b) = &budget {
        crate::budget::kept::put_budget(&ctx.runs, id, b);
    }
    // Listed before the report, so a restart after it can still let go, and its items before it too (`plan_items.rs`).
    ctx.held.keep(id, &ctx.lease);
    let asker = draft.other.get("requestedBy").and_then(Value::as_str);
    super::plan_items::keep(&ctx.items, id, planned.clone(), asker);
    let pr_url = published.url.clone();
    let remaining = match &revised {
        Some(Revised::Keeps { remaining }) => Some(remaining.clone()),
        _ => None,
    };
    let decided = ctx
        .plan_ready(
            id,
            DraftReport {
                titles: Some(titles.clone()),
                summary: Some(r.summary.clone()),
                pr_url: Some(published.url),
                item_ids: (!ids.is_empty()).then(|| ids.clone()),
                breakdown,
                metrics: Some(r.metrics.clone().unwrap_or_else(|| json!([]))),
                rollout: Some(r.rollout.clone().filter(Value::is_object).unwrap_or_else(|| json!({}))),
                system_impact: Some(
                    r.system_impact
                        .clone()
                        .filter(Value::is_array)
                        .unwrap_or_else(|| json!([])),
                ),
                plan: facts,
                budget: budget.as_ref().map(crate::budget::Budget::to_value),
                // Only on a plan that revises an item: what is left of it, or `null` for new work after all.
                revises: revised.as_ref().map(|r| match r {
                    Revised::Keeps { .. } => revises.clone(),
                    Revised::NewWork => None,
                }),
                revision: revised.map(|r| match r {
                    Revised::Keeps { remaining } => Some(Remaining { remaining }),
                    Revised::NewWork => None,
                }),
                ..Default::default()
            },
        )
        .await?;
    // The store's answer is the only word on what happens next: a plan it said nothing about (an older store, or no facts sent)
    // waits for a person.
    // An item the drafter gave no `checking` takes the tier's default: a person checks it first when the tier isn't routine (two-steps.md
    // section 29). The store's tier, or `needsyou` when it sent none. Kept in the project's folder for the Items headers that add it.
    if !release {
        let (tier, reasons) = decided.as_ref().map_or_else(
            || PlanDecision::default().tier_or_careful_owned(),
            PlanDecision::tier_or_careful_owned,
        );
        if planned.is_empty() {
            keep_checking(ctx, &ids, &tier, &reasons);
        } else {
            // An item the drafter gave no `checking` takes the tier's default, and the entry is kept with it.
            let derived = with_derived_checking(&planned, &tier, &reasons);
            super::plan_items::keep(&ctx.items, id, derived, asker);
        }
    }
    let Some(PlanDecision { approve, .. }) = decided else {
        ctx.let_go(id).await;
        return Ok(());
    };
    // A plan the store says goes ahead on the yes given when it was asked for: the same Approve a person's press queues, which
    // the land step carries out on its next pass (paused or not) by the project's workflow. It goes ahead on the lease held
    // now (the store refuses `draft_take` of a held draft); one that waits for a person is let go, as the TS agent does.
    if !approve {
        ctx.let_go(id).await;
    } else {
        ctx.held
            .approved(held_plan::held_plan(ctx, draft, &pr_url, &titles, &ids, remaining));
        let Approve {
            commands,
            project,
            kick,
        } = &ctx.approve;
        commands.push_draft(DraftCommand::Approve {
            project: project.clone(),
            draft: id.to_string(),
        });
        kick.notify_one();
    }
    Ok(())
}

/// What the store reads of a plan's files (`planFacts.ts`): its title, the kinds of the
/// items it adds (each, and altogether), and the files the plan changes and its items list. A worktree that can't be read says no
/// kinds and no paths, never a guess.
struct PlanSeen {
    title: String,
    item_kinds: Vec<String>,
    kinds: std::collections::BTreeMap<String, String>,
    paths: Vec<String>,
}

async fn plan_files(
    ctx: &Ctx,
    draft: &ClaimedDraft,
    dir: &Path,
    r: &DrafterResult,
    ids: &[String],
    planned: &[PlanItem],
) -> PlanSeen {
    let title = r
        .title
        .clone()
        .or_else(|| draft.titles.first().cloned())
        .unwrap_or_default();
    // What the drafter's own `items` say of the plan (backlog.md section 5): no spec header names them.
    let (mut kinds, all_kinds) = kinds_of(planned);
    let mut paths: Vec<String> = planned.iter().flat_map(|i| i.spec_refs.clone()).collect();
    let (host, project, dir) = (ctx.host.clone(), ctx.project.clone(), dir.to_path_buf());
    let Ok(Ok(files)) = tokio::task::spawn_blocking(move || host.changed_files(&project, &dir)).await else {
        return PlanSeen {
            title,
            item_kinds: all_kinds,
            kinds,
            paths,
        };
    };
    // An older plan's items are read from the Items headers of its changed specs, where no `items` came back.
    for (id, kind, refs) in plan_items(&files, ids) {
        paths.extend(refs);
        if let Some(kind) = kind {
            kinds.entry(id).or_insert(kind);
        }
    }
    paths.extend(files.iter().map(|f| f.path.clone()));
    let item_kinds = match planned.is_empty() {
        true => item_kinds(&files, ids).unwrap_or_default(),
        false => all_kinds,
    };
    PlanSeen {
        title,
        item_kinds,
        kinds,
        paths,
    }
}

/// Lists in the project's folder the items a plan adds that a person checks first (`checking: manual` with the tier's reasons, at most
/// 200 characters), for the Items headers that add them to carry; a `routine` plan leaves them to the project's `playtests` setting.
fn keep_checking(ctx: &Ctx, ids: &[String], tier: &str, reasons: &[String]) {
    if tier == "routine" {
        return;
    }
    let why = crate::text::truncate(&crate::text::squish(&reasons.join("; ")), 200);
    for id in ids {
        ctx.checking.put(id, why.clone());
    }
}

/// `entry` with its `stepKind` set when the drafter gave a known one.
fn kinded(mut entry: Value, kind: &Option<String>) -> Value {
    if let Some(k) = kind {
        entry["stepKind"] = json!(k);
    }
    entry
}

#[cfg(test)]
mod step_kind_tests {
    use super::*;

    #[test]
    fn kinded_adds_the_kind_only_when_there_is_one() {
        assert_eq!(
            kinded(json!({"id": "a"}), &Some("flag".into())),
            json!({"id": "a", "stepKind": "flag"})
        );
        assert_eq!(kinded(json!({"id": "a"}), &None), json!({"id": "a"}));
    }
}

/// The drafter's summary as the store keeps it in a draft's details: at most 8000 UTF-16 units (an emoji is two), as
/// the store counts (agent/06.2-implementer.md, "What a `questions` end sends").
fn question_context(summary: &str) -> String {
    crate::text::truncate_utf16(summary, 8000)
}

#[cfg(test)]
mod question_context_tests {
    use super::question_context;

    #[test]
    fn the_context_is_cut_in_utf16_units_as_the_store_counts_them() {
        let cut = question_context(&"😀".repeat(5000));
        assert_eq!(cut.encode_utf16().count(), 8000);
        assert_eq!(question_context("short"), "short");
    }
}
