//! Links started while the agent runs, for the tray to show and start (tray/04-the-tray-agent.md section 4.6, "Link
//! to ▸" and "Waiting for you"): one device flow at a time per cloud, several clouds at once, and the shared
//! backlog's approval. `subscribe` wakes a watcher on every change, so the tray refreshes at once.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;

use serde_json::json;

use super::{BACKLOG_TARGET, CLOUD_TARGET, DeviceCode, Link, LinkTarget, TokenStore, machine_info};
use crate::env::Env;

/// What a link waits on: the code a person types, and the page that approves it.
#[derive(Debug, Clone, PartialEq)]
pub struct Waiting {
    pub user_code: String,
    pub page_url: String,
}

/// The shared backlog's approval: the line the menu shows and the page that approves it.
#[derive(Debug, Clone, PartialEq)]
pub struct BacklogWaiting {
    pub label: String,
    pub page_url: String,
}

/// The label of a backlog link that waits on an approval, as against the "Unlinked on ..." prompt.
const APPROVE_LABEL: &str = "Approve the shared backlog";

impl BacklogWaiting {
    pub fn approve(page_url: &str) -> Self {
        Self {
            label: APPROVE_LABEL.into(),
            page_url: page_url.into(),
        }
    }

    pub fn unlinked(host: &str, page_url: &str) -> Self {
        Self {
            label: format!("Unlinked on {host}: link again?"),
            page_url: page_url.into(),
        }
    }
}

/// How a link that was started ended, for the settings page to say (never a token: the flow's own error words).
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Linked,
    Failed(String),
}

/// What a start does besides the flow itself.
#[derive(Debug, Clone, Default)]
pub struct StartOpts {
    /// Open the approval page in this computer's browser, as the tray does. The settings page shows it as a link
    /// instead, so a click there opens one tab, not two.
    pub open_browser: bool,
    /// On success, start the link to this shared backlog store next, as `retaskable link` does after
    /// retaskable.com's (nothing when this computer already holds that link).
    pub then_backlog: Option<String>,
}

/// An approval address that is safe to show as a link: only an http(s) one, as the store sent it.
pub fn web_address(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.to_string())
}

/// Opens a page in the browser; `super::open_url` in the agent, a recorder in tests.
pub type Opener = Arc<dyn Fn(&str) -> anyhow::Result<()> + Send + Sync>;

#[derive(Default)]
struct State {
    /// A cloud with a flow under way: `None` until its code arrives.
    clouds: BTreeMap<String, Option<Waiting>>,
    backlog: Option<BacklogWaiting>,
    /// How each link started since this run began last ended, until it is started again.
    done: BTreeMap<String, Outcome>,
}

struct Inner {
    store: Arc<dyn TokenStore>,
    http: reqwest::Client,
    machine: serde_json::Value,
    opener: Opener,
    second: Duration,
    state: Mutex<State>,
    changes: watch::Sender<u64>,
}

#[derive(Clone)]
pub struct Links(Arc<Inner>);

impl Links {
    pub fn new(store: Arc<dyn TokenStore>, http: reqwest::Client, env: &Env, version: &str) -> Self {
        Self::with(
            store,
            http,
            machine_info(env, version),
            Arc::new(super::open_url),
            Duration::from_secs(1),
        )
    }

    pub fn with(
        store: Arc<dyn TokenStore>,
        http: reqwest::Client,
        machine: serde_json::Value,
        opener: Opener,
        second: Duration,
    ) -> Self {
        Self(Arc::new(Inner {
            store,
            http,
            machine,
            opener,
            second,
            state: Mutex::default(),
            changes: watch::channel(0).0,
        }))
    }

    /// A receiver that changes whenever any waiting state does.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.changes.subscribe()
    }

    /// The code `url` waits on, while its link does.
    pub fn waiting(&self, url: &str) -> Option<Waiting> {
        self.0.state.lock().unwrap().clouds.get(url).cloned().flatten()
    }

    /// Whether no link to `url` is under way, so `start` would begin one.
    pub fn start_allowed(&self, url: &str) -> bool {
        !self.0.state.lock().unwrap().clouds.contains_key(url)
    }

    pub fn backlog(&self) -> Option<BacklogWaiting> {
        self.0.state.lock().unwrap().backlog.clone()
    }

    pub fn set_backlog(&self, waiting: Option<BacklogWaiting>) {
        self.0.state.lock().unwrap().backlog = waiting;
        self.notify();
    }

    fn notify(&self) {
        self.0.changes.send_modify(|n| *n += 1);
    }

    /// How the last link to `url` ended, while it hasn't been started again.
    pub fn outcome(&self, url: &str) -> Option<Outcome> {
        self.0.state.lock().unwrap().done.get(url).cloned()
    }

    /// Starts the device flow against `url` in a task and opens its `/link?code=…` page. Does nothing, and
    /// returns false, while a link to `url` is already under way. A finished link stores its token as
    /// `retaskable link` does; success, expiry and an error all clear the waiting state.
    pub fn start(&self, url: &str) -> bool {
        self.start_flow(
            url,
            CLOUD_TARGET,
            StartOpts {
                open_browser: true,
                then_backlog: None,
            },
        )
    }

    /// [`start`](Self::start) for retaskable.com or, with `BACKLOG_TARGET`, the shared backlog store (which the tray
    /// also shows under "Waiting for you"). With `then_backlog` naming a store not yet linked, a `CLOUD_TARGET` link
    /// asks it for its own code first and folds it into retaskable.com's own code request as `backlogUserCode`
    /// (installers/04-every-agent-on-the-shared-backlog-shared.md section 4.2, "one press"): approving the one
    /// retaskable.com page links the store too, with no second page. Only when the store can't be asked for a code
    /// at all, or its half isn't approved once retaskable.com's is, does this fall back to the old, separate flow
    /// and page for the store, started once retaskable.com's link succeeds.
    pub fn start_flow(&self, url: &str, target: LinkTarget, opts: StartOpts) -> bool {
        let backlog = target.device_path == BACKLOG_TARGET.device_path;
        {
            let mut state = self.0.state.lock().unwrap();
            // The store's own start at launch holds only the tray's line, not a flow under `clouds`.
            let approving = state.backlog.as_ref().is_some_and(|b| b.label == APPROVE_LABEL);
            if state.clouds.contains_key(url) || (backlog && approving) {
                return false;
            }
            state.clouds.insert(url.to_string(), None);
            state.done.remove(url);
        }
        self.notify();
        let one_press = (!backlog)
            .then(|| opts.then_backlog.clone())
            .flatten()
            .filter(|next| !matches!(self.0.store.get(next), Ok(Some(_))));
        let (links, url) = (self.clone(), url.to_string());
        tokio::spawn(async move {
            if let Some(backlog_url) = one_press {
                run_one_press(links, url, backlog_url, opts).await;
                return;
            }
            run_single(links, url, target, opts, backlog).await;
        });
        true
    }
}

/// The plain, single-target flow ([`Links::start_flow`] without a one-press combination): shows and, when asked,
/// opens its own page, then polls until it is approved, denied or expires. On success with `then_backlog` naming a
/// store not yet linked, starts that store's own flow next (the old, separate two-page behaviour, also how a
/// one-press attempt falls back when the store's half doesn't come through).
async fn run_single(links: Links, url: String, target: LinkTarget, opts: StartOpts, backlog: bool) {
    let flow = Link {
        http: links.0.http.clone(),
        store: links.0.store.as_ref(),
        machine: links.0.machine.clone(),
        target,
        second: links.0.second,
    };
    let shown = |code: &DeviceCode| show_code(&links, &url, backlog, opts.open_browser, code);
    let result = flow.run(&url, shown).await;
    finish(&links, &url, backlog, result, opts);
}

/// One press (installers/04 section 4.2): asks the backlog store for its own code, folds it into retaskable.com's
/// own code request, shows only retaskable.com's page, and polls both at once. The backlog's `user_code` is never
/// carried on the approval page or a query string — only in this one direct, outbound request, so nothing a
/// browser shows or a crafted link could carry is ever trusted for which machine's backlog code a press approves.
async fn run_one_press(links: Links, cloud_url: String, backlog_url: String, opts: StartOpts) {
    // Reserves the store's own row too (the settings page's separate "Link to backlog" button reads it the same
    // way as a standalone flow's), so a press of that button can't race this request with one of its own.
    if !reserve_row(&links, &backlog_url) {
        run_single(links, cloud_url, CLOUD_TARGET, opts, false).await;
        return;
    }
    links.notify();
    let release_backlog_row = |links: &Links| {
        links.0.state.lock().unwrap().clouds.remove(&backlog_url);
        links.notify();
    };
    let backlog_flow = Link {
        http: links.0.http.clone(),
        store: links.0.store.as_ref(),
        machine: links.0.machine.clone(),
        target: BACKLOG_TARGET,
        second: links.0.second,
    };
    // The store can't be asked for a code at all: a plain, cloud-only flow, same as without one-press.
    let Ok((backlog_device_code, backlog_interval, backlog_code)) =
        backlog_flow.request_code(&backlog_url, &links.0.machine).await
    else {
        release_backlog_row(&links);
        run_single(links, cloud_url, CLOUD_TARGET, opts, false).await;
        return;
    };
    let mut cloud_body = links.0.machine.clone();
    if let Some(body) = cloud_body.as_object_mut() {
        body.insert("backlogUserCode".into(), json!(backlog_code.user_code));
    }
    let cloud_flow = Link {
        http: links.0.http.clone(),
        store: links.0.store.as_ref(),
        machine: cloud_body.clone(),
        target: CLOUD_TARGET,
        second: links.0.second,
    };
    let (cloud_device_code, cloud_interval, cloud_code) = match cloud_flow.request_code(&cloud_url, &cloud_body).await {
        Ok(v) => v,
        Err(e) => {
            release_backlog_row(&links);
            finish(&links, &cloud_url, false, Err(e), opts);
            return;
        }
    };
    show_code(&links, &cloud_url, false, opts.open_browser, &cloud_code);
    // Polled side by side, each shown the moment its own result is known: retaskable.com's own Custom row must not
    // wait on the backlog's poll (never shown, and so possibly still pending indefinitely) before saying denied or
    // expired, nor the other way around. Only the fallback below waits for both.
    let cloud_poll = cloud_flow.poll(&cloud_url, &cloud_device_code, cloud_interval);
    let backlog_poll = backlog_flow.poll(&backlog_url, &backlog_device_code, backlog_interval);
    tokio::pin!(cloud_poll, backlog_poll);
    let (mut cloud_ok, mut backlog_result) = (None, None);
    while cloud_ok.is_none() || backlog_result.is_none() {
        tokio::select! {
            result = &mut cloud_poll, if cloud_ok.is_none() => {
                cloud_ok = Some(result.is_ok());
                finish(&links, &cloud_url, false, result, StartOpts::default());
            }
            result = &mut backlog_poll, if backlog_result.is_none() => {
                release_backlog_row(&links);
                backlog_result = Some(result);
            }
        }
    }
    // Only once retaskable.com's own approval is known to have gone through does a denied or expired backlog half
    // fall back to the old, separate flow and page for it — never on a press that was itself denied or left to
    // expire, which falls back to nothing at all.
    if let (Some(true), Some(Err(e))) = (cloud_ok, backlog_result) {
        tracing::warn!("One press didn't link the shared backlog: {e:#}");
        links.start_flow(
            &backlog_url,
            BACKLOG_TARGET,
            StartOpts {
                open_browser: opts.open_browser,
                then_backlog: None,
            },
        );
    }
}

/// Claims `url`'s row for a flow not yet under [`Links::start_flow`] itself (one-press's own backlog request):
/// false when one is already under way there.
fn reserve_row(links: &Links, url: &str) -> bool {
    let mut state = links.0.state.lock().unwrap();
    if state.clouds.contains_key(url) {
        return false;
    }
    state.clouds.insert(url.to_string(), None);
    true
}

/// Records a waiting code, as `on_code` did inline before [`run_single`]/[`run_one_press`] split it out.
fn show_code(links: &Links, url: &str, backlog: bool, open_browser: bool, code: &DeviceCode) {
    let waiting = Waiting {
        user_code: code.user_code.clone(),
        page_url: code.verification_uri_complete.clone(),
    };
    links
        .0
        .state
        .lock()
        .unwrap()
        .clouds
        .insert(url.to_string(), Some(waiting));
    if backlog {
        links.0.state.lock().unwrap().backlog = Some(BacklogWaiting::approve(&code.verification_uri_complete));
    }
    links.notify();
    if !open_browser {
        return;
    }
    if let Err(e) = (links.0.opener)(&code.verification_uri_complete) {
        tracing::warn!("couldn't open the link page for {url}: {e:#}");
    }
}

/// Records how a flow to `url` ended, as the tail of [`Links::start_flow`] did before the one-press split.
fn finish(links: &Links, url: &str, backlog: bool, result: anyhow::Result<u64>, opts: StartOpts) {
    let outcome = match &result {
        Ok(id) => {
            tracing::info!("Linked to {url} as agent {id}.");
            Outcome::Linked
        }
        Err(e) => {
            tracing::warn!("Couldn't link to {url}: {e:#}");
            Outcome::Failed(format!("{e:#}"))
        }
    };
    {
        let mut state = links.0.state.lock().unwrap();
        state.clouds.remove(url);
        state.done.insert(url.to_string(), outcome);
        if backlog {
            state.backlog = None;
        }
    }
    links.notify();
    if let (true, Some(next)) = (result.is_ok(), opts.then_backlog.as_deref()) {
        crate::backlog::clear_unlinked_on_site();
        if !matches!(links.0.store.get(next), Ok(Some(_))) {
            let then = StartOpts {
                then_backlog: None,
                ..opts
            };
            links.start_flow(next, BACKLOG_TARGET, then);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::web_address;

    #[test]
    fn web_address_keeps_http_and_https_addresses_as_the_url_parser_writes_them() {
        assert_eq!(
            web_address("https://retaskable.com/link?code=AB-12").as_deref(),
            Some("https://retaskable.com/link?code=AB-12")
        );
        assert_eq!(
            web_address("http://localhost:8787/link").as_deref(),
            Some("http://localhost:8787/link")
        );
        // A bare host gains the root path, so what is shown is the normalised form.
        assert_eq!(
            web_address("https://retaskable.com").as_deref(),
            Some("https://retaskable.com/")
        );
    }

    #[test]
    fn web_address_refuses_other_schemes_and_text_that_is_no_url() {
        for bad in [
            "javascript:alert(1)",
            "data:text/html,<b>x</b>",
            "file:///etc/passwd",
            "ftp://retaskable.com/link",
            "retaskable.com/link",
            "/link?code=1",
            "",
        ] {
            assert_eq!(web_address(bad), None, "{bad:?} must not become a link");
        }
    }
}
