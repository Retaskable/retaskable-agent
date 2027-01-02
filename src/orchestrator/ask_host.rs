//! The real [`AskHost`]: reads the store for the assistant's prompt (`facts_get`, the items and the drafts) and the
//! agent's run state, runs the assistant session through the project's chosen engine in its base checkout, read-only,
//! and turns the finished session into the intent row's result (`ask::code_answer::answer_from`). The session's
//! process tree registers with `process_tree`, so a restart or Quit cuts it.
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use futures_util::future::BoxFuture;

use super::driver::{AskHost, AskJob, AskStore};
use super::session::watch_for;
use crate::ask::code_answer::answer_from;
use crate::ask::model::{Action, parse_assistant_result};
use crate::ask::prompt::{AssistantInput, AudienceLine, StateDraft, StateItem, StateSummary};
use crate::ask::session::{Session, session_spec};
use crate::backlog::facts::QueuedDraft;
use crate::config::{CursorModels, EngineChoiceConfig};
use crate::engines::cursor::with_project;
use crate::engines::{Role, TranscriptSink, engine_for, engine_of, place, run_session, start_engine};
use crate::env::Env;
use crate::implementer::session::new_session_id;
use crate::intents::Outcome;
use crate::paths;
use crate::tiers::SONNET;

const TEMPLATE: &str = include_str!("../../prompts/assistant.md");

pub struct ClaudeAsks {
    data_dir: PathBuf,
    choice: EngineChoiceConfig,
    env: Env,
    cursor_models: CursorModels,
    /// The machine's `budget.dailyUsd`; 0 is no cap.
    daily_usd: f64,
}

impl ClaudeAsks {
    pub fn new(
        data_dir: PathBuf,
        choice: EngineChoiceConfig,
        env: Env,
        cursor_models: CursorModels,
        daily_usd: f64,
    ) -> Arc<Self> {
        Arc::new(Self {
            data_dir,
            choice,
            env,
            cursor_models,
            daily_usd,
        })
    }
}

fn status_word(status: crate::backlog::ItemStatus) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

impl ClaudeAsks {
    /// What the project's sessions cost today on this computer (the store keeps no spend).
    fn spent_today(&self, project: &str) -> f64 {
        crate::store::MachineStore::load(&self.data_dir).map_or(0.0, |m| m.spend_today(project))
    }
}

impl AskHost for ClaudeAsks {
    fn blocked(&self, store: &AskStore) -> BoxFuture<'static, Result<bool>> {
        let daily = self.daily_usd;
        let spent = self.spent_today(&store.project_id);
        Box::pin(async move { Ok(daily > 0.0 && spent >= daily) })
    }

    fn run(&self, job: AskJob) -> BoxFuture<'static, Outcome> {
        let (data_dir, choice, env, cursor_models, daily_usd) = (
            self.data_dir.clone(),
            self.choice.clone(),
            self.env.clone(),
            self.cursor_models.clone(),
            self.daily_usd,
        );
        Box::pin(async move {
            match ask(job, data_dir, choice, env, cursor_models, daily_usd).await {
                Ok(outcome) => outcome,
                // A store that can't be read leaves the row to fail: nothing is answered without it.
                Err(e) => Outcome::Failed(crate::text::clip(&format!("Couldn't read the project: {e:#}"), 280)),
            }
        })
    }
}

/// One code question from its store reads to the row's outcome. A session that can't start or run is a plain
/// reason the row fails with; an `Err` is the store not answering.
async fn ask(
    job: AskJob,
    data_dir: PathBuf,
    choice: EngineChoiceConfig,
    env: Env,
    cursor_models: CursorModels,
    daily_usd: f64,
) -> Result<Outcome> {
    let AskJob {
        project,
        id,
        question,
        images_block,
        store,
        lanes,
        runs,
        engine,
        sessions,
        website,
    } = job;
    let (client, repo, token) = (&store.client, store.repo, Some(store.token.as_str()));
    // Every read is the store's: one that fails leaves the ask waiting, nothing is answered without it.
    let audiences = client.audiences(repo, token).await?;
    let items = client.list(repo, token).await?;
    let drafts = client.drafts(repo, token).await?;
    let spent_today_usd =
        crate::store::MachineStore::load(&data_dir).map_or(0.0, |m| m.spend_today(&project.id_or_derived()));

    let audiences: Vec<AudienceLine> = (audiences.into_iter())
        .map(|a| AudienceLine {
            id: a.id,
            name: a.name,
            who: Some(a.who),
        })
        .collect();
    let about = website.as_ref().and_then(|w| w.about.clone());
    // A question asked on an item's page reads that item's details, so a request about it can see what is done.
    let details = match &about {
        Some((kind, item)) if kind == "item" => client.details_get(repo, token, item).await?,
        _ => None,
    };
    let state = StateSummary {
        about: about.as_ref().map(|(_, id)| id.clone()),
        items: (items.iter())
            .map(|i| {
                let run = runs.get(&i.id);
                StateItem {
                    id: i.id.clone(),
                    title: i.title.clone(),
                    state: run.map_or_else(|| status_word(i.status), |r| r.state.clone()),
                    backlog_status: status_word(i.status),
                    lane: run.and_then(|r| r.lane),
                    change_url: i.pr_url.clone(),
                    needs_person: run.and_then(|r| r.needs_human_reason.clone()),
                }
            })
            .collect(),
        lanes,
        drafts: (drafts.iter())
            .map(|d| StateDraft {
                id: d.id.clone(),
                title: d.titles.first().cloned().unwrap_or_default(),
                state: if d.pr_url.is_some() {
                    "awaiting approval"
                } else {
                    "being written"
                }
                .into(),
            })
            .collect(),
        status: "running".into(),
        spent_today_usd,
        daily_usd,
    };
    let question = match (&about, details) {
        (Some((_, item)), Some(d)) => format!(
            "{question}\n\nItem {item}'s details as the board holds them:\n{}",
            crate::text::clip(
                &serde_json::to_string_pretty(&d.details).unwrap_or_default(),
                DETAILS_MAX
            )
        ),
        _ => question,
    };
    let question = if images_block.is_empty() {
        question
    } else {
        format!("{question}\n\n{images_block}")
    };
    let sorry = |e: anyhow::Error| Ok(Outcome::Failed(crate::text::clip(&format!("{e:#}"), 280)));
    let chosen = start_engine(
        engine,
        engine_for(&choice, project.engines.as_ref(), Role::Assistant, None),
    );
    let placed = match place(chosen, Role::Assistant, &env, &cursor_models) {
        Ok(placed) => placed,
        Err(why) => return Ok(Outcome::Failed(crate::text::clip(&why, 280))),
    };
    let repo_path = PathBuf::from(&project.repo_path);
    let spec = match session_spec(&Session {
        template: TEMPLATE,
        input: AssistantInput {
            project_type: project.project_type,
            base_branch: &project.base_branch,
            github_repo: &project.github_repo,
            pr: "PR",
            change: "pull request",
            state: &state,
            audiences: &audiences,
            asks: &[],
            reply_to: None,
            question: &question,
            website: website.is_some(),
        },
        engine: chosen,
        tier: SONNET,
        budget: &project.budget,
        cwd: &repo_path,
        cursor: placed.cursor.clone().map(|c| with_project(&project, c)),
    }) {
        Ok(spec) => spec,
        Err(e) => return sorry(e),
    };
    let project_id = project.id_or_derived();
    let sink = TranscriptSink {
        path: paths::run_dir(&data_dir, &project_id, &id).join("assistant.jsonl"),
        lane: None,
        append: false,
        said: None,
    };
    let engine = match engine_of(spec.engine) {
        Ok(engine) => engine,
        Err(e) => return sorry(e),
    };
    let quiet = watch_for(&project, spec.engine.unwrap_or_default());
    let listed = sessions.register_spec(&project_id, &id, None, Role::Assistant, &spec);
    let r = listed
        .scope(run_session(
            engine.as_ref(),
            &placed.bin,
            &spec,
            &new_session_id(),
            Some(&sink),
            quiet,
        ))
        .await;
    let r = match r {
        Ok(r) => r,
        Err(e) => return sorry(e),
    };
    if r.subtype == "interrupted" {
        // Cut by a restart: no word to the store, which opens the row again once the claim is stale.
        return Ok(Outcome::Abandoned);
    }
    let result = match answer_from(&r, project.budget.ask_usd) {
        Ok(result) => result,
        Err(why) => return Ok(Outcome::Failed(why)),
    };
    let Some(website) = website else {
        return Ok(Outcome::Done(result));
    };
    // A website question's request is acted on: each `draft_spec` is queued as the asker's draft. Other actions are
    // the website's own buttons and are left to them.
    for mut draft in drafts_of(&r, &id, website.by.as_deref()) {
        // A revision only of an item the store knows, as `perform` keeps it.
        draft.revises = draft.revises.filter(|r| items.iter().any(|i| i.id == *r));
        if let Err(e) = client.draft_queue(repo, token, &draft).await {
            return Ok(Outcome::Failed(crate::text::clip(
                &format!("Couldn't start writing that up: {e}"),
                280,
            )));
        }
    }
    Ok(Outcome::Done(result))
}

/// The most characters of the item's details the website question's prompt carries.
const DETAILS_MAX: usize = 6000;

/// The drafts a finished website question's `draft_spec` actions ask for, as the asker's (06.6).
fn drafts_of(r: &crate::engines::SessionResult, ask_id: &str, by: Option<&str>) -> Vec<QueuedDraft> {
    let actions = (r.structured.as_ref())
        .and_then(parse_assistant_result)
        .map(|a| a.actions)
        .unwrap_or_default();
    (actions.into_iter())
        .filter_map(|a| match a {
            Action::DraftSpec {
                request,
                titles,
                themes,
                audience,
                revises,
            } => Some(QueuedDraft {
                request,
                titles,
                themes,
                audience,
                revises,
                ask_id: Some(ask_id.to_string()),
                requested_by: by.map(str::to_string),
                ..QueuedDraft::default()
            }),
            _ => None,
        })
        .collect()
}
