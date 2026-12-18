//! The window's way to the agent's own settings, for the app's This computer pages (settings-in-app.md): the app, shown from
//! `app://localhost`, asks `app://localhost/this-computer/api/...`; the window process forwards that to the agent's loopback
//! port, signed in with the one-time link the tray left in `agent-link`. The page never sees the agent's address, a cookie or a
//! token, never reaches the agent's own page, and can ask only for `/api/` paths other than the sign-in itself. The agent's own
//! checks (session, CSRF, this computer only) are unchanged: the bridge is one more local client of the same port.
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// Where the tray leaves the link, beside the window's other files.
pub const LINK_FILE: &str = "agent-link";
/// Where the tray leaves lines for the open window (`companion-show`, `companion-hide`, `quit`), beside the link.
pub const COMMAND_FILE: &str = "window-command";
/// Where the window leaves word that closing it asked the agent to quit; the tray takes it.
pub const QUIT_FILE: &str = "quit-app";
/// What the app asks to open the agent's own settings page in a window of its own: the window answers it, never the agent.
pub const MORE_SETTINGS: &str = "/this-computer/more-settings";
/// The path the app asks under.
pub const PREFIX: &str = "/this-computer";

/// Leaves `link` for the window, readable by this user only.
pub fn leave_link(file: &Path, link: &str) -> std::io::Result<()> {
    let tmp = file.with_extension("tmp");
    let mut out = std::fs::File::create(&tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        out.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    out.write_all(link.as_bytes())?;
    drop(out);
    std::fs::rename(tmp, file)
}

/// The port and the token of a link `http://127.0.0.1:<port>/settings#<token>`.
pub fn parse_link(text: &str) -> Option<(u16, String)> {
    let text = text.trim();
    crate::window_app::settings_origin(text)?;
    let rest = text.strip_prefix("http://127.0.0.1:")?;
    let (port, path) = rest.split_once('/')?;
    let token = path.split_once('#')?.1;
    (!token.is_empty() && token.len() <= 128 && token.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| Some((port.parse().ok()?, token.to_string())))?
}

/// The agent's path for what the app asked, or `None` when the bridge doesn't carry it: only `/api/` paths, never the
/// sign-in, never a way out of the path.
pub fn agent_path(path_and_query: &str) -> Option<String> {
    let rest = path_and_query.strip_prefix(PREFIX)?;
    let ok = rest.starts_with("/api/")
        && !rest.contains("//")
        && !rest.contains("..")
        && !rest.contains('\\')
        && !rest.contains('#')
        && !rest.chars().any(|c| c.is_control() || c.is_whitespace())
        && rest.split('?').next() != Some("/api/settings/session");
    ok.then(|| rest.to_string())
}

pub struct Reply {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

fn failure(status: u16, message: &str) -> Reply {
    Reply {
        status,
        content_type: "application/json".into(),
        body: serde_json::json!({ "error": message }).to_string().into_bytes(),
    }
}

struct Session {
    port: u16,
    cookie: String,
    csrf: String,
}

pub struct Bridge {
    link_file: std::path::PathBuf,
    client: reqwest::blocking::Client,
    session: Mutex<Option<Session>>,
}

const REOPEN: &str = "Retaskable can't reach this computer's settings. Open Retaskable again from the tray's menu.";

impl Bridge {
    pub fn new(link_file: std::path::PathBuf) -> Self {
        Self {
            link_file,
            client: reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(60))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("an HTTP client"),
            session: Mutex::new(None),
        }
    }

    /// Signs in with the link in the file. The agent takes a token once, so a link already used is refused.
    fn sign_in(&self) -> Option<Session> {
        let (port, token) = parse_link(&std::fs::read_to_string(&self.link_file).ok()?)?;
        let res = self
            .client
            .post(format!("http://127.0.0.1:{port}/api/settings/session"))
            .header("Origin", format!("http://127.0.0.1:{port}"))
            .json(&serde_json::json!({ "token": token }))
            .send()
            .ok()?;
        if !res.status().is_success() {
            return None;
        }
        let cookie = res
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|c| c.split(';').next().map(str::to_string))?;
        let csrf = res.json::<serde_json::Value>().ok()?["csrfToken"].as_str()?.to_string();
        Some(Session { port, cookie, csrf })
    }

    fn send(&self, s: &Session, method: &str, path: &str, body: &[u8], content_type: Option<&str>) -> Option<Reply> {
        let method = reqwest::Method::from_bytes(method.as_bytes()).ok()?;
        let mut req = self
            .client
            .request(method, format!("http://127.0.0.1:{}{path}", s.port))
            .header("Origin", format!("http://127.0.0.1:{}", s.port))
            .header("Cookie", &s.cookie)
            .header("X-CSRF-Token", &s.csrf);
        if !body.is_empty() {
            req = req
                .header("Content-Type", content_type.unwrap_or("application/json"))
                .body(body.to_vec());
        }
        let res = req.send().ok()?;
        let status = res.status().as_u16();
        let content_type = res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/json")
            .to_string();
        Some(Reply {
            status,
            content_type,
            body: res.bytes().ok()?.to_vec(),
        })
    }

    /// A new one-time link to the agent's own settings page, asked for with the bridge's session.
    pub fn page_link(&self) -> Option<String> {
        let r = self.call("POST", "/this-computer/api/settings/page-link", b"{}", None);
        let url = serde_json::from_slice::<serde_json::Value>(&r.body).ok()?["url"]
            .as_str()?
            .to_string();
        (r.status == 200 && crate::window_app::settings_origin(&url).is_some()).then_some(url)
    }

    /// Carries one request of the app to the agent and its answer back. A refused session is signed in again once.
    pub fn call(&self, method: &str, path_and_query: &str, body: &[u8], content_type: Option<&str>) -> Reply {
        let Some(path) = agent_path(path_and_query) else {
            return failure(404, "Not found");
        };
        let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        for attempt in 0..2 {
            if session.is_none() {
                *session = self.sign_in();
            }
            let Some(s) = session.as_ref() else {
                return failure(401, REOPEN);
            };
            match self.send(s, method, &path, body, content_type) {
                Some(r) if r.status == 401 && attempt == 0 => *session = None,
                Some(r) => return r,
                None => {
                    *session = None;
                    return failure(502, REOPEN);
                }
            }
        }
        failure(401, REOPEN)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_api_paths_go_through_and_never_the_sign_in() {
        let ok = |p: &str| agent_path(p);
        assert_eq!(ok("/this-computer/api/link").as_deref(), Some("/api/link"));
        assert_eq!(
            ok("/this-computer/api/projects?x=1").as_deref(),
            Some("/api/projects?x=1")
        );
        for bad in [
            "/this-computer/settings",
            "/this-computer/",
            "/this-computer/api/settings/session",
            "/this-computer/api/settings/session?a=b",
            "/this-computer/api/../settings",
            "/this-computer/api//x",
            "/this-computer/api/a\\b",
            "/this-computer/api/a b",
            "/this-computerx/api/link",
            "/api/link",
        ] {
            assert_eq!(ok(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_link_gives_its_port_and_token_and_nothing_else_does() {
        assert_eq!(
            parse_link("http://127.0.0.1:4700/settings#abc123\n"),
            Some((4700, "abc123".into()))
        );
        for bad in [
            "http://127.0.0.1:4700/settings",
            "http://evil.com:4700/settings#abc",
            "http://127.0.0.1:80/settings#abc",
            "http://127.0.0.1:4700/settings#a/b",
            "",
        ] {
            assert_eq!(parse_link(bad), None, "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_link_is_left_for_this_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(LINK_FILE);
        leave_link(&file, "http://127.0.0.1:4700/settings#abc").unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(std::fs::read_to_string(&file).unwrap().ends_with("#abc"));
    }

    /// A stand-in agent: the sign-in, then one answer, then one refused session and a second sign-in.
    #[test]
    fn it_signs_in_once_carries_the_answer_and_signs_in_again_when_refused() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            let mut signins = 0;
            let mut refused = false;
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let text = String::from_utf8_lossy(&buf[..n]).to_string();
                let line = text.lines().next().unwrap_or("").to_string();
                log.lock().unwrap().push(line.clone());
                let (status, extra, body) = if line.starts_with("POST /api/settings/session") {
                    signins += 1;
                    (
                        200,
                        "Set-Cookie: rt_1=abc; HttpOnly\r\n",
                        r#"{"csrfToken":"c1"}"#.to_string(),
                    )
                } else if line.starts_with("GET /api/link") && !refused {
                    refused = true;
                    (401, "", r#"{"error":"no"}"#.to_string())
                } else {
                    let lower = text.to_ascii_lowercase();
                    assert!(lower.contains("cookie: rt_1=abc"), "{text}");
                    assert!(lower.contains("x-csrf-token: c1"), "{text}");
                    (200, "", format!(r#"{{"signins":{signins}}}"#))
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(LINK_FILE);
        leave_link(&file, &format!("http://127.0.0.1:{port}/settings#tok")).unwrap();
        let bridge = Bridge::new(file);
        let r = bridge.call("GET", "/this-computer/api/link", b"", None);
        assert_eq!(r.status, 200);
        assert_eq!(String::from_utf8_lossy(&r.body), r#"{"signins":2}"#);
        assert_eq!(bridge.call("GET", "/this-computer/settings", b"", None).status, 404);
    }
}
