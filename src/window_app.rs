//! The app window's two rules (docs/specs/one-install.md sections 3 and 4): it shows the app that ships with the install, from
//! a local origin, and nothing else; and it serves that app's files from one folder and never from outside it.
//! Plain code; the window itself is `src/bin/window.rs` (feature `window`).
use std::path::{Component, Path, PathBuf};

/// The app's own origin: `app://localhost` where the webview reads a custom scheme, `http://app.localhost` on Windows.
pub const APP_ORIGIN: &str = if cfg!(windows) {
    "http://app.localhost"
} else {
    "app://localhost"
};

/// Whether the window may show `url`: only a page of the app's own origin. Everything else (a link in a spec, a pull
/// request, a sign-in page) opens in the person's browser. The window has no bridge to the agent, so this is what keeps
/// it an app and nothing more.
pub fn nav_allowed(url: &str, app_origin: &str) -> bool {
    let Some(rest) = url
        .get(..app_origin.len())
        .filter(|p| p.eq_ignore_ascii_case(app_origin))
        .map(|_| &url[app_origin.len()..])
    else {
        return false;
    };
    // The origin must end there: the path, a query or a fragment may follow, a longer host or a port or `@` may not.
    matches!(rest.chars().next(), None | Some('/' | '?' | '#'))
        && !rest.contains('\\')
        && !rest.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// The file that answers a request for `uri_path` under `root`, with its content type. A path with no extension is a
/// screen of the app and gets `index.html` (the app routes by itself). `..`, a drive, a backslash or an absolute
/// component answers nothing. Nothing outside `root` is ever named.
pub fn asset_for(root: &Path, uri_path: &str) -> Option<(PathBuf, &'static str)> {
    let path = uri_path.split(['?', '#']).next().unwrap_or("");
    if path.contains('\\') || path.contains('\0') {
        return None;
    }
    let mut file = root.to_path_buf();
    let mut last = "";
    for part in path.split('/').filter(|p| !p.is_empty()) {
        // A part that is not one plain name (`..`, `C:`, an encoded dot) never names a file.
        if part.contains('%')
            || Path::new(part).components().any(|c| !matches!(c, Component::Normal(_)))
            || part.contains(':')
        {
            return None;
        }
        file.push(part);
        last = part;
    }
    if !last.contains('.') {
        file = root.join("index.html");
    }
    let kind = content_type(file.extension().and_then(|e| e.to_str()).unwrap_or(""));
    Some((file, kind))
}

fn content_type(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::{asset_for, nav_allowed};
    use std::path::Path;

    const O: &str = "app://localhost";

    #[test]
    fn only_the_apps_own_origin_may_show() {
        for ok in [
            "app://localhost",
            "app://localhost/",
            "APP://LOCALHOST/start?x=1#y",
            "app://localhost/a/b",
        ] {
            assert!(nav_allowed(ok, O), "{ok}");
        }
        for bad in [
            "app://localhost.evil.com/",
            "app://localhost:80/",
            "app://localhost@evil.com/",
            "app://localhostx/",
            "app://localhost\\@evil.com/",
            "app://other/",
            "https://retaskable.com/",
            "https://github.com/login",
            "http://app.localhost/",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "app://localhost/ x",
            "",
        ] {
            assert!(!nav_allowed(bad, O), "{bad}");
        }
        assert!(nav_allowed("http://app.localhost/x", "http://app.localhost"));
        assert!(!nav_allowed("http://app.localhost.evil.com/", "http://app.localhost"));
    }

    #[test]
    fn a_file_is_served_from_the_folder_with_its_type() {
        let root = Path::new("/bundle");
        assert_eq!(
            asset_for(root, "/_expo/static/js/app.js").unwrap(),
            (root.join("_expo/static/js/app.js"), "text/javascript; charset=utf-8")
        );
        assert_eq!(asset_for(root, "/favicon.ico?v=2").unwrap().1, "image/x-icon");
        assert_eq!(asset_for(root, "/fonts/a.woff2").unwrap().1, "font/woff2");
    }

    #[test]
    fn a_screen_of_the_app_gets_the_index() {
        let root = Path::new("/bundle");
        for p in ["/", "", "/start", "/acme/project/board", "/settings#x"] {
            assert_eq!(
                asset_for(root, p).unwrap(),
                (root.join("index.html"), "text/html; charset=utf-8"),
                "{p}"
            );
        }
    }

    #[test]
    fn nothing_outside_the_folder_is_named() {
        let root = Path::new("/bundle");
        for p in [
            "/../secret.txt",
            "/a/../../etc/passwd",
            "/%2e%2e/x.js",
            "/a\\..\\b.js",
            "/C:/x.js",
            "/a\0b.js",
            "//etc/passwd.txt",
            "/./x.js",
        ] {
            let got = asset_for(root, p);
            assert!(
                got.as_ref()
                    .is_none_or(|(f, _)| f.starts_with(root) && !f.components().any(|c| c.as_os_str() == "..")),
                "{p}: {got:?}"
            );
        }
        assert!(asset_for(root, "/../secret.txt").is_none());
        assert!(asset_for(root, "/%2e%2e/x.js").is_none());
        assert!(asset_for(root, "/C:/x.js").is_none());
    }
}
