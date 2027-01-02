//! Startup helpers for the binary: the log, the settings it logs at launch, and the shutdown wait.
use std::sync::Arc;

use retaskable_agent::env::Env;
use retaskable_agent::{config, release, store, tags};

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

/// Resolves and logs this run's settings: this computer's tags, the poll interval
/// and Cursor's models. Returns the effective tags, since [`serve`] needs them for the cloud view.
pub(crate) fn log_runtime_settings(
    cfg: &config::ConfigFile,
    machine: &store::MachineStore,
    engine_choice: &config::EngineChoiceConfig,
    lane_count: u32,
    env: &Env,
) -> tags::LiveTags {
    let found = tags::found_tags(&tags::machine_facts(env));
    let overrides = machine.tags();
    let tag_list = tags::effective_tags(&found, overrides.as_ref(), env);
    log_tags(&tag_list);
    let poll_interval_sec = config::poll_interval_sec(cfg, env);
    tracing::info!("Settings: {lane_count} lane(s), checking every {poll_interval_sec}s");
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

/// installers/03-the-bundle-agent-bundle.md section 3.7: a release build has no terminal, so
/// `console.log`/`info`/`debug`/`warn`/`error` go to `retaskable.log` in its log folder
/// instead, rotated at 10 MB with 3 old ones kept; a checkout logs to its terminal as before.
/// The first line names the build, and an uncaught panic is logged with its stack.
pub(crate) fn init_logging(build: Option<&release::Build>, env: &Env) {
    match build {
        Some(b) => {
            let logs_dir = release::logs_dir(b, env);
            match release::RotatingLog::open(&logs_dir) {
                Ok(log) => tracing_subscriber::fmt()
                    .with_env_filter(filter())
                    .with_ansi(false)
                    .with_writer(log)
                    .init(),
                Err(e) => {
                    log_to_console();
                    tracing::warn!("couldn't open {}: {e}", logs_dir.join("retaskable.log").display());
                }
            }
            tracing::info!("{}", release::build_line(b));
            std::panic::set_hook(Box::new(|info| {
                tracing::error!(
                    "Retaskable crashed: {info}\n{}",
                    std::backtrace::Backtrace::force_capture()
                );
                // A panic that takes the start down before the tray is up is seen in a dialog too.
                if std::thread::current().name() == Some("main") {
                    retaskable_agent::crash_dialog::on_failure(&info.to_string());
                }
            }));
        }
        None => log_to_console(),
    }
}

/// The terminal menu keeps the console's lines in its log pane while it is up.
fn log_to_console() {
    tracing_subscriber::fmt()
        .with_env_filter(filter())
        .with_writer(retaskable_agent::terminal_menu::console::ConsoleWriter(
            retaskable_agent::terminal_menu::console::ConsoleCapture::console(),
        ))
        .init();
}

fn filter() -> tracing_subscriber::EnvFilter {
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
