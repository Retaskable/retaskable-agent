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
mod stubs;
#[cfg(test)]
mod tests;
mod watching;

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

/// `wss://…/api/agents/connect?project=<id>`, no `project` for the agent's own hub.
pub(crate) fn connect_url(url: &str, project: &str) -> String {
    let base = format!("{}/api/agents/connect", url.replacen("http", "ws", 1));
    if project.is_empty() {
        return base;
    }
    match Url::parse_with_params(&base, [("project", project)]) {
        Ok(u) => u.to_string(),
        Err(_) => base,
    }
}

/// One project's connection: connects, runs it until it closes, and connects again.
async fn run(cloud: Arc<Cloud>, project: String, mut opened: Option<watch::Sender<bool>>) {
    let t = cloud.timing;
    let log = |msg: String| {
        let who = if project.is_empty() {
            String::new()
        } else {
            format!("{project}: ")
        };
        tracing::info!("{}: {who}{msg}", cloud.label);
    };
    let mut attempt = 0u32;
    let next_backoff = |attempt: &mut u32| {
        let wait = backoff(*attempt, t.backoff, random());
        *attempt = attempt.saturating_add(1);
        wait
    };
    let mut stale: Option<String> = None;
    let mut forgotten = cloud.forgotten.subscribe();
    // One project's commands, so a replay is caught across reconnects (commands.ts's `Commands` is one per
    // project's connection too).
    let mut seen = Seen::default();
    loop {
        forgotten.mark_unchanged(); // a forget from here on closes this try's connection
        // A token that never comes (a refresh hanging on the network) is a failed try, not a link that stops.
        let answer = tokio::time::timeout(t.connect, cloud.tokens.access_token(stale.as_deref()))
            .await
            .unwrap_or(TokenAnswer::Unreachable);
        let wait = match answer {
            TokenAnswer::Idle => t.idle,
            TokenAnswer::Unreachable => next_backoff(&mut attempt),
            TokenAnswer::Token { url, access_token } => {
                let ws_url = connect_url(&url, &project);
                // A socket that neither opens nor fails would hold this project off the cloud for good: give it up.
                match tokio::time::timeout(t.connect, open(&ws_url, &access_token)).await {
                    Ok(Ok(ws)) => {
                        log(format!("connected to {url}"));
                        if let Some(opened) = opened.take() {
                            let _ = opened.send(true); // the other projects may connect now
                        }
                        let since = Instant::now();
                        let (code, reason) = connected(ws, &cloud, &project, &log, &mut seen, &mut forgotten).await;
                        if since.elapsed() >= t.stable {
                            attempt = 0;
                        }
                        if code == close::TOKEN_EXPIRED {
                            // The token ran out: the next connect takes a fresh one, at once.
                            stale = Some(access_token);
                            Duration::ZERO
                        } else {
                            stale = None;
                            let wait = next_backoff(&mut attempt);
                            log(format!(
                                "disconnected: {}; retrying in {} s",
                                why(code, &reason),
                                wait.as_secs()
                            ));
                            wait
                        }
                    }
                    failed => {
                        let why = match failed {
                            Ok(Err(e)) => e,
                            _ => format!("no answer from {url} in {} s", t.connect.as_secs()),
                        };
                        // A connect that never opened may have been refused its token: the next takes a fresh one.
                        stale = Some(access_token);
                        let wait = next_backoff(&mut attempt);
                        log(format!("couldn't connect: {why}; retrying in {} s", wait.as_secs()));
                        wait
                    }
                }
            }
        };
        tokio::time::sleep(wait).await;
    }
}

fn why(code: u16, reason: &str) -> String {
    match code {
        close::UNLINKED => "the agent was unlinked".to_string(),
        close::REPLACED => "another connection replaced this one".to_string(),
        _ if reason.is_empty() => format!("closed ({code})"),
        _ => format!("closed ({code}: {reason})"),
    }
}

pub(crate) type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Opens the socket, signing in with the access token beside the subprotocol.
pub(crate) async fn open(ws_url: &str, access_token: &str) -> Result<Socket, String> {
    let mut request = ws_url.into_client_request().map_err(|e| cause(&e))?;
    let protocols = HeaderValue::from_str(&format!("{SUBPROTOCOL}, {access_token}")).map_err(|e| cause(&e))?;
    request.headers_mut().insert("Sec-WebSocket-Protocol", protocols);
    let (ws, _) = tokio_tungstenite::connect_async(request).await.map_err(|e| cause(&e))?;
    Ok(ws)
}

/// Runs an open connection: hello and a snapshot, then answers what the hub sends, and says it's alive in a quiet
/// minute (sync-health.md section 3.1). The close code and reason when it closes.
async fn connected(
    ws: Socket,
    cloud: &Cloud,
    project: &str,
    log: &impl Fn(String),
    seen: &mut Seen,
    forgotten: &mut watch::Receiver<u64>,
) -> (u16, String) {
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let bugs = cloud.bugs.get(project);
    if let Some(bugs) = bugs {
        bugs.opened(out_tx.clone());
    }
    // Undone on the way out however this ends, a task aborted when its stub goes included.
    let _open = Open { cloud, project, bugs };
    // `run_dir` of no item is the folder of them all.
    let runs = crate::paths::run_dir(&cloud.dir, project, "");
    let watching = Watching::new(runs, out_tx.clone());
    cloud.view.item_commands.set_out(project, Some(out_tx));
    cloud.open.fetch_add(1, Ordering::SeqCst);
    cloud.organisations_due.notify_one();
    // A forget drops the socket, which closes it.
    let closed = tokio::select! {
        closed = session(ws, cloud, project, log, seen, out_rx, watching) => closed,
        _ = forgotten.changed() => (1000, "forgotten".to_string()),
    };
    closed
}

/// A project's open connection, as the cloud counts it; dropping it closes the count.
struct Open<'a> {
    cloud: &'a Cloud,
    project: &'a str,
    bugs: Option<&'a Arc<BugLink>>,
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.cloud.open.fetch_sub(1, Ordering::SeqCst);
        self.cloud.view.item_commands.set_out(self.project, None);
        if let Some(bugs) = self.bugs {
            bugs.closed();
        }
    }
}

async fn session(
    ws: Socket,
    cloud: &Cloud,
    project: &str,
    log: &impl Fn(String),
    seen: &mut Seen,
    mut outbound: mpsc::UnboundedReceiver<Value>,
    mut watching: Watching,
) -> (u16, String) {
    let view = &cloud.view;
    let (mut tx, mut rx) = ws.split();
    let hello_sent = view.hello_on(project, &cloud.url).await;
    for msg in [hello_sent.clone(), view.snapshot(project, &cloud.dir)] {
        #[cfg(test)]
        hub_contract::sent(&msg);
        if let Err(e) = tx.send(Message::text(msg.to_string())).await {
            return (1006, cause(&e));
        }
    }
    let t = cloud.timing;
    let mut alive = tokio::time::interval_at(tokio::time::Instant::now() + t.idle, t.idle);
    // The snapshot just sent has the sizes and pause as they are now; a later change sends it again.
    let mut sizes = view.lane_sizes.subscribe();
    sizes.mark_unchanged();
    let mut paused = view.paused.subscribe();
    paused.mark_unchanged();
    let mut store_paused = view.store_paused.subscribe();
    store_paused.mark_unchanged();
    let mut restart = view.restart.subscribe();
    restart.mark_unchanged();
    let mut local_down = view.local.subscribe_down();
    local_down.mark_unchanged();
    let mut settings_saved = view.settings.subscribe();
    settings_saved.mark_unchanged();
    // The owner's role, or this computer's `gh` login's answer, changed: the hello goes again only if it differs.
    let mut release_changed = view.settings.gate().subscribe();
    release_changed.mark_unchanged();
    // A link started, approved or ended (the clouds and the backlog store's states are in the hello's secrets).
    let mut links_changed = view.settings.subscribe_links();
    links_changed.mark_unchanged();
    // The shared backlog's organisation was read (or changed): the hello goes again with it, so the hub attaches the
    // project there without a restart.
    let mut organisation_changed = view.item_commands.organisations.subscribe();
    organisation_changed.mark_unchanged();
    let mut last_hello = hello_sent;
    let mut checks_changed = view.checks.subscribe();
    checks_changed.mark_unchanged();
    let mut live = view.live.subscribe();
    live.mark_unchanged();
    let mut phone_changed = crate::phone_run::subscribe();
    phone_changed.mark_unchanged();
    // When a change in the loop's state is due to be sent: later changes in the wait go in the same snapshot.
    let mut live_due: Option<tokio::time::Instant> = None;
    let mut commands_changed = view.item_commands.gates().subscribe();
    commands_changed.mark_unchanged();
    let mut commands_sent = view.commands_waiting_json(project);
    let mut pending = HashMap::new();
    loop {
        let reply = tokio::select! {
            msg = rx.next() => match msg {
                Some(Ok(Message::Text(text))) => receive(&text, cloud, project, seen, &mut pending, &mut watching, log),
                Some(Ok(Message::Close(frame))) => {
                    return frame.map_or((1005, String::new()), |f| (u16::from(f.code), f.reason.to_string()));
                }
                Some(Ok(_)) => None,
                Some(Err(e)) => return (1006, cause(&e)),
                None => return (1006, String::new()),
            },
            Some(msg) = outbound.recv() => {
                settle_pending(&mut pending, &msg, log);
                Some(on_the_wire(msg))
            },
            _ = alive.tick() => Some(json!({ "type": "alive" })),
            Ok(()) = sizes.changed() => Some(view.snapshot(project, &cloud.dir)),
            Ok(()) = settings_saved.changed() => {
                last_hello = view.hello_on(project, &cloud.url).await;
                Some(last_hello.clone())
            },
            Ok(()) = checks_changed.changed() => {
                last_hello = view.hello_on(project, &cloud.url).await;
                Some(last_hello.clone())
            },
            Ok(()) = links_changed.changed() => {
                let hello = view.hello_on(project, &cloud.url).await;
                if hello == last_hello {
                    None
                } else {
                    last_hello = hello.clone();
                    Some(hello)
                }
            },
            Ok(()) = organisation_changed.changed() => {
                let hello = view.hello_on(project, &cloud.url).await;
                if hello == last_hello {
                    None
                } else {
                    last_hello = hello.clone();
                    Some(hello)
                }
            },
            Ok(()) = release_changed.changed() => {
                let hello = view.hello_on(project, &cloud.url).await;
                if hello == last_hello {
                    None
                } else {
                    last_hello = hello.clone();
                    Some(hello)
                }
            },
            Ok(()) = restart.changed() => Some(view.snapshot(project, &cloud.dir)),
            Ok(()) = local_down.changed() => Some(view.snapshot(project, &cloud.dir)),
            Ok(()) = live.changed(), if live_due.is_none() => {
                live_due = Some(tokio::time::Instant::now() + t.live_coalesce);
                None
            },
            () = tokio::time::sleep_until(live_due.unwrap_or_else(tokio::time::Instant::now)), if live_due.is_some() => {
                live_due = None;
                live.mark_unchanged();
                Some(view.snapshot(project, &cloud.dir))
            },
            Ok(()) = paused.changed() => Some(view.snapshot(project, &cloud.dir)),
            Ok(()) = phone_changed.changed() => Some(view.snapshot(project, &cloud.dir)),
            Ok(()) = store_paused.changed() => Some(view.snapshot(project, &cloud.dir)),
            Ok(()) = commands_changed.changed() => {
                let now = view.commands_waiting_json(project);
                if now != commands_sent {
                    commands_sent = now;
                    Some(view.snapshot(project, &cloud.dir))
                } else {
                    None
                }
            },
        };
        let reply = reply.map(on_the_wire);
        #[cfg(test)]
        if let Some(reply) = &reply {
            hub_contract::sent(reply);
        }
        if let Some(reply) = reply
            && let Err(e) = tx.send(Message::text(reply.to_string())).await
        {
            return (1006, cause(&e));
        }
    }
}

/// The answer to a message from the hub, if it needs one. A command is checked and run (commands.rs), and said on the console;
/// `work_available` wakes the project's run loop; `watch` has a session's live steps sent (watching.rs); everything else is nothing to act on yet.
fn receive(
    text: &str,
    cloud: &Cloud,
    project: &str,
    seen: &mut Seen,
    pending: &mut HashMap<String, commands::Command>,
    watching: &mut Watching,
    log: &impl Fn(String),
) -> Option<Value> {
    let msg: Value = serde_json::from_str(text).ok()?;
    match msg.get("type").and_then(Value::as_str) {
        Some("command") => {}
        Some("work_available") => {
            // Only wakes the project's run loop; nothing runs and nothing is answered.
            cloud.view.work.wake(project);
            return None;
        }
        Some(kind @ ("watch" | "unwatch")) => {
            let session = msg.get("sessionId").and_then(Value::as_str)?;
            if kind == "watch" {
                watching.watch(session);
            } else {
                watching.unwatch(session);
            }
            return None;
        }
        Some("organisations_changed") => {
            // Their organisations, a plan or one of their projects' place changed: ask again now. A new project is among
            // them (auto-projects.md section 4.1 in Retaskable.com): the eligible list is read again too, so its stub and hub come now.
            cloud.organisations_due.notify_one();
            cloud.view.stubs.check_again();
            return None;
        }
        Some("owner_role") => {
            // The owner's role on the project: Allowed to release needs an admin (`release_gate`). It wakes the hello.
            if let Some(role) = msg.get("role").and_then(crate::release_gate::Role::read) {
                cloud.view.settings.gate().set_role(project, role);
            }
            return None;
        }
        Some("bug_reports") => {
            if let Some(bugs) = cloud.bugs.get(project) {
                bugs.consent_said(&msg);
            }
            return None;
        }
        Some("suggestions" | "suggestion_done") => {
            if let Some(bugs) = cloud.bugs.get(project) {
                bugs.ask_answered(&msg);
            }
            return None;
        }
        Some("bug_reported") => {
            if let Some(bugs) = cloud.bugs.get(project) {
                bugs.answered(&msg);
            }
            return None;
        }
        _ => return None,
    }
    let id = msg
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.len() <= 200)?;
    let field = |k: &str| {
        msg.get(k)
            .and_then(Value::as_str)
            .map(|s| truncate(s, 100))
            .unwrap_or_else(|| "?".into())
    };
    let mut args = msg.get("args").cloned().unwrap_or(Value::Null);
    commands::drop_foreign_ids(
        msg.get("name").and_then(Value::as_str),
        &mut args,
        cloud.view.item_commands.organisations.is_primary(&cloud.url),
    );
    let cmd = commands::Command {
        id: id.to_string(),
        name: field("name"),
        args,
        issued_by: field("issuedBy"),
        issued_at: msg.get("issuedAt").and_then(Value::as_i64).unwrap_or(0),
        expires_at: msg.get("expiresAt").and_then(Value::as_i64).unwrap_or(0),
    };
    let answer = if commands::is_release_page(&cmd.name) && !cloud.view.item_commands.cloud.is_primary(&cloud.url) {
        commands::refuse_other_cloud(&cmd)
    } else {
        commands::run(&cmd, project, seen, &cloud.view, cloud.exit.as_ref(), &cloud.dir)
    };
    if answer.get("type").and_then(Value::as_str) == Some(commands::PENDING) {
        // The loop settles it with the store and sends the ack or nack through `outbound`; it's said then.
        pending.insert(cmd.id.clone(), cmd);
        return None;
    }
    let outcome = if answer.get("type").and_then(Value::as_str) == Some("ack") {
        "done".to_string()
    } else {
        answer.get("reason").and_then(Value::as_str).unwrap_or("?").to_string()
    };
    settled(&cmd, &outcome, log);
    Some(answer)
}

/// What the hub takes of an answer: a `nack`'s reason is at most 2000 characters (`shared/cloud.ts`, counted in
/// UTF-16 units as JavaScript does), and the hub drops a longer one whole, leaving its command waiting.
pub(crate) fn on_the_wire(mut msg: Value) -> Value {
    const REASON_MAX: usize = 2000;
    if msg.get("type").and_then(Value::as_str) == Some("nack")
        && let Some(reason) = msg.get("reason").and_then(Value::as_str)
        && reason.encode_utf16().count() > REASON_MAX
    {
        let mut units = 0;
        let cut: String = reason
            .chars()
            .take_while(|c| {
                units += c.len_utf16();
                units <= REASON_MAX
            })
            .collect();
        msg["reason"] = Value::String(cut);
    }
    msg
}

fn settled(cmd: &commands::Command, outcome: &str, log: &impl Fn(String)) {
    log(format!("{} from {}: {outcome}", cmd.name, cmd.issued_by));
}

/// An `ack` or `nack` the loop sent for a command that was pending: said like one answered at once.
fn settle_pending(pending: &mut HashMap<String, commands::Command>, msg: &Value, log: &impl Fn(String)) {
    let id = msg.get("id").and_then(Value::as_str).unwrap_or_default();
    if let Some(cmd) = pending.remove(id) {
        let outcome = msg.get("reason").and_then(Value::as_str).unwrap_or("done");
        settled(&cmd, outcome, log);
    }
}
