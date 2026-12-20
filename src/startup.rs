//! Startup helpers for the binary: the log filter, the settings it logs at launch, and the shutdown wait.
use std::sync::Arc;

use retaskable_agent::env::Env;
use retaskable_agent::{config, local_model, store, tags};

pub(crate) fn log_tags(tag_list: &[String]) {
    tracing::info!(
        "Tags: {}",
        if tag_list.is_empty() {
            "none".to_string()
        } else {
            tag_list.join(", ")
        }
    );
}

/// Resolves and logs this run's settings: this computer's tags, the poll interval, the local
/// model and Cursor's models, and watches the local model if it's on. Returns the effective tags,
/// since [`serve`] needs them for the cloud view.
pub(crate) fn log_runtime_settings(
    cfg: &config::ConfigFile,
    machine: &store::MachineStore,
    engine_choice: &config::EngineChoiceConfig,
    lane_count: u32,
    env: &Env,
    local: &local_model::LocalModel,
) -> tags::LiveTags {
    let found = tags::found_tags(&tags::machine_facts(env));
    let overrides = machine.tags();
    let tag_list = tags::effective_tags(&found, overrides.as_ref(), env);
    log_tags(&tag_list);
    let poll_interval_sec = config::poll_interval_sec(cfg, env);
    let local_model = config::local_model(cfg, env);
    tracing::info!(
        "Settings: {lane_count} lane(s), checking every {poll_interval_sec}s, local model {}",
        if local_model.enabled {
            format!("{} at {}", local_model.model, local_model.base_url)
        } else {
            "off".to_string()
        }
    );
    // 07-orchestrator-loop.md section 7.2: while local is on, watch whether it's up, once per
    // computer (not per project) — a local session running against it is a later slice, since no
    // orchestrator exists yet to start one.
    if local_model.enabled {
        tracing::info!("Watching the local model at {}", local_model.base_url);
        tokio::spawn(local_model::watch(local.clone()));
    }
    // agent-settings.md section 3.1: the computer-wide shape of `engineChoice` (resolved per
    // project and role group above), and Cursor's model per tier. Cursor's models aren't read by
    // anything yet (engines.md section 3.4, a later slice), so still only logged.
    let cursor_models = config::cursor_models(cfg, env);
    tracing::info!(
        "Engines: default {}, lanes [{}], Cursor models top {}, implementer {}, scout {}",
        engine_choice.default.unwrap_or(config::Engine::Claude),
        engine_choice
            .lanes
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", "),
        cursor_models.top.as_deref().unwrap_or("auto"),
        cursor_models.implementer.as_deref().unwrap_or("auto"),
        cursor_models.scout.as_deref().unwrap_or("auto"),
    );
    tag_list.into()
}

pub(crate) fn filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_env("RETASKABLE_LOG").unwrap_or_else(|_| "info".into())
}

pub(crate) async fn shutdown(quit_now: Arc<tokio::sync::Notify>) {
    #[cfg(not(windows))]
    {
        // Linux/macOS's own Quit path (a service stop, a `kill`) as well as Ctrl+C.
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("installing a SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
            _ = quit_now.notified() => {}
        }
    }
    #[cfg(windows)]
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = quit_now.notified() => {}
        }
    }
    tracing::info!("Stopping");
}
