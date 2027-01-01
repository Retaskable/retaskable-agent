//! The agent's side of the shared backlog store (docs/specs/agent/02-principles.md: "The store is
//! the source of truth... When the store can't be reached it stops and waits: it fails closed, and
//! never falls back to a local list."): `list`, `claim_next`, `drafts`, the after-merge try-out
//! queue (`tryouts_list`, `tryout_add`, `tryout_result`, `reopen`,
//! docs/specs/agent/06.4-playtests.md) and a named project-wide lock (`chore_lock`), each read over
//! `POST <store>/v1/repos/<repo id>/ops`
//! (Retaskable.com's docs/specs/backlog.md sections 3.1 and 6.2, and backlog/06.6-handing-out-work.md
//! for `claim_next`), and `auto_link`, this machine's own link to the store
//! (docs/specs/installers/04-every-agent-on-the-shared-backlog-shared.md). A repo's numeric GitHub
//! id, and wiring a linked access token in, come from elsewhere (not ported here yet); every way an
//! operation can fail — no address, no network, a refused or unreadable answer — comes back as a
//! `BacklogError` and never as a guessed or empty answer, so a caller can't mistake "couldn't ask"
//! for "nothing to do".
pub mod access;
pub mod audiences;
pub mod budget;
pub mod ci_result;
pub mod complete;
pub mod decisions;
pub mod deploy;
pub mod draft_details;
pub mod drafts;
pub mod drive;
pub mod expert;
pub mod facts;
pub mod failures;
pub mod intents;
pub mod merge;
pub mod plan_items;
pub mod pool;
pub mod progress;
mod read_cache;
pub mod reports;
pub mod revise;
pub mod runs;
pub mod send_back;
pub mod served;
pub mod settings;
pub mod shown;
#[cfg(test)]
pub mod store_contract;
#[cfg(test)]
pub mod store_fixtures;
pub mod take_over;
mod too_many;
pub mod tryout_taken;
pub mod week;

use crate::env::Env;
use crate::text::{non_blank, trim_url};
pub use send_back::SendBack;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::link::{self, DeviceCode, TokenStore};

/// Every environment and agent uses the one production store (backlog.md section 3.1): no per-project
/// override, only this default and `RETASKABLE_BACKLOG_URL`.
pub const DEFAULT_URL: &str = "https://backlog.retaskable.com";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// `BacklogStore.unlinkedOnSite()`: set when a store call made with this machine's own token answers
/// `invalid_grant` (the site unlinked it). Held in memory only and never saved, so a restart links again.
static UNLINKED_ON_SITE: AtomicBool = AtomicBool::new(false);

/// Whether the store has answered `invalid_grant` since the last link (or since this process started).
pub fn unlinked_on_site() -> bool {
    UNLINKED_ON_SITE.load(Ordering::SeqCst)
}

/// A link is approved or asked for by the person: forget any `invalid_grant`.
pub fn clear_unlinked_on_site() {
    UNLINKED_ON_SITE.store(false, Ordering::SeqCst);
}

/// The store this agent reads: `RETASKABLE_BACKLOG_URL`, else the default. No trailing slash.
pub fn url(env: &Env) -> String {
    let raw = env.get("RETASKABLE_BACKLOG_URL");
    let raw = non_blank(raw.as_deref().unwrap_or_default()).unwrap_or(DEFAULT_URL);
    trim_url(raw).to_string()
}

/// Every agent on the shared backlog (installers/04-every-agent-on-the-shared-backlog-shared.md): starts the
/// store's device flow by itself, the same way `link::Link` links this machine to a cloud, only when its URL
/// is good and this machine holds no link to it yet. Called once at this agent's start when it already holds
/// a retaskable.com link, and once right after a retaskable.com link is approved — never on a timer, so a
/// failed or expired code waits for the next start rather than looping. `Ok(None)` when there was nothing to
/// start (already linked, or a bad URL); the agent id once approved.
pub async fn auto_link(
    store: Arc<dyn TokenStore>,
    http: reqwest::Client,
    env: &Env,
    version: &str,
    on_code: impl FnOnce(&DeviceCode),
) -> Result<Option<u64>> {
    let backlog_url = url(env);
    if let Err(e) = link::valid_http_url(&backlog_url, "backlog store") {
        tracing::warn!("backlog store URL isn't valid: {e:#}");
        return Ok(None);
    }
    if matches!(store.get(&backlog_url), Ok(Some(_))) {
        return Ok(None); // already linked
    }
    if unlinked_on_site() {
        return Ok(None); // the site unlinked this machine: wait for the person's `retaskable link backlog`
    }
    let flow = link::Link {
        http,
        store: store.as_ref(),
        machine: link::machine_info(env, version),
        target: link::BACKLOG_TARGET,
        second: Duration::from_secs(1),
    };
    let id = flow.run(&backlog_url, on_code).await?;
    clear_unlinked_on_site();
    Ok(Some(id))
}

/// backlog/06.1-an-item.md: an item's status in the store.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    Held,
    #[default]
    Todo,
    Claimed,
    Building,
    InReview,
    Merging,
    NeedsPerson,
    OnBranch,
    OnMain,
    InProduction,
    Skipped,
}

/// One item as `list` answers it (backlog/06.1-an-item.md, backlog/06.2-operations.md): only the
/// fields this agent needs to say what work there is and in what order. Other fields the store sends
/// (`claimedBy`, `history`, `lease`, ...) are read by later pieces, not dropped by this one — `Item`
/// just doesn't model them yet, and serde leaves unknown fields alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    /// The issue the plan that added it came from (`{ provider, key, url }`), so each slice's pull request links it.
    #[serde(default)]
    pub issue: Option<Value>,
    pub id: String,
    pub title: String,
    pub status: ItemStatus,
    pub rank: u32,
    #[serde(default)]
    pub do_next: bool,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub spec_refs: Vec<String>,
    #[serde(default)]
    pub slice: u32,
    #[serde(default)]
    pub remaining: Option<String>,
    #[serde(default)]
    pub pr_url: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    /// The holder's own word for what the item is doing (`report { detail }`); `expert_shipped` marks an expert
    /// session's change, open and going on as any item's (`expert::SHIPPED`).
    #[serde(default)]
    pub detail: Option<String>,
    /// The computer holding the item's lease (`{ agentId, machine, environment, .. }`); `None` while no lease is held.
    #[serde(default)]
    pub claimed_by: Option<Value>,
    /// Whether a lease is held (`{ expiresAt }`; the token stays with the store); `None` or null while none is.
    #[serde(default)]
    pub lease: Option<Value>,
    #[serde(default)]
    pub milestone: Option<String>,
    /// The spec draft that added the item (`draft-…`), when one did.
    #[serde(default)]
    pub draft_id: Option<String>,
    /// The item's size (`S`, `M`, `L`, `XL`) when the store sends one; `L` and `XL` keep `opus` (`implementer_model`).
    #[serde(default)]
    pub size: Option<String>,
    /// The tier the store names for the session this claim starts (`opus` or `sonnet`,
    /// agent/07.1-model-tiers.md); set from the `claim_next` answer's `tier`, `None` when it sent none.
    #[serde(default)]
    pub tier: Option<String>,
    /// While a try-out's problem reopened it (`reopen`); missing or null once the fix merges.
    #[serde(default)]
    pub reopened: Option<Reopened>,
    /// On a `fix_main` item: the base commit it was queued for.
    #[serde(default)]
    pub red_sha: Option<String>,
    /// On a `fix_main` item that ended without a merge: the commit fixing found nothing to fix.
    #[serde(default)]
    pub no_fix_sha: Option<String>,
    /// The commit the item's change merged as (`merge_commit`); the rollout report matches it against git.
    #[serde(default)]
    pub merge_commit: Option<String>,
    /// An item worked in pieces (pieces.md): each piece as `list` answers it, of which only its branch is read.
    #[serde(default)]
    pub pieces: Vec<ItemPiece>,
    /// A person's answer or try-out verdict kept on the item from the site (`item_answer`, `item_tryout`), for the computer
    /// that holds it to apply; the store clears it when a computer claims the item. `None` or null otherwise.
    #[serde(default)]
    pub decision: Option<ItemDecision>,
    /// A person's Start again or Carry on kept on an item that needs help (`item_send_back`); cleared when a computer claims it.
    #[serde(default)]
    pub send_back: Option<SendBack>,
}

/// An item's `decision` (shared/backlogTypes.ts's `ItemDecision`), trimmed to what applying an answer reads: `kind` is
/// `answer` or `tryout`; the answers (one per question) and the ids of the pictures that go with the last one. A try-out
/// has its `result` (`pass` or `fail`) and `notes` instead of answers; `at` is when it was kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemDecision {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub answers: Vec<String>,
    #[serde(default)]
    pub pictures: Vec<String>,
    #[serde(default)]
    pub by: Option<String>,
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub at: u64,
}

/// One of an item's pieces as `list` answers it (`PublicPiece`): the branch its change is on, once it has one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemPiece {
    #[serde(default)]
    pub branch: Option<String>,
}

impl Item {
    /// The branches the item's work is on: its own and each of its pieces'.
    pub fn branches(&self) -> impl Iterator<Item = &str> {
        let own = self.branch.as_deref();
        own.into_iter()
            .chain(self.pieces.iter().filter_map(|p| p.branch.as_deref()))
    }
}

/// `reopened` (backlog/06.1-an-item.md): `{ notes, at, by }` while a try-out's problem reopened the
/// item, until its fix merges. Only whether this is `Some` is read today, so a `notes`/`at` the
/// store ever sent without the other doesn't fail the whole item's (or `claim_next`'s) read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reopened {
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default)]
    pub by: Option<String>,
}

/// A spec draft as `drafts` answers it (backlog/06.2-operations.md): what release notes match a merged PR by, and
/// what the loop needs to see a plan merged by hand while it waited (`driver::land`, `status`, `detail`, `heldBy`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    pub id: String,
    #[serde(default)]
    pub titles: Vec<String>,
    #[serde(default)]
    pub pr_url: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    /// The plan's branch, once its drafter pushed one.
    #[serde(default)]
    pub branch: Option<String>,
    /// The computer holding the draft (a lease on it); `None` for one no computer holds.
    #[serde(default)]
    pub held_by: Option<Value>,
    /// A person's Approve on the site (`draft_approve`, `{ by, at }`), kept on the draft until a computer takes it
    /// (`draft_take` clears it); `None` for one nobody approved.
    #[serde(default)]
    pub approved: Option<Value>,
    /// What it started from: `{ trial: true }` for /start's trial change, a note, the chat that asked.
    #[serde(default)]
    pub intake: Option<Value>,
    /// The issue a plan request came from (`{ provider, key, url, author? }`), for an imported one.
    #[serde(default)]
    pub issue: Option<Value>,
    /// The plan's size budget (`{ limits, run?, proposedBy, allowedAt? }`), when it has one: the store's copy, which a
    /// person's "allow the bigger size" raises.
    #[serde(default)]
    pub budget: Option<Value>,
}

/// What `health`, a claim by name and `run_take` send about this agent (backlog/06.6-handing-out-work.md section 6.6.1): its
/// machine name, the host of the retaskable.com it links to, the project's base branch, and this
/// computer's tags (agent/07.5-what-a-claim-and-a-give-back-send.md), left out when it has none so
/// the store matches them against the project's `settings.needs`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimNextAgent {
    pub machine: String,
    pub environment: String,
    pub base_branch: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// This computer's Claude week; left out when it has no reading (backlog/06.6 section 6.6.5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub week: Option<week::WeekUse>,
}

/// What `claim_next` answers: an item claimed, with the lease token that goes with it, or nothing
/// to claim right now (paused, or nothing ready).
#[derive(Debug, Clone, PartialEq)]
pub enum ClaimNextAnswer {
    Item {
        item: Box<Item>,
        token: String,
    },
    Nothing,
    /// Tags the project needs that this computer lacks (`{ waitingFor }`): nothing is handed out until
    /// `work_available`.
    WaitingFor(Value),
    /// Another computer with more of its Claude week left takes the next item; ask again after `retry_ms`.
    Passed(week::Passed),
}

/// What `tryout_add` sends for a merged slice's after-merge try-out (backlog/06-data-and-operations.md
/// section 6.2, docs/specs/agent/06.4-playtests.md): keyed `<itemId>@<mergedAt>` in the store, so
/// sending the same one again changes nothing. The pre-merge `onBranch` variant (keyed by branch and
/// sha instead of `mergedAt`) isn't sent here yet — nothing in this crate tracks an item's approved
/// branch and sha to send it with.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TryoutAdd {
    pub item_id: String,
    pub merged_at: String,
    pub title: String,
    pub what: String,
    pub steps: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// The merge commit the try-out is of, and where staging serves it (`sha`, `servedAt`): both optional in the store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub served_at: Option<String>,
    pub machine: String,
}

/// `onBranch` on a [`Tryout`] still waiting on its PR to merge (docs/specs/agent/06.4-playtests.md's
/// `"on"` mode): present only before the item merges, keyed by branch and sha instead of `mergedAt`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct OnBranch {
    pub branch: String,
    pub sha: String,
}

/// One entry in the shared try-out queue, as `tryouts_list` answers it (shared/backlogTypes.ts's
/// `Tryout`), trimmed to what grouping needs: whether it's still on a branch (not grouped until it
/// merges, docs/specs/agent/06.4-playtests.md) and what a playtester would be told. The fields a
/// played-out row carries (`status`, `result`, `addedBy`, `fix`, ...) aren't modelled yet — nothing
/// in this port reads the done queue — and serde leaves them alone.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tryout {
    pub key: String,
    pub item_id: String,
    pub title: String,
    pub what: String,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub on_branch: Option<OnBranch>,
}

/// The grouping the store holds for the waiting queue (shared/backlogTypes.ts's `TryoutGrouping`), trimmed to its `signature` and
/// when it was made: the groups are the store's (it asks for them with a `playtest_group` job and keeps what it is answered).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TryoutGrouping {
    pub signature: String,
    pub at: i64,
}

/// What `tryouts_list` answers (backlog/06-data-and-operations.md section 6.2,
/// docs/specs/agent/06.4-playtests.md): the after-merge try-outs still waiting on a person, and the
/// grouping last sent for them, if any. `done` and `more` (the played-out page) aren't read here
/// yet, matching `agent/src/storeTryouts.ts`'s own `readTryouts`, which calls this with no
/// arguments and reads only these two fields back.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TryoutsList {
    pub waiting: Vec<Tryout>,
    #[serde(default)]
    pub groups: Option<TryoutGrouping>,
}

/// A person's answer to one try-out, sent with `tryout_result` (backlog/06-data-and-operations.md
/// section 6.2): once per key, after which the store triggers its own `tryout_problem` or
/// merge-cleanup follow-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TryoutOutcome {
    Passed,
    Problem,
}

/// What `reopen` sends about the try-out's problem (docs/specs/agent/06.4-playtests.md "Problem
/// reopens the item itself"; `agent/src/reopen.ts`'s `reopen`; pools-on-server.md section 14.8): the playtest's own
/// `what`/`steps` and who said it, and the try-out's `key`, `title` and `prUrl`, so the store can make the playtest fix
/// itself when the item can't be reopened.
#[derive(Debug, Clone)]
pub struct ReopenRequest<'a> {
    pub item_id: &'a str,
    pub notes: &'a str,
    pub by: Option<&'a str>,
    pub what: Option<&'a str>,
    pub steps: Option<&'a [String]>,
    pub key: Option<&'a str>,
    pub title: Option<&'a str>,
    pub pr_url: Option<&'a str>,
}

/// What the store did when it kept the item and made the playtest fix itself (`fix` in `reopen`'s answer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixMade {
    /// A fix was queued, for the computer that built the slice: it comes back as a task.
    Queued,
    /// A fix for this try-out was open already.
    Open,
    /// The problem already went to its builder or a fix item (a repeat changes nothing).
    Taken,
}

/// What `reopen` answers: the item handed straight back with a lease token, the way `claim_next`
/// hands one out, so the computer that built it resumes there; or the store kept it as it is and made the playtest fix
/// itself ([`FixMade`], sent back as a task); or neither (an older store that doesn't read `key`).
#[derive(Debug, Clone, PartialEq)]
pub enum ReopenAnswer {
    Reopened { item: Box<Item>, token: String },
    Fix(FixMade),
    Kept,
}

/// `chore_lock`'s answer (backlog/06-data-and-operations.md section 6.2, shared/backlogTypes.ts): a
/// project-wide named lock, used for grouping playtests under `TRYOUT_GROUPS_LOCK` as well as chores.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LockAnswer {
    pub held: bool,
    #[serde(default)]
    pub by: Option<String>,
}

/// Why an operation didn't answer. Every variant means the same thing to a caller: don't guess,
/// stop and wait for the store (agent/02-principles.md).
#[derive(Debug)]
pub enum BacklogError {
    /// The store couldn't be reached at all: no address, no network, a timeout, a refused connection.
    Unreachable(String),
    /// The store answered, but refused the request (`code` is its `error`, e.g. `bad_request` or
    /// `not_found`) or sent something this agent can't read (no `code`).
    BadAnswer {
        status: u16,
        code: Option<String>,
        message: String,
    },
}

impl BacklogError {
    /// The store's own refusal code, when it refused.
    pub fn code(&self) -> Option<&str> {
        match self {
            BacklogError::BadAnswer { code, .. } => code.as_deref(),
            BacklogError::Unreachable(_) => None,
        }
    }

    /// What a person sees on the page for this failure, in plain words and with what to do. The event log keeps the exact
    /// error (`Display`); the page says it the way a person would.
    pub fn plain(&self) -> String {
        match self {
            BacklogError::Unreachable(why) => format!("Can't reach the shared backlog right now ({why}). Nothing is lost: this computer keeps trying by itself."),
            BacklogError::BadAnswer { status: 401 | 403, .. } => "Retaskable.com didn't accept this computer's link. Open Setup and link this computer again.".into(),
            BacklogError::BadAnswer { code: Some(code), .. } if code == "stale_lease" => "Another computer took over that work, so this one let it go. It carries on with the next thing by itself.".into(),
            BacklogError::BadAnswer { status, .. } if *status >= 500 => "The shared backlog had a problem on its side. This computer will try again by itself.".into(),
            other => other.to_string(),
        }
    }

    /// The store answered and refused for a reason of its own (it names a code, e.g. `stale_lease`): sending the same
    /// call again can't change that. An unreachable store, a 5xx or an answer this agent can't read is not one: the
    /// call is kept and sent again.
    pub fn is_refusal(&self) -> bool {
        // A 401 that stands after a fresh token is this computer unlinked, not the work moved on: a finished result
        // waits for the link to come back (the owner's outage rule), so it is not a refusal.
        matches!(self, BacklogError::BadAnswer { status, code: Some(_), .. } if *status < 500 && *status != 401)
    }
}

impl std::fmt::Display for BacklogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BacklogError::Unreachable(msg) => write!(f, "couldn't reach the backlog store: {msg}"),
            BacklogError::BadAnswer { status, message, .. } => {
                write!(f, "the backlog store answered {status}: {message}")
            }
        }
    }
}

impl std::error::Error for BacklogError {}

#[derive(Serialize)]
struct OpRequest {
    op: &'static str,
    args: Value,
}

#[derive(Deserialize, Default)]
struct OpResponse {
    #[serde(default)]
    value: Option<Value>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    message: Option<String>,
    /// Why a conflict was refused, when it says (`held`: who holds the item, from which computer).
    #[serde(default)]
    why: Option<Value>,
}

/// A client for one backlog store (one `BacklogStore` in the TypeScript agent, trimmed to `list`).
pub struct Client {
    base_url: String,
    http: crate::http_client::Pool,
    /// Where a refused token's replacement comes from: a call the store answers 401 is sent again once with it.
    access: Option<Arc<dyn access::AccessTokens>>,
    /// This computer's one budget of calls to the store, shared by every client of it (budget.rs).
    budget: Arc<budget::Budget>,
    /// What a project's items, drafts and intent rows were read as a moment ago (read_cache.rs).
    reads: read_cache::Reads,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").field("base_url", &self.base_url).finish()
    }
}

impl Client {
    pub fn new(base_url: impl Into<String>) -> Self {
        let base_url = base_url.into();
        Self {
            budget: budget::for_store(&base_url),
            base_url,
            http: crate::http_client::Pool::new(REQUEST_TIMEOUT),
            access: None,
            reads: Default::default(),
        }
    }

    /// A client that asks again once, with a fresh access token, when the store refuses the one it was given
    /// (storeLink.ts: "Refused although it looked fresh"). A refused refresh token is no link: that answers `None`.
    pub fn with_access(base_url: impl Into<String>, access: Arc<dyn access::AccessTokens>) -> Self {
        Self {
            access: Some(access),
            ..Self::new(base_url)
        }
    }

    /// Sends the request `build` makes for `token`, and once more with a fresh token when the store answers 401 to it.
    async fn send_bearer(
        &self,
        token: Option<&str>,
        build: impl Fn(Option<&str>) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let res = self.send_once(token, &build).await;
        self.http.note(res)
    }

    async fn send_once(
        &self,
        token: Option<&str>,
        build: &impl Fn(Option<&str>) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let res = build(token).send().await?;
        let (Some(stale), Some(access)) = (token, &self.access) else {
            return Ok(res);
        };
        if res.status() != reqwest::StatusCode::UNAUTHORIZED {
            return Ok(res);
        }
        match access.access_token(Some(stale)).await {
            link::TokenAnswer::Token { access_token, .. } => build(Some(&access_token)).send().await,
            _ => Ok(res),
        }
    }

    /// `list` (backlog/06.2-operations.md): every item in the project's backlog, in rank order. `token` is this
    /// machine's access token; a request with none is sent as the store's own `unauthorized`, not guessed around.
    /// Read once for the callers of one pass (`read_cache.rs`).
    pub async fn list(&self, repo_id: u64, token: Option<&str>) -> Result<Vec<Item>, BacklogError> {
        self.read_cached(repo_id, token, "list", "items").await
    }

    /// `list { ids }`: just these items.
    pub async fn list_ids(&self, repo_id: u64, token: Option<&str>, ids: &[String]) -> Result<Vec<Item>, BacklogError> {
        self.op(repo_id, token, "list", json!({ "ids": ids }), "items").await
    }

    /// `drafts` (backlog/06.2-operations.md): the project's spec drafts, oldest first.
    pub async fn drafts(&self, repo_id: u64, token: Option<&str>) -> Result<Vec<Draft>, BacklogError> {
        self.read_cached(repo_id, token, "drafts", "drafts").await
    }

    /// `claim_next` (backlog/06.6-handing-out-work.md): the next item ready for this agent, or
    /// `Nothing` while the project is paused or nothing is ready. Unlike `op`'s other callers, a
    /// `null` value is a real, successful answer here, not a bad one.
    pub async fn claim_next(
        &self,
        repo_id: u64,
        token: Option<&str>,
        agent: &ClaimNextAgent,
    ) -> Result<ClaimNextAnswer, BacklogError> {
        let (status, body) = self
            .send(repo_id, token, "claim_next", json!({ "agent": agent }))
            .await?;
        match body.value {
            None | Some(Value::Null) => Ok(ClaimNextAnswer::Nothing),
            Some(Value::Object(mut o)) if o.contains_key("waitingFor") => {
                Ok(ClaimNextAnswer::WaitingFor(o.remove("waitingFor").unwrap_or_default()))
            }
            Some(Value::Object(o)) if o.contains_key("passed") => {
                Ok(ClaimNextAnswer::Passed(week::Passed::of(&o).unwrap_or(week::Passed {
                    to: "another computer".into(),
                    retry_ms: 60_000,
                })))
            }
            Some(value) => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Answer {
                    item: Item,
                    token: String,
                    #[serde(default)]
                    tier: Option<String>,
                }
                let mut answer: Answer = serde_json::from_value(value).map_err(|e| BacklogError::BadAnswer {
                    status,
                    code: None,
                    message: format!("couldn't read the item it claimed: {e}"),
                })?;
                if answer.tier.is_some() {
                    answer.item.tier = answer.tier;
                }
                Ok(ClaimNextAnswer::Item {
                    item: Box::new(answer.item),
                    token: answer.token,
                })
            }
        }
    }

    /// `release` (backlog/06.6-handing-out-work.md; `HostedWork.release` in the TS agent): gives the
    /// lease `lease` on item `id` back, so the store hands the item out again. A `stale_lease` refusal
    /// means the lease is gone already, which a caller treats as released.
    pub async fn release(&self, repo_id: u64, token: Option<&str>, id: &str, lease: &str) -> Result<(), BacklogError> {
        self.send(repo_id, token, "release", json!({ "id": id, "token": lease }))
            .await?;
        Ok(())
    }

    /// `report` (agent/07.5-what-a-claim-and-a-give-back-send.md): adds `note`, one plain sentence, to
    /// item `id`'s history, sent while the lease `lease` still holds, before a give-back's `release`.
    pub async fn report(
        &self,
        repo_id: u64,
        token: Option<&str>,
        id: &str,
        lease: &str,
        note: &str,
    ) -> Result<(), BacklogError> {
        self.send(
            repo_id,
            token,
            "report",
            json!({ "id": id, "token": lease, "note": note }),
        )
        .await?;
        Ok(())
    }

    /// `skip`: marks item `id` skipped for good, sent after its lease was released. A `conflict` answer means
    /// it was skipped (or finished) already.
    pub async fn skip(&self, repo_id: u64, token: Option<&str>, id: &str) -> Result<(), BacklogError> {
        self.send(repo_id, token, "skip", json!({ "id": id })).await?;
        Ok(())
    }

    /// `park` (`HostedWork.park` in the TS agent): lets go of the lease on item `id` while it waits for
    /// `waits_for` (`answer`, `help`, `ci`, `tryout` or `merge`), staying its owner so it isn't handed out
    /// to another computer. The item is claimed back by name when the wait ends here.
    pub async fn park(
        &self,
        repo_id: u64,
        token: Option<&str>,
        id: &str,
        lease: &str,
        waits_for: &str,
    ) -> Result<(), BacklogError> {
        self.send(
            repo_id,
            token,
            "park",
            json!({ "id": id, "token": lease, "for": waits_for }),
        )
        .await?;
        Ok(())
    }

    /// `specs_commit` (Retaskable.com's backlog.md section 6.4): the commit the store last took Items headers
    /// from, or `None` before it took any.
    pub async fn specs_commit(&self, repo_id: u64, token: Option<&str>) -> Result<Option<String>, BacklogError> {
        let (status, body) = self.send(repo_id, token, "specs_commit", json!({})).await?;
        match body.value {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(commit)) => Ok(Some(commit)),
            Some(other) => Err(BacklogError::BadAnswer {
                status,
                code: None,
                message: format!("couldn't read the specs commit it sent: {other}"),
            }),
        }
    }

    /// `tryouts_list` (backlog/06-data-and-operations.md section 6.2): the shared after-merge
    /// try-out queue still waiting on a person, and the grouping last sent for it, if any.
    pub async fn tryouts_list(&self, repo_id: u64, token: Option<&str>) -> Result<TryoutsList, BacklogError> {
        self.op(repo_id, token, "tryouts_list", json!({}), "try-out queue")
            .await
    }

    /// `tryout_add` (backlog/06-data-and-operations.md section 6.2): adds (or, on a repeat, no-ops) one
    /// merged slice's after-merge try-out to the shared queue.
    pub async fn tryout_add(&self, repo_id: u64, token: Option<&str>, add: &TryoutAdd) -> Result<(), BacklogError> {
        self.send(repo_id, token, "tryout_add", json!(add)).await?;
        Ok(())
    }

    /// `tryout_result` (backlog/06-data-and-operations.md section 6.2): records a person's answer to
    /// the try-out named `key`, once.
    pub async fn tryout_result(
        &self,
        repo_id: u64,
        token: Option<&str>,
        key: &str,
        outcome: TryoutOutcome,
        notes: Option<&str>,
    ) -> Result<(), BacklogError> {
        self.send(
            repo_id,
            token,
            "tryout_result",
            json!({ "key": key, "result": outcome, "notes": notes }),
        )
        .await?;
        Ok(())
    }

    /// `release_playtests`: playtests were switched off, so the store lets go of every try-out in its queue and
    /// every item it holds in `awaiting_playtest` (docs/specs/agent/06.4-playtests.md).
    pub async fn release_playtests(&self, repo_id: u64, token: Option<&str>) -> Result<(), BacklogError> {
        self.send(repo_id, token, "release_playtests", json!({})).await?;
        Ok(())
    }

    /// `reopen` (docs/specs/agent/06.4-playtests.md "Problem reopens the item itself"; pools-on-server.md section 14.8): asks the
    /// store to put the item back in the queue with the try-out's notes as its next slice, and hand it straight back to this
    /// agent (`agent` is this computer's, the same as `claim_next`'s) so the session that built it can resume. When it may not be
    /// reopened the store makes the playtest fix itself, from the try-out's `key`, and says which: [`ReopenAnswer::Fix`]. The
    /// agent decides neither, and sends no `chore_trigger`. `Kept` is an older store that did neither.
    pub async fn reopen(
        &self,
        repo_id: u64,
        token: Option<&str>,
        req: &ReopenRequest<'_>,
        agent: &ClaimNextAgent,
    ) -> Result<ReopenAnswer, BacklogError> {
        let mut args = json!({ "id": req.item_id, "notes": req.notes, "agent": agent });
        let obj = args.as_object_mut().expect("built as an object above");
        if let Some(by) = req.by {
            obj.insert("by".to_string(), json!(by));
        }
        if let Some(what) = req.what {
            obj.insert("what".to_string(), json!(what));
        }
        if let Some(steps) = req.steps {
            obj.insert("steps".to_string(), json!(steps));
        }
        for (name, value) in [("key", req.key), ("title", req.title), ("prUrl", req.pr_url)] {
            if let Some(value) = value {
                obj.insert(name.to_string(), json!(value));
            }
        }
        let (status, body) = self.send(repo_id, token, "reopen", args).await?;
        let bad = |message: String| BacklogError::BadAnswer {
            status,
            code: None,
            message,
        };
        let value = body.value.ok_or_else(|| bad("its answer had no value".to_string()))?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Answer {
            reopened: bool,
            #[serde(default)]
            item: Option<Item>,
            #[serde(default)]
            token: Option<String>,
            #[serde(default)]
            fix: Option<String>,
        }
        let answer: Answer =
            serde_json::from_value(value).map_err(|e| bad(format!("couldn't read its reopen answer: {e}")))?;
        Ok(
            match (answer.reopened, answer.item, answer.token, answer.fix.as_deref()) {
                (true, Some(item), Some(token), _) => ReopenAnswer::Reopened {
                    item: Box::new(item),
                    token,
                },
                (_, _, _, Some("queued")) => ReopenAnswer::Fix(FixMade::Queued),
                (_, _, _, Some("open")) => ReopenAnswer::Fix(FixMade::Open),
                (_, _, _, Some("taken")) => ReopenAnswer::Fix(FixMade::Taken),
                _ => ReopenAnswer::Kept,
            },
        )
    }

    /// `chore_lock` (backlog/06-data-and-operations.md section 6.2, shared/backlogTypes.ts): takes or
    /// drops the project-wide lock named `name`, so only one computer runs the work it guards at a
    /// time.
    pub async fn lock(
        &self,
        repo_id: u64,
        token: Option<&str>,
        name: &str,
        take: bool,
    ) -> Result<LockAnswer, BacklogError> {
        self.op(
            repo_id,
            token,
            "chore_lock",
            json!({ "name": name, "take": take }),
            "lock answer",
        )
        .await
    }

    /// One operation on the project's backlog: `POST <store>/v1/repos/<repo id>/ops` with `{ op, args }`,
    /// answering its `value` read as `T` (`what` names it when it can't be read). A refusal keeps the
    /// store's own `error` code (`bad_request`, `not_found`, ...) so a caller can tell them apart.
    /// An op whose answer says nothing the caller reads: only that the store took it.
    pub async fn op_done(
        &self,
        repo_id: u64,
        token: Option<&str>,
        op: &'static str,
        args: Value,
    ) -> Result<(), BacklogError> {
        self.send(repo_id, token, op, args).await.map(|_| ())
    }

    pub async fn op<T: DeserializeOwned>(
        &self,
        repo_id: u64,
        token: Option<&str>,
        op: &'static str,
        args: Value,
        what: &str,
    ) -> Result<T, BacklogError> {
        let (status, body) = self.send(repo_id, token, op, args).await?;
        let bad = |message: String| BacklogError::BadAnswer {
            status,
            code: None,
            message,
        };
        let value = body.value.ok_or_else(|| bad("its answer had no value".to_string()))?;
        serde_json::from_value(value).map_err(|e| bad(format!("couldn't read the {what} it sent: {e}")))
    }

    /// Sends one `{ op, args }` request and reads back its status and body, every network or
    /// non-2xx failure turned into a `BacklogError` so no caller can mistake "couldn't ask" for an
    /// empty or missing answer.
    async fn send(
        &self,
        repo_id: u64,
        token: Option<&str>,
        op: &'static str,
        args: Value,
    ) -> Result<(u16, OpResponse), BacklogError> {
        self.send_why(repo_id, token, op, args).await.map_err(|(e, _)| e)
    }

    /// [`Self::send`], with the store's `why` beside a refusal.
    async fn send_why(
        &self,
        repo_id: u64,
        token: Option<&str>,
        op: &'static str,
        args: Value,
    ) -> Result<(u16, OpResponse), (BacklogError, Option<Value>)> {
        let url = format!("{}/v1/repos/{}/ops", self.base_url, repo_id);
        self.reads.written(repo_id, op);
        self.post_op(&url, token, op, args).await
    }

    /// `POST <url>` with `{ op, args }`: the one request every op goes through, whatever route names its target.
    async fn post_op(
        &self,
        url: &str,
        token: Option<&str>,
        op: &'static str,
        args: Value,
    ) -> Result<(u16, OpResponse), (BacklogError, Option<Value>)> {
        let body = OpRequest { op, args };
        self.budget.wait().await.map_err(|e| (e, None))?;
        let res = self
            .send_bearer(token, |t| {
                let req = self.http.client().post(url).json(&body);
                match t {
                    Some(t) => req.bearer_auth(t),
                    None => req,
                }
            })
            .await
            .map_err(|e| (BacklogError::Unreachable(crate::http_client::chain(&e)), None))?;
        let status = res.status();
        let retry_after = self.budget.answered(&res);
        let body: OpResponse = res.json().await.unwrap_or_default();
        if !status.is_success() {
            if token.is_some() && body.error.as_deref() == Some("invalid_grant") {
                UNLINKED_ON_SITE.store(true, Ordering::SeqCst);
            }
            let message = body
                .message
                .or_else(|| body.error.clone())
                .unwrap_or_else(|| format!("the store answered {status}"));
            let error = match status.as_u16() {
                429 => BacklogError::too_many_coded(body.error, &message, retry_after),
                _ => BacklogError::BadAnswer {
                    status: status.as_u16(),
                    code: body.error,
                    message,
                },
            };
            return Err((error, body.why));
        }
        Ok((status.as_u16(), body))
    }

    /// `GET /v1/repos/<id>/<rest>` as this machine, answered as raw bytes: a non-2xx or network failure is a
    /// `BacklogError`, as for an op.
    pub(crate) async fn get_bytes(
        &self,
        repo_id: u64,
        token: Option<&str>,
        rest: &str,
    ) -> Result<Vec<u8>, BacklogError> {
        let url = format!("{}/v1/repos/{}/{}", self.base_url, repo_id, rest);
        self.budget.wait().await?;
        let res = self
            .send_bearer(token, |t| {
                let req = self.http.client().get(&url);
                match t {
                    Some(t) => req.bearer_auth(t),
                    None => req,
                }
            })
            .await
            .map_err(|e| BacklogError::Unreachable(crate::http_client::chain(&e)))?;
        let status = res.status();
        self.budget.answered(&res);
        if !status.is_success() {
            let body: OpResponse = res.json().await.unwrap_or_default();
            let message = body
                .message
                .or_else(|| body.error.clone())
                .unwrap_or_else(|| format!("the store answered {status}"));
            return Err(BacklogError::BadAnswer {
                status: status.as_u16(),
                code: body.error,
                message,
            });
        }
        let bytes = res
            .bytes()
            .await
            .map_err(|e| BacklogError::Unreachable(crate::http_client::chain(&e)))?;
        Ok(bytes.to_vec())
    }
}

#[cfg(test)]
pub(crate) mod tests;
