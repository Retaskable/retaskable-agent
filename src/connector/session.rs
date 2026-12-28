//! One project's connection to the cloud: the socket's URL, connecting, the hello and snapshot, and the session loop.
use super::*;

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
pub(super) async fn run(cloud: Arc<Cloud>, project: String, mut opened: Option<watch::Sender<bool>>) {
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

pub(super) fn why(code: u16, reason: &str) -> String {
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
pub(super) async fn connected(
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
                // Whether this computer takes sessions is in the snapshot too (`driveSourceRoot`): send it next.
                live_due = Some(tokio::time::Instant::now());
                Some(last_hello.clone())
            },
            Ok(()) = checks_changed.changed() => {
                last_hello = view.hello_on(project, &cloud.url).await;
                // The snapshot's `expertEngines` comes from the checks too: send it next (expert-chat.md).
                live_due = Some(tokio::time::Instant::now());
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
