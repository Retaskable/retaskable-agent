//! `retaskable-window`: the app, in a window of its own (docs/specs/one-install.md), a second process of the same install
//! that the agent's tray opens. It shows the app that ships with the install, from a local origin, never a website: the
//! app's own sign-in screen when nobody is signed in. The one way to the agent is the bridge for This computer's settings
//! (window_bridge.rs), and the injected script only says who the window is; and any link to
//! elsewhere opens in the person's browser. Closing the window never stops the agent.
//!
//! The app's files are the folder `app/` beside this executable (a `.app`'s `Contents/Resources/app`), or `RETASKABLE_APP_DIR`.
//! Built with `--features window`.
use std::borrow::Cow;
use std::path::{Path, PathBuf};

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use retaskable_agent::window_app::{
    APP_ORIGIN, SIGNED_IN_PAGE, asset_for, init_script, link_event_script, nav_allowed, open_path, pending_link,
    settings_origin, sign_in_code, sign_in_event_script,
};
use retaskable_agent::window_bridge::{Bridge, COMMAND_FILE, MORE_SETTINGS, PREFIX, QUIT_FILE};
use retaskable_agent::window_login::Login;
use retaskable_agent::window_prefs::{
    self, COMPANION_MISSING, Can, Mode, Rect, Size, WindowPrefs, background_script, companion_fallback_script,
    origin_allowed, start_place,
};
use retaskable_agent::window_routes::{Effect, handle_window_route, is_window_path};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::monitor::MonitorHandle;
use tao::window::{Fullscreen, Window, WindowBuilder};
use wry::http::{Response, StatusCode, header::CONTENT_TYPE};
use wry::{WebView, WebViewBuilder};

const MISSING: &str = "<!doctype html><meta charset=utf-8><title>Retaskable</title><body style=\"font:16px system-ui;margin:3rem\"><h1>The app files are missing</h1><p>Reinstall Retaskable to get them back.</p>";

/// Where the app's files are: `RETASKABLE_APP_DIR`, else `app/` beside the executable, else a `.app`'s Resources.
fn app_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("RETASKABLE_APP_DIR") {
        return Some(PathBuf::from(dir));
    }
    let exe = std::env::current_exe().ok()?;
    let here = exe.parent()?;
    [here.join("app"), here.join("../Resources/app")]
        .into_iter()
        .find(|d| d.join("index.html").is_file())
}

/// Open a link the window won't show in the person's own browser. Only web addresses leave the window.
fn open_outside(url: &str) {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    #[cfg(target_os = "macos")]
    let _ = retaskable_agent::spawn::command("open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = retaskable_agent::spawn::command("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = retaskable_agent::spawn::command("xdg-open").arg(url).spawn();
}

fn answer(root: &Option<PathBuf>, path: &str) -> Response<Cow<'static, [u8]>> {
    let page = |status: StatusCode, kind: &str, body: Cow<'static, [u8]>| {
        Response::builder()
            .status(status)
            .header(CONTENT_TYPE, kind)
            .body(body)
            .expect("a response with a status and a type")
    };
    let Some(root) = root else {
        return page(
            StatusCode::NOT_FOUND,
            "text/html; charset=utf-8",
            Cow::Borrowed(MISSING.as_bytes()),
        );
    };
    match asset_for(root, path).and_then(|(file, kind)| read(&file).map(|bytes| (bytes, kind))) {
        Some((bytes, kind)) => page(StatusCode::OK, kind, Cow::Owned(bytes)),
        None => page(
            StatusCode::NOT_FOUND,
            "text/plain; charset=utf-8",
            Cow::Borrowed(b"Not found"),
        ),
    }
}

/// Takes the sign-in code the system browser brings back to this computer's loopback address (spec section 3) and hands it to the
/// page as an event. One request at a time, read with a short timeout and only its first line; whatever is not `GET /auth?code=` gets
/// a plain 404 and goes nowhere. The code is never logged. Ends when the window does.
fn listen(listener: TcpListener, proxy: EventLoopProxy<Msg>) {
    for stream in listener.incoming().flatten() {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        if let Some(code) = first_line(&stream).as_deref().and_then(sign_in_code) {
            let _ = reply(stream, 200, SIGNED_IN_PAGE);
            if proxy.send_event(Msg::SignIn(code)).is_err() {
                return;
            }
        } else {
            let _ = reply(stream, 404, "Not found");
        }
    }
}

/// What the window's helpers tell its event loop.
enum Msg {
    /// The sign-in code the system browser brought back.
    SignIn(String),
    /// The code waiting to link this computer (`pending-link.json`), until the agent takes the file away.
    Link(String),
    /// "Open Retaskable" was pressed while this window is open: bring it to the front and focus it.
    Focus(Option<&'static str>),
    /// The preferences changed (a route, or the tray): apply what is in the shared prefs and save them.
    Apply,
    /// The tray asked for the Companion to be shown or hidden.
    Companion(bool),
    /// The tray is quitting: end this window and the Companion.
    Quit,
}

/// Watches the file the agent writes to ask an open window to come forward (`RETASKABLE_FOCUS_FILE`): four times a second, takes the file
/// away and says so.
fn watch_focus(file: PathBuf, proxy: EventLoopProxy<Msg>) {
    loop {
        if file.exists() {
            let asked = std::fs::read_to_string(&file).ok();
            let _ = std::fs::remove_file(&file);
            if proxy
                .send_event(Msg::Focus(asked.as_deref().and_then(open_path)))
                .is_err()
            {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Un-minimises, shows and focuses the window, in front of whatever else is open.
fn bring_forward(window: &tao::window::Window) {
    window.set_minimized(false);
    window.set_visible(true);
    window.set_focus();
}

/// Reads the agent's `pending-link.json` (`RETASKABLE_LINK_FILE`) every couple of seconds and hands the code on while it is there.
fn watch_link(file: PathBuf, proxy: EventLoopProxy<Msg>) {
    // The Chat Agent leaves its own beside it, in `chat/`.
    let chat = file
        .parent()
        .zip(file.file_name())
        .map(|(dir, name)| dir.join("chat").join(name));
    let files: Vec<PathBuf> = std::iter::once(file).chain(chat).collect();
    loop {
        for f in &files {
            if let Some(code) = std::fs::read_to_string(f).ok().as_deref().and_then(pending_link)
                && proxy.send_event(Msg::Link(code)).is_err()
            {
                return;
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn first_line(stream: &TcpStream) -> Option<String> {
    let mut line = String::new();
    // A request line is short; one that is not is not ours.
    BufReader::new(stream.take(2048)).read_line(&mut line).ok()?;
    Some(line)
}

fn reply(mut stream: TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    let reason = if status == 200 { "OK" } else { "Not Found" };
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn read(file: &Path) -> Option<Vec<u8>> {
    std::fs::read(file).ok()
}

/// `retaskable-window --settings`: the agent's own settings page in a window of its own, at the address `RETASKABLE_SETTINGS_URL`
/// gives (one-install.md section 3). It shows that origin and nothing else.
fn settings_window() -> anyhow::Result<()> {
    let url = std::env::var("RETASKABLE_SETTINGS_URL").unwrap_or_default();
    let origin = settings_origin(&url).ok_or_else(|| anyhow::anyhow!("that is not the agent's settings page"))?;
    let event_loop = EventLoopBuilder::<Msg>::with_user_event().build();
    if let Some(file) = std::env::var_os("RETASKABLE_FOCUS_FILE") {
        let proxy = event_loop.create_proxy();
        std::thread::spawn(move || watch_focus(PathBuf::from(file), proxy));
    }
    let window = WindowBuilder::new()
        .with_title("Retaskable settings")
        .with_inner_size(LogicalSize::new(1000.0, 760.0))
        .build(&event_loop)?;
    let builder = WebViewBuilder::new()
        .with_url(url)
        .with_navigation_handler(move |u| {
            let same = u == origin
                || u.strip_prefix(origin.as_str())
                    .is_some_and(|r| r.starts_with('/') || r.starts_with('#') || r.starts_with('?'));
            if !same {
                open_outside(&u);
            }
            same
        })
        .with_new_window_req_handler(|u, _| {
            open_outside(&u);
            wry::NewWindowResponse::Deny
        });
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _webview = builder.build(&window)?;
    #[cfg(all(unix, not(target_os = "macos")))]
    let _webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        builder.build_gtk(
            window
                .default_vbox()
                .ok_or_else(|| anyhow::anyhow!("no window to draw in"))?,
        )?
    };
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *flow = ControlFlow::Exit,
            Event::UserEvent(Msg::Focus(_)) => bring_forward(&window),
            _ => {}
        }
    });
}

/// Starts this program again as the agent's own settings page, at `url`: its one-time link goes in the environment, as the tray's did.
fn open_settings_window(url: &str) -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            retaskable_agent::spawn::command(exe)
                .arg("--settings")
                .env("RETASKABLE_SETTINGS_URL", url)
                .spawn()
                .ok()
        })
        .is_some()
}

/// How long after the window stops moving or resizing the place is saved.
const SAVE_AFTER: Duration = Duration::from_millis(500);
/// How long after the program changes the window's geometry a resize is still its own, not the person's.
const OWN_RESIZE: Duration = Duration::from_millis(1500);

/// What the protocol handler and the event loop share.
struct Shared {
    prefs: Mutex<WindowPrefs>,
    dir: PathBuf,
    can: Can,
    login: Option<Login>,
}

/// Everything a request to the `app://` protocol needs, for both windows.
struct Ctx {
    root: Option<PathBuf>,
    bridge: Option<Arc<Bridge>>,
    shared: Arc<Shared>,
    proxy: Mutex<EventLoopProxy<Msg>>,
    port: u16,
    cloud: Option<String>,
    machine: Option<String>,
}

fn json_response(status: u16, body: &serde_json::Value) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .header("Cache-Control", "no-store")
        .body(Cow::Owned(body.to_string().into_bytes()))
        .expect("a response with a status and a type")
}

/// What this computer can do.
fn can_do(login: &Option<Login>) -> Can {
    Can {
        // Some Linux window managers (and all Wayland ones) ignore a request to stay on top.
        on_top: !(cfg!(all(unix, not(target_os = "macos")))
            && std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t.eq_ignore_ascii_case("wayland"))),
        launch_at_login: login.is_some(),
        borderless: true,
        fullscreen: true,
        companion: true,
    }
}

/// One request of the window's own routes (window_routes.rs): only from this window's origin.
fn window_route(ctx: &Ctx, request: &wry::http::Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let origin = request.headers().get("origin").and_then(|v| v.to_str().ok());
    if !origin_allowed(origin, APP_ORIGIN) {
        return json_response(404, &serde_json::json!({ "error": "Not found" }));
    }
    let shared = &ctx.shared;
    let mut prefs = shared.prefs.lock().unwrap_or_else(|e| e.into_inner());
    // What the computer says about the login item, not only what was last asked.
    if let Some(login) = &shared.login {
        prefs.launch_at_login = login.is_on();
    }
    let (status, body, effect) = handle_window_route(
        request.method().as_str(),
        request.uri().path(),
        request.body(),
        &mut prefs,
        &shared.can,
    );
    drop(prefs);
    let proxy = ctx.proxy.lock().unwrap_or_else(|e| e.into_inner());
    match effect {
        Effect::Apply => {
            let _ = proxy.send_event(Msg::Apply);
        }
        Effect::Focus => {
            let _ = proxy.send_event(Msg::Focus(None));
        }
        Effect::Nothing => {}
    }
    json_response(status, &body)
}

/// The page the Companion window shows when the app has no `/companion` page.
fn companion_missing() -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/html; charset=utf-8")
        .body(Cow::Borrowed(COMPANION_MISSING.as_bytes()))
        .expect("a response")
}

fn handle_request(
    ctx: &Arc<Ctx>,
    companion: bool,
    request: wry::http::Request<Vec<u8>>,
    responder: wry::RequestAsyncResponder,
) {
    let path = request.uri().path().to_string();
    // The window's own routes: answered here, never sent to the agent.
    if is_window_path(&path) {
        responder.respond(window_route(ctx, &request));
        return;
    }
    // The app's This computer settings: asked under /this-computer/, carried to the agent's own port (window_bridge.rs).
    if let (true, Some(bridge)) = (path.starts_with(PREFIX), &ctx.bridge) {
        let bridge = bridge.clone();
        // "More settings": the agent's own page, for what the app's pages don't hold yet, in a window of its own.
        if path == MORE_SETTINGS {
            std::thread::spawn(move || {
                let ok = bridge
                    .page_link()
                    .map(|url| open_settings_window(&url))
                    .unwrap_or(false);
                responder.respond(
                    Response::builder()
                        .status(if ok { 200 } else { 502 })
                        .header(CONTENT_TYPE, "application/json")
                        .body(Cow::Owned(if ok {
                            br#"{"opened":true}"#.to_vec()
                        } else {
                            br#"{"error":"The settings page didn't open. Open Retaskable again from the tray's menu."}"#
                                .to_vec()
                        }))
                        .expect("a response"),
                );
            });
            return;
        }
        let method = request.method().to_string();
        let target = request
            .uri()
            .path_and_query()
            .map(|p| p.as_str().to_string())
            .unwrap_or(path);
        let content_type = request
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = request.into_body();
        std::thread::spawn(move || {
            let r = bridge.call(&method, &target, &body, content_type.as_deref());
            responder.respond(
                Response::builder()
                    .status(r.status)
                    .header(CONTENT_TYPE, r.content_type)
                    .header("Cache-Control", "no-store")
                    .body(Cow::Owned(r.body))
                    .expect("a response with a status and a type"),
            );
        });
        return;
    }
    // The Companion's page is the app's own `/companion`; with no files for it, a plain note, never a blank frame.
    if companion && path == "/companion" {
        let has = ctx
            .root
            .as_ref()
            .is_some_and(|root| asset_for(root, &path).is_some_and(|(f, _)| f.is_file()));
        if !has {
            responder.respond(companion_missing());
            return;
        }
    }
    responder.respond(answer(&ctx.root, &path));
}

/// A web view on `window`, loading `path` of the app through the `app://` protocol.
fn build_view(window: &Window, ctx: &Arc<Ctx>, companion: bool, path: &str) -> anyhow::Result<WebView> {
    let handler_ctx = ctx.clone();
    let mut builder = WebViewBuilder::new()
        .with_initialization_script(init_script(ctx.port, ctx.cloud.as_deref(), ctx.machine.as_deref()))
        .with_asynchronous_custom_protocol("app".into(), move |_, request, responder| {
            handle_request(&handler_ctx, companion, request, responder);
        })
        .with_url(format!("{APP_ORIGIN}{path}"))
        .with_navigation_handler(|u| {
            let ok = nav_allowed(&u, APP_ORIGIN);
            if !ok {
                open_outside(&u);
            }
            ok
        })
        // A link that asks for a new window opens outside; the window itself never spawns another.
        .with_new_window_req_handler(|u, _| {
            open_outside(&u);
            wry::NewWindowResponse::Deny
        });
    if companion {
        builder = builder
            .with_focused(false)
            .with_initialization_script(companion_fallback_script());
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let webview = builder.build(window)?;
    #[cfg(all(unix, not(target_os = "macos")))]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        builder.build_gtk(
            window
                .default_vbox()
                .ok_or_else(|| anyhow::anyhow!("no window to draw in"))?,
        )?
    };
    Ok(webview)
}

fn rect_of(m: &MonitorHandle) -> Rect {
    let (p, s) = (m.position(), m.size());
    Rect {
        x: p.x,
        y: p.y,
        w: s.width,
        h: s.height,
    }
}

/// The monitors, as physical rectangles.
fn screens(target: &EventLoopWindowTarget<Msg>) -> Vec<Rect> {
    target.available_monitors().map(|m| rect_of(&m)).collect()
}

/// The Companion's own window: borderless, on top, off the task bar, never the one with the keyboard.
fn companion_window(target: &EventLoopWindowTarget<Msg>) -> anyhow::Result<Window> {
    let builder = WindowBuilder::new()
        .with_title("Retaskable Companion")
        .with_decorations(false)
        .with_resizable(false)
        .with_always_on_top(true)
        .with_focused(false)
        .with_focusable(false)
        .with_visible(false);
    #[cfg(any(windows, all(unix, not(target_os = "macos"))))]
    let builder = {
        #[cfg(all(unix, not(target_os = "macos")))]
        use tao::platform::unix::WindowBuilderExtUnix as Ext;
        #[cfg(windows)]
        use tao::platform::windows::WindowBuilderExtWindows as Ext;
        builder.with_skip_taskbar(true)
    };
    Ok(builder.build(target)?)
}

/// The main window, the Companion and what was last applied to them.
struct Ui {
    window: Window,
    webview: WebView,
    companion: Option<(Window, WebView)>,
    ctx: Arc<Ctx>,
    applied: Option<WindowPrefs>,
    /// How the window was when last Windowed: where it returns to, and what is saved as its place.
    last_windowed: Option<Rect>,
    mode_now: Mode,
    /// A place to save once the window has been still for [`SAVE_AFTER`].
    dirty: Option<Instant>,
    /// Resizes before this are the program's own.
    own_until: Instant,
    background: bool,
    fullscreen_seen: bool,
}

impl Ui {
    fn current_rect(&self) -> Option<Rect> {
        let p = self.window.outer_position().ok()?;
        let s = self.window.inner_size();
        Some(Rect {
            x: p.x,
            y: p.y,
            w: s.width,
            h: s.height,
        })
    }

    fn prefs(&self) -> WindowPrefs {
        self.ctx.shared.prefs.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn save(&self) {
        let prefs = self.prefs();
        if let Err(e) = window_prefs::save(&self.ctx.shared.dir, &prefs) {
            eprintln!("retaskable-window: couldn't save the window preferences: {e:#}");
        }
    }

    /// The main window moved or was resized: remember where it is (while Windowed), and a size that is none of the presets is
    /// "custom".
    fn geometry_changed(&mut self) {
        if self.mode_now != Mode::Windowed || self.window.fullscreen().is_some() || !self.window.is_visible() {
            return;
        }
        if let Some(r) = self.current_rect() {
            self.last_windowed = Some(r);
        }
        if Instant::now() >= self.own_until {
            let scale = self.window.scale_factor();
            let logical = self.window.inner_size().to_logical::<f64>(scale);
            let mut prefs = self.ctx.shared.prefs.lock().unwrap_or_else(|e| e.into_inner());
            let off_preset = prefs.preset_dims().is_none_or(|(w, h)| {
                (f64::from(w) - logical.width).abs() > 1.5 || (f64::from(h) - logical.height).abs() > 1.5
            });
            if off_preset && prefs.size != Size::Custom {
                prefs.size = Size::Custom;
                if let Some(a) = self.applied.as_mut() {
                    a.size = Size::Custom;
                }
            }
        }
        self.dirty = Some(Instant::now());
    }

    /// Saves a place that has stopped changing, and moves the Companion with the main window.
    fn flush(&mut self) {
        let Some(at) = self.dirty else { return };
        if at.elapsed() < SAVE_AFTER {
            return;
        }
        self.dirty = None;
        {
            let mut prefs = self.ctx.shared.prefs.lock().unwrap_or_else(|e| e.into_inner());
            if prefs.remember_place {
                prefs.place = self.last_windowed.or(prefs.place);
            }
        }
        self.save();
        self.place_companion();
    }

    fn place_companion(&self) {
        let Some((window, _)) = &self.companion else { return };
        let Some(monitor) = self.window.current_monitor().or_else(|| self.window.primary_monitor()) else {
            return;
        };
        let c = self.prefs().companion;
        let r = window_prefs::companion_rect(&rect_of(&monitor), monitor.scale_factor(), &c);
        window.set_inner_size(PhysicalSize::new(r.w, r.h));
        window.set_outer_position(PhysicalPosition::new(r.x, r.y));
    }

    /// Does what the prefs say, to what changed since last time.
    fn apply(&mut self, target: &EventLoopWindowTarget<Msg>) {
        let prefs = self.prefs();
        let old = self.applied.clone();
        let first = old.is_none();
        let changed = |f: &dyn Fn(&WindowPrefs) -> bool| old.as_ref().is_none_or(|o| f(o) != f(&prefs));

        if first
            || old
                .as_ref()
                .is_some_and(|o| o.mode != prefs.mode || o.size != prefs.size)
        {
            self.own_until = Instant::now() + OWN_RESIZE;
            if self.mode_now == Mode::Windowed && !first {
                self.last_windowed = self.current_rect().or(self.last_windowed);
            }
            let came_back = self.mode_now != Mode::Windowed && prefs.mode == Mode::Windowed;
            match prefs.mode {
                Mode::Windowed => {
                    self.window.set_fullscreen(None);
                    self.window.set_decorations(true);
                    match prefs.preset_dims() {
                        Some((w, h)) => self.window.set_inner_size(LogicalSize::new(w, h)),
                        None => {
                            if let Some(r) = self.last_windowed.or(prefs.place) {
                                self.window.set_inner_size(PhysicalSize::new(r.w, r.h));
                            }
                        }
                    }
                    if came_back && let Some(r) = self.last_windowed {
                        self.window.set_outer_position(PhysicalPosition::new(r.x, r.y));
                    }
                }
                Mode::Borderless => {
                    self.window.set_fullscreen(None);
                    self.window.set_decorations(false);
                    if let Some(m) = self.window.current_monitor() {
                        self.window.set_outer_position(m.position());
                        self.window.set_inner_size(m.size());
                    }
                }
                Mode::Fullscreen => self.window.set_fullscreen(Some(Fullscreen::Borderless(None))),
            }
            self.mode_now = prefs.mode;
        }

        let on_top = |p: &WindowPrefs| p.on_top && p.mode != Mode::Fullscreen;
        if changed(&on_top) {
            self.window.set_always_on_top(on_top(&prefs));
        }
        if old.as_ref().is_none_or(|o| o.zoom != prefs.zoom) {
            let _ = self.webview.zoom(prefs.zoom);
        }
        if !first
            && old.as_ref().is_some_and(|o| o.launch_at_login != prefs.launch_at_login)
            && let Some(login) = &self.ctx.shared.login
            && let Err(e) = login.set(prefs.launch_at_login)
        {
            eprintln!("retaskable-window: couldn't change launch at login: {e:#}");
            self.ctx
                .shared
                .prefs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .launch_at_login = login.is_on();
        }
        if !prefs.background_saver && self.background {
            self.background = false;
            let _ = self.webview.evaluate_script(background_script(false));
        }
        self.apply_companion(target, &prefs, old.as_ref());
        self.applied = Some(prefs);
        self.save();
    }

    fn apply_companion(&mut self, target: &EventLoopWindowTarget<Msg>, prefs: &WindowPrefs, old: Option<&WindowPrefs>) {
        // Never over the person's work in Full screen (rule 4).
        let want = prefs.companion.on
            && self.ctx.shared.can.companion
            && prefs.mode != Mode::Fullscreen
            && self.window.fullscreen().is_none();
        if want && self.companion.is_none() {
            let made = companion_window(target).and_then(|w| {
                let v = build_view(&w, &self.ctx, true, "/companion")?;
                Ok((w, v))
            });
            match made {
                Ok(c) => self.companion = Some(c),
                Err(e) => eprintln!("retaskable-window: couldn't open the Companion: {e:#}"),
            }
        }
        // Companion only: the main window steps aside while the strip is shown, and returns when it is not.
        let only = want && prefs.companion.only;
        if only {
            if self.window.is_visible() {
                self.window.set_visible(false);
            }
        } else if !self.window.is_visible() {
            bring_forward(&self.window);
        }
        let Some((window, view)) = &self.companion else { return };
        if !want {
            window.set_visible(false);
            return;
        }
        if old.is_none_or(|o| o.companion.text != prefs.companion.text) || !window.is_visible() {
            let _ = view.zoom(prefs.companion.text);
        }
        self.place_companion();
        if let Some((window, _)) = &self.companion
            && !window.is_visible()
        {
            window.set_visible(true);
        }
    }

    /// Saves at once, for a window that is closing.
    fn flush_now(&mut self) {
        if self.dirty.is_some() {
            self.dirty = Some(Instant::now() - SAVE_AFTER);
            self.flush();
        }
    }

    /// Full screen on the main window, however it came about, hides the Companion; leaving it brings the Companion back.
    fn follow_fullscreen(&mut self, target: &EventLoopWindowTarget<Msg>) {
        let fs = self.window.fullscreen().is_some();
        if fs != self.fullscreen_seen {
            self.fullscreen_seen = fs;
            let prefs = self.prefs();
            self.apply_companion(target, &prefs, None);
        }
    }

    fn focus_changed(&mut self, focused: bool) {
        let saver = self.prefs().background_saver;
        if !focused && saver {
            self.background = true;
            let _ = self.webview.evaluate_script(background_script(true));
        } else if focused && self.background {
            self.background = false;
            let _ = self.webview.evaluate_script(background_script(false));
        }
    }
}

/// Takes the lines the tray leaves in `window-command` four times a second.
fn watch_commands(dir: PathBuf, proxy: EventLoopProxy<Msg>) {
    let file = dir.join(COMMAND_FILE);
    let taken = dir.join(format!("{COMMAND_FILE}.taken"));
    loop {
        if file.exists() && std::fs::rename(&file, &taken).is_ok() {
            let text = std::fs::read_to_string(&taken).unwrap_or_default();
            let _ = std::fs::remove_file(&taken);
            for line in text.lines() {
                let msg = match line.trim() {
                    "companion-show" => Msg::Companion(true),
                    "companion-hide" => Msg::Companion(false),
                    "quit" => Msg::Quit,
                    _ => continue,
                };
                if proxy.send_event(msg).is_err() {
                    return;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--settings") {
        return settings_window();
    }
    let root = app_dir();
    // The sign-in code comes back to this computer's loopback address, at a port picked now (RFC 8252 section 7.3).
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let cloud = std::env::var("RETASKABLE_CLOUD_ORIGIN").ok();
    let event_loop = EventLoopBuilder::<Msg>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    std::thread::spawn(move || listen(listener, proxy));
    if let Some(file) = std::env::var_os("RETASKABLE_LINK_FILE") {
        let proxy = event_loop.create_proxy();
        std::thread::spawn(move || watch_link(PathBuf::from(file), proxy));
    }
    if let Some(file) = std::env::var_os("RETASKABLE_FOCUS_FILE") {
        let proxy = event_loop.create_proxy();
        std::thread::spawn(move || watch_focus(PathBuf::from(file), proxy));
    }
    let machine = std::env::var("RETASKABLE_MACHINE").ok();
    let link_file = std::env::var_os("RETASKABLE_AGENT_LINK_FILE").map(PathBuf::from);
    let bridge = link_file.clone().map(|f| Arc::new(Bridge::new(f)));

    // The preferences: in the agent's state folder, beside the link the tray leaves.
    let env = retaskable_agent::env::Env::from_process();
    let dir = link_file
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| retaskable_agent::paths::current_data_dir(&env));
    let login = retaskable_agent::window_login::detect(std::env::current_exe().ok().as_deref(), &env);
    let can = can_do(&login);
    let mut prefs = window_prefs::load(&dir).limited(&can);
    if let Some(l) = &login {
        prefs.launch_at_login = l.is_on();
    }
    // The Companion opens with the app when asked to (or when the tray's Show Companion started this window).
    prefs.companion.on = can.companion
        && (prefs.companion.start_with_app || std::env::var("RETASKABLE_COMPANION").as_deref() == Ok("show"));
    // The main window always opens with the app: Companion only is for the session it was chosen in.
    prefs.companion.only = false;
    let shared = Arc::new(Shared {
        prefs: Mutex::new(prefs.clone()),
        dir: dir.clone(),
        can,
        login,
    });
    {
        let proxy = event_loop.create_proxy();
        std::thread::spawn(move || watch_commands(dir, proxy));
    }
    let ctx = Arc::new(Ctx {
        root,
        bridge,
        shared,
        proxy: Mutex::new(event_loop.create_proxy()),
        port,
        cloud,
        machine,
    });

    let monitors = screens(&event_loop);
    let start = start_place(&prefs, &monitors);
    let (w, h) = prefs.preset_dims().unwrap_or((1200, 800));
    let mut builder = WindowBuilder::new()
        .with_title("Retaskable")
        .with_visible(false)
        .with_decorations(prefs.mode == Mode::Windowed);
    builder = match (prefs.preset_dims(), prefs.place) {
        (None, Some(p)) => builder.with_inner_size(PhysicalSize::new(p.w, p.h)),
        _ => builder.with_inner_size(LogicalSize::new(w, h)),
    };
    let window = builder.build(&event_loop)?;
    match start {
        Some(p) => window.set_outer_position(PhysicalPosition::new(p.x, p.y)),
        // Rule 2: nowhere to return to, so the middle of the screen the window is on.
        None => {
            if let Some(m) = window.current_monitor().or_else(|| window.primary_monitor()) {
                let (mp, ms, ws) = (m.position(), m.size(), window.outer_size());
                window.set_outer_position(PhysicalPosition::new(
                    mp.x + (ms.width.saturating_sub(ws.width) / 2) as i32,
                    mp.y + (ms.height.saturating_sub(ws.height) / 2) as i32,
                ));
            }
        }
    }
    let open_path = std::env::var("RETASKABLE_OPEN_PATH")
        .ok()
        .as_deref()
        .and_then(open_path)
        .unwrap_or("/");
    let webview = build_view(&window, &ctx, false, open_path)?;
    let mut ui = Ui {
        window,
        webview,
        companion: None,
        ctx,
        applied: None,
        last_windowed: start,
        mode_now: Mode::Windowed,
        dirty: None,
        own_until: Instant::now(),
        background: false,
        fullscreen_seen: false,
    };
    let mut started = false;
    event_loop.run(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        if !started {
            started = true;
            ui.apply(target);
            ui.window.set_visible(true);
        }
        let main_id = ui.window.id();
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                window_id,
                ..
            } if window_id == main_id => {
                ui.flush_now();
                // Closing the window with "keep running" off asks the agent to quit too (the tray takes the file).
                if !ui.prefs().close_keeps_running {
                    let _ = std::fs::write(ui.ctx.shared.dir.join(QUIT_FILE), "closed\n");
                }
                *flow = ControlFlow::Exit;
            }
            // The Companion closed some other way than its own buttons: it is hidden, not gone.
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                {
                    let mut prefs = ui.ctx.shared.prefs.lock().unwrap_or_else(|e| e.into_inner());
                    prefs.companion.on = false;
                    prefs.companion.only = false;
                }
                ui.apply(target);
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(_) | WindowEvent::Moved(_),
                window_id,
                ..
            } if window_id == main_id => ui.geometry_changed(),
            Event::WindowEvent {
                event: WindowEvent::Focused(focused),
                window_id,
                ..
            } if window_id == main_id => ui.focus_changed(focused),
            // The system browser brought the sign-in code back: hand it to the page and bring the window forward.
            Event::UserEvent(Msg::SignIn(code)) => {
                if let Some(script) = sign_in_event_script(&code) {
                    let _ = ui.webview.evaluate_script(&script);
                    ui.window.set_focus();
                }
            }
            // The agent is waiting for this computer to be approved: the app does it once someone is signed in.
            Event::UserEvent(Msg::Link(code)) => {
                if let Some(script) = link_event_script(&code) {
                    let _ = ui.webview.evaluate_script(&script);
                }
            }
            Event::UserEvent(Msg::Focus(page)) => {
                // Only the main window comes forward; the Companion never takes the keyboard. Asking for the app while it is
                // Companion only turns that off (the Companion stays as a strip).
                let was_only = {
                    let mut prefs = ui.ctx.shared.prefs.lock().unwrap_or_else(|e| e.into_inner());
                    std::mem::replace(&mut prefs.companion.only, false)
                };
                if was_only {
                    ui.apply(target);
                }
                bring_forward(&ui.window);
                // Settings… while the window is open: turn it to the page (only the one page the agent may ask for).
                if let Some(page) = page {
                    let _ = ui
                        .webview
                        .evaluate_script(&format!("window.location.assign(\"{APP_ORIGIN}{page}\")"));
                }
            }
            Event::UserEvent(Msg::Apply) => ui.apply(target),
            Event::UserEvent(Msg::Companion(show)) => {
                {
                    let mut prefs = ui.ctx.shared.prefs.lock().unwrap_or_else(|e| e.into_inner());
                    prefs.companion.on = show && ui.ctx.shared.can.companion;
                }
                ui.apply(target);
            }
            Event::UserEvent(Msg::Quit) => {
                ui.flush_now();
                *flow = ControlFlow::Exit;
            }
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {}
            _ => {}
        }
        // Mind the place waiting to be saved.
        ui.flush();
        if *flow != ControlFlow::Exit
            && let Some(at) = ui.dirty
        {
            *flow = ControlFlow::WaitUntil(at + SAVE_AFTER);
        }
        // Full screen on the main window hides the Companion, and leaving it brings the Companion back.
        ui.follow_fullscreen(target);
    });
}
