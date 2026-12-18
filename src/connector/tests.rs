use std::collections::VecDeque;
use std::sync::Mutex as StdMutex;

use axum::{Json, Router, extract::State, routing::post};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};

use super::bug_link::BugOutcome;
use super::*;
use crate::link::FileStore;
use crate::telemetry::events::now_ms;
use crate::view::{CHORE_LANE_NOTE, NO_WORK_YET};

mod checks;
mod commands;
mod links;
mod live;
mod own_cloud;
mod release;
mod smoke;
mod stub_sockets;
mod watch;

/// A connection the fake hub took: the path and query it was asked for, the protocols offered, and the socket.
struct Accepted {
    uri: String,
    protocols: String,
    ws: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
}

/// A fake cloud: `/api/device/token` hands out access tokens a1, a2 … (and rotates the refresh token), and every
/// WebSocket it accepts comes out of the receiver.
#[allow(clippy::result_large_err)] // tungstenite's handshake callback returns its own error response
async fn cloud() -> (
    String,
    Arc<StdMutex<VecDeque<Value>>>,
    mpsc::UnboundedReceiver<Accepted>,
) {
    let refreshes = Arc::new(StdMutex::new(VecDeque::new()));
    async fn token(State(seen): State<Arc<StdMutex<VecDeque<Value>>>>, Json(body): Json<Value>) -> Json<Value> {
        let mut seen = seen.lock().unwrap();
        seen.push_back(body);
        let n = seen.len();
        Json(json!({ "access_token": format!("a{n}"), "refresh_token": format!("r{}", n + 1), "expires_in": 3600 }))
    }
    // The person's organisations: the first ask fails, so every test also goes through the retry.
    async fn organisations(
        State(asked): State<Arc<std::sync::atomic::AtomicUsize>>,
    ) -> (axum::http::StatusCode, Json<Value>) {
        if asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, Json(json!({})));
        }
        (
            axum::http::StatusCode::OK,
            Json(
                json!({ "organisations": [{ "id": 3, "slug": "acme", "name": "Acme", "avatarUrl": null }], "projects": {} }),
            ),
        )
    }
    let app = Router::new()
        .route("/api/device/token", post(token).with_state(refreshes.clone()))
        .route(
            "/api/agents/organisations",
            axum::routing::get(organisations).with_state(Arc::new(std::sync::atomic::AtomicUsize::new(0))),
        );
    let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(http, app).await.unwrap() });

    // The cloud serves both on one port: a POST goes on to the token endpoint, anything else is a socket.
    let (tx, rx) = mpsc::unbounded_channel();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut head = [0u8; 30];
            let got = stream.peek(&mut head).await.unwrap_or(0);
            if head[..got].starts_with(b"POST") || head[..got].starts_with(b"GET /api/agents/organisations") {
                // The token's POST and the organisations' GET: hand the bytes to the HTTP server.
                tokio::spawn(async move {
                    let mut upstream = tokio::net::TcpStream::connect(http_addr).await.unwrap();
                    let mut stream = stream;
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
                });
                continue;
            }
            let tx = tx.clone();
            tokio::spawn(async move {
                let seen = Arc::new(StdMutex::new((String::new(), String::new())));
                let kept = seen.clone();
                let callback = move |req: &Request, mut res: Response| {
                    let protocols = req
                        .headers()
                        .get("Sec-WebSocket-Protocol")
                        .and_then(|v| v.to_str().ok());
                    *kept.lock().unwrap() = (req.uri().to_string(), protocols.unwrap_or("").to_string());
                    res.headers_mut()
                        .insert("Sec-WebSocket-Protocol", HeaderValue::from_static(SUBPROTOCOL));
                    Ok(res)
                };
                if let Ok(ws) = tokio_tungstenite::accept_hdr_async(stream, callback).await {
                    let (uri, protocols) = seen.lock().unwrap().clone();
                    let _ = tx.send(Accepted { uri, protocols, ws });
                }
            });
        }
    });
    (format!("http://{addr}"), refreshes, rx)
}

fn timing() -> Timing {
    Timing {
        idle: Duration::from_millis(200),
        connect: Duration::from_secs(5),
        backoff: Duration::from_millis(10),
        stable: Duration::from_secs(30),
        live_coalesce: Duration::from_millis(100),
    }
}

fn view(projects: &[&str]) -> Arc<AgentView> {
    Arc::new(crate::test_support::agent_view(
        vec!["windows".into()],
        projects
            .iter()
            .map(|id| crate::test_support::project_view(id))
            .collect(),
        "9.9.9",
        2,
    ))
}

/// An `exit` that does nothing, for tests that don't send Restart.
fn noop_exit() -> Arc<Exit> {
    Arc::new(|_: i32| {})
}

fn linked(url: &str) -> (tempfile::TempDir, Arc<dyn TokenStore>) {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn TokenStore> = Arc::new(FileStore::new(dir.path().join("credentials.json"), "retaskable"));
    store.set(url, "r1").unwrap();
    (dir, store)
}

async fn next(rx: &mut mpsc::UnboundedReceiver<Accepted>) -> Accepted {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("a connection")
        .unwrap()
}

async fn read(a: &mut Accepted) -> Value {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(10), a.ws.next())
            .await
            .expect("a message");
        if let Message::Text(text) = msg.unwrap().unwrap() {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

/// The next message that isn't a heartbeat, which can land between any two.
async fn read_not_alive(a: &mut Accepted) -> Value {
    loop {
        let v = read(a).await;
        if v["type"] != "alive" {
            return v;
        }
    }
}

async fn close(a: &mut Accepted, code: u16) {
    let frame = CloseFrame {
        code: CloseCode::from(code),
        reason: "bye".into(),
    };
    a.ws.close(Some(frame)).await.unwrap();
}

#[tokio::test]
async fn each_project_connects_with_its_token_says_hello_and_sends_a_snapshot() {
    let (url, refreshes, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let c = Connector::start(
        &url,
        store.clone(),
        reqwest::Client::new(),
        view(&["one", "two"]),
        timing(),
        noop_exit(),
        dir.path(),
    );
    let mut first = next(&mut rx).await;
    assert_eq!(first.uri, "/api/agents/connect?project=one");
    assert_eq!(first.protocols, "retaskable, a1");
    let hello = read(&mut first).await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["machine"], "pc");
    assert_eq!(hello["agentVersion"], "9.9.9");
    assert_eq!(
        hello["project"],
        json!({ "githubRepo": "o/one", "backlogPath": "backlog", "codeHost": "github", "codeHostRef": "o/one" })
    );
    assert_eq!(hello["tags"], json!(["windows"]));
    let snapshot = read(&mut first).await;
    assert_eq!(snapshot["type"], "snapshot");
    assert_eq!(snapshot["state"]["orchestrator"]["status"], "paused");
    assert_eq!(snapshot["state"]["items"], json!([]));

    // The second project waits for the first, then shares its token: one refresh for both.
    let second = next(&mut rx).await;
    assert_eq!(second.uri, "/api/agents/connect?project=two");
    assert_eq!(second.protocols, "retaskable, a1");
    assert_eq!(refreshes.lock().unwrap().len(), 1);
    assert_eq!(store.get(&url).unwrap().as_deref(), Some("r2"));

    // A quiet spell: it says it's alive.
    assert_eq!(read(&mut first).await, json!({ "type": "alive" }));
    c.stop(Duration::from_secs(1)).await;
}

fn start_connector(url: &str, store: Arc<dyn TokenStore>, view: &Arc<AgentView>, dir: &std::path::Path) -> Connector {
    Connector::start(
        url,
        store,
        reqwest::Client::new(),
        view.clone(),
        timing(),
        noop_exit(),
        dir,
    )
}

#[tokio::test]
async fn every_open_project_connection_sends_a_new_hello_when_settings_are_saved() {
    let (url, _, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let view = view(&["one", "two"]);
    let c = start_connector(&url, store, &view, dir.path());
    let mut one = next(&mut rx).await;
    let mut two = next(&mut rx).await;
    for a in [&mut one, &mut two] {
        assert_eq!(read(a).await["type"], "hello");
        assert_eq!(read(a).await["type"], "snapshot");
    }
    view.settings.fire();
    for a in [&mut one, &mut two] {
        assert_eq!(read_not_alive(a).await["type"], "hello");
    }
    c.stop(Duration::from_secs(1)).await;
}

/// The organisation is named by slug at once, in the first hello, and the cloud's own id for it follows once the cloud has
/// said which organisations there are (the first ask fails here, and is asked again): the hello goes again, no restart.
#[tokio::test]
async fn a_hello_names_the_organisation_by_slug_and_goes_again_with_the_own_id_once_the_cloud_has_answered() {
    let (url, _, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let view = view(&["one"]);
    // The store picked it by slug; this cloud knows the organisation as 3 ("acme").
    view.item_commands.organisations.set("one", Some("acme".into()));
    let c = start_connector(&url, store, &view, dir.path());
    let mut a = next(&mut rx).await;
    let first = read(&mut a).await;
    assert_eq!(first["type"], "hello");
    assert_eq!(first["project"]["organisationSlug"], "acme", "{first}");
    assert!(first["project"].get("organisationId").is_none(), "{first}");
    assert_eq!(read(&mut a).await["type"], "snapshot");
    let again = read_not_alive(&mut a).await;
    assert_eq!(again["type"], "hello");
    assert_eq!(again["project"]["organisationSlug"], "acme");
    assert_eq!(again["project"]["organisationId"], 3);
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn the_snapshot_lists_the_lanes_and_is_sent_again_when_their_disk_use_changes() {
    let (url, _, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let view = view(&["one"]);
    let c = start_connector(&url, store, &view, dir.path());
    let mut first = next(&mut rx).await;
    read(&mut first).await; // hello
    let lanes = read(&mut first).await["state"]["lanes"].clone();
    assert_eq!(
        lanes,
        json!([
            { "k": 1, "diskGb": 0.0, "playing": false },
            { "k": 2, "diskGb": 0.0, "playing": false, "note": CHORE_LANE_NOTE },
        ])
    );
    view.lane_sizes.set("one", std::collections::BTreeMap::from([(1, 3.3)]));
    let mut again = read(&mut first).await;
    while again["type"] == "alive" {
        again = read(&mut first).await;
    }
    assert_eq!(again["type"], "snapshot");
    assert_eq!(again["state"]["lanes"][0]["diskGb"], 3.3);
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn the_snapshot_is_sent_again_when_the_local_model_goes_down_or_up() {
    let (url, _, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let local = crate::local_model::LocalModel::new(crate::config::LocalModelConfig {
        enabled: true,
        base_url: "http://localhost:1".into(),
        model: "m".into(),
    });
    local.mark_up_for_test();
    let mut v = crate::test_support::agent_view(vec!["windows".into()], vec![], "9.9.9", 2);
    v.local = local.clone();
    let c = start_connector(&url, store, &Arc::new(v), dir.path());
    let mut a = next(&mut rx).await;
    read(&mut a).await; // hello
    let first = read(&mut a).await;
    assert_eq!(first["type"], "snapshot");
    assert!(first["state"]["usage"].get("localDown").is_none(), "{first}");
    local.mark_down_for_test();
    assert!(local.signal_down(false));
    let down = read_not_alive(&mut a).await;
    assert_eq!(down["type"], "snapshot");
    assert_eq!(down["state"]["usage"]["localDown"], true);
    local.mark_up_for_test();
    assert!(!local.signal_down(true));
    let up = read_not_alive(&mut a).await;
    assert_eq!(up["type"], "snapshot");
    assert!(up["state"]["usage"].get("localDown").is_none(), "{up}");
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn before_setup_it_connects_to_its_own_hub() {
    let (url, _, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let c = Connector::start(
        &url,
        store,
        reqwest::Client::new(),
        view(&[]),
        timing(),
        noop_exit(),
        dir.path(),
    );
    let mut a = next(&mut rx).await;
    assert_eq!(a.uri, "/api/agents/connect");
    assert_eq!(read(&mut a).await["project"], Value::Null);
    assert_eq!(read(&mut a).await["state"]["orchestrator"]["status"], "setup");
    c.stop(Duration::from_secs(1)).await;
}

/// A fresh, still-valid command: callers override `name`/`args` as needed.
fn command(id: &str, name: &str, args: Value) -> Value {
    let now = now_ms();
    json!({
        "type": "command",
        "id": id,
        "name": name,
        "args": args,
        "issuedBy": "jc",
        "issuedAt": now,
        "expiresAt": now + 60_000,
    })
}

/// Starts a connector for one project ("one") with `exit`, and returns it once its hello and
/// snapshot have been read, ready for a test to send it a command. The returned `TempDir` must
/// be kept (as `_dir`): dropping it removes the credentials file the connector's still using.
async fn connected_project(exit: Arc<Exit>) -> (Connector, Accepted, tempfile::TempDir) {
    connected_with(view(&["one"]), exit).await
}

async fn connected_with(v: Arc<AgentView>, exit: Arc<Exit>) -> (Connector, Accepted, tempfile::TempDir) {
    let (url, _, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let c = Connector::start(&url, store, reqwest::Client::new(), v, timing(), exit, dir.path());
    let mut a = next(&mut rx).await;
    read(&mut a).await; // hello
    read(&mut a).await; // snapshot
    (c, a, dir)
}

#[tokio::test]
async fn an_unported_command_is_refused_with_a_nack() {
    let (c, mut a, _dir) = connected_project(noop_exit()).await;
    a.ws.send(Message::text(json!({ "type": "ping" }).to_string()))
        .await
        .unwrap();
    a.ws.send(Message::text(command("c1", "start_over", json!({})).to_string()))
        .await
        .unwrap();
    let nack = read(&mut a).await;
    assert_eq!(nack["type"], "nack");
    assert_eq!(nack["id"], "c1");
    assert_eq!(nack["reason"], "Not a command this agent takes yet: start_over");
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn every_command_is_answered_and_no_remote_log_is_written() {
    let (c, mut a, dir) = connected_project(noop_exit()).await;
    a.ws.send(Message::text(command("c1", "start_over", json!({})).to_string()))
        .await
        .unwrap();
    let nack = read(&mut a).await;
    assert_eq!(nack["reason"], "Not a command this agent takes yet: start_over");
    a.ws.send(Message::text(command("c2", "restart", json!({})).to_string()))
        .await
        .unwrap();
    assert_eq!(read(&mut a).await, json!({ "type": "ack", "id": "c2" }));
    c.stop(Duration::from_secs(1)).await;
    // The cloud's audit_log is the record; the agent keeps no file of its own (Retaskable.com #3192).
    assert!(!dir.path().join("remote.log").exists());
}

#[tokio::test]
async fn setup_check_acks_with_the_checks() {
    let mut v = view(&["one"]);
    Arc::get_mut(&mut v).unwrap().settings =
        crate::hello_settings::HelloSettings::new(std::path::PathBuf::new(), crate::env::Env::empty());
    let (c, mut a, dir) = connected_with(v, noop_exit()).await;
    a.ws.send(Message::text(command("c1", "setup_check", json!({})).to_string()))
        .await
        .unwrap();
    let mut ack = read(&mut a).await;
    while ack["type"] == "hello" {
        ack = read(&mut a).await; // the changed result resends hello, in either order
    }
    assert_eq!((ack["type"].as_str(), ack["id"].as_str()), (Some("ack"), Some("c1")));
    assert!(ack["result"]["git"].is_object());
    c.stop(Duration::from_secs(1)).await;
    assert!(!dir.path().join("remote.log").exists());
}

#[tokio::test]
async fn pause_and_resume_need_computer_true_or_the_site_answered_it_itself() {
    let (c, mut a, _dir) = connected_project(noop_exit()).await;

    a.ws.send(Message::text(command("c1", "pause", json!({})).to_string()))
        .await
        .unwrap();
    let nack = read_not_alive(&mut a).await;
    assert_eq!(
        nack["reason"],
        "retaskable.com answers this one itself; it doesn't take a computer."
    );

    a.ws.send(Message::text(
        command("c2", "pause", json!({ "computer": true })).to_string(),
    ))
    .await
    .unwrap();
    assert_eq!(read_not_alive(&mut a).await, json!({ "type": "ack", "id": "c2" }));
    let snapshot = read_not_alive(&mut a).await;
    assert_eq!(snapshot["type"], "snapshot");
    assert_eq!(
        snapshot["state"]["orchestrator"]["pausedReason"],
        "This computer is paused"
    );

    a.ws.send(Message::text(
        command("c3", "resume", json!({ "computer": true })).to_string(),
    ))
    .await
    .unwrap();
    assert_eq!(read_not_alive(&mut a).await, json!({ "type": "ack", "id": "c3" }));
    let snapshot = read_not_alive(&mut a).await;
    assert_eq!(snapshot["state"]["orchestrator"]["pausedReason"], NO_WORK_YET);
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn restart_acks_and_calls_exit_with_75() {
    let calls: Arc<StdMutex<Vec<i32>>> = Arc::new(StdMutex::new(Vec::new()));
    let kept = calls.clone();
    let exit: Arc<Exit> = Arc::new(move |code: i32| kept.lock().unwrap().push(code));
    let (c, mut a, _dir) = connected_project(exit).await;
    a.ws.send(Message::text(command("c1", "restart", json!({})).to_string()))
        .await
        .unwrap();
    assert_eq!(read(&mut a).await, json!({ "type": "ack", "id": "c1" }));
    assert_eq!(*calls.lock().unwrap(), vec![75]);
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_replayed_command_id_is_refused_the_second_time() {
    let (c, mut a, _dir) = connected_project(noop_exit()).await;
    let cmd = command("c1", "restart", json!({}));
    a.ws.send(Message::text(cmd.to_string())).await.unwrap();
    assert_eq!(read(&mut a).await, json!({ "type": "ack", "id": "c1" }));
    // The pending restart is a change to the snapshot, sent again.
    assert_eq!(
        read(&mut a).await["state"]["orchestrator"]["restart"]["step"],
        "waiting"
    );
    a.ws.send(Message::text(cmd.to_string())).await.unwrap();
    let nack = read(&mut a).await;
    assert_eq!(nack["reason"], "Already received: a command runs once.");
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn an_expired_command_is_refused() {
    let (c, mut a, _dir) = connected_project(noop_exit()).await;
    let issued_at = now_ms() - 61_000;
    let old = json!({
        "type": "command",
        "id": "c1",
        "name": "restart",
        "args": {},
        "issuedBy": "jc",
        "issuedAt": issued_at,
        "expiresAt": issued_at + 60_000,
    });
    a.ws.send(Message::text(old.to_string())).await.unwrap();
    let nack = read(&mut a).await;
    assert!(nack["reason"].as_str().unwrap().starts_with("Expired"));
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn it_reconnects_after_a_close_and_takes_a_fresh_token_when_its_one_expired() {
    let (url, refreshes, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let c = Connector::start(
        &url,
        store.clone(),
        reqwest::Client::new(),
        view(&["one"]),
        timing(),
        noop_exit(),
        dir.path(),
    );
    let mut a = next(&mut rx).await;
    close(&mut a, close::REPLACED).await;
    // Same token, after a backoff.
    let mut b = next(&mut rx).await;
    assert_eq!(b.protocols, "retaskable, a1");
    close(&mut b, close::TOKEN_EXPIRED).await;
    let c2 = next(&mut rx).await;
    assert_eq!(c2.protocols, "retaskable, a2");
    assert_eq!(refreshes.lock().unwrap()[1]["refresh_token"], "r2");
    assert_eq!(store.get(&url).unwrap().as_deref(), Some("r3"));
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn an_unlinked_agent_waits_and_connects_once_linked() {
    let (url, _, mut rx) = cloud().await;
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn TokenStore> = Arc::new(FileStore::new(dir.path().join("credentials.json"), "retaskable"));
    let c = Connector::start(
        &url,
        store.clone(),
        reqwest::Client::new(),
        view(&["one"]),
        timing(),
        noop_exit(),
        dir.path(),
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rx.recv())
            .await
            .is_err()
    );
    // `retaskable link` in a terminal: the next idle look finds the token.
    store.set(&url, "r1").unwrap();
    assert_eq!(next(&mut rx).await.protocols, "retaskable, a1");
    c.stop(Duration::from_secs(1)).await;
}

#[test]
fn backoff_doubles_to_sixty_times_its_unit_less_up_to_half() {
    let s = Duration::from_secs(1);
    assert_eq!(backoff(0, s, 0.0), s);
    assert_eq!(backoff(3, s, 0.0), Duration::from_secs(8));
    assert_eq!(backoff(10, s, 0.0), Duration::from_secs(60));
    assert_eq!(backoff(40, s, 0.0), Duration::from_secs(60));
    assert_eq!(backoff(1, s, 1.0), s);
    let r = random();
    assert!((0.0..1.0).contains(&r));
}

#[test]
fn the_socket_url_swaps_the_scheme_and_names_the_project() {
    assert_eq!(
        connect_url("https://retaskable.com", ""),
        "wss://retaskable.com/api/agents/connect"
    );
    assert_eq!(
        connect_url("http://localhost:8787", "a b"),
        "ws://localhost:8787/api/agents/connect?project=a+b"
    );
    assert_eq!(why(close::UNLINKED, ""), "the agent was unlinked");
    assert_eq!(why(1011, "oops"), "closed (1011: oops)");
}

#[tokio::test]
async fn work_available_wakes_the_projects_loop_and_is_not_answered() {
    let (url, _, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let v = view(&["one"]);
    let c = Connector::start(
        &url,
        store,
        reqwest::Client::new(),
        v.clone(),
        timing(),
        noop_exit(),
        dir.path(),
    );
    let mut a = next(&mut rx).await;
    read(&mut a).await; // hello
    read(&mut a).await; // snapshot
    let signal = v.work.signal("one");
    a.ws.send(Message::text(json!({ "type": "work_available" }).to_string()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), signal.notified())
        .await
        .expect("the loop was woken");
    // No answer: the next thing sent is the answer to a command sent after it.
    a.ws.send(Message::text(command("c1", "start_over", json!({})).to_string()))
        .await
        .unwrap();
    assert_eq!(read(&mut a).await["id"], "c1");
    c.stop(Duration::from_secs(1)).await;
}

/// A new project in one of the owner's organisations: the site sends `organisations_changed`, and the eligible list is
/// read again at once (auto-projects.md section 4.1 in Retaskable.com), not in up to 30 minutes.
#[tokio::test]
async fn organisations_changed_reads_the_eligible_projects_again() {
    let (url, _, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let v = view(&["one"]);
    let c = Connector::start(
        &url,
        store,
        reqwest::Client::new(),
        v.clone(),
        timing(),
        noop_exit(),
        dir.path(),
    );
    let mut a = next(&mut rx).await;
    read(&mut a).await; // hello
    read(&mut a).await; // snapshot
    a.ws.send(Message::text(json!({ "type": "organisations_changed" }).to_string()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), v.stubs.asked())
        .await
        .expect("the eligible list is read again");
    c.stop(Duration::from_secs(1)).await;
}

/// A connected project's bug link, with the hub's hello and snapshot read.
async fn bug_hub() -> (Connector, Accepted, Arc<BugLink>, tempfile::TempDir) {
    let (c, a, dir) = connected_project(noop_exit()).await;
    let link = c.bug_link("one").unwrap();
    (c, a, link, dir)
}

fn bug(same_as: Option<&str>) -> crate::triage::bug_report::BugReportMessage {
    crate::triage::bug_report::BugReportMessage {
        signature: "sig".into(),
        title: "A title".into(),
        details: "Details".into(),
        same_as: same_as.map(str::to_string),
    }
}

async fn said(a: &mut Accepted, msg: Value) {
    a.ws.send(Message::text(msg.to_string())).await.unwrap();
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

#[tokio::test]
async fn bug_consent_is_off_until_said_on_and_off_again_when_the_connection_closes() {
    let (c, mut a, link, _dir) = bug_hub().await;
    assert!(!link.consent());
    said(
        &mut a,
        json!({ "type": "bug_reports", "on": true, "known": [{ "id": "retaskable-bug-0123456789", "title": "T" }] }),
    )
    .await;
    until("on", || link.consent()).await;
    assert_eq!(link.known()[0].id, "retaskable-bug-0123456789");
    close(&mut a, 1000).await;
    until("off", || !link.consent()).await;
    assert!(link.known().is_empty());
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_bug_sent_while_on_is_answered_by_its_ref_and_same_as_must_be_listed() {
    let (c, mut a, link, _dir) = bug_hub().await;
    said(
        &mut a,
        json!({ "type": "bug_reports", "on": true, "known": [{ "id": "retaskable-bug-0123456789", "title": "T" }] }),
    )
    .await;
    until("on", || link.consent()).await;
    let sender = link.clone();
    let listed = tokio::spawn(async move { sender.send(&bug(Some("retaskable-bug-0123456789")), "1.0 (abc)").await });
    let sent = read_not_alive(&mut a).await;
    assert_eq!(sent["type"], "bug_report");
    assert_eq!(sent["sameAs"], "retaskable-bug-0123456789");
    assert_eq!(sent["version"], "1.0 (abc)");
    assert_eq!(sent["signature"], "sig");
    said(&mut a, json!({ "type": "bug_reported", "ref": "other", "ok": false })).await;
    said(
        &mut a,
        json!({ "type": "bug_reported", "ref": sent["ref"], "ok": true, "duplicate": true, "itemId": "retaskable-bug-0123456789" }),
    )
    .await;
    let BugOutcome::Answered(answer) = listed.await.unwrap() else {
        panic!("not answered")
    };
    assert!(answer.ok && answer.duplicate);
    assert_eq!(answer.item_id.as_deref(), Some("retaskable-bug-0123456789"));

    let sender = link.clone();
    let unlisted = tokio::spawn(async move { sender.send(&bug(Some("zzz")), "1.0").await });
    let sent = read_not_alive(&mut a).await;
    assert!(sent.get("sameAs").is_none());
    said(
        &mut a,
        json!({ "type": "bug_reported", "ref": sent["ref"], "ok": false, "reason": "no" }),
    )
    .await;
    let BugOutcome::Answered(answer) = unlisted.await.unwrap() else {
        panic!("not answered")
    };
    assert_eq!(answer.reason.as_deref(), Some("no"));
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_bug_sent_while_off_or_unanswered_is_not_sent_with_why() {
    let (c, mut a, link, _dir) = bug_hub().await;
    let BugOutcome::NotSent(why) = link.send(&bug(None), "1.0").await else {
        panic!("sent")
    };
    assert!(why.contains("agreed"));
    said(&mut a, json!({ "type": "bug_reports", "on": true })).await;
    until("on", || link.consent()).await;
    let quick = BugLink::new(Duration::from_millis(100));
    let (tx, mut rx) = mpsc::unbounded_channel();
    quick.opened(tx);
    quick.consent_said(&json!({ "on": true }));
    let BugOutcome::NotSent(why) = quick.send(&bug(None), "1.0").await else {
        panic!("sent")
    };
    assert!(why.contains("no answer"));
    assert_eq!(rx.recv().await.unwrap()["type"], "bug_report");
    quick.closed();
    let BugOutcome::NotSent(why) = quick.send(&bug(None), "1.0").await else {
        panic!("sent")
    };
    assert!(why.contains("isn't connected"));
    c.stop(Duration::from_secs(1)).await;
}

fn start_with(url: &str, store: Arc<dyn TokenStore>, dir: &std::path::Path, timing: Timing) -> Connector {
    Connector::start(
        url,
        store,
        reqwest::Client::new(),
        view(&["one"]),
        timing,
        noop_exit(),
        dir,
    )
}

async fn state_becomes(c: &Connector, want: CloudLink) {
    until(&format!("{want:?}"), || c.connected() == want).await;
}

#[tokio::test]
async fn a_fresh_connector_with_no_token_reads_not_linked() {
    let (url, _, _rx) = cloud().await;
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn TokenStore> = Arc::new(FileStore::new(dir.path().join("credentials.json"), "retaskable"));
    let c = start_with(&url, store, dir.path(), timing());
    assert_eq!(c.connected(), CloudLink::NotLinked);
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_token_reads_connected_while_the_cloud_accepts_and_offline_once_it_drops() {
    let (url, _, mut rx) = cloud().await;
    let (dir, store) = linked(&url);
    let slow = Timing {
        backoff: Duration::from_secs(5),
        ..timing()
    };
    let c = start_with(&url, store, dir.path(), slow);
    let mut a = next(&mut rx).await;
    state_becomes(&c, CloudLink::Connected).await;
    close(&mut a, close::REPLACED).await;
    state_becomes(&c, CloudLink::Offline).await;
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn invalid_grant_reads_unlinked_on_the_website_until_forgotten() {
    async fn refuse() -> (axum::http::StatusCode, Json<Value>) {
        (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_grant" })),
        )
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route("/api/device/token", post(refuse));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (dir, store) = linked(&url);
    let c = start_with(&url, store.clone(), dir.path(), timing());
    state_becomes(&c, CloudLink::UnlinkedOnTheWebsite).await;
    assert_eq!(store.get(&url).unwrap(), None);
    // It stays so while waiting.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(c.connected(), CloudLink::UnlinkedOnTheWebsite);
    c.forget().unwrap();
    assert_eq!(c.connected(), CloudLink::NotLinked);
    c.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn forget_deletes_the_token_closes_the_socket_and_leaves_other_clouds_connected() {
    let (url, _, mut rx) = cloud().await;
    let (url2, _, mut rx2) = cloud().await;
    let (dir, store) = linked(&url);
    store.set(&url2, "r1").unwrap();
    let c = start_with(&url, store.clone(), dir.path(), timing());
    let c2 = start_with(&url2, store.clone(), dir.path(), timing());
    let mut a = next(&mut rx).await;
    let _b = next(&mut rx2).await;
    state_becomes(&c, CloudLink::Connected).await;
    state_becomes(&c2, CloudLink::Connected).await;
    c.forget().unwrap();
    assert_eq!(store.get(&url).unwrap(), None);
    assert_eq!(c.connected(), CloudLink::NotLinked);
    // The socket is closed: the fake cloud's side ends.
    loop {
        match tokio::time::timeout(Duration::from_secs(10), a.ws.next())
            .await
            .expect("closed")
        {
            None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
            Some(Ok(_)) => {}
        }
    }
    // It doesn't reconnect, and the other cloud is still up and still has its token.
    assert!(
        tokio::time::timeout(Duration::from_millis(400), rx.recv())
            .await
            .is_err()
    );
    assert_eq!(c2.connected(), CloudLink::Connected);
    assert!(store.get(&url2).unwrap().is_some());
    // A later link reconnects it.
    store.set(&url, "r9").unwrap();
    next(&mut rx).await;
    c.stop(Duration::from_secs(1)).await;
    c2.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_refresh_that_lands_after_forget_stores_nothing() {
    use tokio::sync::Notify;
    #[derive(Clone)]
    struct Slow {
        arrived: Arc<Notify>,
        release: Arc<Notify>,
    }
    async fn token(State(s): State<Slow>) -> Json<Value> {
        s.arrived.notify_one();
        s.release.notified().await;
        Json(json!({ "access_token": "a1", "refresh_token": "r2", "expires_in": 3600 }))
    }
    let slow = Slow {
        arrived: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/api/device/token", post(token))
        .with_state(slow.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (dir, store) = linked(&url);
    let c = start_with(&url, store.clone(), dir.path(), timing());
    tokio::time::timeout(Duration::from_secs(10), slow.arrived.notified())
        .await
        .expect("a refresh under way");
    c.forget().unwrap();
    slow.release.notify_one();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(store.get(&url).unwrap(), None);
    assert_eq!(c.connected(), CloudLink::NotLinked);
    c.stop(Duration::from_secs(1)).await;
}
