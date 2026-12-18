//! The tray agent (tray/04-the-tray-agent.md sections 4.2 and 4.6), following `agent/src/trayAgent.ts`: reads the
//! running agent into a [`TrayInput`], computes the menu, icon and tooltip, draws them on a [`TrayView`] every 2
//! seconds and at once when a watched signal changes, and runs the action of the item as last shown when one is
//! chosen. Everything it does to the world is behind a small trait, so tests use fakes.
#[cfg(test)]
pub(crate) mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::menu::{Action, Menu, tray_menu};
use super::state::{BacklogWait, CloudInput, Exit, IconState, LinkState, TrayInput, icon_state, tooltip};
use crate::connector::{CloudHandle, CloudLink};
use crate::link::pending::{BacklogWaiting, Links};
use crate::restart::RestartState;
use crate::settings_server::SettingsServer;
use crate::start_at_login::StartAtLogin;
use crate::view::AgentView;

/// How often the menu is read again; it's also read at once on each change the agent announces.
pub const REFRESH: Duration = Duration::from_secs(2);
/// The reason a pause from the tray records.
const PAUSE_REASON: &str = "paused from the tray";
/// How long "For 1 hour" pauses for.
const PAUSE_HOUR: Duration = Duration::from_secs(3600);

/// What the view draws: the whole menu, the icon's state and the tooltip.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub menu: Menu,
    pub icon: IconState,
    pub tooltip: String,
}

/// What draws the menu: the tray helper or the terminal menu. It is given the whole frame each time and sends
/// only what changed.
pub trait TrayView: Send + Sync {
    fn draw(&self, frame: &Frame) -> Result<()>;
    fn close(&self);
}

/// One cloud's connector, as the tray reads and acts on it.
pub trait CloudConn: Send + Sync {
    fn connected(&self) -> CloudLink;
    fn forget(&self) -> Result<()>;
}

impl CloudConn for CloudHandle {
    fn connected(&self) -> CloudLink {
        CloudHandle::connected(self)
    }
    fn forget(&self) -> Result<()> {
        CloudHandle::forget(self)
    }
}

/// The links in progress: a cloud's code waiting, the shared backlog's approval, and starting a flow (which opens
/// the link page itself).
pub trait LinkRegistry: Send + Sync {
    /// The user code and its page while `url`'s flow waits; `flowing` is true from the start of a flow, before its code.
    fn waiting(&self, url: &str) -> Option<(String, String)>;
    fn flowing(&self, url: &str) -> bool;
    fn start(&self, url: &str) -> bool;
    fn backlog(&self) -> Option<BacklogWaiting>;
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64>;
}

impl LinkRegistry for Links {
    fn waiting(&self, url: &str) -> Option<(String, String)> {
        Links::waiting(self, url).map(|w| (w.user_code, w.page_url))
    }
    fn flowing(&self, url: &str) -> bool {
        !self.start_allowed(url)
    }
    fn start(&self, url: &str) -> bool {
        Links::start(self, url)
    }
    fn backlog(&self) -> Option<BacklogWaiting> {
        Links::backlog(self)
    }
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        Links::subscribe(self)
    }
}

/// What the tray does on the computer: open a page or a file, show a notification.
pub trait Opener: Send + Sync {
    /// Only ever called with an `http(s)` URL.
    fn open_url(&self, url: &str) -> Result<()>;
    fn open_file(&self, file: &Path) -> Result<()>;
    fn notify(&self, text: &str);
}

/// The OS's own: the default browser and app, without a shell.
pub struct SystemOpener;

impl Opener for SystemOpener {
    fn open_url(&self, url: &str) -> Result<()> {
        crate::link::open_url(url)
    }

    /// Explorer's on Windows, the default text editor on macOS, `xdg-open`'s on Linux.
    fn open_file(&self, file: &Path) -> Result<()> {
        #[cfg(target_os = "windows")]
        let mut cmd = crate::spawn::command("explorer.exe");
        #[cfg(target_os = "macos")]
        let mut cmd = {
            let mut c = crate::spawn::command("open");
            c.arg("-t");
            c
        };
        #[cfg(all(unix, not(target_os = "macos")))]
        let mut cmd = crate::spawn::command("xdg-open");
        cmd.arg(file)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        cmd.spawn().with_context(|| format!("opening {}", file.display()))?;
        Ok(())
    }

    fn notify(&self, text: &str) {
        crate::notify::notify(text);
    }
}

/// How the agent stops.
pub trait Quit: Send + Sync {
    /// Quit now: the agent's shutdown path (sessions stopped, their items go back as on any crash).
    fn now(&self);
    /// Quit when idle: the restart's exit, with 0 instead of 75.
    fn exit(&self, code: i32);
}

pub trait Login: Send + Sync {
    fn is_on(&self) -> bool;
    fn set(&self, on: bool) -> Result<()>;
}

impl Login for StartAtLogin {
    fn is_on(&self) -> bool {
        StartAtLogin::is_on(self)
    }
    fn set(&self, on: bool) -> Result<()> {
        StartAtLogin::set(self, on)
    }
}

/// Opens the install's window (one-install.md section 4a). Opening while it is already open brings it to the front and focuses it.
pub trait AppWindow: Send + Sync {
    /// `agent_link` is a one-time link to the agent's own page: the window uses it to sign in to the agent for the app's
    /// This computer settings (window_bridge.rs), never to show that page.
    fn open(&self, agent_link: &str) -> Result<()>;
    /// The agent's settings page, at `url` (a one-time link), in a window of its own.
    fn settings(&self, url: &str) -> Result<()>;
    /// Whether the Companion strip is shown now (window-prefs.md section 5).
    fn companion_shown(&self) -> bool {
        false
    }
    /// Shows or hides the Companion; with no window open, `show` opens one (signed in with `agent_link`) with it shown.
    fn companion(&self, _show: bool, _agent_link: &str) -> Result<()> {
        Ok(())
    }
    /// The agent is quitting: end the window and the Companion with it.
    fn close(&self) {}
    /// Whether the window asked the agent to quit (closing it with "keep running" off); taken once.
    fn quit_requested(&self) -> bool {
        false
    }
}

/// `retaskable-window` as a second process: started on a click, never twice at once, and never ended by the agent.
pub struct WindowProcess {
    program: PathBuf,
    /// The website this install belongs to: the window's sign-in goes there (`RETASKABLE_CLOUD_ORIGIN`).
    cloud_origin: String,
    /// Where the agent leaves the code waiting to link this computer (`RETASKABLE_LINK_FILE`), and this computer's name.
    link_file: PathBuf,
    machine: String,
    /// Where a window already open is asked to come to the front: a file it watches, one per window, in the folder beside `link_file`.
    focus_dir: PathBuf,
    app: Mutex<Option<std::process::Child>>,
}

impl WindowProcess {
    pub fn new(program: PathBuf, cloud_origin: String, link_file: PathBuf, machine: String) -> Self {
        Self {
            program,
            cloud_origin,
            focus_dir: link_file.parent().map(Path::to_path_buf).unwrap_or_default(),
            link_file,
            machine,
            app: Mutex::new(None),
        }
    }

    /// Starts the window unless the one in `slot` is still open, which is asked to come to the front (by the file named `focus`).
    fn start(
        &self,
        slot: &Mutex<Option<std::process::Child>>,
        focus: &str,
        asked: &str,
        configure: impl FnOnce(&mut std::process::Command),
    ) -> Result<()> {
        let mut child = slot.lock().unwrap_or_else(|e| e.into_inner());
        let focus_file = self.focus_dir.join(focus);
        if child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None))) {
            std::fs::write(&focus_file, asked)
                .with_context(|| format!("asking the open window to come forward ({})", focus_file.display()))?;
            return Ok(());
        }
        // A request left from before this window must not bring a new one forward a second time.
        let _ = std::fs::remove_file(&focus_file);
        let mut cmd = crate::spawn::command(&self.program);
        cmd.env("RETASKABLE_FOCUS_FILE", &focus_file);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        configure(&mut cmd);
        *child = Some(
            cmd.spawn()
                .with_context(|| format!("opening {}", self.program.display()))?,
        );
        Ok(())
    }
}

impl WindowProcess {
    fn running(&self) -> bool {
        self.app
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    /// Tells the open window something, as a line in `window-command` (it reads the file four times a second).
    fn command(&self, line: &str) -> Result<()> {
        use std::io::Write;
        let file = self.focus_dir.join(crate::window_bridge::COMMAND_FILE);
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .with_context(|| format!("asking the window ({})", file.display()))?;
        writeln!(out, "{line}")?;
        Ok(())
    }
}

impl AppWindow for WindowProcess {
    fn companion_shown(&self) -> bool {
        self.running() && crate::window_prefs::load_quiet(&self.focus_dir).companion.on
    }

    fn companion(&self, show: bool, agent_link: &str) -> Result<()> {
        if self.running() {
            return self.command(if show { "companion-show" } else { "companion-hide" });
        }
        if !show {
            return Ok(());
        }
        crate::window_bridge::leave_link(&self.focus_dir.join(crate::window_bridge::LINK_FILE), agent_link)
            .with_context(|| "leaving the window its way in to this computer's settings")?;
        self.start(&self.app, "focus-window", "", |c| {
            c.env("RETASKABLE_CLOUD_ORIGIN", &self.cloud_origin)
                .env("RETASKABLE_LINK_FILE", &self.link_file)
                .env("RETASKABLE_MACHINE", &self.machine)
                .env(
                    "RETASKABLE_AGENT_LINK_FILE",
                    self.focus_dir.join(crate::window_bridge::LINK_FILE),
                )
                .env("RETASKABLE_COMPANION", "show");
        })
    }

    fn close(&self) {
        if self.running() {
            let _ = self.command("quit");
        }
    }

    fn quit_requested(&self) -> bool {
        let file = self.focus_dir.join(crate::window_bridge::QUIT_FILE);
        file.exists() && std::fs::remove_file(&file).is_ok()
    }

    fn open(&self, agent_link: &str) -> Result<()> {
        // Left in a file only this user reads, not in the environment or the arguments, which other programs can list; a window
        // that is already open reads it again when its sign-in to the agent runs out (window_bridge.rs).
        crate::window_bridge::leave_link(&self.focus_dir.join(crate::window_bridge::LINK_FILE), agent_link)
            .with_context(|| "leaving the window its way in to this computer's settings")?;
        self.start(&self.app, "focus-window", "", |c| {
            c.env("RETASKABLE_CLOUD_ORIGIN", &self.cloud_origin)
                .env("RETASKABLE_LINK_FILE", &self.link_file)
                .env(
                    "RETASKABLE_AGENT_LINK_FILE",
                    self.focus_dir.join(crate::window_bridge::LINK_FILE),
                )
                .env("RETASKABLE_MACHINE", &self.machine);
        })
    }

    /// This computer's settings are a page of the app (settings-in-app.md): the app's window, opened on it (or turned to it when
    /// already open). The one-time link is left in a file for the window's bridge, never in the environment or the arguments.
    fn settings(&self, url: &str) -> Result<()> {
        crate::window_bridge::leave_link(&self.focus_dir.join(crate::window_bridge::LINK_FILE), url)
            .with_context(|| "leaving the window its way in to this computer's settings")?;
        self.start(&self.app, "focus-window", crate::window_app::SETTINGS_PATH, |c| {
            c.env("RETASKABLE_CLOUD_ORIGIN", &self.cloud_origin)
                .env("RETASKABLE_LINK_FILE", &self.link_file)
                .env("RETASKABLE_MACHINE", &self.machine)
                .env(
                    "RETASKABLE_AGENT_LINK_FILE",
                    self.focus_dir.join(crate::window_bridge::LINK_FILE),
                )
                .env("RETASKABLE_OPEN_PATH", crate::window_app::SETTINGS_PATH);
        })
    }
}

/// The computer's own settings page link, a new one-time token each call.
pub trait SettingsLink: Send + Sync {
    fn settings_link(&self) -> String;
}

impl SettingsLink for SettingsServer {
    fn settings_link(&self) -> String {
        SettingsServer::settings_link(self)
    }
}

/// One cloud the tray lists.
pub struct CloudSlot {
    pub name: String,
    /// No trailing slash.
    pub url: String,
    pub conn: Arc<dyn CloudConn>,
}

/// What the tray reads and acts on.
pub struct TrayDeps {
    pub view: Arc<AgentView>,
    pub clouds: Vec<CloudSlot>,
    pub links: Arc<dyn LinkRegistry>,
    /// Sessions running now.
    pub sessions: Arc<dyn Fn() -> usize + Send + Sync>,
    pub restart: Arc<RestartState>,
    pub opener: Arc<dyn Opener>,
    pub quit: Arc<dyn Quit>,
    pub settings: Arc<dyn SettingsLink>,
    /// A release build: Open Retaskable. (Start at login, Keep awake and the log are on the settings page.)
    pub is_release: bool,
    /// The install's own window, when `retaskable-window` is beside the executable.
    pub window: Option<Arc<dyn AppWindow>>,
    /// Link the shared backlog's store again.
    pub link_backlog: Arc<dyn Fn() + Send + Sync>,
}

pub struct TrayAgent {
    deps: TrayDeps,
    view: Arc<dyn TrayView>,
    /// Each item's action as last shown, so a click does what the person saw.
    actions: Mutex<HashMap<String, Action>>,
    quitting: AtomicBool,
    exited: AtomicBool,
    backlog_notified: AtomicBool,
    prompted: AtomicBool,
    /// Serialises reads and draws, so the last read is the last drawn.
    drawing: Mutex<()>,
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split('/').next().unwrap_or(rest).to_string()
}

fn is_linked_state(l: &LinkState) -> bool {
    matches!(l, LinkState::Connected | LinkState::Offline)
}

impl TrayAgent {
    pub fn new(deps: TrayDeps, view: Arc<dyn TrayView>) -> Arc<Self> {
        Arc::new(Self {
            deps,
            view,
            actions: Mutex::default(),
            quitting: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            backlog_notified: AtomicBool::new(false),
            prompted: AtomicBool::new(false),
            drawing: Mutex::default(),
        })
    }

    fn cloud_input(&self, slot: &CloudSlot) -> CloudInput {
        let waiting = self.deps.links.waiting(&slot.url);
        let link = if let Some((code, _)) = &waiting {
            LinkState::Waiting {
                code: Some(code.clone()),
            }
        } else if self.deps.links.flowing(&slot.url) {
            LinkState::Waiting { code: None }
        } else {
            match slot.conn.connected() {
                CloudLink::NotLinked => LinkState::NotLinked,
                CloudLink::Offline => LinkState::Offline,
                CloudLink::Connected => LinkState::Connected,
                CloudLink::UnlinkedOnTheWebsite => LinkState::UnlinkedOnTheWebsite,
            }
        };
        CloudInput {
            name: slot.name.clone(),
            url: slot.url.clone(),
            host: host_of(&slot.url),
            link_page: waiting.map(|(_, page)| page),
            link,
        }
    }

    pub fn input(&self) -> TrayInput {
        let projects = &self.deps.view.projects;
        let step = self.deps.restart.step();
        let exit = if self.quitting.load(Ordering::SeqCst) {
            Exit::QuittingWhenIdle
        } else if step.is_some() {
            Exit::RestartingForNewCode
        } else {
            Exit::None
        };
        TrayInput {
            clouds: self.deps.clouds.iter().map(|c| self.cloud_input(c)).collect(),
            all_paused: projects.iter().all(|p| self.deps.view.pause_reason(&p.id).is_some()),
            sessions: (self.deps.sessions)(),
            has_project: !projects.is_empty(),
            exit,
            backlog: self.deps.links.backlog().map(|b| BacklogWait {
                host: host_of(&b.page_url),
                unlinked: b.label.starts_with("Unlinked on"),
                link_page: Some(b.page_url),
            }),
            is_release: self.deps.is_release,
            has_window: self.deps.window.is_some(),
            companion: self.deps.window.as_ref().map(|w| w.companion_shown()),
            machine: self.deps.view.machine.clone(),
            signing_in: self
                .deps
                .view
                .setup
                .as_ref()
                .and_then(|s| s.signing_in())
                .map(str::to_string),
            spend: {
                let ids = projects.iter().map(|p| p.id.as_str());
                let (mut today, mut daily) = (0.0_f64, 0.0_f64);
                for id in ids {
                    let (spent, cap) = self.deps.view.settings.spend_today(id);
                    today += spent;
                    daily = daily.max(cap);
                }
                let cents = |d: f64| (d.max(0.0) * 100.0).round() as u64;
                Some(super::state::Spend {
                    today_cents: cents(today),
                    daily_cents: cents(daily),
                })
            },
            resumes_in: self.timed_pause_left(),
            attention: {
                let live = self.deps.view.live.snapshot();
                let cutoff = crate::text::iso8601_ago(super::state::ATTENTION_AFTER);
                super::state::attention(
                    live.projects
                        .values()
                        .filter_map(|p| p.store_error.as_ref())
                        .map(|f| (f.since.as_str(), f.message.as_str())),
                    &cutoff,
                )
            },
        }
    }

    /// When the pause from the tray was a timed one: how long it has left (zero once due).
    fn timed_pause_left(&self) -> Option<Duration> {
        let until = self
            .deps
            .view
            .projects
            .iter()
            .filter_map(|p| self.deps.view.paused.reason(&p.id))
            .filter_map(|r| {
                r.strip_prefix(PAUSE_REASON)?
                    .strip_prefix(" until ")
                    .map(str::to_string)
            })
            .filter_map(|t| time::OffsetDateTime::parse(&t, &time::format_description::well_known::Rfc3339).ok())
            .max()?;
        let left = until - time::OffsetDateTime::now_utc();
        Some(Duration::try_from(left).unwrap_or(Duration::ZERO))
    }

    /// A timed pause that has run out resumes the projects it paused.
    fn resume_if_due(&self) {
        if self.timed_pause_left() != Some(Duration::ZERO) {
            return;
        }
        for p in &self.deps.view.projects {
            if self
                .deps
                .view
                .paused
                .reason(&p.id)
                .is_some_and(|r| r.starts_with(&format!("{PAUSE_REASON} until ")))
            {
                self.deps.view.paused.set(&p.id, None);
            }
        }
    }

    /// The agent as it is now, and the frame it draws; the frame's items are what a click then runs.
    fn read(&self) -> (TrayInput, Frame) {
        let input = self.input();
        let menu = tray_menu(&input);
        *self.actions.lock().unwrap() = menu
            .flatten()
            .into_iter()
            .filter(|i| i.enabled && !i.hidden)
            .filter_map(|i| Some((i.id.clone(), i.action.clone()?)))
            .collect();
        let frame = Frame {
            icon: icon_state(&input),
            tooltip: tooltip(&input),
            menu,
        };
        (input, frame)
    }

    /// The first frame, for a view that has to show something before it is ready.
    pub fn frame(&self) -> Frame {
        let _guard = self.drawing.lock().unwrap();
        self.read().1
    }

    /// Reads the agent again and draws it. Notifies once when the backlog starts waiting, and exits 0 when a
    /// Quit when idle finds nothing running.
    pub fn refresh(&self) {
        let _guard = self.drawing.lock().unwrap();
        self.resume_if_due();
        let (input, frame) = self.read();
        // Launched signed out: the window opens once on its sign-in.
        let signed_out =
            input.has_window && input.is_release && input.clouds.first().is_some_and(|c| !is_linked_state(&c.link));
        if signed_out
            && !self.prompted.swap(true, Ordering::SeqCst)
            && let Some(w) = &self.deps.window
            && let Err(e) = w.open(&self.deps.settings.settings_link())
        {
            tracing::warn!("tray: couldn't open the sign-in window: {e:#}");
        }
        // Closing the window with "keep running" off asks the agent to quit too.
        if self.deps.window.as_ref().is_some_and(|w| w.quit_requested()) {
            self.view.close();
            self.deps.quit.now();
            return;
        }
        if let Err(e) = self.view.draw(&frame) {
            tracing::warn!("tray: couldn't update the menu: {e:#}");
        }
        match &input.backlog {
            Some(b) if !self.backlog_notified.swap(true, Ordering::SeqCst) => self.deps.opener.notify(&format!(
                "Approve this computer on {}, open in your browser. It's in the tray's Waiting for you too.",
                b.host
            )),
            None => self.backlog_notified.store(false, Ordering::SeqCst),
            _ => {}
        }
        if self.quitting.load(Ordering::SeqCst)
            && input.sessions == 0
            && self.deps.restart.held().is_empty()
            && !self.exited.swap(true, Ordering::SeqCst)
        {
            tracing::info!("tray: nothing is running, quitting");
            self.view.close();
            self.deps.quit.exit(0);
        }
    }

    /// Draws every [`REFRESH`] and at once when pause, a restart or a link changes; ends when `stop` fires.
    pub async fn run(self: Arc<Self>, stop: tokio::sync::oneshot::Receiver<()>) {
        self.run_every(REFRESH, stop).await;
    }

    pub async fn run_every(self: Arc<Self>, every: Duration, mut stop: tokio::sync::oneshot::Receiver<()>) {
        let mut paused = self.deps.view.paused.subscribe();
        let mut restart = self.deps.restart.subscribe();
        let mut links = self.deps.links.subscribe();
        let mut tick = tokio::time::interval(every);
        loop {
            tokio::select! {
                _ = &mut stop => break,
                _ = tick.tick() => {}
                _ = paused.changed() => {}
                _ = restart.changed() => {}
                _ = links.changed() => {}
            }
            self.refresh();
        }
        self.view.close();
    }

    /// A chosen item, by id: runs its action as last shown; a greyed-out or hidden item does nothing.
    pub fn click(&self, id: &str) {
        let action = self.actions.lock().unwrap().get(id).cloned();
        if let Some(action) = action {
            if let Err(e) = self.act(&action) {
                tracing::warn!("tray: {action:?} failed: {e:#}");
            }
            self.refresh();
        }
    }

    /// A choice the view already resolved to its action (the helper tells which item, and checks it as last shown).
    pub fn choose(&self, action: &Action) {
        if let Err(e) = self.act(action) {
            tracing::warn!("tray: {action:?} failed: {e:#}");
        }
        self.refresh();
    }

    fn open(&self, url: &str) -> Result<()> {
        if !url.starts_with("http://") && !url.starts_with("https://") {
            bail!("not a web address: {url}");
        }
        self.deps.opener.open_url(url)
    }

    fn act(&self, action: &Action) -> Result<()> {
        match action {
            Action::Link(url) => {
                self.deps.links.start(url);
            }
            Action::LinkBacklog => (self.deps.link_backlog)(),
            Action::OpenUrl(url) => self.open(url)?,
            Action::OpenWindow => {
                if let Some(w) = &self.deps.window {
                    w.open(&self.deps.settings.settings_link())?;
                }
            }
            Action::Companion(show) => {
                if let Some(w) = &self.deps.window {
                    w.companion(*show, &self.deps.settings.settings_link())?;
                }
            }
            Action::Pause | Action::PauseHour | Action::Resume => {
                let reason = match action {
                    Action::Pause => Some(PAUSE_REASON.to_string()),
                    Action::PauseHour => Some(format!("{PAUSE_REASON} until {}", crate::text::iso8601_in(PAUSE_HOUR))),
                    _ => None,
                };
                for p in &self.deps.view.projects {
                    self.deps.view.paused.set(&p.id, reason.clone());
                }
            }
            Action::Settings => match &self.deps.window {
                Some(w) => w.settings(&self.deps.settings.settings_link())?,
                None => self.open(&self.deps.settings.settings_link())?,
            },
            Action::QuitWhenIdle => self.quitting.store(true, Ordering::SeqCst),
            Action::QuitNow => {
                if let Some(w) = &self.deps.window {
                    w.close();
                }
                self.view.close();
                self.deps.quit.now();
            }
        }
        Ok(())
    }
}
