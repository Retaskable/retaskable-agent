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
    for raw in path.split('/').filter(|p| !p.is_empty()) {
        // Each part is read as the browser meant it (`%40expo` is the `@expo` folder of the icon fonts), then has to be one plain
        // name: `..`, `C:`, a slash or a backslash that was only encoded never names a file.
        let part = percent_decoded(raw)?;
        if part.contains(['/', '\\', '\0', ':'])
            || Path::new(&part)
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return None;
        }
        file.push(&part);
        last = raw;
    }
    if !last.contains('.') {
        file = root.join("index.html");
    }
    let kind = content_type(file.extension().and_then(|e| e.to_str()).unwrap_or(""));
    Some((file, kind))
}

/// `%XX` sequences in one path part read as the bytes they stand for; none when one is malformed or the result is not UTF-8.
fn percent_decoded(part: &str) -> Option<String> {
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = part.get(i + 1..i + 3)?;
            // `from_str_radix` takes a leading `+` ("%+f" is not an escape).
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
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

/// The page the person's browser shows once the sign-in code is taken: the app's own look (the pop UI library's tokens and parts, in
/// plain CSS), as one inline-styled page with no script and nothing loaded from anywhere.
pub const SIGNED_IN_PAGE: &str = include_str!("window_app/signed_in.html");

/// The one-time sign-in code in a request to this computer's loopback listener, or none: only `GET /auth?code=<code> HTTP/1.x`,
/// with a code of letters, digits, `-` and `_` (the site's own alphabet) and nothing else in the query. Anything else is no sign-in.
pub fn sign_in_code(request_line: &str) -> Option<String> {
    let mut parts = request_line.trim_end().split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    if method != "GET" || !version.starts_with("HTTP/1.") || parts.next().is_some() {
        return None;
    }
    let code = target.strip_prefix("/auth?code=")?;
    let ok = !code.is_empty()
        && code.len() <= 100
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then(|| code.to_string())
}

/// What the page is told before its own scripts run (`readDesktopShell` in the app checks it): where the system browser sends the
/// sign-in code, and the cloud when it is an https address. Nothing else, and nothing the page can call.
pub fn init_script(port: u16, cloud_origin: Option<&str>, machine: Option<&str>, start: Option<&str>) -> String {
    let cloud = cloud_origin
        .filter(|o| {
            o.strip_prefix("https://").is_some_and(|h| {
                !h.is_empty()
                    && h.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b':')
            })
        })
        .map(|o| format!(",cloudOrigin:\"{o}\""))
        .unwrap_or_default();
    // The computer's name goes in as a JSON string, so whatever it holds stays inside the quotes.
    let machine = machine
        .filter(|m| !m.is_empty() && m.chars().count() <= 100 && !m.chars().any(char::is_control))
        .and_then(|m| serde_json::to_string(m).ok())
        .map(|m| format!(",machine:{m}"))
        .unwrap_or_default();
    // The one thing the agent can ask a window that is starting to do: show its Add an idea box. Nothing else gets through.
    let start = if start == Some("add-idea") {
        ",start:\"add-idea\""
    } else {
        ""
    };
    format!(
        "window.__retaskableDesktop=Object.freeze({{signInReturn:\"http://127.0.0.1:{port}/auth\"{cloud}{machine}{start}}});"
    )
}

/// The script that asks an open page for its Add an idea box: an event, which the app listens for (`ADD_IDEA_EVENT`).
pub const ADD_IDEA_SCRIPT: &str = "window.dispatchEvent(new CustomEvent('retaskable-add-idea'));";

/// The script that hands the page a sign-in code: an event, which the app listens for (`SIGN_IN_EVENT`). The code is already checked
/// by [`sign_in_code`], so it is only ever letters, digits, `-` and `_`.
pub fn sign_in_event_script(code: &str) -> Option<String> {
    let safe = !code.is_empty()
        && code.len() <= 100
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    safe.then(|| format!("window.dispatchEvent(new CustomEvent('retaskable-sign-in',{{detail:{{code:'{code}'}}}}));"))
}

/// The origin of the agent's own settings page, `http://127.0.0.1:<port>`, when `url` is that page (`/settings`, a one-time token after `#`);
/// `None` for anything else, so the window never shows another address as the settings.
pub fn settings_origin(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://127.0.0.1:")?;
    let (port, path) = rest.split_once('/')?;
    let ok =
        (1..=5).contains(&port.len()) && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u32>().ok()? >= 1024;
    (ok && (path == "settings" || path.starts_with("settings#") || path.starts_with("settings?")))
        .then(|| format!("http://127.0.0.1:{port}"))
}

/// What `pending-link.json` says (`link_beacon::text`): a code of letters, digits and `-`, and this computer's name. `None` for anything else.
pub fn pending_link(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let code = v.get("code")?.as_str()?;
    let safe = !code.is_empty() && code.len() <= 32 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    safe.then(|| code.to_string())
}

/// The script that hands the page the code waiting to link this computer: an event (`retaskable-link`), one way. The code is checked by
/// [`pending_link`].
pub fn link_event_script(code: &str) -> Option<String> {
    let safe = !code.is_empty() && code.len() <= 32 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    safe.then(|| format!("window.dispatchEvent(new CustomEvent('retaskable-link',{{detail:{{code:'{code}'}}}}));"))
}

#[cfg(test)]
mod tests {
    use super::{asset_for, init_script, link_event_script, nav_allowed, pending_link, settings_origin};

    #[test]
    fn the_page_is_told_the_computers_name_as_a_quoted_string_and_only_a_code_of_plain_characters() {
        let s = init_script(
            5000,
            Some("https://retaskable.com"),
            Some("Ann's \"Mac\"</script>"),
            None,
        );
        assert!(s.contains(r#"machine:"Ann's \"Mac\"</script>""#), "{s}");
        assert!(!init_script(5000, None, Some("bad\nname"), None).contains("machine"));
        assert!(!init_script(5000, None, None, None).contains("machine"));
        // A starting window is asked for the Add an idea box by one word, and by nothing else.
        assert!(init_script(5000, None, None, Some("add-idea")).contains(r#"start:"add-idea""#));
        assert!(!init_script(5000, None, None, Some("x\"});alert(1)//")).contains("start"));
        assert!(!init_script(5000, None, None, None).contains("start"));
        assert_eq!(
            pending_link(r#"{"code":"ABCD-2345","machine":"m"}"#).as_deref(),
            Some("ABCD-2345")
        );
        for bad in [
            r#"{"code":"a'b"}"#,
            r#"{"code":""}"#,
            r#"{"code":5}"#,
            "nope",
            r#"{"code":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#,
        ] {
            assert_eq!(pending_link(bad), None, "{bad}");
        }
        assert_eq!(
            link_event_script("ABCD-2345").unwrap(),
            "window.dispatchEvent(new CustomEvent('retaskable-link',{detail:{code:'ABCD-2345'}}));"
        );
        assert!(link_event_script("x');alert(1);('").is_none());
    }

    #[test]
    fn the_settings_window_shows_only_the_agents_own_settings_page() {
        assert_eq!(
            settings_origin("http://127.0.0.1:4700/settings#tok").as_deref(),
            Some("http://127.0.0.1:4700")
        );
        assert_eq!(
            settings_origin("http://127.0.0.1:4700/settings").as_deref(),
            Some("http://127.0.0.1:4700")
        );
        for bad in [
            "https://127.0.0.1:4700/settings",
            "http://localhost:4700/settings",
            "http://127.0.0.1:4700/other",
            "http://127.0.0.1:80/settings",
            "http://127.0.0.1:4700@evil.com/settings",
            "http://127.0.0.1:47000000/settings",
            "http://evil.com/http://127.0.0.1:4700/settings",
        ] {
            assert_eq!(settings_origin(bad), None, "{bad}");
        }
    }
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
    fn the_signed_in_page_is_one_self_contained_page_in_both_colour_schemes() {
        let page = super::SIGNED_IN_PAGE;
        assert!(page.contains("You're signed in") && page.contains("prefers-color-scheme:dark"));
        for external in [
            "<script", "<link", "<img", "src=", "@import", "url(", "http://", "https://",
        ] {
            assert!(!page.contains(external), "{external}");
        }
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
    fn an_encoded_name_is_read_as_the_name_it_stands_for() {
        // The icon fonts live under node_modules/@expo, which the browser asks for as %40expo.
        let root = Path::new("/bundle");
        let (file, kind) = asset_for(root, "/assets/node_modules/%40expo/vector-icons/Fonts/Ionicons.abc.ttf").unwrap();
        assert_eq!(
            file,
            root.join("assets/node_modules/@expo/vector-icons/Fonts/Ionicons.abc.ttf")
        );
        assert_eq!(kind, "font/ttf");
        // Encoded dots, slashes, backslashes, colons and NULs still name nothing, and so does a broken escape.
        for bad in [
            "/%2e%2e/x.js",
            "/a/%2E%2E/b.js",
            "/a%2fb.js",
            "/a%5cb.js",
            "/C%3a/x.js",
            "/a%00b.js",
            "/a%zz.js",
            "/a%4",
            "/a%+f.js",
            "/%ff.js",
        ] {
            assert_eq!(asset_for(root, bad), None, "{bad}");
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

    #[test]
    fn only_a_get_of_auth_with_a_plain_code_is_a_sign_in() {
        use super::sign_in_code;
        assert_eq!(
            sign_in_code("GET /auth?code=abc_123-XYZ HTTP/1.1\r\n").as_deref(),
            Some("abc_123-XYZ")
        );
        assert_eq!(sign_in_code("GET /auth?code=a HTTP/1.0").as_deref(), Some("a"));
        for bad in [
            "POST /auth?code=abc HTTP/1.1",
            "GET /auth HTTP/1.1",
            "GET /auth?code= HTTP/1.1",
            "GET /auth?code=abc&x=1 HTTP/1.1",
            "GET /auth?x=1&code=abc HTTP/1.1",
            "GET /other?code=abc HTTP/1.1",
            "GET /auth/?code=abc HTTP/1.1",
            "GET /auth?code=a%20b HTTP/1.1",
            "GET /auth?code=';alert(1)// HTTP/1.1",
            "GET /auth?code=abc HTTP/2",
            "GET /auth?code=abc HTTP/1.1 extra",
            "GET",
            "",
        ] {
            assert_eq!(sign_in_code(bad), None, "{bad}");
        }
        assert_eq!(
            sign_in_code(&format!("GET /auth?code={} HTTP/1.1", "a".repeat(101))),
            None
        );
    }

    #[test]
    fn the_page_is_told_only_its_return_and_an_https_cloud() {
        use super::{init_script, sign_in_event_script};
        assert_eq!(
            init_script(54321, None, None, None),
            "window.__retaskableDesktop=Object.freeze({signInReturn:\"http://127.0.0.1:54321/auth\"});"
        );
        assert!(
            init_script(54321, Some("https://staging.retaskable.com"), None, None)
                .contains(",cloudOrigin:\"https://staging.retaskable.com\"")
        );
        for bad in [
            "http://retaskable.com",
            "https://",
            "https://a\"b",
            "https://x.com/\"+alert(1)+\"",
        ] {
            assert!(
                !init_script(54321, Some(bad), None, None).contains("cloudOrigin"),
                "{bad}"
            );
        }
        assert_eq!(
            sign_in_event_script("abc-1_Z").unwrap(),
            "window.dispatchEvent(new CustomEvent('retaskable-sign-in',{detail:{code:'abc-1_Z'}}));"
        );
        assert_eq!(sign_in_event_script("a'b"), None);
        assert_eq!(sign_in_event_script(""), None);
    }
}
