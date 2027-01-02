//! Linking this agent to retaskable.com (Retaskable.com agent/src/link.ts, cloud.md section 4.2): the OAuth device
//! authorization grant (RFC 8628), like `gh auth login`. The refresh token goes in the credential store
//! (`credentials`), one per URL, and is swapped for short-lived access tokens (`DeviceTokens`).
mod credentials;
#[cfg(test)]
pub(crate) mod fake_cloud;
pub mod pending;
#[cfg(test)]
mod tests;

use crate::env::Env;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use reqwest::Url;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

pub use credentials::{
    FileStore, TokenStore, credential_file_note, credentials_file, keychain, keychain_for, os_store,
};

use crate::config::ConfigFile;

/// retaskable.com's three environments (environments.md section 2), in the order the tray lists them.
pub const ENVIRONMENTS: [(&str, &str); 3] = [
    ("production", "https://retaskable.com"),
    ("staging", "https://staging.retaskable.com"),
    ("local", "http://localhost:8787"),
];

const DEFAULT_CLOUD_URL: &str = ENVIRONMENTS[0].1;

/// The device-code grant's `grant_type` (shared/deviceGrant.ts).
const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// The URL of the environment named `name` (`production`, `staging` or `local`).
pub fn environment_url(name: &str) -> Option<&'static str> {
    ENVIRONMENTS.iter().find(|(n, _)| *n == name).map(|(_, url)| *url)
}

/// Production, Staging or Local for retaskable.com's three, else Custom.
pub fn environment_name(url: &str) -> &'static str {
    match crate::text::trim_url(url) {
        "https://retaskable.com" => "Production",
        "https://staging.retaskable.com" => "Staging",
        "http://localhost:8787" => "Local",
        _ => "Custom",
    }
}

/// installers/03-the-bundle-agent-bundle.md section 3.8 "One environment" (tray.md decision 7): a release
/// build's own cloud, ignoring `cloud.url` and `RETASKABLE_CLOUD_URL` entirely, so `cloud_url`/`cloud_urls`
/// answer only it.
fn fixed_environment_url(build: Option<&crate::release::Build>) -> Option<&'static str> {
    environment_url(build?.environment.name())
}

/// The cloud this agent links to: `build.json`'s environment in a release build (section 3.8), else
/// `RETASKABLE_CLOUD_URL`, else `cloud.url`, else retaskable.com. No trailing slash. Errors on an address
/// that isn't http or https, before anything is sent.
pub fn cloud_url(cfg: &ConfigFile, env: &Env, build: Option<&crate::release::Build>) -> Result<String> {
    if let Some(fixed) = fixed_environment_url(build) {
        return Ok(fixed.to_string());
    }
    let url = env
        .get("RETASKABLE_CLOUD_URL")
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
        .or_else(|| {
            cfg.machine
                .cloud
                .url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(String::from)
        })
        .unwrap_or_else(|| DEFAULT_CLOUD_URL.to_string());
    valid_http_url(&url, "cloud")?;
    Ok(crate::text::trim_url(&url).to_string())
}

/// Parses `url` as an address and requires http or https, before anything is sent to it (link.ts `httpUrl`).
pub(crate) fn valid_http_url(url: &str, what: &str) -> Result<()> {
    let parsed = Url::parse(url).with_context(|| format!("The {what} URL isn't an address: {url}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("The {what} URL must be http or https: {url}");
    }
    Ok(())
}

/// Opens `url` in the default browser, without a shell, as the TypeScript agent's `openUrl` does
/// (tray.md section 4.4): `rundll32 url.dll,FileProtocolHandler` on Windows, `open` on macOS, `xdg-open` on
/// Linux. Only `http(s)` addresses; spawned, not waited on.
pub fn open_url(url: &str) -> Result<()> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        bail!("not an http(s) URL: {url}");
    }
    // A start check (installers/03, section 3.10) runs a throwaway agent that must not open a person's browser.
    if std::env::var_os("RETASKABLE_NO_BROWSER").is_some() {
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = crate::spawn::command("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = crate::spawn::command("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = crate::spawn::command("xdg-open");
    cmd.arg(url);
    cmd.spawn().with_context(|| format!("opening {url}"))?;
    Ok(())
}

/// Every cloud this agent connects to (environments.md section 3.4): the three environments, then the agent's own
/// cloud URL when it's none of them, the Custom one. A bad `cloud.url` is logged, and the three still connect. A
/// release build (section 3.8) has only its one, fixed environment, never the other two or a Custom one.
pub fn cloud_urls(cfg: &ConfigFile, env: &Env, build: Option<&crate::release::Build>) -> Vec<String> {
    if let Some(fixed) = fixed_environment_url(build) {
        return vec![fixed.to_string()];
    }
    let mut urls: Vec<String> = ENVIRONMENTS.iter().map(|(_, url)| url.to_string()).collect();
    match cloud_url(cfg, env, None) {
        Ok(own) if !urls.contains(&own) => urls.push(own),
        Ok(_) => {}
        Err(e) => tracing::warn!("cloud.url isn't a valid address: {e:#}"),
    }
    urls
}

/// What a link is to: retaskable.com's device endpoints are under `/api/device`.
#[derive(Debug, Clone, Copy)]
pub struct LinkTarget {
    pub name: &'static str,
    pub device_path: &'static str,
    /// Where the URL comes from, for a message when it can't be reached.
    pub setting: &'static str,
}

pub const CLOUD_TARGET: LinkTarget = LinkTarget {
    name: "cloud",
    device_path: "/api/device",
    setting: "cloud.url or RETASKABLE_CLOUD_URL",
};

/// The shared backlog store's device endpoints are under `/v1/device` (backlog.md section 4.2).
pub const BACKLOG_TARGET: LinkTarget = LinkTarget {
    name: "backlog store",
    device_path: "/v1/device",
    setting: "RETASKABLE_BACKLOG_URL",
};

/// The name this machine goes by on retaskable.com: `RETASKABLE_MACHINE` when set (a container's hostname is a random
/// id, docker.md section 3), else the hostname.
pub fn machine_name(env: &Env) -> String {
    env.get("RETASKABLE_MACHINE")
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .or_else(|| Some(gethostname::gethostname().to_string_lossy().to_string()).filter(|h| !h.is_empty()))
        .unwrap_or_else(|| "unknown".to_string())
}

/// What the `/link` page shows about this machine. `version` is this crate's own in a checkout,
/// or a release build's `build.json` one.
pub fn machine_info(env: &Env, version: &str) -> Value {
    let os = match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    };
    json!({
        "machine": crate::text::truncate_utf16(&machine_name(env), 100),
        "os": os,
        "agentVersion": version,
    })
}

/// The code to show while a link waits for approval.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceCode {
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub expires_in: u64,
}

/// One link's device flow (link.ts `link`).
pub struct Link<'a> {
    pub http: reqwest::Client,
    pub store: &'a dyn TokenStore,
    /// `machine_info`, sent with the code request.
    pub machine: Value,
    pub target: LinkTarget,
    /// What one second of the server's polling interval is: a second, or less in tests.
    pub second: Duration,
}

impl Link<'_> {
    /// Asks `url` for a device code, shows it with `on_code`, polls until approved, and stores the refresh token.
    /// The agent's id on the cloud when it's done.
    pub async fn run(&self, url: &str, on_code: impl FnOnce(&DeviceCode)) -> Result<u64> {
        let (device_code, interval, code) = self.request_code(url, &self.machine).await?;
        on_code(&code);
        self.poll(url, &device_code, interval).await
    }

    /// The `/code` half of [`run`](Self::run), split out so a combined request (programs.md "one press links a
    /// computer") can ask the shared backlog store for its own code first and fold its `user_code` into
    /// retaskable.com's own request `body`, before either is shown or polled. The device code (never shown), the
    /// polling interval in seconds, and what `on_code` would have been shown.
    pub(crate) async fn request_code(&self, url: &str, body: &Value) -> Result<(String, u64, DeviceCode)> {
        let path = self.target.device_path;
        let (ok, code) = self.post(url, &format!("{path}/code"), body).await?;
        if !ok {
            bail!("Couldn't get a code: {}", describe(&code));
        }
        let interval = code
            .get("interval")
            .and_then(Value::as_u64)
            .filter(|i| *i > 0)
            .unwrap_or(5);
        Ok((
            text(&code, "device_code"),
            interval,
            DeviceCode {
                user_code: text(&code, "user_code"),
                verification_uri: text(&code, "verification_uri"),
                verification_uri_complete: text(&code, "verification_uri_complete"),
                expires_in: code
                    .get("expires_in")
                    .and_then(Value::as_u64)
                    .filter(|e| *e > 0)
                    .unwrap_or(600),
            },
        ))
    }

    /// The polling half of [`run`](Self::run): polls until `device_code` is approved, denied or expires, storing
    /// the refresh token on success. The agent's id on the cloud when it's done.
    pub(crate) async fn poll(&self, url: &str, device_code: &str, mut interval: u64) -> Result<u64> {
        let path = self.target.device_path;
        loop {
            tokio::time::sleep(self.second * interval as u32).await;
            let body = json!({ "grant_type": DEVICE_CODE_GRANT, "device_code": device_code });
            let (ok, res) = self.post(url, &format!("{path}/token"), &body).await?;
            if ok {
                let refresh = res
                    .get("refresh_token")
                    .and_then(Value::as_str)
                    .filter(|t| !t.is_empty());
                let Some(refresh) = refresh else {
                    bail!("The {} approved the link but sent no refresh token.", self.target.name);
                };
                self.store.set(url, refresh)?;
                // The cloud sends the id as a number, the backlog store as a string (`String(agentId)`).
                let id = res.get("agent_id").and_then(|v| match v {
                    Value::String(s) => s.parse().ok(),
                    v => v.as_u64(),
                });
                return Ok(id.unwrap_or(0));
            }
            match res.get("error").and_then(Value::as_str) {
                Some("authorization_pending") => {}
                Some("slow_down") => interval += 5, // RFC 8628 section 3.5
                Some("access_denied") => bail!("The link was denied on the /link page."),
                Some("expired_token") => bail!("The code expired before it was approved. Run the link again."),
                _ => bail!("Linking failed: {}", describe(&res)),
            }
        }
    }

    /// POSTs JSON; whether it answered 2xx, and its JSON body.
    async fn post(&self, url: &str, path: &str, body: &Value) -> Result<(bool, Map<String, Value>)> {
        let res = self
            .http
            .post(format!("{url}{path}"))
            .json(body)
            .send()
            .await
            .map_err(|e| anyhow!("Couldn't reach {url}: {}. Check {}.", cause(&e), self.target.setting))?;
        let status = res.status();
        match res.json::<Value>().await {
            Ok(Value::Object(json)) => Ok((status.is_success(), json)),
            _ => bail!(
                "{url}{path} answered {} without JSON. Is {url} a Retaskable {}?",
                status.as_u16(),
                self.target.name
            ),
        }
    }
}

fn text(json: &Map<String, Value>, key: &str) -> String {
    match json.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => String::new(),
    }
}

fn describe(json: &Map<String, Value>) -> String {
    ["error_description", "error", "message"]
        .iter()
        .find_map(|k| {
            // A null field says nothing (`??` in the TypeScript agent): the next one is tried.
            json.get(*k)
                .filter(|v| !v.is_null())
                .map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))
        })
        .unwrap_or_else(|| Value::Object(json.clone()).to_string())
}

/// The innermost cause of a request's failure ("connection refused"), as the TypeScript agent's `causeMessage`.
pub(crate) fn cause(err: &(dyn std::error::Error + 'static)) -> String {
    let mut inner = err;
    while let Some(next) = inner.source() {
        inner = next;
    }
    inner.to_string()
}

/// installers/03-the-bundle-agent-bundle.md section 3.10: logged once at start, after the connections start, naming
/// every cloud and the shared backlog store and whether each is linked — a checkout or release build alike (the
/// release build's start check greps for it), the same words `linksLine`/`computerView.ts` uses for This computer's
/// settings. For example: "Links: staging.retaskable.com not linked, backlog store backlog.retaskable.com not linked".
pub fn links_line(cloud_urls: &[String], backlog_url: &str, linked: impl Fn(&str) -> bool) -> String {
    let mut parts: Vec<String> = cloud_urls
        .iter()
        .map(|url| format!("{} {}", strip_scheme(url), state(linked(url))))
        .collect();
    parts.push(format!(
        "backlog store {} {}",
        strip_scheme(backlog_url),
        state(linked(backlog_url))
    ));
    format!("Links: {}", parts.join(", "))
}

fn strip_scheme(url: &str) -> &str {
    url.trim_start_matches("https://").trim_start_matches("http://")
}

fn state(linked: bool) -> &'static str {
    if linked { "linked" } else { "not linked" }
}

/// An access token for one cloud, or why there's none.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenAnswer {
    Token {
        url: String,
        access_token: String,
    },
    /// Not linked: look again later.
    Idle,
    /// The cloud couldn't be reached.
    Unreachable,
}

/// An access token is used until a minute before it expires.
const TOKEN_MARGIN: Duration = Duration::from_secs(60);

/// The access token's lifetime when a `/token` reply's `expires_in` is missing, zero or unreadable: the store's own
/// (`ACCESS_TOKEN_SECONDS` in `shared/deviceGrant.ts`, 15 minutes), so a token still gets kept and used for a real
/// stretch instead of reading as already past [`TOKEN_MARGIN`] and forcing a refresh on every single call.
const FALLBACK_EXPIRES_IN: u64 = 15 * 60;

/// `expires_in` from a `/token` reply: the device grant RFC (8628) has it as a JSON number of whole seconds, read
/// here as a number or (some issuers send it this way) a numeric string. Missing, zero or unreadable falls back to
/// [`FALLBACK_EXPIRES_IN`] rather than `0`, which `Instant::now() + Duration::from_secs(0)` would read as already
/// expired.
fn expires_in_seconds(json: &Value) -> u64 {
    let field = json.get("expires_in");
    field
        .and_then(Value::as_u64)
        .or_else(|| field.and_then(Value::as_str).and_then(|s| s.trim().parse().ok()))
        .filter(|seconds| *seconds > 0)
        .unwrap_or(FALLBACK_EXPIRES_IN)
}

struct Held {
    access_token: String,
    until: Instant,
    /// `DeviceTokens::epoch` when it was handed out: a forget since makes it no good.
    epoch: u64,
}

/// One link's access token, refreshed from the stored refresh token when it runs out (link.ts `DeviceTokens`).
/// Refresh tokens rotate on every use and reusing one unlinks the agent, so there's only ever one refresh under way:
/// the lock is held across it.
pub struct DeviceTokens {
    url: String,
    target: LinkTarget,
    store: Arc<dyn TokenStore>,
    http: crate::http_client::Pool,
    held: Mutex<Option<Held>>,
    /// Counts `forget`s, so a refresh under way can tell it was forgotten and drop what it gets.
    epoch: AtomicU64,
    /// The cloud answered `invalid_grant` (its token deleted) and nothing has linked or forgotten since.
    unlinked_on_site: AtomicBool,
}

impl DeviceTokens {
    pub fn new(
        url: String,
        target: LinkTarget,
        store: Arc<dyn TokenStore>,
        http: impl Into<crate::http_client::Pool>,
    ) -> Self {
        Self {
            url,
            target,
            store,
            http: http.into(),
            held: Mutex::new(None),
            epoch: AtomicU64::new(0),
            unlinked_on_site: AtomicBool::new(false),
        }
    }

    /// The cloud's address.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Whether a refresh token is stored (a store that can't be read counts as none).
    pub fn linked(&self) -> bool {
        matches!(self.store.get(&self.url), Ok(Some(_)))
    }

    /// Whether the cloud answered `invalid_grant`, until the next link (a stored token found) or forget.
    pub fn unlinked_on_site(&self) -> bool {
        self.unlinked_on_site.load(Ordering::SeqCst)
    }

    /// Deletes the refresh token and drops the access token in hand; a refresh under way stores nothing of what
    /// it gets (link.ts `forget`).
    pub fn forget(&self) -> Result<()> {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.unlinked_on_site.store(false, Ordering::SeqCst);
        self.store.delete(&self.url)
    }

    /// The token in hand while it has a minute left, else a fresh one. `stale`: a token the caller found no good,
    /// which isn't handed out again.
    pub async fn access_token(&self, stale: Option<&str>) -> TokenAnswer {
        let mut held = self.held.lock().await;
        if let Some(h) = held.as_ref()
            && Some(h.access_token.as_str()) != stale
            && Instant::now() < h.until
            && h.epoch == self.epoch.load(Ordering::SeqCst)
        {
            return TokenAnswer::Token {
                url: self.url.clone(),
                access_token: h.access_token.clone(),
            };
        }
        *held = None;
        let (answer, fresh) = self.refresh().await;
        *held = fresh;
        answer
    }

    /// Waits up to `wait` for a refresh under way to answer and store its new refresh token. Exiting in the middle of
    /// one loses the token the server just rotated to, and the next start's replay of the old one unlinks the agent.
    /// `then` runs with no refresh able to start, to stop whatever would start one.
    pub async fn settled(&self, wait: Duration, then: impl FnOnce()) {
        let _held = tokio::time::timeout(wait, self.held.lock()).await;
        then();
    }

    /// Swaps the refresh token for an access token, storing the new refresh token at once.
    async fn refresh(&self) -> (TokenAnswer, Option<Held>) {
        let url = &self.url;
        let epoch = self.epoch.load(Ordering::SeqCst);
        let forgotten = || self.epoch.load(Ordering::SeqCst) != epoch;
        let refresh_token = match self.store.get(url) {
            Ok(Some(token)) => {
                self.unlinked_on_site.store(false, Ordering::SeqCst); // linked again
                token
            }
            Ok(None) => return (TokenAnswer::Idle, None), // not linked (yet)
            Err(e) => {
                tracing::warn!("cloud ({url}): not connecting: {e:#}");
                return (TokenAnswer::Idle, None);
            }
        };
        let body = json!({ "grant_type": "refresh_token", "refresh_token": refresh_token });
        let sent = self
            .http
            .client()
            .post(format!("{url}{}/token", self.target.device_path))
            .json(&body)
            .send()
            .await;
        let res = match self.http.note(sent) {
            Ok(res) => res,
            Err(e) => {
                tracing::warn!("cloud ({url}): couldn't reach {url}: {}", crate::http_client::chain(&e));
                return (TokenAnswer::Unreachable, None);
            }
        };
        let status = res.status();
        let json = res.json::<Value>().await.unwrap_or(Value::Null);
        if forgotten() {
            return (TokenAnswer::Idle, None); // forgotten while it was away: keep nothing
        }
        let access = json.get("access_token").and_then(Value::as_str);
        let rotated = json.get("refresh_token").and_then(Value::as_str);
        if let (true, Some(access), Some(rotated)) = (status.is_success(), access, rotated) {
            if let Err(e) = self.store.set(url, rotated) {
                tracing::warn!("cloud ({url}): couldn't keep the new refresh token: {e:#}");
            }
            if forgotten() {
                // A forget landed between the check and the store.
                let _ = self.store.delete(url);
                return (TokenAnswer::Idle, None);
            }
            let seconds = expires_in_seconds(&json);
            let expires = Instant::now() + Duration::from_secs(seconds);
            let until = expires.checked_sub(TOKEN_MARGIN).unwrap_or(expires);
            let answer = TokenAnswer::Token {
                url: url.clone(),
                access_token: access.to_string(),
            };
            return (
                answer,
                Some(Held {
                    access_token: access.to_string(),
                    until,
                    epoch,
                }),
            );
        }
        let said = |k: &str| json.get(k).and_then(Value::as_str);
        if said("error") == Some("invalid_grant") {
            // Unlinked on the website (or the token was reused): the stored token is no good any more.
            let why = said("error_description").unwrap_or("invalid_grant");
            tracing::warn!("cloud ({url}): not linked any more: {why}");
            self.unlinked_on_site.store(true, Ordering::SeqCst);
            if let Err(e) = self.store.delete(url) {
                tracing::warn!("cloud ({url}): couldn't delete the old token: {e:#}");
            }
            return (TokenAnswer::Idle, None);
        }
        let why = said("error_description").or_else(|| said("error")).unwrap_or("");
        tracing::warn!(
            "cloud ({url}): refreshing the access token failed: {} {why}",
            status.as_u16()
        );
        (TokenAnswer::Unreachable, None)
    }
}
