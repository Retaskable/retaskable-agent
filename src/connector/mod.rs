//! The cloud connector (Retaskable.com agent/src/connector.ts, cloud.md section 5): once linked, the agent keeps a
//! WebSocket open to an AgentHub on each cloud for each of its projects (projects.md section 9.1), on the machine's
//! one access token for that cloud. Each says hello, sends a snapshot, and says it's alive in a quiet minute; it
//! reconnects with backoff. Outbound only: nothing listens on a public port.
//!
//! What it reports is what this agent has so far: the machine, its tags, each project's repo and backlog, and an orchestrator that runs no work yet (`AgentView`). A command from
//! the site (`commands.rs`) is checked and run if it's one this agent has ported — so far Restart, Pause and Resume
//! — and refused otherwise.
pub mod bug_link;
#[cfg(test)]
pub(crate) mod hub_contract;
mod organisations;
mod receive;
mod session;
mod stubs;
#[cfg(test)]
mod tests;
mod watching;

use self::receive::{receive, settle_pending};
pub(crate) use self::receive::on_the_wire;
pub(crate) use self::session::{Socket, connect_url, open};
use self::session::run;
#[cfg(test)]
use self::session::why;

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use reqwest::Url;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue};

use self::bug_link::BugLink;
use self::watching::Watching;
use crate::commands::{self, Seen};
use crate::link::{CLOUD_TARGET, DeviceTokens, TokenAnswer, TokenStore, cause, environment_name};
use crate::text::truncate;
use crate::view::{AgentView, Exit};

/// The name a socket that signs in with a token offers beside it (shared/cloud.ts `SUBPROTOCOL`).
pub const SUBPROTOCOL: &str = "retaskable";

/// WebSocket close codes the hub uses (shared/cloud.ts `CLOSE`).
pub mod close {
    pub const REPLACED: u16 = 4000;
    pub const TOKEN_EXPIRED: u16 = 4001;
    pub const UNLINKED: u16 = 4003;
    /// A `hello`'s role is not the role the agent was linked with (chat-agent-process.md section 3).
    pub const WRONG_ROLE: u16 = 4004;
}

/// How long the connector waits for things (connector.ts's constants); shorter in tests.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// How often an unlinked agent looks for a refresh token (`retaskable link` in the terminal), and how long a
    /// connected one stays quiet before it says it's alive.
    pub idle: Duration,
    /// How long a connect may take, its token included, before it counts as failed and is tried again.
    pub connect: Duration,
    /// The first reconnect's wait: they back off from this to 60 times it.
    pub backoff: Duration,
    /// A connection that lasted this long was a good one: the next reconnect starts from the first wait again.
    pub stable: Duration,
    /// How long a change in the loop's live state waits for others before the snapshot is sent again.
    pub live_coalesce: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(60),
            connect: Duration::from_secs(30),
            live_coalesce: Duration::from_secs(3),
            backoff: Duration::from_secs(1),
            stable: Duration::from_secs(30),
        }
    }
}

/// 1 s, 2 s, 4 s … up to 60 s, each with up to half taken off at random (`random` in 0..1) so agents don't reconnect
/// in step.
pub fn backoff(attempt: u32, unit: Duration, random: f64) -> Duration {
    let wait = unit.saturating_mul(2u32.saturating_pow(attempt)).min(unit * 60);
    wait.mul_f64(1.0 - random.clamp(0.0, 1.0) / 2.0)
}

/// A number in 0..1 that differs from one call and one process to the next (each `RandomState` has fresh keys).
pub(crate) fn random() -> f64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u8(0);
    (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64
}

/// What the tray shows of one cloud (tray/04-the-tray-agent.md section 4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudLink {
    /// No refresh token.
    NotLinked,
    /// A refresh token, but no connection open: connecting, or the cloud can't be reached.
    Offline,
    /// At least one project's connection is open.
    Connected,
    /// The cloud answered `invalid_grant` (the token is deleted), until the next link or forget.
    UnlinkedOnTheWebsite,
}

/// One cloud's link: one access token shared by every project's connection, and those connections.
pub struct Connector {
    tokens: Arc<DeviceTokens>,
    tasks: Vec<JoinHandle<()>>,
    cloud: Arc<Cloud>,
}

/// A cloud's link state and `forget`, shareable while the [`Connector`] itself is stopped by its owner.
#[derive(Clone)]
pub struct CloudHandle {
    tokens: Arc<DeviceTokens>,
    cloud: Arc<Cloud>,
}

impl CloudHandle {
    pub fn connected(&self) -> CloudLink {
        if self.tokens.unlinked_on_site() {
            CloudLink::UnlinkedOnTheWebsite
        } else if !self.tokens.linked() {
            CloudLink::NotLinked // also right after a forget, before its sockets have closed
        } else if self.cloud.open.load(Ordering::SeqCst) > 0 {
            CloudLink::Connected
        } else {
            CloudLink::Offline
        }
    }

    pub fn forget(&self) -> anyhow::Result<()> {
        let deleted = self.tokens.forget();
        self.cloud.forgotten.send_modify(|n| *n += 1);
        deleted
    }
}

/// What every connection to one cloud shares.
struct Cloud {
    /// For the log: "cloud (staging)".
    label: String,
    tokens: Arc<DeviceTokens>,
    view: Arc<AgentView>,
    timing: Timing,
    exit: Arc<Exit>,
    /// The agent's own data directory, for the snapshot.
    dir: PathBuf,
    /// The cloud's url, which the hello names its settings for.
    url: String,
    /// Each project's connection's bug-report consent and sender (bug_link.rs).
    bugs: HashMap<String, Arc<BugLink>>,
    /// How many project connections are open now.
    open: AtomicUsize,
    /// Counts forgets: an open connection closes when it changes.
    forgotten: watch::Sender<u64>,
    http: reqwest::Client,
    /// Asks for the person's organisations on this cloud (organisations.rs).
    organisations_due: tokio::sync::Notify,
}

impl Cloud {
    /// Starts `project`'s connection, which keeps itself up. `opened` is told once it has connected; `after` makes it
    /// wait until the first project's has (so the first keeps the agent's own hub). Also how a project added after start
    /// gets its socket (stubs.rs).
    fn spawn_project(
        cloud: &Arc<Cloud>,
        project: String,
        opened: Option<watch::Sender<bool>>,
        after: Option<watch::Receiver<bool>>,
    ) -> JoinHandle<()> {
        let cloud = cloud.clone();
        tokio::spawn(async move {
            if let Some(mut first) = after {
                let _ = first.wait_for(|o| *o).await;
            }
            run(cloud, project, opened).await;
        })
    }
}

impl Connector {
    /// Starts a connection for each of `view`'s projects to the cloud at `url`. Projects after the first wait until
    /// the first has connected once, so the first is the one that keeps the agent's own hub (projects.md section 9.2).
    /// `exit` is Restart's (the same one the settings page's restart button uses). `dir` is the agent's own data
    /// directory.
    pub fn start(
        url: &str,
        store: Arc<dyn TokenStore>,
        http: reqwest::Client,
        view: Arc<AgentView>,
        timing: Timing,
        exit: Arc<Exit>,
        dir: &Path,
    ) -> Self {
        let tokens = Arc::new(DeviceTokens::new(url.to_string(), CLOUD_TARGET, store, http.clone()));
        // The first cloud this agent connects to is its own (the release notes' page is published there).
        view.item_commands.cloud.set_primary(tokens.clone());
        // Whose ids the store's organisation is in, unless the agent already named its own (main.rs).
        view.item_commands.organisations.set_primary(url);
        let label = format!("cloud ({})", environment_name(url).to_lowercase());
        let cloud = Arc::new(Cloud {
            label,
            tokens: tokens.clone(),
            view: view.clone(),
            timing,
            exit,
            dir: dir.to_path_buf(),
            url: url.to_string(),
            bugs: view
                .keys()
                .into_iter()
                .map(|k| (k, Arc::new(BugLink::new(timing.connect))))
                .collect(),
            open: AtomicUsize::new(0),
            forgotten: watch::channel(0).0,
            http,
            organisations_due: tokio::sync::Notify::new(),
        });
        let (opened, first_opened) = watch::channel(false);
        let mut opened = Some(opened);
        // A computer with no checkouts leaves its own hub to stubs.rs: the projectless connection while it has no
        // stubs, else the stubs', the first of which the site gives the agent's own hub (projects.md section 9.2).
        let tasks = cloud
            .view
            .projects
            .iter()
            .map(|p| p.id.clone())
            .enumerate()
            .map(|(i, project)| {
                let opened = if i == 0 { opened.take() } else { None };
                Cloud::spawn_project(&cloud, project, opened, (i > 0).then(|| first_opened.clone()))
            })
            .collect();
        let mut tasks: Vec<JoinHandle<()>> = tasks;
        // The owner's projects with no checkout yet get their hubs as they appear (eligible.rs).
        tasks.push(tokio::spawn(stubs::follow(cloud.clone(), first_opened)));
        tasks.push(tokio::spawn(organisations::keep_asking(cloud.clone())));
        Self { tokens, tasks, cloud }
    }

    /// The bug-report link of `project`'s connection to this cloud (`""` before Setup): its consent and known bugs,
    /// and sending a `bug_report`. Off and unsent while that connection isn't up.
    pub fn bug_link(&self, project: &str) -> Option<Arc<BugLink>> {
        self.cloud.bugs.get(project).cloned()
    }

    /// This cloud's link state, as the tray shows it (connector.ts `connected`).
    pub fn connected(&self) -> CloudLink {
        self.handle().connected()
    }

    /// Deletes this cloud's refresh token, closes its connections and drops a token refresh under way without
    /// storing what it gets. The connections go on waiting, unlinked, so a later link reconnects them (connector.ts
    /// `forget`). Other clouds' connectors are untouched.
    pub fn forget(&self) -> anyhow::Result<()> {
        self.handle().forget()
    }

    /// What the tray holds of this connector: its link state and `forget`, while [`Connector::stop`] stays here.
    pub fn handle(&self) -> CloudHandle {
        CloudHandle {
            tokens: self.tokens.clone(),
            cloud: self.cloud.clone(),
        }
    }

    /// Stops every connection, once a token refresh under way has landed (up to `wait`): stopping in the middle of
    /// one loses the token the cloud just rotated to, and unlinks the agent at its next start.
    pub async fn stop(self, wait: Duration) {
        let tasks = self.tasks;
        self.tokens
            .settled(wait, || {
                for task in &tasks {
                    task.abort();
                }
            })
            .await;
    }
}
