//! `retaskable-window`: the app, in a window of its own (docs/specs/one-install.md), a second process of the same install
//! that the agent's tray opens. It shows the app that ships with the install, from a local origin, never a website: the
//! app's own sign-in screen when nobody is signed in. No bridge to the agent and no injected script, and any link to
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
    APP_ORIGIN, asset_for, init_script, nav_allowed, sign_in_code, sign_in_event_script,
};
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

/// The page the person's browser shows once the code is taken.
const SIGNED_IN: &str = "<!doctype html><meta charset=utf-8><title>Retaskable</title><body style=\"font:16px system-ui;margin:3rem\"><h1>You're signed in</h1><p>You can close this tab and go back to Retaskable.</p>";

/// Takes the sign-in code the system browser brings back to this computer's loopback address (spec section 3) and hands it to the
/// page as an event. One request at a time, read with a short timeout and only its first line; whatever is not `GET /auth?code=` gets
/// a plain 404 and goes nowhere. The code is never logged. Ends when the window does.
fn listen(listener: TcpListener, proxy: EventLoopProxy<String>) {
    for stream in listener.incoming().flatten() {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        if let Some(code) = first_line(&stream).as_deref().and_then(sign_in_code) {
            let _ = reply(stream, 200, SIGNED_IN);
            if proxy.send_event(code).is_err() {
                return;
            }
        } else {
            let _ = reply(stream, 404, "Not found");
        }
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
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn read(file: &Path) -> Option<Vec<u8>> {
    std::fs::read(file).ok()
}

fn main() -> anyhow::Result<()> {
    let root = app_dir();
    // The sign-in code comes back to this computer's loopback address, at a port picked now (RFC 8252 section 7.3).
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let cloud = std::env::var("RETASKABLE_CLOUD_ORIGIN").ok();
    let event_loop = EventLoopBuilder::<String>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    std::thread::spawn(move || listen(listener, proxy));
    let window = WindowBuilder::new()
        .with_title("Retaskable")
        .with_inner_size(LogicalSize::new(1200.0, 800.0))
        .build(&event_loop)?;
    let builder = WebViewBuilder::new()
        .with_initialization_script(init_script(port, cloud.as_deref()))
        .with_custom_protocol("app".into(), move |_, request| answer(&root, request.uri().path()))
        .with_url(format!(
            "{}/",
            if cfg!(windows) {
                "http://app.localhost"
            } else {
                "app://localhost"
            }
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
            Event::UserEvent(code) => {
                if let Some(script) = sign_in_event_script(&code) {
                    let _ = webview.evaluate_script(&script);
                    window.set_focus();
                }
            }
            _ => {}
        }
    });
}
