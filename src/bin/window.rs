//! `retaskable-window`: the app, in a window of its own (docs/specs/one-install.md), a second process of the same install
//! that the agent's tray opens. It shows the app that ships with the install, from a local origin, never a website: the
//! app's own sign-in screen when nobody is signed in. No bridge to the agent and no injected script, and any link to
//! elsewhere opens in the person's browser. Closing the window never stops the agent.
//!
//! The app's files are the folder `app/` beside this executable (a `.app`'s `Contents/Resources/app`), or `RETASKABLE_APP_DIR`.
//! Built with `--features window`.
use std::borrow::Cow;
use std::path::{Path, PathBuf};

use retaskable_agent::window_app::{APP_ORIGIN, asset_for, nav_allowed};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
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

fn read(file: &Path) -> Option<Vec<u8>> {
    std::fs::read(file).ok()
}

fn main() -> anyhow::Result<()> {
    let root = app_dir();
    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("Retaskable")
        .with_inner_size(LogicalSize::new(1200.0, 800.0))
        .build(&event_loop)?;
    let builder = WebViewBuilder::new()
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
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *flow = ControlFlow::Exit;
        }
    });
}
