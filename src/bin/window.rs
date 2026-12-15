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
use retaskable_agent::window_bridge::{Bridge, MORE_SETTINGS, PREFIX};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::WindowBuilder;
use wry::WebViewBuilder;
use wry::http::{Response, StatusCode, header::CONTENT_TYPE};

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
    let bridge =
        std::env::var_os("RETASKABLE_AGENT_LINK_FILE").map(|f| std::sync::Arc::new(Bridge::new(PathBuf::from(f))));
    let window = WindowBuilder::new()
        .with_title("Retaskable")
        .with_inner_size(LogicalSize::new(1200.0, 800.0))
        .build(&event_loop)?;
    let builder = WebViewBuilder::new()
        .with_initialization_script(init_script(port, cloud.as_deref(), machine.as_deref()))
        .with_asynchronous_custom_protocol("app".into(), move |_, request, responder| {
            let path = request.uri().path().to_string();
            // The app's This computer settings: asked under /this-computer/, carried to the agent's own port (window_bridge.rs).
            if let (true, Some(bridge)) = (path.starts_with(PREFIX), &bridge) {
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
                                .body(Cow::Owned(
                                    if ok {
                                        br#"{"opened":true}"#.to_vec()
                                    } else {
                                        br#"{"error":"The settings page didn't open. Open Retaskable again from the tray's menu."}"#.to_vec()
                                    },
                                ))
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
            responder.respond(answer(&root, &path));
        })
        .with_url(format!(
            "{APP_ORIGIN}{}",
            std::env::var("RETASKABLE_OPEN_PATH")
                .ok()
                .as_deref()
                .and_then(open_path)
                .unwrap_or("/")
        ))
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
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let webview = builder.build(&window)?;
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
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *flow = ControlFlow::Exit,
            // The system browser brought the sign-in code back: hand it to the page and bring the window forward.
            Event::UserEvent(Msg::SignIn(code)) => {
                if let Some(script) = sign_in_event_script(&code) {
                    let _ = webview.evaluate_script(&script);
                    window.set_focus();
                }
            }
            // The agent is waiting for this computer to be approved: the app does it once someone is signed in.
            Event::UserEvent(Msg::Link(code)) => {
                if let Some(script) = link_event_script(&code) {
                    let _ = webview.evaluate_script(&script);
                }
            }
            Event::UserEvent(Msg::Focus(page)) => {
                bring_forward(&window);
                // Settings… while the window is open: turn it to the page (only the one page the agent may ask for).
                if let Some(page) = page {
                    let _ = webview.evaluate_script(&format!("window.location.assign(\"{APP_ORIGIN}{page}\")"));
                }
            }
            _ => {}
        }
    });
}
