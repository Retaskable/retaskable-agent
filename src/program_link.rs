//! How the Chat Agent and the CI runner are linked (agent-settings.md section 4.6, programs.md): the one place that says
//! each one's role, its own credential identity and what it links to. `retaskable-chat-agent link`, `retaskable-ci link`
//! and the settings page's **Link** button (`page_host::link`) all read it, so the token the page writes is the one the
//! program's own command would, in the same store with the same permissions, and the running program finds it with no
//! restart (`link::DeviceTokens` reads its store on every refresh).
//!
//! A neutral module (programs.md): it names neither program's own code.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::backlog;
use crate::config::ConfigFile;
use crate::env::Env;
use crate::link::{self, BACKLOG_TARGET, CLOUD_TARGET, DeviceCode, Link, LinkTarget, TokenAnswer, TokenStore};
use crate::paths;
use crate::program_status::{CHAT_AGENT, CI_RUNNER};
use crate::view::CloudToken;

/// One program's link.
pub struct Spec {
    /// `program_status`'s id for it.
    pub program: &'static str,
    /// What the page calls it.
    pub label: &'static str,
    /// The `role` its code request carries, which the store's `/link` page shows.
    pub role: &'static str,
    /// The OS credential service its tokens are kept under: its own identity, never the Coding Agent's.
    pub service: &'static str,
    /// The variable that names a file for its tokens instead (a container has no OS credential store).
    pub file_var: &'static str,
    /// Whether it links to retaskable.com's Worker as well as the shared backlog store.
    pub cloud: bool,
    /// The terminal command that does the same, for a program the page can't link.
    pub command: &'static str,
}

pub const CI: Spec = Spec {
    program: CI_RUNNER,
    label: "CI runner",
    role: "ci",
    service: "retaskable-ci",
    file_var: "RETASKABLE_CI_CREDENTIALS_FILE",
    cloud: false,
    command: "retaskable-ci link",
};

pub const CHAT: Spec = Spec {
    program: CHAT_AGENT,
    label: "Chat agent",
    role: "chat",
    service: "retaskable-chat",
    file_var: "RETASKABLE_CHAT_CREDENTIALS_FILE",
    cloud: true,
    command: "retaskable-chat-agent link",
};

/// The spec of the program with id `program`.
pub fn spec(program: &str) -> Option<&'static Spec> {
    [&CI, &CHAT].into_iter().find(|s| s.program == program)
}

/// One link to make: what it is called, where, and which device endpoints.
pub struct Step {
    pub label: &'static str,
    pub url: String,
    pub target: LinkTarget,
}

impl Spec {
    /// Its own folder inside the data folder `root`.
    pub fn folder(&self, root: &Path) -> PathBuf {
        if self.program == CI_RUNNER {
            paths::ci_dir(root)
        } else {
            paths::chat_dir(root)
        }
    }

    /// Where its refresh tokens are kept, as its own command finds them.
    pub fn store(&self, root: &Path, env: &Env) -> Arc<dyn TokenStore> {
        link::keychain_for(&self.folder(root), env, self.service, self.file_var)
    }

    /// This machine and the role the program asks to be linked as.
    pub fn machine(&self, env: &Env, version: &str) -> Value {
        let mut info = link::machine_info(env, version);
        if let Some(o) = info.as_object_mut() {
            o.insert("role".into(), json!(self.role));
        }
        info
    }

    /// What it links to, in order, each address checked before anything is sent. The Worker is `RETASKABLE_CLOUD_URL`,
    /// else retaskable.com: never the Coding Agent's config.json, which the Chat Agent doesn't read.
    pub fn steps(&self, env: &Env) -> Result<Vec<Step>> {
        let mut steps = Vec::new();
        if self.cloud {
            let url = link::cloud_url(&ConfigFile::default(), env, None)?;
            steps.push(Step {
                label: "retaskable.com",
                url,
                target: CLOUD_TARGET,
            });
        }
        let url = backlog::url(env);
        link::valid_http_url(&url, "backlog store")?;
        steps.push(Step {
            label: "the shared backlog store",
            url,
            target: BACKLOG_TARGET,
        });
        Ok(steps)
    }
}

/// This computer's own root links (its retaskable.com and backlog-store access tokens), for minting a sibling
/// with no person in the loop (programs.md "One approval mints every program's sibling link"). The same live
/// `view::CloudToken`s the connector and the orchestrator's own store calls already keep current — `None` before
/// this computer holds that link itself.
#[derive(Clone, Default)]
pub struct RootLinks {
    pub cloud: Option<Arc<dyn CloudToken>>,
    pub store: Option<Arc<dyn CloudToken>>,
}

impl RootLinks {
    fn for_target(&self, target: LinkTarget) -> Option<&Arc<dyn CloudToken>> {
        if target.device_path == BACKLOG_TARGET.device_path {
            self.store.as_ref()
        } else {
            self.cloud.as_ref()
        }
    }
}

/// Silently asks `step`'s own address to mint `spec`'s sibling token there, bearer the root's own access token
/// (`root`) — no device code, no person in the loop. `None` whenever minting doesn't apply: no root link for this
/// step yet, the root's link is to a different address than `step.url` (a custom cloud, say), an older site or
/// store that answers 404, or any other failure — the caller falls back to the step's own device flow exactly as
/// before this existed.
async fn try_mint(
    spec: &Spec,
    step: &Step,
    root: Option<&Arc<dyn CloudToken>>,
    http: &reqwest::Client,
) -> Option<String> {
    let root = root?;
    if root.url() != step.url {
        return None;
    }
    let TokenAnswer::Token { access_token, .. } = root.answer().await else {
        return None;
    };
    // The store's `/v1/device/mint` takes the role asked for; retaskable.com's `/api/device/mint` mints only the
    // Chat Agent and takes no body (backlog/04-who-may-read-and-write.md section 4.4, cloud/04.2-agents-
    // device-linking.md section 4.2.1).
    let body = if step.target.device_path == BACKLOG_TARGET.device_path {
        json!({ "role": spec.role })
    } else {
        json!({})
    };
    let res = http
        .post(format!("{}{}/mint", step.url, step.target.device_path))
        .bearer_auth(access_token)
        .json(&body)
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    let body = res.json::<Value>().await.ok()?;
    body.get("refresh_token").and_then(Value::as_str).map(String::from)
}

/// Drives `spec`'s own device flow for every step ([`Spec::steps`]) it doesn't yet hold a token for — the one its
/// own `link` command and the settings page's **Link** button both run — logging the code to approve each one
/// (programs.md "The code agent hands the Chat Agent its own link"). Tries [`try_mint`] first for each step, which
/// needs no approval; a step it mints is never put through the device flow. Returns once every step is linked, or
/// the first one that can't be; a step already linked is left alone.
pub async fn auto_link(spec: &Spec, root: &Path, env: &Env, version: &str, own: &RootLinks) -> Result<()> {
    auto_link_every(spec, root, env, version, Duration::from_secs(1), own).await
}

/// [`auto_link`], polling every `second` (a test's is shorter, so it doesn't wait on the real thing).
async fn auto_link_every(
    spec: &Spec,
    root: &Path,
    env: &Env,
    version: &str,
    second: Duration,
    own: &RootLinks,
) -> Result<()> {
    let steps = spec.steps(env)?;
    let store = spec.store(root, env);
    let todo: Vec<Step> = steps
        .into_iter()
        .filter(|s| !matches!(store.get(&s.url), Ok(Some(_))))
        .collect();
    let http = reqwest::Client::new();
    let machine = spec.machine(env, version);
    for step in &todo {
        if let Some(refresh) = try_mint(spec, step, own.for_target(step.target), &http).await {
            store.set(&step.url, &refresh)?;
            tracing::info!(
                "Linked the {} to {} (minted, no approval needed).",
                spec.label,
                step.label
            );
            continue;
        }
        let flow = Link {
            http: http.clone(),
            store: store.as_ref(),
            machine: machine.clone(),
            target: step.target,
            second,
        };
        let (label, step_label, command) = (spec.label, step.label, spec.command);
        let shown = |c: &DeviceCode| {
            tracing::info!(
                "{label} isn't linked to {step_label}: approve {} (code {}), or run `{command}`.",
                c.verification_uri_complete,
                c.user_code
            );
        };
        flow.run(&step.url, shown)
            .await
            .with_context(|| format!("linking the {label} to {step_label}"))?;
        tracing::info!("Linked the {label} to {step_label}.");
    }
    Ok(())
}

/// Mints `spec`'s sibling token for every step it doesn't yet hold one for, and nothing else: never the step's own
/// device flow (programs.md "One approval mints every program's sibling link"). For the CI runner, which unlike the
/// Chat Agent has no auto-link of its own (programs.md "The code agent hands the Chat Agent its own link", "Scope"):
/// minting asks for nothing and shows no code, so it carries none of the cost an auto-opened approval page would on
/// a server with no one expecting it. A step minting fails leaves it exactly as before this existed: the settings
/// page's **Link** button or the program's own `link` command.
pub async fn mint_silently(spec: &Spec, root: &Path, env: &Env, own: &RootLinks) -> Result<()> {
    let steps = spec.steps(env)?;
    let store = spec.store(root, env);
    let http = reqwest::Client::new();
    for step in steps {
        if matches!(store.get(&step.url), Ok(Some(_))) {
            continue;
        }
        if let Some(refresh) = try_mint(spec, &step, own.for_target(step.target), &http).await {
            store.set(&step.url, &refresh)?;
            tracing::info!(
                "Linked the {} to {} (minted, no approval needed).",
                spec.label,
                step.label
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_program_links_as_its_own_role_in_its_own_credential_identity() {
        let env = Env::from_pairs([("RETASKABLE_MACHINE", "box")]);
        assert_eq!(CI.machine(&env, "1.0.0")["role"], json!("ci"));
        assert_eq!(CHAT.machine(&env, "1.0.0")["role"], json!("chat"));
        assert_ne!(CI.service, CHAT.service);
        assert_ne!(CI.service, "retaskable", "never the Coding Agent's");
        assert_ne!(CI.file_var, CHAT.file_var);
    }

    #[test]
    fn the_chat_agent_links_the_worker_then_the_store_and_the_ci_runner_only_the_store() {
        let env = Env::from_pairs([
            ("RETASKABLE_CLOUD_URL", "http://cloud.example/"),
            ("RETASKABLE_BACKLOG_URL", "http://store.example"),
        ]);
        let urls = |spec: &Spec| -> Vec<String> { spec.steps(&env).unwrap().into_iter().map(|s| s.url).collect() };
        assert_eq!(urls(&CHAT), ["http://cloud.example", "http://store.example"]);
        assert_eq!(urls(&CI), ["http://store.example"]);
    }

    #[test]
    fn a_program_is_found_by_its_status_id_and_the_code_agent_is_not_one() {
        assert_eq!(spec("ci-runner").map(|s| s.role), Some("ci"));
        assert_eq!(spec("chat-agent").map(|s| s.role), Some("chat"));
        assert!(spec("code-agent").is_none());
    }

    /// A root link the fake cloud's refresh grant accepts (`fake_cloud::REFRESH`), wrapped as the same
    /// `view::CloudToken` the connector and `main.rs`'s own store calls use — never a fresh `TokenStore` of its own,
    /// so a test exercises exactly what `try_mint` is handed in the running agent.
    fn root_link(dir: &Path, name: &str, url: &str, target: link::LinkTarget) -> Arc<dyn CloudToken> {
        let file = dir.join(format!("{name}-root-credentials.json"));
        let store: Arc<dyn TokenStore> = Arc::new(link::FileStore::new(file, "root-test"));
        store.set(url, link::fake_cloud::REFRESH).unwrap();
        Arc::new(link::DeviceTokens::new(
            url.to_string(),
            target,
            store,
            reqwest::Client::new(),
        ))
    }

    /// A file, never the OS credential store (tests must not touch the real one): the same override a container
    /// uses, and the one `src/settings_server/program_link_tests.rs` sets for these two programs.
    fn test_env(dir: &Path, cloud: &str, store: &str) -> Env {
        Env::from_pairs([
            ("RETASKABLE_CLOUD_URL", cloud.to_string()),
            ("RETASKABLE_BACKLOG_URL", store.to_string()),
            (
                "RETASKABLE_CHAT_CREDENTIALS_FILE",
                CHAT.folder(dir).join("credentials.json").to_string_lossy().into_owned(),
            ),
        ])
    }

    /// The bug (programs.md "The code agent hands the Chat Agent its own link"): a Chat Agent with no stored token
    /// and no window beside it never linked itself. `auto_link` is what the code agent now drives in its place.
    #[tokio::test]
    async fn auto_link_gets_the_chat_agent_linked_to_every_step_it_was_missing() {
        let dir = tempfile::tempdir().unwrap();
        let (cloud, store) = (link::fake_cloud::spawn().await, link::fake_cloud::spawn().await);
        let env = test_env(dir.path(), &cloud.base(), &store.base());
        cloud.approve();
        store.approve();
        auto_link_every(
            &CHAT,
            dir.path(),
            &env,
            "1.2.3",
            Duration::from_millis(1),
            &RootLinks::default(),
        )
        .await
        .unwrap();
        let kept = CHAT.store(dir.path(), &env);
        assert!(
            matches!(kept.get(&cloud.base()), Ok(Some(_))),
            "the cloud's token wasn't kept"
        );
        assert!(
            matches!(kept.get(&store.base()), Ok(Some(_))),
            "the backlog store's token wasn't kept"
        );
        assert_eq!(cloud.asked(), 1);
        assert_eq!(store.asked(), 1);
    }

    #[tokio::test]
    async fn auto_link_leaves_a_step_alone_once_it_already_holds_a_token() {
        let dir = tempfile::tempdir().unwrap();
        let (cloud, store) = (link::fake_cloud::spawn().await, link::fake_cloud::spawn().await);
        let env = test_env(dir.path(), &cloud.base(), &store.base());
        CHAT.store(dir.path(), &env)
            .set(&cloud.base(), "already-linked")
            .unwrap();
        CHAT.store(dir.path(), &env)
            .set(&store.base(), "already-linked")
            .unwrap();
        auto_link_every(
            &CHAT,
            dir.path(),
            &env,
            "1.2.3",
            Duration::from_millis(1),
            &RootLinks::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            cloud.asked(),
            0,
            "a step that already holds a token is never asked for a new code"
        );
        assert_eq!(store.asked(), 0);
    }

    #[tokio::test]
    async fn auto_link_stops_at_the_first_step_that_is_refused_and_keeps_what_came_before() {
        let dir = tempfile::tempdir().unwrap();
        let (cloud, store) = (link::fake_cloud::spawn().await, link::fake_cloud::spawn().await);
        let env = test_env(dir.path(), &cloud.base(), &store.base());
        cloud.approve();
        store.refuse("access_denied");
        let err = auto_link_every(
            &CHAT,
            dir.path(),
            &env,
            "1.2.3",
            Duration::from_millis(1),
            &RootLinks::default(),
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("backlog store"), "{err:#}");
        let kept = CHAT.store(dir.path(), &env);
        assert!(
            matches!(kept.get(&cloud.base()), Ok(Some(_))),
            "the cloud step still linked"
        );
        assert!(
            matches!(kept.get(&store.base()), Ok(None)),
            "the refused step kept nothing"
        );
    }

    /// programs.md "One approval mints every program's sibling link": once this computer holds its own links,
    /// the Chat Agent's get minted with no code shown and nothing to approve.
    #[tokio::test]
    async fn auto_link_mints_the_chat_agent_with_no_approval_when_the_root_already_holds_its_own_links() {
        let dir = tempfile::tempdir().unwrap();
        let (cloud, store) = (link::fake_cloud::spawn().await, link::fake_cloud::spawn().await);
        cloud.support_mint();
        store.support_mint();
        let env = test_env(dir.path(), &cloud.base(), &store.base());
        let own = RootLinks {
            cloud: Some(root_link(dir.path(), "cloud", &cloud.base(), CLOUD_TARGET)),
            store: Some(root_link(dir.path(), "store", &store.base(), BACKLOG_TARGET)),
        };
        auto_link_every(&CHAT, dir.path(), &env, "1.2.3", Duration::from_millis(1), &own)
            .await
            .unwrap();
        let kept = CHAT.store(dir.path(), &env);
        assert_eq!(
            kept.get(&cloud.base()).unwrap().as_deref(),
            Some(link::fake_cloud::MINTED_REFRESH)
        );
        assert_eq!(
            kept.get(&store.base()).unwrap().as_deref(),
            Some(link::fake_cloud::MINTED_REFRESH)
        );
        assert_eq!(cloud.asked(), 0, "minting never asks for a device code");
        assert_eq!(store.asked(), 0);
        assert_eq!(cloud.minted(), 1);
        assert_eq!(store.minted(), 1);
        assert_eq!(store.mints.lock().unwrap()[0]["role"], json!("chat"));
        assert!(
            cloud.mint_bearers.lock().unwrap()[0].starts_with("Bearer "),
            "the root's access token, not its refresh token, is the bearer"
        );
    }

    /// An older site or store (404 on `/mint`) is read as "not supported here": the Chat Agent falls back to its
    /// own device flow exactly as before minting existed.
    #[tokio::test]
    async fn auto_link_falls_back_to_the_device_flow_when_minting_isnt_supported() {
        let dir = tempfile::tempdir().unwrap();
        let (cloud, store) = (link::fake_cloud::spawn().await, link::fake_cloud::spawn().await);
        // Neither fake calls `support_mint()`: `/mint` answers 404, as an agent-repo this old would see today.
        cloud.approve();
        store.approve();
        let env = test_env(dir.path(), &cloud.base(), &store.base());
        let own = RootLinks {
            cloud: Some(root_link(dir.path(), "cloud", &cloud.base(), CLOUD_TARGET)),
            store: Some(root_link(dir.path(), "store", &store.base(), BACKLOG_TARGET)),
        };
        auto_link_every(&CHAT, dir.path(), &env, "1.2.3", Duration::from_millis(1), &own)
            .await
            .unwrap();
        let kept = CHAT.store(dir.path(), &env);
        assert_eq!(
            kept.get(&cloud.base()).unwrap().as_deref(),
            Some(link::fake_cloud::REFRESH)
        );
        assert_eq!(cloud.asked(), 1, "fell back to its own device flow");
        assert_eq!(store.asked(), 1);
    }

    /// The CI runner has no auto-link of its own (programs.md "Scope"): [`mint_silently`] only ever mints, never
    /// opens its own device flow, whether minting is supported or not.
    #[tokio::test]
    async fn mint_silently_links_the_ci_runner_with_no_approval_and_never_starts_its_own_device_flow() {
        let dir = tempfile::tempdir().unwrap();
        let store = link::fake_cloud::spawn().await;
        store.support_mint();
        let env = Env::from_pairs([
            ("RETASKABLE_BACKLOG_URL", store.base()),
            (
                "RETASKABLE_CI_CREDENTIALS_FILE",
                CI.folder(dir.path())
                    .join("credentials.json")
                    .to_string_lossy()
                    .into_owned(),
            ),
        ]);
        let own = RootLinks {
            cloud: None,
            store: Some(root_link(dir.path(), "store", &store.base(), BACKLOG_TARGET)),
        };
        mint_silently(&CI, dir.path(), &env, &own).await.unwrap();
        let kept = CI.store(dir.path(), &env);
        assert_eq!(
            kept.get(&store.base()).unwrap().as_deref(),
            Some(link::fake_cloud::MINTED_REFRESH)
        );
        assert_eq!(store.mints.lock().unwrap()[0]["role"], json!("ci"));
        assert_eq!(store.asked(), 0, "mint_silently never starts a device flow");
    }

    /// No root link yet (this computer hasn't done its own setup): [`mint_silently`] does nothing, the same fail-
    /// closed rule `auto_link` already follows (programs.md "Fail closed").
    #[tokio::test]
    async fn mint_silently_does_nothing_with_no_root_link() {
        let dir = tempfile::tempdir().unwrap();
        let store = link::fake_cloud::spawn().await;
        store.support_mint();
        let env = Env::from_pairs([
            ("RETASKABLE_BACKLOG_URL", store.base()),
            (
                "RETASKABLE_CI_CREDENTIALS_FILE",
                CI.folder(dir.path())
                    .join("credentials.json")
                    .to_string_lossy()
                    .into_owned(),
            ),
        ]);
        mint_silently(&CI, dir.path(), &env, &RootLinks::default())
            .await
            .unwrap();
        assert_eq!(store.minted(), 0);
        let kept = CI.store(dir.path(), &env);
        assert!(matches!(kept.get(&store.base()), Ok(None)));
    }
}
