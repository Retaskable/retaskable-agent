use std::sync::atomic::AtomicUsize;

use super::*;
use crate::view::PauseState;

#[derive(Default)]
pub(crate) struct FakeView {
    frames: Mutex<Vec<Frame>>,
    closed: AtomicBool,
    /// A real view to pass everything on to.
    pub(crate) forward: std::sync::OnceLock<Arc<dyn TrayView>>,
}
impl TrayView for FakeView {
    fn draw(&self, frame: &Frame) -> Result<()> {
        self.frames.lock().unwrap().push(frame.clone());
        self.forward.get().map_or(Ok(()), |v| v.draw(frame))
    }
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(v) = self.forward.get() {
            v.close();
        }
    }
}

struct FakeConn {
    state: Mutex<CloudLink>,
    forgot: AtomicUsize,
}
impl FakeConn {
    fn new(state: CloudLink) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(state),
            forgot: AtomicUsize::new(0),
        })
    }
}
impl CloudConn for FakeConn {
    fn connected(&self) -> CloudLink {
        *self.state.lock().unwrap()
    }
    fn forget(&self) -> Result<()> {
        self.forgot.fetch_add(1, Ordering::SeqCst);
        *self.state.lock().unwrap() = CloudLink::NotLinked;
        Ok(())
    }
}

pub(crate) struct FakeLinks {
    started: Mutex<Vec<String>>,
    pub(crate) backlog: Mutex<Option<BacklogWaiting>>,
    tx: tokio::sync::watch::Sender<u64>,
}
impl LinkRegistry for FakeLinks {
    fn waiting(&self, _: &str) -> Option<(String, String)> {
        None
    }
    fn flowing(&self, url: &str) -> bool {
        self.started.lock().unwrap().iter().any(|u| u == url)
    }
    fn start(&self, url: &str) -> bool {
        self.started.lock().unwrap().push(url.to_string());
        true
    }
    fn backlog(&self) -> Option<BacklogWaiting> {
        self.backlog.lock().unwrap().clone()
    }
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.tx.subscribe()
    }
}

#[derive(Default)]
struct FakeOpener {
    urls: Mutex<Vec<String>>,
    files: Mutex<Vec<PathBuf>>,
    notes: Mutex<Vec<String>>,
}
impl Opener for FakeOpener {
    fn open_url(&self, url: &str) -> Result<()> {
        self.urls.lock().unwrap().push(url.into());
        Ok(())
    }
    fn open_file(&self, file: &Path) -> Result<()> {
        self.files.lock().unwrap().push(file.into());
        Ok(())
    }
    fn notify(&self, text: &str) {
        self.notes.lock().unwrap().push(text.into());
    }
}

#[derive(Default)]
pub(crate) struct FakeQuit {
    pub(crate) now: AtomicUsize,
    codes: Mutex<Vec<i32>>,
}
impl Quit for FakeQuit {
    fn now(&self) {
        self.now.fetch_add(1, Ordering::SeqCst);
    }
    fn exit(&self, code: i32) {
        self.codes.lock().unwrap().push(code);
    }
}

struct FakeSettings(AtomicUsize);
impl SettingsLink for FakeSettings {
    fn settings_link(&self) -> String {
        format!(
            "http://127.0.0.1:4700/settings#t{}",
            self.0.fetch_add(1, Ordering::SeqCst)
        )
    }
}

pub(crate) struct Rig {
    pub(crate) agent: Arc<TrayAgent>,
    pub(crate) view: Arc<FakeView>,
    prod: Arc<FakeConn>,
    local: Arc<FakeConn>,
    pub(crate) links: Arc<FakeLinks>,
    opener: Arc<FakeOpener>,
    pub(crate) quit: Arc<FakeQuit>,
    sessions: Arc<AtomicUsize>,
    pub(crate) agent_view: Arc<AgentView>,
    restart: Arc<RestartState>,
    backlog_links: Arc<AtomicUsize>,
}

pub(crate) fn rig(release: bool) -> Rig {
    rig_with(release, None)
}

pub(crate) fn rig_with(release: bool, window: Option<Arc<dyn AppWindow>>) -> Rig {
    let projects = ["a", "b"]
        .iter()
        .map(|id| crate::test_support::project_view(id))
        .collect();
    let mut v = AgentView::blank();
    v.projects = projects;
    v.paused = PauseState::default();
    let agent_view = Arc::new(v);
    let (prod, local) = (FakeConn::new(CloudLink::Connected), FakeConn::new(CloudLink::Connected));
    let links = Arc::new(FakeLinks {
        started: Mutex::default(),
        backlog: Mutex::default(),
        tx: tokio::sync::watch::channel(0).0,
    });
    let (opener, quit, view) = (
        Arc::new(FakeOpener::default()),
        Arc::new(FakeQuit::default()),
        Arc::new(FakeView::default()),
    );
    let sessions = Arc::new(AtomicUsize::new(0));
    let restart = Arc::new(RestartState::default());
    let backlog_links = Arc::new(AtomicUsize::new(0));
    let (s, b) = (sessions.clone(), backlog_links.clone());
    let deps = TrayDeps {
        view: agent_view.clone(),
        clouds: vec![
            CloudSlot {
                name: "Production".into(),
                url: "https://retaskable.com".into(),
                conn: prod.clone(),
            },
            CloudSlot {
                name: "Local".into(),
                url: "http://localhost:8787".into(),
                conn: local.clone(),
            },
        ],
        links: links.clone(),
        sessions: Arc::new(move || s.load(Ordering::SeqCst)),
        restart: restart.clone(),
        opener: opener.clone(),
        quit: quit.clone(),
        settings: Arc::new(FakeSettings(AtomicUsize::new(0))),
        is_release: release,
        window,
        link_backlog: Arc::new(move || {
            b.fetch_add(1, Ordering::SeqCst);
        }),
    };
    let agent = TrayAgent::new(deps, view.clone());
    agent.refresh();
    Rig {
        agent,
        view,
        prod,
        local,
        links,
        opener,
        quit,
        sessions,
        agent_view,
        restart,
        backlog_links,
    }
}

fn last(r: &Rig) -> Frame {
    r.view.frames.lock().unwrap().last().unwrap().clone()
}

fn draws(r: &Rig) -> usize {
    r.view.frames.lock().unwrap().len()
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(60)).await;
}

#[tokio::test]
async fn redraws_on_the_tick_and_at_once_on_a_pause_change() {
    let r = rig(false);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(r.agent.clone().run_every(Duration::from_millis(500), rx));
    settle().await;
    let before = draws(&r);
    r.agent_view.paused.set("a", Some("x".into()));
    r.agent_view.paused.set("b", Some("x".into()));
    settle().await; // far under the tick: only the pause change can have drawn
    assert!(draws(&r) > before);
    assert!(last(&r).tooltip.contains("Paused"));
    let before = draws(&r);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(draws(&r) > before, "the tick draws again");
    tx.send(()).unwrap();
    task.await.unwrap();
    assert!(r.view.closed.load(Ordering::SeqCst));
}

#[test]
fn link_starts_the_flow_and_forget_forgets_only_that_cloud() {
    let r = rig(false);
    *r.local.state.lock().unwrap() = CloudLink::NotLinked;
    r.agent.refresh();
    r.agent.click("link.1.do");
    assert_eq!(*r.links.started.lock().unwrap(), ["http://localhost:8787"]);
    r.agent.click("link.0.do"); // Forget Production
    assert_eq!(r.prod.forgot.load(Ordering::SeqCst), 1);
    assert_eq!(r.local.forgot.load(Ordering::SeqCst), 0);
}

#[test]
fn open_on_opens_the_clouds_page_and_refuses_anything_not_http() {
    let r = rig(false);
    *r.local.state.lock().unwrap() = CloudLink::NotLinked;
    r.agent.refresh();
    r.agent.click("open");
    assert_eq!(*r.opener.urls.lock().unwrap(), ["https://retaskable.com/"]);
    r.agent.act(&Action::OpenUrl("file:///etc/passwd".into())).unwrap_err();
    r.agent.act(&Action::OpenUrl("javascript:alert(1)".into())).unwrap_err();
    assert_eq!(r.opener.urls.lock().unwrap().len(), 1);
}

#[test]
fn pause_pauses_every_project_and_resume_undoes_it() {
    let r = rig(false);
    r.agent.click("pause.until");
    assert!(r.agent_view.paused.reason("a").is_some() && r.agent_view.paused.reason("b").is_some());
    assert!(
        last(&r)
            .menu
            .flatten()
            .iter()
            .any(|i| i.id == "pause.resume" && !i.hidden)
    );
    r.agent.click("pause.resume");
    assert!(r.agent_view.paused.reason("a").is_none() && r.agent_view.paused.reason("b").is_none());
}

#[test]
fn a_pause_for_an_hour_resumes_by_itself_when_it_runs_out() {
    let r = rig(false);
    r.agent.click("pause.hour");
    let reason = r.agent_view.paused.reason("a").unwrap();
    assert!(reason.starts_with("paused from the tray until "), "{reason}");
    assert!(
        last(&r).menu.items[0].text.contains("back in"),
        "{}",
        last(&r).menu.items[0].text
    );
    // Still running its hour: a refresh leaves it paused.
    r.agent.refresh();
    assert!(r.agent_view.paused.reason("a").is_some());
    // An hour on: the next refresh resumes both.
    let past = crate::text::iso8601_ago(Duration::from_secs(5));
    for p in ["a", "b"] {
        r.agent_view
            .paused
            .set(p, Some(format!("paused from the tray until {past}")));
    }
    r.agent.refresh();
    assert!(r.agent_view.paused.reason("a").is_none() && r.agent_view.paused.reason("b").is_none());
    // A pause that was not timed is never ended by the clock.
    r.agent.click("pause.until");
    r.agent.refresh();
    assert!(r.agent_view.paused.reason("a").is_some());
}

#[test]
fn settings_opens_a_fresh_token_link_each_time() {
    let r = rig(false);
    r.agent.click("settings");
    r.agent.click("settings");
    let urls = r.opener.urls.lock().unwrap().clone();
    assert_eq!(urls.len(), 2);
    assert_ne!(urls[0], urls[1]);
    assert!(urls[0].starts_with("http://127.0.0.1:4700/settings#"));
}

#[test]
fn the_tray_has_no_more_menu_for_start_at_login_keep_awake_or_the_log() {
    // They are on the settings page's This computer card (agent-settings.md section 4.8).
    let r = rig(true);
    let frame = last(&r);
    let all = frame.menu.flatten();
    for gone in ["more", "machine", "start_at_login", "keep_awake", "open_log"] {
        assert!(!all.iter().any(|i| i.id == gone), "{gone}");
    }
    // A click on one of them does nothing.
    r.agent.click("start_at_login");
    r.agent.click("open_log");
    assert!(r.opener.files.lock().unwrap().is_empty());
}

#[test]
fn quit_now_closes_the_view_and_quits() {
    let r = rig(false);
    r.agent.click("quit");
    assert_eq!(r.quit.now.load(Ordering::SeqCst), 1);
    assert!(r.view.closed.load(Ordering::SeqCst));
}

#[test]
fn quit_when_idle_waits_for_running_work_then_exits_zero() {
    let r = rig(false);
    r.sessions.store(2, Ordering::SeqCst);
    r.agent.refresh();
    r.agent.click("quit_when_idle");
    assert!(last(&r).menu.items[0].text.contains("Quitting when idle (2 things)"));
    assert!(r.quit.codes.lock().unwrap().is_empty());
    let guard = r.restart.hold("a merge");
    r.sessions.store(0, Ordering::SeqCst);
    r.agent.refresh();
    assert!(r.quit.codes.lock().unwrap().is_empty(), "held work still runs");
    drop(guard);
    r.agent.refresh();
    r.agent.refresh();
    assert_eq!(*r.quit.codes.lock().unwrap(), [0]);
    assert_eq!(r.quit.now.load(Ordering::SeqCst), 0);
}

#[test]
fn a_click_on_a_hidden_or_greyed_item_does_nothing() {
    let r = rig(false); // not a release build: these are hidden
    r.agent.click("open_app");
    r.agent.click("quit_when_idle"); // hidden while nothing runs
    r.agent.click("link.2.do"); // no such cloud
    r.agent.click("status"); // greyed out
    assert!(r.opener.files.lock().unwrap().is_empty() && r.opener.urls.lock().unwrap().is_empty());
    assert!(r.links.started.lock().unwrap().is_empty());
    assert!(!r.quit.codes.lock().unwrap().contains(&0));
}

#[test]
fn the_notification_fires_once_per_wait() {
    let r = rig(false);
    assert!(r.opener.notes.lock().unwrap().is_empty());
    *r.links.backlog.lock().unwrap() = Some(BacklogWaiting::approve("https://store.example.com/link?code=A"));
    r.agent.refresh();
    r.agent.refresh();
    assert_eq!(r.opener.notes.lock().unwrap().len(), 1);
    assert!(r.opener.notes.lock().unwrap()[0].contains("store.example.com"));
    *r.links.backlog.lock().unwrap() = None;
    r.agent.refresh();
    *r.links.backlog.lock().unwrap() = Some(BacklogWaiting::unlinked(
        "store.example.com",
        "https://store.example.com/link",
    ));
    r.agent.refresh();
    assert_eq!(r.opener.notes.lock().unwrap().len(), 2);
    r.agent.click("request.backlog.do"); // Link again
    assert_eq!(r.backlog_links.load(Ordering::SeqCst), 1);
}

#[test]
fn a_project_paused_by_the_store_counts_as_paused() {
    let r = rig(false);
    for p in ["a", "b"] {
        r.agent_view
            .store_paused
            .set(p, crate::view::StorePause::Paused("Paused for everyone".into()));
    }
    r.agent.refresh();
    assert!(
        last(&r)
            .menu
            .flatten()
            .iter()
            .any(|i| i.id == "pause.resume" && !i.hidden)
    );
}

#[derive(Default)]
struct FakeWindow {
    opened: AtomicUsize,
    add_idea: AtomicUsize,
    settings: Mutex<Vec<String>>,
}

impl AppWindow for FakeWindow {
    fn open(&self) -> Result<()> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn add_idea(&self) -> Result<()> {
        self.add_idea.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn settings(&self, url: &str) -> Result<()> {
        self.settings.lock().unwrap().push(url.to_string());
        Ok(())
    }
}

#[test]
fn with_a_window_open_retaskable_and_settings_open_in_it_not_the_browser() {
    let w = Arc::new(FakeWindow::default());
    let r = rig_with(true, Some(w.clone()));
    r.agent.click("open_app");
    r.agent.click("settings");
    assert_eq!(w.opened.load(Ordering::SeqCst), 1);
    let urls = w.settings.lock().unwrap().clone();
    assert_eq!(urls.len(), 1);
    assert!(urls[0].starts_with("http://127.0.0.1:4700/settings#"));
    assert!(r.opener.urls.lock().unwrap().is_empty(), "nothing went to the browser");
}

#[test]
fn launched_signed_out_the_window_opens_once_on_its_sign_in() {
    let w = Arc::new(FakeWindow::default());
    let r = rig_with(true, Some(w.clone()));
    *r.prod.state.lock().unwrap() = CloudLink::NotLinked;
    r.agent.refresh();
    r.agent.refresh();
    assert_eq!(w.opened.load(Ordering::SeqCst), 1);
}

#[test]
fn launched_signed_in_the_window_stays_closed() {
    let w = Arc::new(FakeWindow::default());
    let r = rig_with(true, Some(w.clone()));
    r.agent.refresh();
    assert_eq!(w.opened.load(Ordering::SeqCst), 0);
}

#[cfg(unix)]
#[test]
fn opening_a_window_that_is_already_open_asks_it_to_come_to_the_front_and_never_starts_a_second() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    // A "window" that stays open and says each time it was started.
    let started = dir.path().join("started");
    let program = dir.path().join("fake-window");
    std::fs::write(
        &program,
        format!("#!/bin/sh\necho started >> '{}'\nexec sleep 30\n", started.display()),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let w = WindowProcess::new(
        program,
        "https://retaskable.com".into(),
        dir.path().join("pending-link.json"),
        "pc".into(),
    );
    let focus = dir.path().join("focus-window");
    w.open().unwrap();
    assert!(!focus.exists(), "a window that was just started is already in front");
    // The second press: no second window, and a request to the first.
    w.open().unwrap();
    assert!(focus.exists());
    // The one window says it started (a loaded machine can take a moment); a second would say so too.
    for _ in 0..100 {
        if started.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(std::fs::read_to_string(&started).unwrap().lines().count(), 1);
    // The settings window has its own file.
    w.settings("http://127.0.0.1:4700/settings#x").unwrap();
    w.settings("http://127.0.0.1:4700/settings#x").unwrap();
    assert!(dir.path().join("focus-settings").exists());
    for slot in [&w.app, &w.settings] {
        if let Some(c) = slot.lock().unwrap().as_mut() {
            let _ = c.kill();
        }
    }
}

#[test]
fn add_an_idea_asks_the_window_for_its_box_and_does_nothing_without_a_window() {
    let w = Arc::new(FakeWindow::default());
    let r = rig_with(true, Some(w.clone()));
    r.agent.click("add_idea");
    assert_eq!(w.add_idea.load(Ordering::SeqCst), 1);
    assert_eq!(
        w.opened.load(Ordering::SeqCst),
        0,
        "it is its own request, not a plain open"
    );
    let bare = rig(true);
    bare.agent.click("add_idea");
    assert!(bare.opener.urls.lock().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn a_window_already_open_is_told_add_idea_in_its_focus_file_and_a_new_one_is_started_with_it() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("fake-window");
    let seen = dir.path().join("start");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\necho \"$RETASKABLE_START\" > '{}'\nexec sleep 30\n",
            seen.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let w = WindowProcess::new(
        program,
        "https://retaskable.com".into(),
        dir.path().join("pending-link.json"),
        "pc".into(),
    );
    w.add_idea().unwrap();
    for _ in 0..100 {
        if seen.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(std::fs::read_to_string(&seen).unwrap().trim(), "add-idea");
    // The second press goes to the open window, in its file.
    w.add_idea().unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("focus-window")).unwrap(),
        "add-idea"
    );
    w.open().unwrap();
    assert_eq!(std::fs::read_to_string(dir.path().join("focus-window")).unwrap(), "");
    if let Some(c) = w.app.lock().unwrap().as_mut() {
        let _ = c.kill();
    }
}
