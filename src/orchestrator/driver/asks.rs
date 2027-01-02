//! The ask step of a project's loop (docs/specs/agent/06.6-ask-claude.md, "Code questions"): the `ask` intent rows
//! that are code questions, pulled from the store by the intent puller (`intents/mod.rs`) and answered here, one
//! `AskHost` session each. A question has a person waiting, so it doesn't queue behind `concurrency` but counts toward
//! it while it runs. It isn't taken while this computer or the project is paused, over the daily budget, at the
//! engine's usage limit, signed out or while the agent is stopping: the row stays open and is taken once that passes
//! (the store times it out after 5 minutes unclaimed). A store that can't be reached takes nothing: nothing is
//! answered locally.
use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;

use super::Shared;
use super::project::ProjectLoop;
use super::start_gate::StartGate;
use crate::ask::code_answer::{question_of, website_question};
use crate::ask::pictures;
use crate::ask::prompt::StateLane;
use crate::backlog::Client;
use crate::backlog::intents::IntentRow;
use crate::config::ProjectConfig;
use crate::engines::{Role, engine_for, program_of};
use crate::intents::{Handler, IntentStore, Outcome, Puller, StoreLink};
use crate::lane_pool::{Holder, LanePool};
use crate::store::RunRecord;

/// The store as the ask reads it.
#[derive(Clone)]
pub struct AskStore {
    pub client: Arc<Client>,
    pub repo: u64,
    /// The project's id, for what it has spent on this computer today.
    pub project_id: String,
    pub token: String,
    /// Where a failed write is kept for the loop to log.
    pub failures: crate::backlog::failures::Failures,
}

/// What an assistant session needs besides the store: the agent's own run state, for the prompt.
pub struct AskJob {
    pub project: ProjectConfig,
    /// The intent row's id.
    pub id: String,
    pub question: String,
    /// The "Attached images" block made from the row's pictures, empty when there are none.
    pub images_block: String,
    pub store: AskStore,
    /// The lanes this project holds.
    pub lanes: Vec<StateLane>,
    /// The runs this computer holds, by item id.
    pub runs: BTreeMap<String, RunRecord>,
    /// The engine to start on when it isn't the assistant's chosen one.
    pub engine: Option<crate::engines::EngineId>,
    /// The sessions running now: this one is listed while it runs.
    pub sessions: crate::orchestrator::live::sessions::Sessions,
    /// A website chat question's own parts (06.6); `None` for a code question.
    pub website: Option<WebsiteAsk>,
}

/// What a website chat row says besides its question: a request in it is acted on with a `draft_spec`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WebsiteAsk {
    /// The page it was asked on: `args.about`'s `kind` (`item`, `draft`) and `id`.
    pub about: Option<(String, String)>,
    /// Who asked (the row's `issuedBy`), for the draft's `requestedBy`.
    pub by: Option<String>,
}

impl WebsiteAsk {
    fn of(row: &IntentRow) -> Self {
        let about = row.args.get("about").and_then(|a| {
            let text = |k: &str| a.get(k).and_then(serde_json::Value::as_str).filter(|s| !s.is_empty());
            Some((text("kind")?.to_string(), text("id")?.to_string()))
        });
        let by = (row.issued_by.as_deref())
            .filter(|b| !b.is_empty() && *b != "system")
            .map(str::to_string);
        Self { about, by }
    }
}

/// The parts of an ask that touch the store, the machine and the engine. Faked in tests.
pub trait AskHost: Send + Sync {
    /// Whether the store says new asks must wait: the project is paused, or today's spend is over the daily budget.
    /// An `Err` is the store not answering.
    fn blocked(&self, store: &AskStore) -> BoxFuture<'static, Result<bool>>;
    /// Reads the store for the prompt and runs the assistant session in the base checkout, read-only. `Done` carries
    /// the row's `{ answer }`; a session that fails is `Failed` with its plain reason; one cut by a restart is
    /// `Abandoned`.
    fn run(&self, job: AskJob) -> BoxFuture<'static, Outcome>;
}

/// What the ask handler knows when the puller takes a row.
pub(super) struct AskCx {
    project: ProjectConfig,
    store: AskStore,
    lanes: Vec<StateLane>,
    runs: BTreeMap<String, RunRecord>,
    engine: Option<crate::engines::EngineId>,
    sessions: crate::orchestrator::live::sessions::Sessions,
    /// The project's hub connection, where a website question's answer goes.
    hub: Option<Arc<crate::connector::bug_link::BugLink>>,
}

/// The `ask` kind: a code question or a website chat question, answered by a read-only session with the pictures it
/// came with.
struct AskHandler {
    host: Arc<dyn AskHost>,
    /// Where pictures are saved.
    pictures: std::path::PathBuf,
}

impl Handler<AskCx> for AskHandler {
    fn kind(&self) -> &'static str {
        "ask"
    }

    fn takes(&self, row: &IntentRow) -> bool {
        question_of(&row.kind, &row.args).is_some() || website_question(&row.kind, &row.args).is_some()
    }

    fn run(&self, row: IntentRow, cx: &AskCx) -> BoxFuture<'static, Outcome> {
        let host = self.host.clone();
        let dir = self.pictures.clone();
        let job = AskJob {
            project: cx.project.clone(),
            id: row.id.clone(),
            question: (question_of(&row.kind, &row.args).or_else(|| website_question(&row.kind, &row.args)))
                .unwrap_or_default()
                .to_string(),
            images_block: String::new(),
            store: cx.store.clone(),
            lanes: cx.lanes.clone(),
            runs: cx.runs.clone(),
            engine: cx.engine,
            sessions: cx.sessions.clone(),
            website: question_of(&row.kind, &row.args)
                .is_none()
                .then(|| WebsiteAsk::of(&row)),
        };
        let website = job.website.is_some();
        let hub = cx.hub.clone();
        async move {
            // A website question is answered into the asker's chat. The hub's connection cycles for a fresh token
            // every so often and reconnects at once (connector/session.rs), so a "thinking" report that misses it
            // is retried briefly before the row gives up on it: only a restart genuinely under way abandons the
            // row quietly for the store to reopen; any other reason fails it in words, so a row already marked
            // running is never left claimed with nothing ever said about it (docs/specs/agent/06.6-ask-claude.md,
            // "A website question's hub gap").
            let chat = website.then(|| ChatReply::new(&row));
            if let Some(chat) = &chat {
                let mut sent = false;
                for attempt in 0..THINKING_RETRIES {
                    if hub
                        .as_ref()
                        .is_some_and(|hub| hub.send_raw(chat.report("thinking", None)))
                    {
                        sent = true;
                        break;
                    }
                    if attempt + 1 < THINKING_RETRIES {
                        tokio::time::sleep(THINKING_RETRY_WAIT).await;
                    }
                }
                if !sent {
                    if crate::process_tree::stopping() || crate::runs::winding_down() {
                        return Outcome::Abandoned;
                    }
                    let why = format!(
                        "{}: this computer's connection to retaskable.com was down too long to say it was thinking about this question",
                        row.id
                    );
                    tracing::warn!("{why}");
                    return Outcome::Failed(why);
                }
            }
            let ids = pictures::ids_of(&row.args);
            let store = &job.store;
            let saved = match pictures::fetch(&store.client, store.repo, Some(&store.token), &ids, &dir).await {
                Ok(saved) => saved,
                Err(why) => return reply(chat, hub.as_deref(), Outcome::Failed(why)),
            };
            // `saved` lives until the session is done: the pictures are removed after the run.
            let outcome = host
                .run(AskJob {
                    images_block: saved.block(),
                    ..job
                })
                .await;
            drop(saved);
            reply(chat, hub.as_deref(), outcome)
        }
        .boxed()
    }
}

/// A website question's ask as the hub's `chat_report` takes it (shared/storeAsks.ts `ASK`).
struct ChatReply {
    ask: serde_json::Value,
}

impl ChatReply {
    fn new(row: &IntentRow) -> Self {
        let args = &row.args;
        let mut ask = serde_json::json!({
            "id": row.id,
            "question": crate::text::truncate_utf16(website_question(&row.kind, args).unwrap_or_default(), crate::connector::bug_link::QUESTION_MAX),
            "outcomes": [],
            "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        });
        let o = ask.as_object_mut().expect("an object");
        if let Some(by) = row.issued_by.as_deref().filter(|b| !b.is_empty() && *b != "system") {
            o.insert("by".into(), by.into());
        }
        for key in ["about", "audience", "pictures"] {
            if let Some(v) = args.get(key) {
                o.insert(key.into(), v.clone());
            }
        }
        Self { ask }
    }

    fn report(&self, state: &str, answer: Option<&str>) -> serde_json::Value {
        let mut ask = self.ask.clone();
        ask["state"] = state.into();
        if let Some(answer) = answer {
            ask["answer"] = crate::text::truncate_utf16(answer, crate::connector::bug_link::ANSWER_MAX).into();
        }
        serde_json::json!({ "type": "chat_report", "ask": ask })
    }
}

/// Puts a website question's outcome in the asker's chat and finishes its row `{ messageId }`; a code question's
/// outcome is the row's as it is.
fn reply(chat: Option<ChatReply>, hub: Option<&crate::connector::bug_link::BugLink>, outcome: Outcome) -> Outcome {
    let (Some(chat), Some(hub)) = (chat, hub) else {
        return outcome;
    };
    match outcome {
        Outcome::Done(result) => {
            let answer = result
                .get("answer")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if !hub.send_raw(chat.report("done", Some(answer))) {
                return Outcome::Failed("The answer couldn't reach retaskable.com.".into());
            }
            Outcome::Done(serde_json::json!({ "messageId": chat.ask["id"] }))
        }
        Outcome::Failed(why) | Outcome::Refused(why) => {
            hub.send_raw(chat.report("failed", Some(&why)));
            Outcome::Failed(why)
        }
        Outcome::Abandoned => Outcome::Abandoned,
    }
}

/// How often the store is asked for new questions (docs/specs/intent-rows.md section 3.3).
const POLL_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// How many times a website question's "thinking" report is tried before its row is given up on, and how long it
/// waits between tries: long enough to ride out the hub's routine reconnect (connector/session.rs's token refresh
/// reconnects at once), short enough that a genuinely down hub still fails the row quickly
/// (docs/specs/agent/06.6-ask-claude.md, "A website question's hub gap").
const THINKING_RETRIES: u32 = 40;
const THINKING_RETRY_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// A project's asks: the puller, built the first time a pass has a host.
pub(super) struct Asks {
    puller: Option<Puller<AskCx>>,
    polled: Option<std::time::Instant>,
    /// How long after one look at the store the next may be.
    pub(super) poll_every: std::time::Duration,
    /// Where the pictures a question carries are saved.
    pub(super) pictures: std::path::PathBuf,
    /// The reason asks are on hold, last logged; `None` once they aren't. Kept so the log says it once on each
    /// change, not every pass (docs/specs/agent/06.6-ask-claude.md, "Why this pass takes no question").
    held: Option<String>,
}

impl Default for Asks {
    fn default() -> Self {
        Self {
            puller: None,
            polled: None,
            poll_every: POLL_EVERY,
            pictures: pictures::folder(),
            held: None,
        }
    }
}

impl ProjectLoop {
    /// How many asks are running here now; finished ones are forgotten.
    pub(super) fn asking(&mut self) -> u32 {
        self.drain_failures();
        self.asks.puller.as_mut().map_or(0, crate::intents::Puller::active)
    }

    /// Takes the code questions the store lists for this project and starts each one that may run. Every path that
    /// takes no question without reading the store logs why, once on each change, so a question left unclaimed
    /// never hides silently (docs/specs/agent/06.6-ask-claude.md, "Why this pass takes no question").
    pub(super) async fn ask_pass(
        &mut self,
        paused: bool,
        pool: &LanePool,
        slots: &mut u32,
        host: &Arc<dyn AskHost>,
        shared: &Shared<'_>,
    ) {
        if shared.stopping {
            return self.hold_asks(Some("the agent is stopping".to_string()));
        }
        let Some(repo) = self.repo else {
            return self.hold_asks(Some("the project's repo id isn't known yet".to_string()));
        };
        let token = match shared.links.store_token().await {
            Ok(Some(token)) => token,
            Ok(None) => return self.hold_asks(Some("this computer isn't linked to the backlog yet".to_string())),
            Err(e) => {
                let why = format!("reading the backlog link: {e:#}");
                self.hold_asks(Some(why.clone()));
                return self.cant_start(why);
            }
        };
        let failures = self.failures.clone();
        let store = AskStore {
            client: self.client.clone(),
            repo,
            project_id: self.id.clone(),
            token: token.clone(),
            failures: failures.clone(),
        };
        let gate = StartGate::for_lanes(self, pool.rules().lanes, shared);
        let (hold, start_on, why) = match gate.role_start(self, shared, Role::Assistant, true) {
            Some(engine) if paused => (true, engine, "paused".to_string()),
            Some(engine) => (false, engine, String::new()),
            None => {
                let chosen = program_of(engine_for(
                    &shared.links.engine_choice,
                    self.project.engines.as_ref(),
                    Role::Assistant,
                    None,
                ));
                let why = gate
                    .why_out(chosen)
                    .unwrap_or_else(|| format!("{chosen:?} can't start right now"));
                (true, None, why)
            }
        };
        if hold {
            return self.hold_asks(Some(why));
        }
        if self.asks.polled.is_some_and(|at| at.elapsed() < self.asks.poll_every) {
            return;
        }
        self.asks.polled = Some(std::time::Instant::now());
        match host.blocked(&store).await {
            Ok(false) => {}
            Ok(true) => return self.hold_asks(Some("over today's budget".to_string())),
            Err(e) => return tracing::warn!("{}: the ask gate couldn't read the store: {e:#}", self.id),
        }
        self.hold_asks(None);
        let link: Arc<dyn IntentStore> = Arc::new(StoreLink {
            client: self.client.clone(),
            repo,
            token,
            machine: shared.links.machine.clone(),
            failures,
        });
        let cx = AskCx {
            project: self.project.clone(),
            store,
            lanes: self.ask_lanes(pool),
            runs: self.records.clone(),
            engine: start_on,
            sessions: self.live.sessions().clone(),
            hub: shared.links.bugs.get(&self.id).cloned(),
        };
        let puller = self.asks.puller.get_or_insert_with(|| {
            Puller::default()
                .keeping(self.store.dir())
                .register(Arc::new(AskHandler {
                    host: host.clone(),
                    pictures: self.asks.pictures.clone(),
                }))
        });
        let started = puller.pass(&link, || cx).await;
        *slots = slots.saturating_sub(started);
        if started > 0 {
            tracing::info!("{}: answering {started} question(s)", self.id);
        }
    }

    /// The reason the last pass held asks back, for tests (`None` once they aren't held).
    #[cfg(test)]
    pub(super) fn ask_hold(&self) -> Option<&str> {
        self.asks.held.as_deref()
    }

    /// Logs `reason` once, the first pass it holds asks back for it (and once more when they resume, `None`):
    /// a silent hold otherwise looks exactly like no questions waiting (docs/specs/agent/06.6-ask-claude.md,
    /// "Why this pass takes no question").
    fn hold_asks(&mut self, reason: Option<String>) {
        if self.asks.held == reason {
            return;
        }
        match &reason {
            Some(why) => tracing::info!("{}: asks on hold: {why}", self.id),
            None => tracing::info!("{}: asks resumed", self.id),
        }
        self.asks.held = reason;
    }

    fn ask_lanes(&self, pool: &LanePool) -> Vec<StateLane> {
        (1..=pool.rules().lanes)
            .filter_map(|lane| match pool.holder(lane)? {
                Holder::Item { project, item } | Holder::Play { project, item } if *project == self.id => {
                    Some(StateLane {
                        lane,
                        item_id: Some(item.clone()),
                        running: self.records.get(item).is_some_and(|r| r.state == "implementing"),
                    })
                }
                _ => None,
            })
            .collect()
    }
}
