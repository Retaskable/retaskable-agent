//! Starts the outbound cloud links (split out of `main.rs`).
use std::path::Path;
use std::sync::Arc;

use retaskable_agent::env::Env;
use retaskable_agent::{backlog, connector, link, program_link, view};

use crate::auto_link_backlog;

/// cloud.md section 5 / environments.md section 3.4: starts one outbound link to each cloud,
/// every project on it, and the shared backlog's auto-link beside them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn link_clouds(
    cloud_urls: &[String],
    keychain: &Arc<dyn link::TokenStore>,
    http: &reqwest::Client,
    view: &Arc<view::AgentView>,
    exit: &Arc<view::Exit>,
    dir: &Path,
    version: &str,
    env: &Env,
    links: &link::pending::Links,
) -> Vec<connector::Connector> {
    let connectors: Vec<_> = cloud_urls
        .iter()
        .map(|url| {
            connector::Connector::start(
                url,
                keychain.clone(),
                http.clone(),
                view.clone(),
                connector::Timing::default(),
                exit.clone(),
                dir,
            )
        })
        .collect();
    // installers/03-the-bundle-agent-bundle.md section 3.10: named once, after the connections above
    // start, so the log says whether this build is linked — the start check greps for it, and a
    // release build has no other way to tell.
    let backlog_url = backlog::url(env);
    tracing::info!(
        "{}",
        link::links_line(cloud_urls, &backlog_url, |url| matches!(keychain.get(url), Ok(Some(_))))
    );
    // installers/04-every-agent-on-the-shared-backlog-shared.md: once this computer already holds a
    // retaskable.com link, the shared backlog's device flow starts by itself too, opening its own
    // `/link` page. Fire-and-forget so a slow or unreachable store doesn't delay serving `/api/health`;
    // it isn't tried again this run (a failed or expired code waits for the next start).
    if cloud_urls.iter().any(|url| matches!(keychain.get(url), Ok(Some(_)))) {
        tokio::spawn(auto_link_backlog(
            links.clone(),
            keychain.clone(),
            http.clone(),
            env.clone(),
            version.to_string(),
        ));
    }
    // programs.md "The code agent hands the Chat Agent its own link": once this computer already holds its own
    // backlog link, it hands the Chat Agent (its own, separate credential identity) the same kind of link, rather
    // than leaving a manual `retaskable-chat-agent link` as the only way on a computer with no window to auto-link it
    // itself (one-install.md section 3). Fire-and-forget, same as the backlog auto-link above: a failed or expired
    // code waits for the next start.
    //
    // programs.md "One approval mints every program's sibling link": `own` carries this computer's own, already-live
    // access tokens (the connector's for retaskable.com, `main.rs`'s `store_tokens` for the store, set as each
    // slot's primary before this runs) so both `auto_link` and the CI runner's own mint below can ask for a sibling
    // with no person in the loop, ahead of (for the Chat Agent) or instead of (for the CI runner) a device flow.
    let own = program_link::RootLinks {
        cloud: view.item_commands.cloud.get(),
        store: view.item_commands.store.get(),
    };
    if matches!(keychain.get(&backlog_url), Ok(Some(_))) {
        let (chat_dir, chat_env, chat_version, chat_own) =
            (dir.to_path_buf(), env.clone(), version.to_string(), own.clone());
        tokio::spawn(async move {
            if let Err(e) =
                program_link::auto_link(&program_link::CHAT, &chat_dir, &chat_env, &chat_version, &chat_own).await
            {
                tracing::warn!("Couldn't link the Chat Agent: {e:#}");
            }
        });
        let (ci_dir, ci_env) = (dir.to_path_buf(), env.clone());
        tokio::spawn(async move {
            if let Err(e) = program_link::mint_silently(&program_link::CI, &ci_dir, &ci_env, &own).await {
                tracing::warn!("Couldn't mint the CI runner's link: {e:#}");
            }
        });
    }
    connectors
}
